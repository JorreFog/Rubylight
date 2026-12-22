//! Desktop and program audio from PipeWire, and Opus.
use crate::pw::{self, Kind, Open, Samples};
use anyhow::{Context, Result};
use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

mod opus;
mod samples;
pub use opus::{Opus, OpusDecoder};
use samples::CaptureSamples;

/// What capture asks the graph for: 5.3 ms, where Windows delivers every 10 ms. The whole desktop
/// runs at the pace of its quickest program and PipeWire rounds down to a power of two, so half
/// of this makes games crackle and drops sound on a busy PC. The host's own sinks set a pace
/// of their own (`pw::SINK_QUANTUM`), which wins over this; a real device keeps this one.
const LATENCY_FRAMES: u32 = 256;
/// The most the host lets wait; a reader later than this lost what came before.
const ROOM: Duration = Duration::from_millis(200);

/// Samples between PipeWire's data thread and the reader.
struct Inbox {
    waiting: Mutex<Waiting>,
    ready: Condvar,
}
struct Waiting {
    samples: Vec<f32>,
    limit: usize,
    lost: u64,
    ended: bool,
    trace: Option<Vec<butterpollo_media_policy::audio_cadence::Captured>>,
    position: u64,
}
impl Samples for Inbox {
    fn process(&self, samples: &mut [f32], channels: usize) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let frames = (samples.len() / channels) as u64;
        let position = waiting.position;
        waiting.position += frames;
        if let Some(trace) = &mut waiting.trace {
            let now = crate::os_helpers::qpc_ms();
            trace.push(butterpollo_media_policy::audio_cadence::Captured {
                read_ms: now,
                device_qpc_ms: now,
                position,
                frames: frames as u32,
                flags: 0,
            });
        }
        if waiting.samples.len() + samples.len() > waiting.limit {
            waiting.lost += frames;
        } else {
            waiting.samples.extend_from_slice(samples);
        }
        drop(waiting);
        self.ready.notify_one();
    }
    fn ended(&self) {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ended = true;
        self.ready.notify_one();
    }
}

pub struct Loopback {
    stream: pw::Stream,
    inbox: Arc<Inbox>,
    /// The other half of the exchange with the data thread, so neither side allocates.
    taken: Vec<f32>,
    samples: CaptureSamples,
    drained: Option<Instant>,
    delivered: Option<u64>,
    process: Option<crate::process::AudioProcess>,
    source: (usize, u32),
}
impl Loopback {
    pub fn new(output_channels: usize) -> Result<Self> {
        Self::new_sink(output_channels, "")
    }
    pub fn new_sink(output_channels: usize, sink: &str) -> Result<Self> {
        Self::new_sink_traced(output_channels, sink, false)
    }
    /// [`Self::new_sink`], recording every captured packet for `drain_trace` when `trace` is set.
    pub fn new_sink_traced(output_channels: usize, sink: &str, trace: bool) -> Result<Self> {
        Self::new_sink_rate_traced(output_channels, 48_000, sink, trace)
    }
    /// [`Self::new_sink_traced`] at `output_rate` Hz (48 kHz for Opus and standard PCM, or
    /// 96/176.4 kHz for negotiated Hi-Res PCM passthrough).
    pub fn new_sink_rate_traced(
        output_channels: usize,
        output_rate: u32,
        sink: &str,
        trace: bool,
    ) -> Result<Self> {
        let connection = pw::connect()?;
        let name = if sink.is_empty() {
            connection
                .default(pw::Default::Sink)
                .context("no audio output is available")?
        } else {
            sink.to_owned()
        };
        let node = connection
            .nodes()
            .into_iter()
            .find(|node| node.is_sink() && node.name == name)
            .with_context(|| format!("the audio output {name} is not available"))?;
        // Following the default sink is the route's business, which reopens the capture.
        Self::open(
            &connection,
            Kind::SinkCapture,
            &name,
            &node.positions(),
            output_channels,
            output_rate,
            None,
            trace,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn open(
        connection: &Arc<pw::Connection>,
        kind: Kind,
        target: &str,
        positions: &[u32],
        output_channels: usize,
        output_rate: u32,
        process: Option<crate::process::AudioProcess>,
        trace: bool,
    ) -> Result<Self> {
        use butterpollo_media_policy::audio::{Resampler, mix_is_identity, mix_matrix};
        let channels = positions.len();
        let mask = pw::mask(positions);
        let matrix = mix_matrix(channels, mask, output_channels)?;
        let mut resampler = Resampler::with_output_rate(48_000, output_rate, output_channels)?;
        resampler.preallocate_drift_table();
        let limit = (ROOM.as_millis() as usize * 48) * channels;
        let inbox = Arc::new(Inbox {
            waiting: Mutex::new(Waiting {
                samples: Vec::with_capacity(limit),
                limit,
                lost: 0,
                ended: false,
                trace: trace.then(Vec::new),
                position: 0,
            }),
            ready: Condvar::new(),
        });
        let stream = connection.stream(
            Open {
                kind,
                target: Some(target),
                name: "Rubylight capture",
                rate: 48_000,
                positions,
                latency_frames: LATENCY_FRAMES,
            },
            inbox.clone(),
        )?;
        Ok(Self {
            stream,
            inbox,
            taken: Vec::with_capacity(limit),
            samples: CaptureSamples {
                channels,
                resampler,
                output_rate: output_rate.max(1),
                identity: mix_is_identity(&matrix),
                matrix,
                input: Vec::with_capacity(limit),
                output: vec![0.; output_channels],
                trimmed: 0,
            },
            drained: None,
            delivered: None,
            process,
            source: (channels, mask),
        })
    }
    pub fn process_identity(&self) -> Option<butterpollo_session::audio_scope::Identity> {
        self.process.as_ref().map(|p| p.identity)
    }
    /// Wait up to `timeout` for captured audio.
    pub fn wait(&self, timeout: Duration) {
        let waiting = self
            .inbox
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _ = self
            .inbox
            .ready
            .wait_timeout_while(waiting, timeout, |w| w.samples.is_empty() && !w.ended);
    }
    pub fn event_driven(&self) -> bool {
        true
    }
    /// The sink's own channel count and speaker mask, before they are
    /// mixed to the output channels; a mask of 0 means the standard order.
    pub fn source(&self) -> (usize, u32) {
        self.source
    }
    /// How much audio is held between reads.
    pub fn buffer(&self) -> Duration {
        ROOM
    }
    /// The time since the previous call, None on the first.
    pub fn since_drained(&mut self) -> Option<Duration> {
        let now = Instant::now();
        self.drained
            .replace(now)
            .map(|at| now.saturating_duration_since(at))
    }
    /// None when no audio arrived since the last call, else how much was lost before it
    /// because there was no room.
    pub fn take_delivered(&mut self) -> Option<Duration> {
        self.delivered
            .take()
            .map(|frames| Duration::from_secs_f64(frames as f64 / 48_000.))
    }
    /// How much captured audio this host discarded since the last call (a backlog trimmed
    /// after a late wake, or the 100 ms cap), in 48 kHz samples.
    pub fn take_trimmed(&mut self) -> u64 {
        self.samples.take_trimmed(48_000)
    }
    /// Frames still in the resampler at 48 kHz.
    pub fn queued_frames_48k(&self) -> u64 {
        self.samples.queued(48_000)
    }
    /// What this capture holds that will never be sent because it is being dropped.
    pub fn take_discarded(&mut self) -> u64 {
        self.samples.take_trimmed(48_000) + self.queued_frames_48k()
    }
    /// Moves what waits into the resampler queue, so a capture being retired counts it.
    pub fn drain_pending(&mut self) {
        self.pull_pending();
    }
    /// Moves the packets traced since the last call into `into`; nothing without
    /// `audio_cadence_trace`.
    pub fn drain_trace(&mut self, into: &mut butterpollo_media_policy::audio_cadence::Trace) {
        let mut waiting = self
            .inbox
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for entry in waiting.trace.iter_mut().flat_map(|trace| trace.drain(..)) {
            into.capture(entry);
        }
    }
    pub fn read(&mut self, frames: usize) -> Result<Option<Vec<f32>>> {
        let mut out = Vec::new();
        Ok(self.read_into(frames, &mut out)?.then_some(out))
    }
    /// As [`Self::read`], into `out` (emptied first), whose room the audio thread reuses for
    /// every packet: whether a whole packet was there.
    pub fn read_into(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<bool> {
        anyhow::ensure!(
            self.process.as_ref().is_none_or(|process| process.alive()),
            "game audio process exited; waiting for a verified surviving game process"
        );
        self.stream.check()?;
        self.pull_pending();
        Ok(self.samples.read_into(frames, out))
    }
    fn pull_pending(&mut self) {
        let lost = {
            let mut waiting = self
                .inbox
                .waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if waiting.samples.is_empty() {
                return;
            }
            std::mem::swap(&mut waiting.samples, &mut self.taken);
            std::mem::take(&mut waiting.lost)
        };
        *self.delivered.get_or_insert(0) += lost;
        self.samples.push_packet(&self.taken);
        self.taken.clear();
    }
}

/// Opens the capture of one program's sound once it plays any.
pub struct ProcessActivation {
    process: crate::process::AudioProcess,
}
impl ProcessActivation {
    pub fn new(process: crate::process::AudioProcess) -> Result<Self> {
        pw::connect()?;
        Ok(Self { process })
    }
    pub fn identity(&self) -> butterpollo_session::audio_scope::Identity {
        self.process.identity
    }
    pub fn poll(&self, output_channels: usize) -> Result<Option<Loopback>> {
        self.poll_rate(output_channels, 48_000)
    }
    /// Returns at once: `None` until the program or a child of it has a stream to capture.
    pub fn poll_rate(&self, output_channels: usize, output_rate: u32) -> Result<Option<Loopback>> {
        anyhow::ensure!(
            self.process.alive(),
            "game process exited during audio activation"
        );
        let connection = pw::connect()?;
        let family = crate::process::family(self.process.identity.pid);
        let mut nodes: Vec<_> = connection
            .nodes()
            .into_iter()
            .filter(|node| node.plays() && node.pid.is_some_and(|pid| family.contains(&pid)))
            .collect();
        nodes.sort_by_key(|node| (!node.running, node.serial));
        let Some(node) = nodes.first() else {
            return Ok(None);
        };
        Loopback::open(
            &connection,
            Kind::AppCapture,
            &node.serial.to_string(),
            &node.positions(),
            output_channels,
            output_rate,
            Some(self.process.clone()),
            false,
        )
        .map(Some)
    }
}
