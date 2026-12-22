//! Running WebRTC transport handles, shared counters, audio/control senders and guest fan-out.

use super::{
    AudioPacket, Engine, FrameData, Hooks, IdrReason, SendQueue, Session, Submit, TransportOptions,
    TransportStats, VideoFrame, WebRtcAudioSink,
    worker::{DatagramPool, media_loop, receive_loop, start_threads},
};
use crate::sdp::VideoCodec;
use anyhow::{Context, Result};
use butterpollo_media_policy::audio::OpusLayout;
use butterpollo_win_graphics::timing::Signal;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Counters {
    pub(super) video_frames: AtomicU64,
    pub(super) video_bytes: AtomicU64,
    pub(super) video_dropped: AtomicU64,
    pub(super) audio_packets: AtomicU64,
    pub(super) audio_dropped: AtomicU64,
    pub(super) datagrams_sent: AtomicU64,
    pub(super) bytes_sent: AtomicU64,
    pub(super) send_errors: AtomicU64,
    pub(super) idr_requests: AtomicU64,
    pub(super) datagrams_received: AtomicU64,
    /// Received but not queued: the media thread was behind.
    pub(super) datagrams_dropped: AtomicU64,
    /// Not the peer's, or refused by str0m.
    pub(super) datagrams_rejected: AtomicU64,
    pub(super) datagram_errors: AtomicU64,
    pub(super) recv_errors: AtomicU64,
    /// Paced packets thrown away by the backlog cap.
    pub(super) paced_dropped: AtomicU64,
    pub(super) channel_sent: AtomicU64,
    pub(super) channel_dropped: AtomicU64,
    /// Video datagrams the loss switch (`webrtc_loss_permille`) threw away instead of sending.
    pub(super) simulated_losses: AtomicU64,
}

pub(super) struct Shared {
    pub(super) stop: AtomicBool,
    /// Set by every other thread after it queues work, so the media thread's one wait covers
    /// the pacer, str0m's timer and the queues.
    pub(super) wake: Signal,
    pub(super) authenticated: Arc<AtomicBool>,
    pub(super) pending_video: AtomicUsize,
    pub(super) pending_audio: AtomicUsize,
    pub(super) pending_datagrams: AtomicUsize,
    /// Live video bitrate (kbps) the media thread's [`SendQueue`] paces against.
    pub(super) stream_kbps: AtomicU32,
    /// Monotonically incremented whenever a video frame is dropped or fails to send (starting at
    /// `1` because a stream begins needing a keyframe). Compared separately against
    /// `producer_epoch` and `worker_epoch` so queueing a recovery keyframe never lets stale
    /// P-frames already in the channel pass the media thread ahead of that keyframe.
    pub(super) drop_epoch: AtomicU64,
    /// Highest `drop_epoch` for which the producer has queued a recovery keyframe.
    pub(super) producer_epoch: AtomicU64,
    /// Highest `drop_epoch` for which the media thread has written a recovery keyframe.
    pub(super) worker_epoch: AtomicU64,
    pub(super) last_idr_ms: AtomicU64,
    pub(super) epoch: Instant,
    pub(super) counters: Counters,
    pub(super) hooks: Hooks,
    pub(super) options: TransportOptions,
    /// Where the last datagram went: the remote end of the ICE pair str0m selected.
    pub(super) peer: std::sync::Mutex<Option<SocketAddr>>,
    /// Reusable incoming UDP datagram buffers returned from `webrtc-media` to `webrtc-recv`.
    pub(super) datagram_pool: DatagramPool,
}

impl Shared {
    pub(super) fn request_idr(&self, reason: IdrReason, now: Instant) {
        let at = now.saturating_duration_since(self.epoch).as_millis() as u64;
        self.last_idr_ms.store(at, Ordering::Relaxed);
        self.counters.idr_requests.fetch_add(1, Ordering::Relaxed);
        (self.hooks.idr)(reason);
    }

    pub(super) fn notify(&self) {
        if let Err(e) = self.wake.set() {
            tracing::error!("webrtc: waking the media thread failed: {e:#}");
        }
    }

    pub(super) fn mark_drop(&self) -> u64 {
        self.drop_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Nothing but a keyframe can go out.
    pub(super) fn need_keyframe(&self) -> bool {
        self.worker_epoch.load(Ordering::Acquire) < self.drop_epoch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn producer_needs_keyframe(&self) -> bool {
        self.producer_epoch.load(Ordering::Acquire) < self.drop_epoch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn clear_keyframe_for_test(&self) {
        let epoch = self.drop_epoch.load(Ordering::Acquire);
        self.producer_epoch.fetch_max(epoch, Ordering::AcqRel);
        self.worker_epoch.fetch_max(epoch, Ordering::AcqRel);
    }

    pub(super) fn drop_video(&self, reason: IdrReason) -> Submit {
        self.counters.video_dropped.fetch_add(1, Ordering::Relaxed);
        self.mark_drop();
        self.request_idr(reason, Instant::now());
        Submit::Dropped
    }
}

/// The queues of a running transport, for a session that sends it media it was given itself: a
/// guest's transport, fed by the owner's ([`Followers`]). Like [`AudioSender`] it does not own
/// the transport.
#[derive(Clone)]
pub struct Feed {
    tx: Sender<Command>,
    shared: Arc<Shared>,
}

impl Feed {
    /// As [`MediaHandle::submit_video`]: never blocks, and a frame this transport cannot take is
    /// dropped here alone, with its own keyframe request.
    pub fn submit_video(&self, frame: VideoFrame) -> Submit {
        queue_video(&self.shared, &self.tx, frame)
    }

    pub fn submit_audio(&self, packet: AudioPacket) -> Submit {
        queue_audio(&self.shared, &self.tx, packet)
    }

    pub fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
        set_stream_kbps(&self.shared, bitrate_kbps);
    }

    /// Nothing this transport holds can be decoded without a keyframe.
    pub(crate) fn missed_frame(&self) {
        self.shared.drop_video(IdrReason::WriteFailed);
    }
}

fn set_stream_kbps(shared: &Shared, bitrate_kbps: u32) {
    if shared.stream_kbps.load(Ordering::Relaxed) != bitrate_kbps
        && shared.stream_kbps.swap(bitrate_kbps, Ordering::Release) != bitrate_kbps
    {
        shared.notify();
    }
}

type FirstAttachHook = Arc<dyn Fn() + Send + Sync>;

/// The transports that are sent whatever a session's own transport is given, after it: the
/// guests watching the owner's stream (docs/browser-guests.md). Each has its own queues, pacer
/// and keyframe state, so a slow one drops frames alone. Empty for every other session, whose
/// media then takes exactly the path it took before guests existed.
#[derive(Default)]
pub struct Followers {
    feeds: std::sync::Mutex<Arc<[(u64, Feed)]>>,
    /// Latest BWE estimate (kbps) per guest transport, for the shared egress budget.
    bwe: std::sync::Mutex<std::collections::HashMap<u64, u32>>,
    /// The aggregate uplink estimate (kbps) every transport shares; 0 when unknown.
    uplink_kbps: AtomicU64,
    /// `feeds`' length, read without the lock: with nobody following, a frame takes no lock.
    count: AtomicUsize,
    /// Wakes parked video threads immediately when the first follower attaches (`0 -> 1`).
    wake: std::sync::Condvar,
    /// Optional hook fired outside the lock on a `0 -> 1` follower transition (e.g. requesting
    /// an IDR keyframe for a PC-owned guest room waking from 0-viewer park).
    on_first_attach: std::sync::Mutex<Option<FirstAttachHook>>,
}

impl Followers {
    /// Register a callback invoked whenever follower count transitions from `0` to `1`.
    pub fn set_on_first_attach(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.on_first_attach.lock().unwrap() = Some(Arc::new(hook));
    }

    /// Attach `feed` for guest `id`. Returns `true` when this transitions follower count from `0`
    /// to `1`, waking any parked video thread and invoking the first-attach hook.
    pub fn add(&self, id: u64, feed: Feed) -> bool {
        let first = {
            let mut feeds = self.feeds.lock().unwrap();
            let before = feeds.len();
            let mut list: Vec<(u64, Feed)> =
                feeds.iter().filter(|(i, _)| *i != id).cloned().collect();
            list.push((id, feed));
            *feeds = list.into();
            let after = feeds.len();
            self.count.store(after, Ordering::Release);
            let first = before == 0 && after > 0;
            if first {
                self.wake.notify_all();
            }
            first
        };
        if first {
            let hook = self.on_first_attach.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        first
    }

    /// False when `id` was not following.
    pub fn remove(&self, id: u64) -> bool {
        let mut feeds = self.feeds.lock().unwrap();
        let before = feeds.len();
        *feeds = feeds.iter().filter(|(i, _)| *i != id).cloned().collect();
        self.count.store(feeds.len(), Ordering::Release);
        self.bwe.lock().unwrap().remove(&id);
        feeds.len() != before
    }

    /// Record guest `id`'s latest BWE estimate (kbps); returns the smallest across guests.
    pub fn note_bwe(&self, id: u64, kbps: u32) -> Option<u32> {
        let mut bwe = self.bwe.lock().unwrap();
        bwe.insert(id, kbps);
        bwe.values().copied().min()
    }

    /// The smallest guest BWE estimate recorded; None when none has.
    pub fn min_bwe(&self) -> Option<u32> {
        self.bwe.lock().unwrap().values().copied().min()
    }

    /// The aggregate uplink estimate (kbps) the transports share; 0 when unknown.
    pub fn set_uplink_kbps(&self, kbps: u64) {
        self.uplink_kbps.store(kbps, Ordering::Release);
    }

    pub fn uplink_kbps(&self) -> u64 {
        self.uplink_kbps.load(Ordering::Acquire)
    }

    /// The bitrate one follower transport may pace at when the shared uplink estimate caps the
    /// encode: the uplink split over the followers plus the owner's own transport when it has
    /// one (a PC-owned guest room has none). Unknown uplink leaves the encode untouched.
    pub fn capped_bitrate(&self, encode_kbps: u32, owner_present: bool) -> u32 {
        let streams = self.len() as u32 + u32::from(owner_present);
        crate::bwe::egress_capped_kbps(encode_kbps, self.uplink_kbps(), streams)
    }

    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn has_any(&self) -> bool {
        !self.is_empty()
    }

    /// Wait up to `timeout` for at least one follower to attach. Returns `true` if a follower is
    /// now present.
    pub fn wait_for_any(&self, timeout: Duration) -> bool {
        if self.has_any() {
            return true;
        }
        let feeds = self.feeds.lock().unwrap();
        let (feeds, _) = self
            .wake
            .wait_timeout_while(feeds, timeout, |list| list.is_empty())
            .unwrap();
        !feeds.is_empty()
    }

    /// The followers now; a list taken under the lock and read outside it. None, without the
    /// lock, while nobody follows.
    pub(crate) fn snapshot(&self) -> Option<Arc<[(u64, Feed)]>> {
        if self.is_empty() {
            return None;
        }
        Some(self.feeds.lock().unwrap().clone()).filter(|feeds| !feeds.is_empty())
    }
}

pub(super) enum Command {
    Datagram {
        at: Instant,
        from: SocketAddr,
        data: Vec<u8>,
    },
    Video(VideoFrame, u64),
    Audio(AudioPacket),
    Control {
        data: Vec<u8>,
        binary: bool,
    },
    Gamepad {
        data: Vec<u8>,
        binary: bool,
    },
    RemoteCandidate(String),
    IceRestartAnswer(String),
    Stop,
}

/// The running transport. Dropping it stops the threads.
pub struct MediaHandle {
    pub(super) tx: Sender<Command>,
    pub(super) shared: Arc<Shared>,
    pub(super) threads: Vec<JoinHandle<()>>,
    pub(super) local: SocketAddr,
    pub(super) audio_layout: Option<OpusLayout>,
    pub(super) codec: VideoCodec,
    pub(super) followers: Arc<Followers>,
}

/// The audio side of a [`MediaHandle`], for the thread that encodes the host's sound. It does not
/// own the transport: closing the handle stops the threads, and a packet sent after that is
/// dropped.
#[derive(Clone)]
pub struct AudioSender {
    tx: Sender<Command>,
    shared: Arc<Shared>,
    layout: OpusLayout,
    followers: Arc<Followers>,
}

impl AudioSender {
    /// The multistream layout the encoder must use: the one the client answered with.
    pub fn layout(&self) -> &OpusLayout {
        &self.layout
    }

    /// Never blocks; a full queue drops the packet (Opus conceals one).
    pub fn submit(&self, packet: AudioPacket) -> Submit {
        queue_audio_followed(&self.shared, &self.tx, &self.followers, packet)
    }
}

impl WebRtcAudioSink for AudioSender {
    fn layout(&self) -> &OpusLayout {
        AudioSender::layout(self)
    }

    fn submit(&self, packet: AudioPacket) -> Submit {
        AudioSender::submit(self, packet)
    }
}

/// The packet for this transport first, then a copy for each follower; an Opus packet is a few
/// hundred bytes.
fn queue_audio_followed(
    shared: &Shared,
    tx: &Sender<Command>,
    followers: &Followers,
    packet: AudioPacket,
) -> Submit {
    let Some(followers) = followers.snapshot() else {
        return queue_audio(shared, tx, packet);
    };
    let AudioPacket {
        data,
        capture,
        position,
    } = packet;
    let copy = |data: Vec<u8>| AudioPacket {
        data,
        capture,
        position,
    };
    for (_, feed) in followers.iter() {
        feed.submit_audio(copy(data.clone()));
    }
    queue_audio(shared, tx, copy(data))
}

/// Never blocks. A full queue drops the frame and requests an IDR, and until a keyframe goes
/// through nothing else is queued: it would reference the dropped frame. The media thread asks
/// for that keyframe again (`retry_keyframe`).
fn queue_video(shared: &Shared, tx: &Sender<Command>, frame: VideoFrame) -> Submit {
    let drop_epoch = shared.drop_epoch.load(Ordering::Acquire);
    if !frame.keyframe && shared.producer_epoch.load(Ordering::Acquire) < drop_epoch {
        shared
            .counters
            .video_dropped
            .fetch_add(1, Ordering::Relaxed);
        return Submit::Dropped;
    }
    if shared.pending_video.fetch_add(1, Ordering::AcqRel) >= shared.options.video_queue {
        shared.pending_video.fetch_sub(1, Ordering::AcqRel);
        return shared.drop_video(IdrReason::QueueFull);
    }
    // Advance only the producer's epoch here; the media thread advances `worker_epoch` only once
    // this keyframe is actually written, so older P-frames still in the channel stay gated.
    let epoch = if frame.keyframe {
        let current = shared.drop_epoch.load(Ordering::Acquire);
        shared.producer_epoch.fetch_max(current, Ordering::AcqRel);
        current
    } else {
        drop_epoch
    };
    if tx.send(Command::Video(frame, epoch)).is_err() {
        shared.pending_video.fetch_sub(1, Ordering::AcqRel);
        shared.mark_drop();
        shared
            .counters
            .video_dropped
            .fetch_add(1, Ordering::Relaxed);
        return Submit::Dropped;
    }
    shared.notify();
    Submit::Queued
}

/// The `control` channel of a [`MediaHandle`], for the input worker. Like [`AudioSender`] it does
/// not own the transport: a message sent after the handle closed is counted in `channel_dropped`
/// while the transport's state is still around. It holds that state weakly: the state owns the
/// transport's hooks, and a guest's hooks own its seat in the input worker, which keeps this
/// sender, so a strong one would keep the guest (and its pads) plugged in after it left.
#[derive(Clone)]
pub struct ControlSender {
    tx: Sender<Command>,
    shared: Weak<Shared>,
}

impl ControlSender {
    /// Never blocks. False when the transport is gone.
    pub fn send(&self, data: Vec<u8>, binary: bool) -> bool {
        let shared = self.shared.upgrade();
        if self.tx.send(Command::Control { data, binary }).is_err() {
            if let Some(shared) = shared {
                shared
                    .counters
                    .channel_dropped
                    .fetch_add(1, Ordering::Relaxed);
            }
            return false;
        }
        if let Some(shared) = shared {
            shared.notify();
        }
        true
    }
}

/// Non-owning handle for forwarding trickle ICE candidates and ICE-restart answers into a running
/// [`MediaHandle`].
#[derive(Clone)]
pub struct CandidateSender {
    tx: Sender<Command>,
    shared: Weak<Shared>,
}

impl CandidateSender {
    /// Never blocks. False when the transport is gone.
    pub fn send(&self, candidate: String) -> bool {
        if self.tx.send(Command::RemoteCandidate(candidate)).is_err() {
            return false;
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.notify();
        }
        true
    }

    /// Forward a client's SDP answer to a host-initiated ICE restart offer.
    /// Never blocks. False when the transport is gone.
    pub fn send_answer(&self, sdp: String) -> bool {
        if self.tx.send(Command::IceRestartAnswer(sdp)).is_err() {
            return false;
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.notify();
        }
        true
    }
}

fn queue_audio(shared: &Shared, tx: &Sender<Command>, packet: AudioPacket) -> Submit {
    if shared.pending_audio.fetch_add(1, Ordering::AcqRel) >= shared.options.audio_queue
        || tx.send(Command::Audio(packet)).is_err()
    {
        shared.pending_audio.fetch_sub(1, Ordering::AcqRel);
        shared
            .counters
            .audio_dropped
            .fetch_add(1, Ordering::Relaxed);
        return Submit::Dropped;
    }
    shared.notify();
    Submit::Queued
}

impl MediaHandle {
    /// Start the media thread for an accepted answer. `local` is the advertised host candidate.
    pub fn spawn(
        socket: UdpSocket,
        local: SocketAddr,
        session: Session<'_>,
        options: TransportOptions,
        hooks: Hooks,
    ) -> Result<Self> {
        let Session {
            rtc,
            ids,
            spec,
            authenticated,
        } = session;
        let epoch = Instant::now();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            wake: Signal::new().context("creating the media thread's wake event")?,
            authenticated: authenticated.clone(),
            pending_video: AtomicUsize::new(0),
            pending_audio: AtomicUsize::new(0),
            pending_datagrams: AtomicUsize::new(0),
            stream_kbps: AtomicU32::new(spec.video.bitrate_kbps),
            drop_epoch: AtomicU64::new(1),
            producer_epoch: AtomicU64::new(0),
            worker_epoch: AtomicU64::new(0),
            last_idr_ms: AtomicU64::new(0),
            epoch,
            counters: Counters::default(),
            hooks,
            options,
            peer: std::sync::Mutex::new(None),
            datagram_pool: DatagramPool::default(),
        });
        let (tx, rx) = mpsc::channel::<Command>();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .context("setting the receive timeout")?;
        let recv_socket = socket.try_clone().context("cloning the media socket")?;
        let engine = Engine::new(rtc, ids, spec, local, epoch, authenticated);
        let queue = SendQueue::new(
            options.pacing,
            spec.video.bitrate_kbps,
            Duration::from_secs_f64(1. / f64::from(spec.video.fps.max(1))),
            local.is_ipv6(),
            Instant::now(),
        )
        .with_loss(options.loss_permille);
        let (shared_rx, tx_rx) = (shared.clone(), tx.clone());
        let shared_media = shared.clone();
        let threads = start_threads(
            &shared,
            || {
                std::thread::Builder::new()
                    .name("webrtc-recv".into())
                    .spawn(move || receive_loop(recv_socket, tx_rx, shared_rx))
            },
            || {
                std::thread::Builder::new()
                    .name("webrtc-media".into())
                    .spawn(move || media_loop(engine, queue, socket, rx, shared_media))
            },
        )?;
        Ok(Self {
            tx,
            shared,
            threads,
            local,
            audio_layout: None,
            codec: spec.video.codec,
            followers: Arc::default(),
        })
    }

    /// The transports that get this one's media after it (the guests of the owner's stream).
    pub fn followers(&self) -> Arc<Followers> {
        self.followers.clone()
    }

    /// This transport's queues, for a session that follows another ([`Followers::add`]).
    pub fn feed(&self) -> Feed {
        Feed {
            tx: self.tx.clone(),
            shared: self.shared.clone(),
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// The client's address on the selected ICE pair, once media has gone out to it.
    pub fn peer(&self) -> Option<SocketAddr> {
        *self.shared.peer.lock().unwrap()
    }

    /// Whether both threads are still running. A session that ended (or was closed) is not.
    pub fn is_running(&self) -> bool {
        !self.threads.is_empty() && self.threads.iter().all(|t| !t.is_finished())
    }

    /// Hand a command to the media thread and wake it. False when the thread is gone.
    fn queue(&self, command: Command) -> bool {
        if self.tx.send(command).is_err() {
            return false;
        }
        self.shared.notify();
        true
    }

    /// Never blocks. A full queue drops the frame and requests an IDR, and until a keyframe goes
    /// through nothing else is queued: it would reference the dropped frame.
    ///
    /// With followers the frame is queued here first, then for each of them from the same
    /// buffer; what one of them cannot take is dropped for it alone.
    pub fn submit_video(&self, frame: VideoFrame) -> Submit {
        let Some(followers) = self.followers.snapshot() else {
            return queue_video(&self.shared, &self.tx, frame);
        };
        let VideoFrame {
            data,
            capture,
            keyframe,
        } = frame;
        let data = match data.share(self.codec) {
            Ok(data) => data,
            Err(e) => {
                // What the media thread does with a frame it cannot write, for every peer.
                tracing::error!("webrtc: {e:#}");
                for (_, feed) in followers.iter() {
                    feed.missed_frame();
                }
                return self.shared.drop_video(IdrReason::WriteFailed);
            }
        };
        let shared = |data: &Arc<[u8]>| VideoFrame {
            data: FrameData::Shared(data.clone()),
            capture,
            keyframe,
        };
        let submitted = queue_video(&self.shared, &self.tx, shared(&data));
        for (_, feed) in followers.iter() {
            feed.submit_video(shared(&data));
        }
        submitted
    }

    /// Never blocks; a full queue drops the packet (Opus conceals one).
    pub fn submit_audio(&self, packet: AudioPacket) -> Submit {
        queue_audio_followed(&self.shared, &self.tx, &self.followers, packet)
    }

    /// Update the live stream bitrate (kbps) the media thread's [`SendQueue`] paces against, and
    /// forward it to any guest transports following this stream.
    pub fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
        set_stream_kbps(&self.shared, bitrate_kbps);
        if let Some(followers) = self.followers.snapshot() {
            // The followers share one uplink with this transport: each paces at its share of
            // the aggregate budget, not at the whole encode copy each.
            let capped = self.followers.capped_bitrate(bitrate_kbps, true);
            for (_, feed) in followers.iter() {
                feed.set_bitrate_kbps(capped);
            }
        }
    }

    /// Record the Opus layout the answer agreed to, which [`AudioSender::layout`] hands the audio
    /// thread's encoder.
    pub fn with_audio_layout(mut self, layout: OpusLayout) -> Self {
        self.audio_layout = Some(layout);
        self
    }

    /// The audio end of the transport for the audio thread, which starts before the video worker
    /// takes this handle. `None` until the layout is recorded.
    pub fn audio_sender(&self) -> Option<AudioSender> {
        Some(AudioSender {
            tx: self.tx.clone(),
            shared: self.shared.clone(),
            layout: self.audio_layout.clone()?,
            followers: self.followers.clone(),
        })
    }

    pub fn send_control(&self, data: Vec<u8>, binary: bool) {
        self.send_channel(Command::Control { data, binary });
    }

    pub fn send_gamepad(&self, data: Vec<u8>, binary: bool) {
        self.send_channel(Command::Gamepad { data, binary });
    }

    fn send_channel(&self, command: Command) {
        if !self.queue(command) {
            self.shared
                .counters
                .channel_dropped
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The control-channel end of the transport for the input worker (rumble, mouse-mode), which
    /// does not own the handle.
    pub fn control_sender(&self) -> ControlSender {
        ControlSender {
            tx: self.tx.clone(),
            shared: Arc::downgrade(&self.shared),
        }
    }

    /// Forward a client trickle ICE candidate into the running transport.
    pub fn add_remote_candidate(&self, candidate: String) -> bool {
        self.queue(Command::RemoteCandidate(candidate))
    }

    /// Non-owning trickle candidate sender for the session actor.
    pub fn candidate_sender(&self) -> CandidateSender {
        CandidateSender {
            tx: self.tx.clone(),
            shared: Arc::downgrade(&self.shared),
        }
    }

    /// Whether the client may open the `input` channel. Set it once the session is authenticated.
    pub fn set_authenticated(&self, authenticated: bool) {
        self.shared
            .authenticated
            .store(authenticated, Ordering::Release);
    }

    pub fn stats(&self) -> TransportStats {
        let c = &self.shared.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        TransportStats {
            video_frames: get(&c.video_frames),
            video_bytes: get(&c.video_bytes),
            video_dropped: get(&c.video_dropped),
            audio_packets: get(&c.audio_packets),
            audio_dropped: get(&c.audio_dropped),
            datagrams_sent: get(&c.datagrams_sent),
            bytes_sent: get(&c.bytes_sent),
            send_errors: get(&c.send_errors),
            idr_requests: get(&c.idr_requests),
            datagrams_received: get(&c.datagrams_received),
            datagrams_dropped: get(&c.datagrams_dropped),
            datagrams_rejected: get(&c.datagrams_rejected),
            datagram_errors: get(&c.datagram_errors),
            recv_errors: get(&c.recv_errors),
            paced_dropped: get(&c.paced_dropped),
            channel_sent: get(&c.channel_sent),
            channel_dropped: get(&c.channel_dropped),
            simulated_losses: get(&c.simulated_losses),
        }
    }

    /// The video datagrams the loss switch has thrown away so far, for the `stream timings` line;
    /// None while the switch is off.
    pub fn simulated_losses(&self) -> Option<u64> {
        (self.shared.options.loss_permille > 0).then(|| {
            self.shared
                .counters
                .simulated_losses
                .load(Ordering::Relaxed)
        })
    }

    /// Stop and join the threads. Called from one of the transport's own hooks (the event hook
    /// runs on the media thread) it leaves that thread to finish by itself: a thread can't join
    /// itself.
    pub fn close(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.tx.send(Command::Stop);
        self.shared.notify();
        let current = std::thread::current().id();
        for thread in self.threads.drain(..) {
            if thread.thread().id() != current {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for MediaHandle {
    fn drop(&mut self) {
        self.close();
    }
}
