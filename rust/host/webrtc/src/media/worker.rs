//! Media transport receive/send threads, pacing loop and command dispatch.

use super::{
    Batch, EARLY_SEND, Engine, IDR_REQUEST_INTERVAL, IdrReason, RECV_DATAGRAM_BYTES, SendQueue,
    TransportEvent,
    handle::{Command, Shared},
};
use anyhow::{Context, Result};
use butterpollo_win_graphics::timing::Timer;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Maximum number of reusable incoming UDP datagram buffers kept in [`DatagramPool`].
pub(super) const DATAGRAM_POOL_CAP: usize = 64;
/// Default allocation capacity for pooled incoming UDP datagram buffers (covers MTU packets).
const DATAGRAM_BUF_INITIAL_CAP: usize = 2048;
/// Largest buffer capacity retained on recycle; oversized UDP packets are freed so
/// jumbo or garbage traffic cannot pin large allocations in the pool.
pub(super) const DATAGRAM_BUF_MAX_RETAINED_CAP: usize = 4096;

/// Bounded pool of reusable incoming UDP datagram buffers shared between `webrtc-recv`
/// and `webrtc-media` so steady-state input and RTCP traffic avoids per-datagram heap churn.
pub(super) struct DatagramPool {
    buffers: Mutex<Vec<Vec<u8>>>,
}

impl Default for DatagramPool {
    fn default() -> Self {
        Self {
            buffers: Mutex::new(Vec::with_capacity(DATAGRAM_POOL_CAP)),
        }
    }
}

impl DatagramPool {
    /// Pop a pooled buffer (or allocate one if empty) and copy `bytes` into it.
    pub(super) fn fill(&self, bytes: &[u8]) -> Vec<u8> {
        let mut buf = self
            .buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(bytes.len().max(DATAGRAM_BUF_INITIAL_CAP)));
        buf.clear();
        buf.extend_from_slice(bytes);
        buf
    }

    /// Return `buf` to the pool unless the pool is full or `buf` grew past
    /// [`DATAGRAM_BUF_MAX_RETAINED_CAP`].
    pub(super) fn recycle(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 || buf.capacity() > DATAGRAM_BUF_MAX_RETAINED_CAP {
            return;
        }
        buf.clear();
        let mut pool = self.buffers.lock().unwrap_or_else(PoisonError::into_inner);
        if pool.len() < DATAGRAM_POOL_CAP {
            pool.push(buf);
            return;
        }
        drop(pool);
        drop(buf);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Start the receive and media threads. If the media thread cannot start, the receive thread is
/// stopped and joined so the socket (and its port) is released before the error returns.
pub(super) fn start_threads(
    shared: &Shared,
    receive: impl FnOnce() -> std::io::Result<JoinHandle<()>>,
    media: impl FnOnce() -> std::io::Result<JoinHandle<()>>,
) -> Result<Vec<JoinHandle<()>>> {
    let receive = receive().context("starting the receive thread")?;
    match media() {
        Ok(media) => Ok(vec![receive, media]),
        Err(e) => {
            shared.stop.store(true, Ordering::Release);
            let _ = receive.join();
            Err(anyhow::Error::new(e).context("starting the media thread"))
        }
    }
}

/// Consecutive receive errors tolerated before the receive thread backs off: a lone error costs
/// one datagram and no latency, a persistent one must not spin the thread.
pub(super) const RECV_ERRORS_BEFORE_BACKOFF: u32 = 8;
pub(super) const RECV_ERROR_BACKOFF: Duration = Duration::from_millis(5);

/// Count one more consecutive receive error; the pause to take, if any.
pub(super) fn recv_error_backoff(consecutive: &mut u32) -> Option<Duration> {
    *consecutive = consecutive.saturating_add(1);
    (*consecutive >= RECV_ERRORS_BEFORE_BACKOFF).then_some(RECV_ERROR_BACKOFF)
}

pub(super) fn receive_loop(socket: UdpSocket, tx: Sender<Command>, shared: Arc<Shared>) {
    let mut buf = vec![0u8; RECV_DATAGRAM_BYTES];
    let mut consecutive_errors = 0u32;
    while !shared.stop.load(Ordering::Acquire) {
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                consecutive_errors = 0;
                let counters = &shared.counters;
                counters.datagrams_received.fetch_add(1, Ordering::Relaxed);
                // Only the datagram that takes the queue from empty to non-empty wakes the media
                // thread: the rest of a burst is already behind it in the channel, which the media
                // thread drains before it waits, so one signal covers the whole burst.
                let pending = shared.pending_datagrams.fetch_add(1, Ordering::AcqRel);
                if pending >= shared.options.datagram_queue {
                    shared.pending_datagrams.fetch_sub(1, Ordering::AcqRel);
                    if counters
                        .datagrams_dropped
                        .fetch_add(1, Ordering::Relaxed)
                        .is_multiple_of(1000)
                    {
                        tracing::warn!(
                            "webrtc: the media thread is behind, dropping received datagrams"
                        );
                    }
                    continue;
                }
                let command = Command::Datagram {
                    at: Instant::now(),
                    from,
                    data: shared.datagram_pool.fill(&buf[..len]),
                };
                if tx.send(command).is_err() {
                    return;
                }
                if pending == 0 {
                    shared.notify();
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                consecutive_errors = 0
            }
            // Windows reports an ICMP port-unreachable for an earlier send as a receive error.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            // Anything else costs the datagram, not the session: whoever can reach this port
            // must not be able to end it.
            Err(e) => {
                let n = shared.counters.recv_errors.fetch_add(1, Ordering::Relaxed);
                if n.is_multiple_of(100) {
                    tracing::warn!(
                        "webrtc: media socket receive failed ({} so far): {e}",
                        n + 1
                    );
                }
                if let Some(pause) = recv_error_backoff(&mut consecutive_errors) {
                    std::thread::sleep(pause);
                }
            }
        }
    }
}

pub(super) fn media_loop(
    mut engine: Engine,
    mut queue: SendQueue,
    socket: UdpSocket,
    rx: mpsc::Receiver<Command>,
    shared: Arc<Shared>,
) {
    // Match the host's other video/pacing media threads under MMCSS; test workers must not
    // boost their priority or consume MMCSS task slots.
    #[cfg(not(any(test, feature = "test-support")))]
    let _priority = butterpollo_win_graphics::capture::Priority::new();
    let result = (|| -> Result<()> {
        // The high-resolution waitable timer the host's other senders pace with; it belongs to
        // this thread.
        let timer = Timer::new().context("creating the pacing timer")?;
        // The datagrams being sent, kept between batches.
        let mut batch = Batch::default();
        // Cache the last reported peer address locally so steady-state sends skip `shared.peer.lock()`.
        let mut last_peer: Option<SocketAddr> = None;
        // Last ICE media destination classified as on-link or remote (WAN), so route probing
        // runs only when the selected path changes.
        let mut last_destination: Option<SocketAddr> = None;
        loop {
            if shared.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            // Reset before draining: whatever is queued after the drain sets it again, so the
            // wait below returns at once instead of sleeping on it.
            shared.wake.reset()?;
            if !drain_commands(&rx, &shared, |command| {
                handle_command(&mut engine, &shared, command)
            }) {
                return Ok(());
            }
            let timeout = engine.advance(Instant::now())?;
            // The frame's size first: it sets the pace its own packets are sent at.
            let frame = engine.take_frame_wire_bytes();
            if frame > 0 {
                queue.note_frame(frame);
            }
            for out in engine.drain_outgoing() {
                queue.push(out);
            }
            sync_pacing_bitrate(&mut queue, &shared);
            sync_pacing_destination(
                &mut queue,
                &mut last_destination,
                engine.media_destination(),
                butterpollo_win_io::net::routed_same_link,
            );
            if enforce_backlog(&mut queue, &shared) {
                engine.note_pacer_backlog(Instant::now());
            }
            dispatch(&mut engine, &shared);
            if engine.is_closed() {
                return Ok(());
            }
            let retry = retry_keyframe(&shared, engine.is_connected(), Instant::now());
            let timeout = retry.map_or(timeout, |retry| retry.min(timeout));
            send_due(&socket, &mut queue, &mut batch, &shared, &mut last_peer);
            let (rejected, failed) = engine.dropped_datagrams();
            shared
                .counters
                .datagrams_rejected
                .store(rejected, Ordering::Relaxed);
            shared
                .counters
                .datagram_errors
                .store(failed, Ordering::Relaxed);
            // The receive thread wakes this thread only for the datagram that took the queue
            // from empty, and a datagram is counted before its bytes are copied into the
            // channel: one that arrives as the drain above ends is already in the queue, so
            // drain again rather than sleep until the timer.
            if shared.pending_datagrams.load(Ordering::Acquire) > 0 {
                continue;
            }
            match queue.due(Instant::now()) {
                Some(due) if due < timeout => {
                    timer.until_paced_or_signal(due, &shared.wake)?;
                }
                _ => {
                    timer.until_or_signal(timeout, &shared.wake)?;
                }
            }
        }
    })();
    if let Err(e) = result {
        tracing::error!("webrtc: media thread stopped: {e:#}");
    }
    if !engine.connected {
        // `received` tells a browser that never reached this socket from one that did.
        tracing::warn!(
            media = %engine.local,
            received = engine.received,
            "webrtc: the stream ended before its media connected"
        );
    }
    engine.disconnect();
    (shared.hooks.event)(TransportEvent::Closed);
}

/// Refresh the pacer's stream bitrate from the latest value published by the session worker.
pub(super) fn sync_pacing_bitrate(queue: &mut SendQueue, shared: &Shared) {
    queue.set_stream_kbps(shared.stream_kbps.load(Ordering::Acquire));
}

/// Tell the pacer whether the video goes to this network or beyond it. That follows the address
/// the primary video is really sent to, never the WebSocket signalling peer, and is only worked
/// out again when that address changes. `None` clears it (ICE handover/disconnect or before the
/// first video RTP), so the next active path is classified from fresh traffic. The route
/// classifier is injectable for deterministic tests.
pub(super) fn sync_pacing_destination(
    queue: &mut SendQueue,
    last_destination: &mut Option<SocketAddr>,
    destination: Option<SocketAddr>,
    same_link: impl FnOnce(SocketAddr) -> bool,
) {
    if *last_destination == destination {
        return;
    }
    *last_destination = destination;
    let remote = match destination {
        Some(address) => !same_link(address),
        None => false,
    };
    queue.set_remote(remote);
}

/// The pacer fell further behind than it can ever catch up: what it holds is stale, so drop it
/// and start over from a keyframe instead of delivering late. Returns `true` when packets dropped.
pub(super) fn enforce_backlog(queue: &mut SendQueue, shared: &Shared) -> bool {
    if !queue.backlog_exceeded() {
        return false;
    }
    let dropped = queue.drop_paced() as u64;
    let total = shared
        .counters
        .paced_dropped
        .fetch_add(dropped, Ordering::Relaxed)
        + dropped;
    tracing::warn!(
        "webrtc: the pacer fell behind, dropped {dropped} packets ({total} so far), asking for a keyframe"
    );
    shared.mark_drop();
    shared.request_idr(IdrReason::PacerBacklog, Instant::now());
    true
}

/// Asks for the keyframe a connected transport is waiting for again, [`IDR_REQUEST_INTERVAL`]
/// after any request, and returns when to ask next. Not when a frame arrives that has to be
/// dropped: before the connection that used up the keyframe the guests share, and a guest whose
/// request was refused saw nothing of a still picture until its next resend.
pub(super) fn retry_keyframe(shared: &Shared, connected: bool, now: Instant) -> Option<Instant> {
    if !connected || !shared.need_keyframe() {
        return None;
    }
    let last = Duration::from_millis(shared.last_idr_ms.load(Ordering::Relaxed));
    let due = shared.epoch + last + IDR_REQUEST_INTERVAL;
    if now < due {
        return Some(due);
    }
    shared.request_idr(IdrReason::WaitingForKeyframe, now);
    Some(now + IDR_REQUEST_INTERVAL)
}

pub(super) fn handle_command(engine: &mut Engine, shared: &Shared, command: Command) {
    let counters = &shared.counters;
    match command {
        Command::Datagram { at, from, data } => {
            shared.pending_datagrams.fetch_sub(1, Ordering::AcqRel);
            // The outcome is counted from the engine's own tallies.
            engine.handle_datagram(at.min(Instant::now()), from, &data);
            shared.datagram_pool.recycle(data);
        }
        Command::Video(frame, epoch) => {
            shared.pending_video.fetch_sub(1, Ordering::AcqRel);
            let drop_epoch = shared.drop_epoch.load(Ordering::Acquire);
            if !frame.keyframe
                && (epoch < drop_epoch || shared.worker_epoch.load(Ordering::Acquire) < drop_epoch)
            {
                // Queued before a drop: it references a frame that never left.
                counters.video_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let (bytes, keyframe) = (frame.data.len() as u64, frame.keyframe);
            match engine.write_video(Instant::now(), frame) {
                Ok(true) => {
                    counters.video_frames.fetch_add(1, Ordering::Relaxed);
                    counters.video_bytes.fetch_add(bytes, Ordering::Relaxed);
                    if keyframe {
                        shared.worker_epoch.fetch_max(epoch, Ordering::AcqRel);
                    }
                }
                Ok(false) => {
                    // Not connected, or the path is down: this frame never left, so the next
                    // one needs a keyframe (`Connected` and `Reconnected` ask for it).
                    counters.video_dropped.fetch_add(1, Ordering::Relaxed);
                    shared.mark_drop();
                }
                Err(e) => {
                    tracing::error!("webrtc: {e:#}");
                    counters.video_dropped.fetch_add(1, Ordering::Relaxed);
                    shared.mark_drop();
                    shared.request_idr(IdrReason::WriteFailed, Instant::now());
                }
            }
        }
        Command::Audio(packet) => {
            shared.pending_audio.fetch_sub(1, Ordering::AcqRel);
            match engine.write_audio(Instant::now(), packet) {
                Ok(true) => {
                    counters.audio_packets.fetch_add(1, Ordering::Relaxed);
                }
                Ok(false) => {
                    counters.audio_dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    tracing::error!("webrtc: {e:#}");
                    counters.audio_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Command::Control { data, binary } => {
            let sent = engine.send_control(&data, binary);
            note_channel_send(shared, "control", sent);
        }
        Command::Gamepad { data, binary } => {
            let sent = engine.send_gamepad(&data, binary);
            note_channel_send(shared, "gamepad", sent);
        }
        Command::RemoteCandidate(candidate) => {
            engine.add_remote_candidate(&candidate);
        }
        Command::IceRestartAnswer(sdp) => match engine.accept_ice_restart_answer(&sdp) {
            Ok(true) => {}
            Ok(false) => {
                // No restart is pending: the answer was already accepted, or ICE recovered on
                // its own and cleared the offer. Not an error worth a warning.
                tracing::debug!(
                    "webrtc: ICE restart answer with no pending restart ignored (already answered or recovered)"
                );
            }
            Err(error) => {
                tracing::warn!("webrtc: ignoring ICE restart answer: {error:#}");
            }
        },
        Command::Stop => {}
    }
}

/// A message for the client that couldn't go: the channel isn't open, its buffer is full, or
/// the write failed. Counted, and logged for the first and every hundredth.
pub(super) fn note_channel_send(shared: &Shared, channel: &str, sent: Result<bool>) {
    let counters = &shared.counters;
    let why = match sent {
        Ok(true) => {
            counters.channel_sent.fetch_add(1, Ordering::Relaxed);
            return;
        }
        Ok(false) => "the channel is not open or its buffer is full".to_string(),
        Err(e) => format!("{e:#}"),
    };
    let n = counters.channel_dropped.fetch_add(1, Ordering::Relaxed);
    if n.is_multiple_of(100) {
        tracing::warn!(
            "webrtc: {channel} message not sent ({} so far): {why}",
            n + 1
        );
    }
}

fn dispatch(engine: &mut Engine, shared: &Shared) {
    for reason in engine.take_idr_requests() {
        shared.request_idr(reason, Instant::now());
    }
    for event in engine.take_events() {
        (shared.hooks.event)(event);
    }
}

pub(super) fn send_due(
    socket: &UdpSocket,
    queue: &mut SendQueue,
    batch: &mut Batch,
    shared: &Shared,
    last_peer: &mut Option<SocketAddr>,
) {
    let mut now = Instant::now();
    // The pacing timer wakes up to its learned lead early; that is on schedule for the first
    // paced batch, after which follow-up batches wait until `due <= now`.
    let mut early = EARLY_SEND;
    while queue.due(now).is_some_and(|due| due <= now + early) {
        queue.fill_batch(now, early, batch);
        if batch.packets.is_empty() {
            break;
        }
        if batch.paced_packets > 0 {
            early = Duration::ZERO;
        }
        if let Some(last) = batch.packets.last()
            && *last_peer != Some(last.destination)
        {
            *last_peer = Some(last.destination);
            *shared.peer.lock().unwrap() = *last_peer;
        }
        // The simulated link loses them before the socket; the pacer still spent their time.
        let lost = queue.remove_simulated_losses(&mut batch.packets);
        if lost != 0 {
            shared
                .counters
                .simulated_losses
                .fetch_add(lost as u64, Ordering::Relaxed);
        }
        // In order: each peer's run of datagrams in as few writes as segmentation allows.
        let mut rest = &batch.packets[..];
        while let Some(first) = rest.first() {
            let to = first.destination;
            let (run, tail) =
                rest.split_at(rest.iter().take_while(|out| out.destination == to).count());
            rest = tail;
            let sent = batch.segments.send(socket, run, to);
            let counters = &shared.counters;
            counters
                .datagrams_sent
                .fetch_add(sent.datagrams as u64, Ordering::Relaxed);
            counters
                .bytes_sent
                .fetch_add(sent.bytes as u64, Ordering::Relaxed);
            if let Some(e) = sent.error {
                // Loud, but not fatal: the peer may be between networks. Logged for the first
                // and every hundredth.
                let failed = sent.failed as u64;
                let n = counters.send_errors.fetch_add(failed, Ordering::Relaxed);
                if n.next_multiple_of(100) < n + failed {
                    tracing::warn!("webrtc: sending to {to} failed: {e}");
                }
            }
        }
        now = Instant::now();
        queue.sent(now, batch);
    }
    // The sent datagrams' buffers go now, not with the next batch.
    batch.packets.clear();
}

pub(super) const MAX_COMMANDS_PER_PASS: usize = 64;

/// Drain at most [`MAX_COMMANDS_PER_PASS`] commands in one worker tick so pacing/recv keep running.
/// Returns `false` when `Command::Stop` or sender disconnect ends the loop.
pub(super) fn drain_commands(
    rx: &mpsc::Receiver<Command>,
    shared: &Shared,
    mut handle: impl FnMut(Command),
) -> bool {
    let mut capped = true;
    for _ in 0..MAX_COMMANDS_PER_PASS {
        match rx.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => return false,
            Ok(command) => handle(command),
            Err(mpsc::TryRecvError::Empty) => {
                capped = false;
                break;
            }
        }
    }
    if capped {
        // Keep the wake signal armed so remaining commands run immediately on the next pass.
        shared.notify();
    }
    true
}
