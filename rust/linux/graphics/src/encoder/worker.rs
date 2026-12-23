//! The encoder's thread and its queues.
use super::{Encoded, Unit, picture::Writer};
use crate::capture::route::{self, Import};
use crate::{capture::GpuImage, frame_pool, overlay::Overlay, timing::Signal};
use anyhow::{Error, Result, anyhow};
use butterpollo_media_policy::rtsp::Negotiated;
use rubylight_linux_encode as native;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) struct Job {
    pub image: GpuImage,
    pub number: u64,
    pub idr: bool,
    pub kbps: u32,
    pub vbv_kbits: u32,
    /// The rate is a lower one for a moment.
    pub eased: bool,
    /// The most bytes the rate control lets a picture take, and what the host asked for.
    pub cap: Option<u64>,
    pub target: Option<u64>,
    pub white_nits: f32,
    pub overlay: Option<Overlay>,
    pub submitted: Instant,
}
#[derive(Default)]
struct Input {
    jobs: VecDeque<Job>,
    /// The first picture the client lost.
    lost: Option<u64>,
    stop: bool,
}
#[derive(Default)]
struct Output {
    ready: Vec<Encoded>,
    error: Option<Error>,
}
struct Shared {
    input: Mutex<Input>,
    work: Condvar,
    output: Mutex<Output>,
    signal: Signal,
    /// Submitted and not finished.
    backlog: AtomicUsize,
    /// Slices are put together into whole pictures.
    joined: AtomicBool,
    /// The encoder takes a new rate without a keyframe.
    follows: AtomicBool,
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
pub(super) struct Worker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    on_gpu: bool,
}
impl Worker {
    pub fn start(
        encoder: native::Encoder,
        settings: native::Settings,
        stream: Negotiated,
        on_gpu: bool,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            input: Mutex::default(),
            work: Condvar::new(),
            output: Mutex::default(),
            signal: Signal::new()?,
            backlog: AtomicUsize::new(0),
            joined: AtomicBool::new(settings.whole_frames),
            follows: AtomicBool::new(false),
        });
        let state = shared.clone();
        let thread = std::thread::Builder::new()
            .name("encoder".into())
            .spawn(move || {
                // Encoding on the CPU is long work, which must not hold up the real-time
                // threads that capture and send.
                // On a GPU the first picture opens the device and the encoder, which may take
                // longer than a real-time thread may run without a pause.
                let mut waits_for_gpu = settings.backend != native::Backend::Software;
                let mut _priority = None;
                let mut encoding = Encoding {
                    imported: false,
                    kbps: settings.bitrate_kbps,
                    vbv_kbits: settings.vbv_kbits,
                    eased: false,
                    writer: Writer::new(&settings, &stream),
                    encoder,
                    on_gpu,
                    live_rate: settings.backend == native::Backend::Software
                        && settings.codec == native::Codec::H264,
                    spent: Spent::default(),
                };
                while let Some((job, lost)) = state.next() {
                    let mut finished = false;
                    let result = encoding.run(job, lost, &state, &mut finished);
                    let failed = result.is_err();
                    if !failed && std::mem::take(&mut waits_for_gpu) {
                        _priority = Some(crate::capture::EncoderPriority::new());
                    }
                    if let Err(error) = result {
                        let mut output = lock(&state.output);
                        if output.error.is_none() {
                            tracing::warn!(error = %format!("{error:#}"), "a picture could not be encoded");
                            output.error = Some(error);
                        }
                    }
                    if !finished {
                        state.backlog.fetch_sub(1, Ordering::AcqRel);
                    }
                    // Output already gave its signal, and may be taken by now.
                    if failed || !finished {
                        let _ = state.signal.set();
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
            on_gpu,
        })
    }
    pub fn submit(&self, job: Job) {
        self.shared.backlog.fetch_add(1, Ordering::AcqRel);
        lock(&self.shared.input).jobs.push_back(job);
        self.shared.work.notify_one();
    }
    pub fn invalidate(&self, first: u64) {
        let mut input = lock(&self.shared.input);
        input.lost = Some(input.lost.map_or(first, |lost| lost.min(first)));
    }
    pub fn on_gpu(&self) -> bool {
        self.on_gpu
    }
    pub fn backlog(&self) -> usize {
        self.shared.backlog.load(Ordering::Acquire)
    }
    pub fn pending(&self) -> bool {
        self.backlog() > 0 || {
            let output = lock(&self.shared.output);
            !output.ready.is_empty() || output.error.is_some()
        }
    }
    pub fn signal(&self) -> &Signal {
        &self.shared.signal
    }
    /// Clears the event, unless it tells of something that was not taken yet. Output is stored
    /// before the event is set, so none is missed.
    pub fn arm(&self) {
        let output = lock(&self.shared.output);
        if output.ready.is_empty() && output.error.is_none() {
            let _ = self.shared.signal.reset();
        }
    }
    pub fn take(&self) -> Result<Vec<Encoded>> {
        let mut output = lock(&self.shared.output);
        if output.ready.is_empty()
            && let Some(error) = output.error.take()
        {
            return Err(error);
        }
        Ok(std::mem::take(&mut output.ready))
    }
    pub fn finish(&self) -> Result<Vec<Encoded>> {
        let timer = crate::timing::Timer::new()?;
        let until = Instant::now() + std::time::Duration::from_secs(10);
        while self.backlog() > 0 {
            anyhow::ensure!(Instant::now() < until, "the encoder does not answer");
            self.shared.signal.reset()?;
            if self.backlog() > 0 {
                let turn = Instant::now() + std::time::Duration::from_millis(100);
                timer.until_or_signal(turn, &self.shared.signal)?;
            }
        }
        self.take()
    }
    pub fn joined(&self) -> bool {
        self.shared.joined.load(Ordering::Acquire)
    }
    pub fn follows(&self) -> bool {
        self.shared.follows.load(Ordering::Acquire)
    }
    pub fn join_slices(&self) {
        self.shared.joined.store(true, Ordering::Release);
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let mut input = lock(&self.shared.input);
        input.stop = true;
        input.jobs.clear();
        drop(input);
        self.shared.work.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Shared {
    /// The next picture and the loss reported before it; `None` at the end.
    fn next(&self) -> Option<(Job, Option<u64>)> {
        let mut input = lock(&self.input);
        loop {
            if input.stop {
                return None;
            }
            if let Some(job) = input.jobs.pop_front() {
                return Some((job, input.lost.take()));
            }
            input = self
                .work
                .wait(input)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
    /// Hands over a piece. With a picture's last one the encoder counts as free in the same
    /// moment: whoever takes it, or waits for the encoder to finish, sees both or neither.
    fn deliver(&self, piece: Encoded, ends: bool) {
        let mut output = lock(&self.output);
        output.ready.push(piece);
        if ends {
            self.backlog.fetch_sub(1, Ordering::AcqRel);
        }
        drop(output);
        let _ = self.signal.set();
    }
}

struct Encoding {
    encoder: native::Encoder,
    writer: Writer,
    on_gpu: bool,
    /// The encoder takes a new rate without starting over.
    live_rate: bool,
    /// The encoder read a GPU buffer before.
    imported: bool,
    kbps: u32,
    vbv_kbits: u32,
    /// The last picture had a lower rate for a moment.
    eased: bool,
    spent: Spent,
}
/// Where the encoder thread's time went, for the log when a stream ends.
#[derive(Default)]
struct Spent {
    pictures: u32,
    waited: Duration,
    converted: Duration,
    encoded: Duration,
}
impl Drop for Spent {
    fn drop(&mut self) {
        let mean = |total: Duration| total.as_secs_f64() * 1e3 / f64::from(self.pictures.max(1));
        tracing::info!(
            pictures = self.pictures,
            wait_mean_ms = mean(self.waited),
            convert_mean_ms = mean(self.converted),
            encode_mean_ms = mean(self.encoded),
            "video encoder closed"
        );
    }
}
/// Whether a new rate is worth the keyframe that most encoders need for it. Less than a tenth
/// is within what the link estimate moves by itself.
fn worth_a_keyframe(from: u32, to: u32) -> bool {
    from.abs_diff(to) * 10 >= from.max(1)
}
impl Encoding {
    fn run(
        &mut self,
        job: Job,
        lost: Option<u64>,
        shared: &Shared,
        finished: &mut bool,
    ) -> Result<()> {
        if (job.kbps, job.vbv_kbits) != (self.kbps, self.vbv_kbits)
            && (self.live_rate
                || job.eased
                || self.eased
                || job.idr
                || worth_a_keyframe(self.kbps, job.kbps))
        {
            // Down and back up again: a keyframe would cost more than the lower rate saves.
            if job.eased || self.eased {
                self.encoder.follow_bitrate(job.kbps, job.vbv_kbits)?;
            } else {
                self.encoder.set_bitrate(job.kbps, job.vbv_kbits)?;
            }
            (self.kbps, self.vbv_kbits) = (job.kbps, job.vbv_kbits);
        }
        self.eased = job.eased;
        let mut idr = job.idr;
        let mut recovers = false;
        if let Some(lost) = lost
            && !idr
        {
            recovers = self.encoder.invalidate(lost as i64);
            idr = !recovers;
        }
        let joined = shared.joined.load(Ordering::Acquire);
        let mut whole: Option<Vec<u8>> = None;
        let mut index = 0;
        let piece = |bytes: Vec<u8>, unit: Unit, keyframe: bool| Encoded {
            bytes,
            framing: None,
            unit,
            idr: keyframe,
            after_invalidation: recovers && !keyframe,
            ltr_marked: false,
            frame_cap_bytes: job.cap,
            reencoded: false,
            frame_cap_target: job.target,
            latency: Some(job.submitted.elapsed()),
            ready_at: Some(Instant::now()),
            presentation: Some(job.image.captured),
        };
        let mut emit = |packet: native::Packet<'_>| {
            let ends = packet.last && !std::mem::replace(finished, true);
            let copy = |mut bytes: Vec<u8>| {
                bytes.extend_from_slice(packet.data);
                bytes
            };
            if joined || packet.keyframe || whole.is_some() || (packet.last && index == 0) {
                let bytes = whole
                    .take()
                    .unwrap_or_else(|| frame_pool::take(packet.data.len()));
                let bytes = copy(bytes);
                if packet.last {
                    shared.deliver(piece(bytes, Unit::Whole, packet.keyframe), ends);
                } else {
                    whole = Some(bytes);
                }
                return;
            }
            let bytes = copy(frame_pool::take(packet.data.len()));
            let unit = if packet.last {
                Unit::Last { index }
            } else {
                Unit::Slice { index }
            };
            index += 1;
            shared.deliver(piece(bytes, unit, false), ends);
        };
        let number = job.number as i64;
        if self.on_gpu {
            let image = job
                .image
                .texture
                .dmabuf()?
                .ok_or_else(|| anyhow!("the capture gave up its GPU buffers"))?;
            self.writer.check_gpu(&job);
            let result = self.encoder.encode_dmabuf(&image, number, idr, &mut emit);
            if !self.imported
                && let Some(maker) = job.image.texture.maker()
            {
                // The first picture tells whether this GPU can read such buffers at all.
                self.imported = result.is_ok();
                let gpu = job.image.gpu.key();
                let known = route::import(gpu, maker) != Import::Untried;
                if !known && (result.is_ok() || self.encoder.refused_buffer()) {
                    route::learn(gpu, maker, result.is_ok());
                }
            }
            result?;
        } else {
            let start = Instant::now();
            self.spent.waited += start - job.submitted;
            self.writer.write(&job, &mut self.encoder)?;
            let converted = Instant::now();
            self.encoder.encode(number, idr, &mut emit)?;
            self.spent.pictures += 1;
            self.spent.converted += converted - start;
            self.spent.encoded += converted.elapsed();
        }
        let follows = self.live_rate || self.encoder.follows_bitrate();
        shared.follows.store(follows, Ordering::Release);
        Ok(())
    }
}
