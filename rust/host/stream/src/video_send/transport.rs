//! Socket pacing consumes packets whose Moonlight timing was already written.
use super::{link_watch::LinkWatch, *};
use butterpollo_media_policy::{
    network_pacing,
    performance::Timing,
    stream_policy::{
        AdapterStall, JitterLine, SendDrop, SendJitter, SendLoss, SendLossRecovery, SendOutage,
    },
    wifi_keepawake::GapKeepAwake,
};
use butterpollo_session::multilink::Picture;
use butterpollo_win_graphics::timing::Timer;
use butterpollo_win_io::net::{Batch, BatchDrops, Link, WRITABLE_WAIT, WritableWaits};

/// How long the sender waits between frames before it looks for a new one,
/// while a test stall holds datagrams.
const HELD_POLL: Duration = Duration::from_millis(1);

/// How the transport thread waits when no prepared video frame is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleWait {
    /// Default path: sleep on the condvar with zero periodic wakeups.
    Park,
    /// A test stall holds batches: poll `send(None)` immediately to release them on time.
    Poll,
    /// Opt-in Wi-Fi keep-awake is active: wake at `deadline` or immediately on a new frame.
    Until(Instant),
}

impl Slot {
    /// Hands each prepared frame to `send`. On the default path (`IdleWait::Park`) this blocks
    /// on the condvar with zero extra wakeups; when test jitter holds datagrams (`Poll`) or
    /// opt-in Wi-Fi keep-awake schedules an idle tick (`Until`), `send(None)` runs between frames.
    fn transmit_with_idle(
        &self,
        idle_timer: &Timer,
        mut send: impl FnMut(Option<&Prepared>) -> Result<IdleWait>,
    ) -> Result<()> {
        let mut idle_wait = IdleWait::Park;
        loop {
            let frame = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if self.stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    if state.ready.is_some() {
                        break;
                    }
                    if std::mem::take(&mut state.wake_idle) {
                        break;
                    }
                    match idle_wait {
                        IdleWait::Park => {
                            state = self.ready_changed.wait(state).unwrap();
                        }
                        IdleWait::Poll => break,
                        IdleWait::Until(deadline) => {
                            if Instant::now() >= deadline {
                                break;
                            }
                            // Reset `ready_signal` while holding `state` so any concurrent
                            // `enqueue` or `wake_transport` either ran before this check or sets
                            // `ready_signal` after we release the lock.
                            let _ = self.ready_signal.reset();
                            state.timed_wait = true;
                            drop(state);
                            let _ = idle_timer.until_or_signals(
                                deadline,
                                &self.ready_signal,
                                Some(&self.stop_signal),
                            );
                            state = self.state.lock().unwrap();
                            state.timed_wait = false;
                            state.wake_idle = false;
                            break;
                        }
                    }
                }
                if self.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                let frame = state.ready.take();
                if let Some(frame) = &frame {
                    state.transmitting = true;
                    state.transmitting_frame = Some(frame.wire_frame);
                    state.transmitting_keyframe = frame.idr;
                    // A whole frame sent block by block stays one keyframe in
                    // flight: its first part counts all of it, so from there the
                    // remaining time stands in for the packetizer still building it.
                    if !frame.continues_whole() {
                        state.transmitting_remaining = None;
                    }
                    // Only while the packetizer is still on this frame: once it
                    // closed, `sending_keyframe` may be the next frame's.
                    if frame.whole
                        && frame.stream.is_some_and(|part| part.first)
                        && state.whole_open
                    {
                        state.sending_keyframe = false;
                    }
                    // Room for the packetizer; the backlog is the same.
                    self.ready_changed.notify_one();
                }
                frame
            };
            let Some(frame) = frame else {
                idle_wait = send(None)?;
                continue;
            };
            idle_wait = send(Some(&frame))?;
            {
                let mut state = self.state.lock().unwrap();
                state.transmitting = false;
                state.transmitting_frame = None;
                // More blocks of the whole frame follow: it stays in flight.
                let more = frame.whole
                    && frame.stream.is_some_and(|part| !part.last)
                    && (state.whole_open || state.ready.is_some());
                if !more {
                    state.transmitting_keyframe = false;
                    state.transmitting_remaining = None;
                }
                self.changed.notify_all();
            }
            self.recycle_slabs(frame.blocks);
        }
    }

    /// Wakes the stream thread only when the keyframe's remaining time
    /// crosses its recovery lead, not after every batch. Returns whether it
    /// did.
    #[cfg(test)]
    pub(super) fn recovery_progress(&self, remaining: Option<Duration>) -> bool {
        let mut last_open = None;
        self.recovery_progress_locked(remaining, &mut last_open)
    }

    /// Hot-path variant of [`Self::recovery_progress`] that reads the atomic
    /// `recovery_lead_nanos` mirror and skips `state.lock()` on every batch
    /// where the open/closed state matches `last_open`.
    pub(super) fn recovery_progress_cached(
        &self,
        remaining: Option<Duration>,
        last_open: &mut Option<bool>,
    ) -> bool {
        let lead_nanos = self.recovery_lead_nanos.load(Ordering::Acquire);
        let now_open = slot::lead_open(remaining, lead_nanos);
        if *last_open == Some(now_open) {
            return false;
        }
        self.recovery_progress_locked(remaining, last_open)
    }

    fn recovery_progress_locked(
        &self,
        remaining: Option<Duration>,
        last_open: &mut Option<bool>,
    ) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.transmitting_keyframe {
            let lead = state.recovery_lead;
            let open = |remaining: Option<Duration>| {
                remaining
                    .zip(lead)
                    .is_some_and(|(remaining, lead)| remaining <= lead)
            };
            let new_open = open(remaining);
            let crossed = open(state.transmitting_remaining) != new_open;
            state.transmitting_remaining = remaining;
            *last_open = Some(new_open);
            if crossed {
                self.changed.notify_all();
            }
            return crossed;
        }
        *last_open = Some(false);
        false
    }
}

/// What the paced sender keeps of the frame it is sending. A streamed frame
/// arrives as one part per FEC block and this lives from its first part to
/// its last; a whole frame is a single part.
struct Sending {
    wire_frame: u32,
    dequeued: Instant,
    /// When the first part was ready, which the send queue is counted from.
    prepared: Instant,
    bps: u64,
    /// The small-buffer cap this picture skips, while it leaves at the route's pace.
    capped_bps: Option<u64>,
    /// The stream's wire demand when the first batch may hold an average picture
    /// ([`network_pacing::opening_burst_payload_limit`]).
    opening_burst: Option<u64>,
    packets: usize,
    frame_bytes: usize,
    wire_bytes: usize,
    remaining_wire_bytes: usize,
    /// `remaining_wire_bytes` counted the whole frame with its first part.
    frame_wire_known: bool,
    recovery_overlap_safe: bool,
    /// Last recovery-lead open/closed state observed for this keyframe so
    /// per-batch progress checks avoid locking `state` when unchanged.
    /// `None` forces one sync on the first batch of a continued whole frame.
    recovery_last_open: Option<bool>,
    drops_before: BatchDrops,
    before: WritableWaits,
    pacing_wait: Duration,
    send_time: Duration,
    batches: usize,
    first_send: Option<Instant>,
    last_send: Option<Instant>,
    first_sent: Option<Instant>,
    lost: SendLoss,
    /// The socket refused more than FEC repairs: the rest is not sent.
    given_up: bool,
    abandoned: usize,
    /// Packets offered to the socket, refused ones included.
    sent_packets: usize,
    /// Bytes the socket took.
    sent_bytes: usize,
}

/// Add a part to the bytes the keyframe recovery estimate waits for, and
/// whether the frame's own size was counted. A whole frame sent block by
/// block is counted whole from its first part (`frame_wire`): the estimate
/// must not open admission while blocks are unbuilt, nor count its later
/// parts again.
pub(super) fn count_remaining(
    (remaining, known): (usize, bool),
    part_wire: usize,
    frame_wire: Option<usize>,
) -> (usize, bool) {
    match frame_wire {
        Some(frame_wire) => (remaining + frame_wire, true),
        None if known => (remaining, true),
        None => (remaining + part_wire, false),
    }
}

struct Transport<'a> {
    shared: &'a Slot,
    socket: Arc<ReplySocket>,
    s: Arc<Session>,
    /// The address `link` was routed for.
    routed: Option<SocketAddr>,
    c: Config,
    h: Shared,
    start: Instant,
    timer: Timer,
    batch: Batch,
    pacer: network_pacing::Pacer,
    /// Which pictures skip the pace cap of a client with a small receive buffer.
    recv_burst: network_pacing::RecvBurst,
    link: Option<Link>,
    /// The route, looked up off this thread.
    watch: Arc<LinkWatch>,
    link_due: Instant,
    reported_pacing: Option<u64>,
    slow_reported: Option<Instant>,
    outage: Option<SendOutage>,
    /// `BUTTERPOLLO_TEST_SEND_OUTAGE=..:stall`: a large frame meets a stalled
    /// adapter.
    stall: Option<AdapterStall>,
    /// `BUTTERPOLLO_TEST_SEND_JITTER`: Wi-Fi stalls hold the batches sent
    /// during them, as an access point would.
    jitter: Option<JitterLine<(SocketAddr, Vec<u8>, usize)>>,
    send_drop: Option<SendDrop>,
    send_loss: SendLossRecovery,
    batch_kb: usize,
    pacing_config: recovery::PacingConfig,
    send_buffer: crate::pyrowave_send::transport::SendBuffer,
    keepawake: GapKeepAwake,
}

impl<'a> Transport<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        shared: &'a Slot,
        socket: Arc<ReplySocket>,
        s: Arc<Session>,
        c: Config,
        h: Shared,
        start: Instant,
        pacing_due: Instant,
        send_loss: SendLossRecovery,
        send_drop: Option<SendDrop>,
        jitter: Option<SendJitter>,
        watch: Arc<LinkWatch>,
    ) -> Result<Self> {
        let mut batch = Batch::default();
        batch.waits = Some(Default::default());
        batch.dont_fragment = crate::stream::video_refuses_fragmentation();
        let batch_kb = 64;
        let pacing_config = recovery::PacingConfig::from_config(&c, false);
        let outage = SendOutage::from_env();
        let recv_burst = network_pacing::RecvBurst::new(s.config.client_recv_buf_kib, pacing_due);
        Ok(Self {
            shared,
            socket,
            s,
            routed: None,
            c,
            h,
            start,
            timer: Timer::new()?,
            batch,
            pacer: network_pacing::Pacer::new(pacing_due),
            recv_burst,
            link: None,
            watch,
            link_due: Instant::now(),
            reported_pacing: None,
            slow_reported: None,
            outage,
            stall: outage.and_then(|outage| outage.stall()),
            jitter: jitter.map(JitterLine::new),
            send_drop,
            send_loss,
            batch_kb,
            pacing_config,
            send_buffer: crate::pyrowave_send::transport::SendBuffer::default(),
            keepawake: GapKeepAwake::default(),
        })
    }
}

impl Transport<'_> {
    /// The frame a part belongs to begins: its pace and counters.
    fn begin(&mut self, frame: &Prepared) -> Sending {
        let dequeued = Instant::now();
        let s = &self.s;
        let period = s.stream_mode().period();
        let peer = frame.peer;
        // A client that roamed takes another route.
        if recovery::new_route(&mut self.routed, peer) {
            self.link = None;
        }
        let first = self.link.is_none();
        let route = self.watch.get(peer);
        self.link = Some(route);
        if first {
            recovery::warn_if_client_link_below_stream(s, route);
        }
        let steady = recovery::pace_with(
            s,
            self.pacing_config,
            &frame.packetizer,
            period,
            peer,
            route,
        );
        let recovery_frame = frame.idr || frame.after_invalidation;
        let pace = if recovery_frame {
            recovery::recovery_pace_with(
                s,
                self.pacing_config,
                &frame.packetizer,
                period,
                peer,
                route,
            )
        } else {
            steady
        };
        let configured_kbps = self.pacing_config.manual_pacing_kbps;
        let (bps, capped_bps) = recovery::picture_pace(
            s,
            pace,
            steady.burst_bps.filter(|_| !recovery_frame),
            frame.planned_frame.map(|(_, wire)| wire as u64),
            (frame.wire_frame, frame.idr),
            dequeued,
            &mut self.recv_burst,
            &mut self.pacer,
        );
        if Instant::now() >= self.link_due {
            crate::video_send::check_route_mtu(s, s.config.packet_size, self.watch.mtu(peer));
            recovery::report_selected_pacing(
                s,
                route,
                capped_bps.unwrap_or(bps),
                pace.needed,
                configured_kbps,
                &mut self.reported_pacing,
            );
        }
        self.send_buffer.fit(&self.socket, bps);
        // Only where the adaptive controller found room above the demand for a client it knows is
        // behind an access point. Keyframes and repairs stay spread.
        let opening_burst = (cfg!(target_os = "linux")
            && !frame.idr
            && !frame.after_invalidation
            && configured_kbps == 0
            && s.client_wireless()
            && s.automatic_pacing_enabled())
        .then_some(pace.needed);
        s.stats
            .video_frame
            .store(u64::from(frame.wire_frame) + 1, Ordering::Release);
        // Pre-record planned whole-frame counts before block 0 leaves so early-block
        // `0x5502` FEC reports arriving while later blocks still pace are not dropped by
        // `LinkRate::on_status`; `finish()` reconciles final actual sent counts.
        if frame.stream.is_none_or(|part| part.first)
            && let Some((planned_packets, planned_wire_bytes)) = frame.planned_frame
            && planned_packets > 0
        {
            s.record_link_sent(frame.wire_frame, planned_packets, planned_wire_bytes as u64);
        }
        // A full socket is waited on for about one picture period, shared by
        // every batch of this frame; transient ENOBUFS gets a separate recovery
        // window so startup bursts do not drop while QoS and adapter queues warm.
        self.batch.begin_frame_with_enobufs(
            network_pacing::frame_send_wait(period),
            network_pacing::enobufs_frame_wait(frame.wire_frame, period),
        );
        let waits = self.batch.waits.unwrap();
        Sending {
            wire_frame: frame.wire_frame,
            dequeued,
            prepared: frame.prepared,
            bps,
            capped_bps,
            opening_burst,
            packets: 0,
            frame_bytes: 0,
            wire_bytes: 0,
            remaining_wire_bytes: 0,
            frame_wire_known: false,
            recovery_overlap_safe: true,
            recovery_last_open: if frame.continues_whole() {
                None
            } else {
                Some(false)
            },
            drops_before: self.batch.drops(),
            before: waits,
            pacing_wait: Duration::ZERO,
            send_time: Duration::ZERO,
            batches: 0,
            first_send: None,
            last_send: None,
            first_sent: None,
            lost: if frame.stream.is_some() {
                SendLoss::streamed()
            } else {
                SendLoss::new(frame.layout)
            },
            given_up: false,
            abandoned: 0,
            sent_packets: 0,
            sent_bytes: 0,
        }
    }

    /// One batch to the socket, or to the test stall, outage or loss in its
    /// place. A held batch counts as sent. Returns `(bytes, sent_packets, sent_mask)`.
    fn send_chunk(
        &mut self,
        bytes: &[u8],
        stride: usize,
        peer: SocketAddr,
    ) -> Result<(usize, usize, u64)> {
        if self.jitter.is_some() {
            self.release_held()?;
            if let Some(line) = self.jitter.as_mut()
                && line.holds(self.start.elapsed())
            {
                let count = bytes.len() / stride;
                line.hold((peer, bytes.to_vec(), stride));
                return Ok((bytes.len(), count, recovery::full_mask(count)));
            }
        }
        self.socket_chunk(bytes, stride, peer)
    }

    /// The batches a test stall held, once it is over: in order and unpaced,
    /// as the access point's burst.
    fn release_held(&mut self) -> Result<()> {
        let Some(line) = self.jitter.as_mut() else {
            return Ok(());
        };
        let held: Vec<_> = line.release(self.start.elapsed()).collect();
        for (peer, bytes, stride) in held {
            self.socket_chunk(&bytes, stride, peer)?;
        }
        Ok(())
    }

    fn keepawake_target(&self) -> Option<SocketAddr> {
        self.keepawake
            .last_peer()
            .and_then(|fallback| self.s.active_video_peer(fallback))
    }

    /// Emits a best-effort 4-byte keep-awake datagram when opt-in Wi-Fi keep-awake is due.
    /// Never touches pacing debt, stream stats, or the congestion ledger.
    fn emit_keepawake(&mut self) {
        let interval_ms = self.s.wifi_keepawake_ms();
        if interval_ms == 0 {
            return;
        }
        let target = self.keepawake_target();
        if let Some(peer) = self.keepawake.due(Instant::now(), interval_ms, target) {
            let _ = self
                .socket
                .send_to(&rubylight_protocol::wifi_keepawake::DATAGRAM, peer);
        }
    }

    fn idle_wait(&self) -> IdleWait {
        if self.holding() {
            IdleWait::Poll
        } else if let Some(due) = self
            .keepawake
            .next_due(self.s.wifi_keepawake_ms(), self.keepawake_target())
        {
            IdleWait::Until(due)
        } else {
            IdleWait::Park
        }
    }

    /// Between frames while a test stall holds batches or opt-in Wi-Fi keep-awake is active.
    fn idle(&mut self) -> Result<IdleWait> {
        if let Some(at) = self.jitter.as_ref().and_then(JitterLine::release_at) {
            self.timer
                .until((self.start + at).min(Instant::now() + HELD_POLL));
        }
        self.release_held()?;
        self.emit_keepawake();
        Ok(self.idle_wait())
    }

    fn holding(&self) -> bool {
        self.jitter
            .as_ref()
            .is_some_and(|line| line.release_at().is_some())
    }

    /// One contiguous batch, including any test outage or simulated loss.
    fn socket_chunk(
        &mut self,
        bytes: &[u8],
        stride: usize,
        peer: SocketAddr,
    ) -> Result<(usize, usize, u64)> {
        recovery::send_slab_masked(
            &mut self.batch,
            &self.socket,
            bytes,
            stride,
            peer,
            self.outage
                .filter(|outage| outage.active(self.start, Instant::now())),
            self.send_drop.as_mut(),
        )
    }

    /// Send the blocks of one part. Returns whether the stream is stopping.
    fn send_blocks(&mut self, frame: &Prepared, cur: &mut Sending) -> Result<bool> {
        // Its own handle: `send_chunk` borrows the whole transport.
        let s = Arc::clone(&self.s);
        let period = s.stream_mode().period();
        let peer = frame.peer;
        // An IPv4 client on a dual-stack socket arrives IPv4-mapped: its
        // packets carry IPv4 headers, which the pacer counts too. A
        // tunnelled peer's sealing rides on every packet as well.
        let ipv6 = super::peer_is_ipv6(peer.ip());
        let wire_overhead = super::peer_wire_overhead(ipv6, peer);
        let tunnelled = crate::network::tunnelled_ip(peer.ip());
        let bps = cur.bps;
        // The datagram size, pace and batch cap are constant for the frame,
        // so the batch payload limit is computed once, not for every batch.
        let max_batch =
            network_pacing::recv_buf_batch_cap(s.config.client_recv_buf_kib, self.batch_kb * 1024);
        let budget = network_pacing::startup_batch_payload_limit_for_period_with_overhead(
            frame.wire_frame,
            bps,
            super::early::datagram(&frame.packetizer),
            wire_overhead,
            max_batch,
            period,
        );
        let opening = cur.opening_burst.map_or(budget, |needed| {
            network_pacing::opening_burst_payload_limit(
                bps,
                needed,
                period,
                super::early::datagram(&frame.packetizer),
                wire_overhead,
                budget,
                max_batch,
            )
        });
        let part_packets: usize = frame.counts.iter().sum();
        let part_bytes: usize = frame
            .blocks
            .iter()
            .zip(&frame.counts)
            .map(|(slab, &count)| count * slab.stride())
            .sum();
        let part_wire = part_bytes + part_packets * wire_overhead;
        cur.packets += part_packets;
        cur.frame_bytes += part_bytes;
        cur.wire_bytes += part_wire;
        (cur.remaining_wire_bytes, cur.frame_wire_known) = count_remaining(
            (cur.remaining_wire_bytes, cur.frame_wire_known),
            part_wire,
            frame.frame_wire_bytes,
        );
        if frame.stream.is_some() {
            for &(data, parity) in &frame.layout {
                cur.lost.push_block(data, parity);
            }
        }
        if let Some(stall) = self.stall.as_mut()
            && stall.frame(cur.wire_bytes, Instant::now())
        {
            tracing::info!(
                frame = frame.wire_frame,
                wire_bytes = cur.wire_bytes,
                "test adapter stall started"
            );
        }
        let line_rate = self.link.is_some_and(|route| {
            network_pacing::is_line_rate(
                bps,
                route.bps,
                network_pacing::route_is_wireless(
                    route.wireless,
                    s.client_wireless_sets_route_pacing(),
                ),
                self.pacing_config.manual_pacing_kbps,
            )
        });
        // What the second path needs to know: which datagrams are FEC, and the picture's
        // size once its first part is here.
        let (data, parity) = (frame.layout.iter()).fold((0, 0), |(data, parity), block| {
            (data + block.0, parity + block.1)
        });
        let planned = frame.planned_frame.map_or(0, |(packets, _)| {
            packets * data / (data + parity).max(1) * super::early::datagram(&frame.packetizer)
        });
        let picture = |data: usize, offset: usize| Picture {
            number: frame.wire_frame,
            period,
            data: data.saturating_sub(offset),
            planned,
        };
        'blocks: for (index, (slab, &block_count)) in
            frame.blocks.iter().zip(&frame.counts).enumerate()
        {
            let data = frame.layout.get(index).map_or(block_count, |block| block.0);
            let stride = slab.stride();
            let mut offset = 0usize;
            while offset < block_count {
                if cur.given_up {
                    // The main path takes no more of this picture. The second one still
                    // gets all of it, at once: nothing paces it now.
                    let Some(path) = s.second_path() else {
                        break 'blocks;
                    };
                    let count = Batch::slab_count(block_count - offset, stride, budget);
                    path.video(
                        picture(data, offset),
                        slab.range_bytes(offset, count),
                        stride,
                    );
                    offset += count;
                    continue;
                }
                if self.shared.stop.load(Ordering::Acquire)
                    || s.stopping()
                    || self.h.stop.load(Ordering::Acquire)
                {
                    self.shared.stop();
                    return Ok(true);
                }
                let mut send_started = Instant::now();
                if !line_rate && self.pacer.due() > send_started {
                    if self
                        .timer
                        .until_paced_or_signal(self.pacer.due(), &self.shared.stop_signal)?
                        || self.shared.stop.load(Ordering::Acquire)
                        || s.stopping()
                        || self.h.stop.load(Ordering::Acquire)
                    {
                        self.shared.stop();
                        return Ok(true);
                    }
                    let after_wait = Instant::now();
                    cur.pacing_wait += after_wait.saturating_duration_since(send_started);
                    send_started = after_wait;
                }
                let limit = if cur.batches == 0 { opening } else { budget };
                let count = Batch::slab_count(block_count - offset, stride, limit);
                let chunk = slab.range_bytes(offset, count);
                let batch_wire_bytes = if frame.idr {
                    chunk.len() + count * wire_overhead
                } else {
                    0
                };
                let batch_before = self.batch.drops();
                let full_until = self
                    .stall
                    .as_mut()
                    .and_then(|stall| stall.full_until(chunk.len(), send_started));
                let (send_at, bytes, sent_packets, sent_mask) = match full_until {
                    // The stalled adapter's socket is full: wait for room as a
                    // refused send does, then send if the stall is over.
                    Some(end) => {
                        self.timer.until(end.min(send_started + WRITABLE_WAIT));
                        if let Some(waits) = self.batch.waits.as_mut() {
                            waits.count += 1;
                            waits.elapsed += send_started.elapsed();
                        }
                        if Instant::now() >= end {
                            let send_at = Instant::now();
                            let (bytes, sent_packets, sent_mask) =
                                self.send_chunk(chunk, stride, peer)?;
                            (send_at, bytes, sent_packets, sent_mask)
                        } else {
                            self.batch.refuse(count);
                            (send_started, 0, 0, 0)
                        }
                    }
                    None => {
                        let (bytes, sent_packets, sent_mask) =
                            self.send_chunk(chunk, stride, peer)?;
                        (send_started, bytes, sent_packets, sent_mask)
                    }
                };
                // Behind the main path: both may share a network card. This only copies
                // the bytes into the path's own queue.
                if let Some(path) = s.second_path() {
                    path.video(picture(data, offset), chunk, stride);
                }
                if sent_mask != 0
                    && let Some(ledger) = s.transport_ledger_for(peer)
                {
                    ledger.record_slab_mask(
                        chunk,
                        stride,
                        count,
                        sent_mask,
                        wire_overhead,
                        send_at,
                    );
                }
                let finished = Instant::now();
                if sent_packets > 0 {
                    self.keepawake.note_send(finished, peer);
                }
                cur.first_send.get_or_insert(send_started);
                cur.last_send = Some(finished);
                cur.first_sent.get_or_insert(finished);
                cur.send_time += finished.duration_since(send_started);
                cur.batches += 1;
                offset += count;
                cur.sent_packets += count;
                cur.sent_bytes += bytes;
                let paced_bytes = bytes
                    + if tunnelled {
                        sent_packets * super::TUNNEL_OVERHEAD
                    } else {
                        0
                    };
                self.pacer
                    .sent(finished, paced_bytes, sent_packets, ipv6, bps);
                self.recv_burst
                    .sent(finished, paced_bytes, sent_packets, ipv6, cur.capped_bps);
                if frame.idr {
                    cur.remaining_wire_bytes =
                        cur.remaining_wire_bytes.saturating_sub(batch_wire_bytes);
                    // A stalled socket is not predictable from the configured
                    // pace. Keep the strict barrier for the rest of that IDR.
                    cur.recovery_overlap_safe &= self.batch.dropped == cur.drops_before.dropped
                        && self.batch.waits.unwrap().count == cur.before.count
                        && finished.saturating_duration_since(send_started)
                            <= network_pacing::SEND_SLACK;
                    self.shared.recovery_progress_cached(
                        cur.recovery_overlap_safe.then(|| {
                            recovery::recovery_remaining(
                                finished,
                                self.pacer.due(),
                                cur.remaining_wire_bytes,
                                bps,
                            )
                        }),
                        &mut cur.recovery_last_open,
                    );
                }
                s.stats
                    .packets
                    .fetch_add(sent_packets as u64, Ordering::Relaxed);
                s.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                let batch_drops = self.batch.drops_since(batch_before);
                let non_route_unrecoverable = cur.lost.sent_with_route(
                    count,
                    batch_drops.dropped as usize,
                    batch_drops.route_unavailable as usize,
                );
                if non_route_unrecoverable || batch_drops.route_unavailable > 0 {
                    recovery::on_block_unrecoverable(
                        &s,
                        &mut self.send_loss,
                        Instant::now(),
                        period,
                        cur.lost.reached_socket(),
                        non_route_unrecoverable,
                        batch_drops,
                    );
                    cur.given_up = true;
                }
            }
        }
        if cur.given_up {
            cur.abandoned = cur.packets - cur.sent_packets;
        }
        Ok(false)
    }

    /// The frame's last part is out: account for it.
    fn finish(&mut self, frame: &Prepared, cur: Sending) {
        self.batch.end_frame();
        let (s, c) = (&self.s, &self.c);
        let period = s.stream_mode().period();
        let start = self.start;
        let Sending {
            dequeued,
            prepared,
            bps,
            packets: packet_count,
            frame_bytes,
            wire_bytes,
            drops_before,
            before,
            pacing_wait,
            send_time,
            batches,
            first_send,
            last_send,
            first_sent,
            lost,
            abandoned,
            sent_packets,
            sent_bytes,
            ..
        } = cur;
        let frame_drops = self.batch.drops_since(drops_before);
        let (link_packets, link_bytes) =
            super::reached_socket(sent_packets, frame_drops.dropped, sent_bytes, frame.peer);
        s.record_link_sent(frame.wire_frame, link_packets, link_bytes);
        let non_route_unrecoverable = lost.unrecoverable();
        let unrecoverable = non_route_unrecoverable || frame_drops.route_unavailable > 0;
        recovery::finish_frame_drops(
            s,
            &mut self.send_loss,
            recovery::FrameDrop {
                wire_frame: frame.wire_frame,
                idr: frame.idr,
                non_route_unrecoverable,
                reached_socket: link_packets > 0,
                abandoned,
                drops: frame_drops,
            },
        );
        super::report_oversized(s, &self.batch, drops_before.oversized);
        s.stats.latency_us.store(frame.latency, Ordering::Relaxed);
        s.stats.frames.fetch_add(1, Ordering::Relaxed);
        let sent = Instant::now();
        let queue_wait = dequeued.saturating_duration_since(prepared);
        let elapsed = sent.saturating_duration_since(dequeued);
        recovery::report(
            s,
            c,
            recovery::RecoveryFrame {
                frame: frame.wire_frame,
                idr: frame.idr,
                after_invalidation: frame.after_invalidation,
                payload_bytes: frame.payload_bytes,
                cap_bytes: frame.frame_cap_bytes,
                cap_target_bytes: frame.cap_target_bytes,
                reencoded: frame.reencoded,
                fec_limited: frame.fec_limited,
                wire_bytes: wire_bytes as u64,
                pace_bps: bps,
                elapsed,
                lost: unrecoverable,
            },
        );
        let after = self.batch.waits.unwrap();
        tracing::trace!(target: "pacing", frame=frame.wire_frame, packets=packet_count, batches,
            payload_bytes=frame.payload_bytes, wire_bytes, pacing_bps=bps,
            packetizer_queue_us=micros(frame.packetized.saturating_duration_since(frame.polled)),
            queue_wait_us=micros(queue_wait), pacing_wait_us=micros(pacing_wait), send_us=micros(send_time),
            first_send_us=micros(first_send.unwrap_or(dequeued).saturating_duration_since(start)),
            last_send_us=micros(last_send.unwrap_or(sent).saturating_duration_since(start)),
            writable_waits=after.count-before.count, writable_wait_us=micros(after.elapsed-before.elapsed),
            dropped=frame_drops.dropped, stream_id=%s.launch.id, "send");
        if (elapsed >= period * 2 || queue_wait >= period)
            && self
                .slow_reported
                .is_none_or(|at| sent.saturating_duration_since(at) >= Duration::from_secs(5))
        {
            self.slow_reported = Some(sent);
            tracing::info!(
                frame = frame.wire_frame,
                payload_bytes = frame.payload_bytes,
                wire_bytes,
                pacing_bps = bps,
                ideal_wire_ms = wire_bytes as f64 * 8000. / bps.max(1) as f64,
                queue_ms = queue_wait.as_secs_f64() * 1000.,
                elapsed_ms = elapsed.as_secs_f64() * 1000.,
                pacing_wait_ms = pacing_wait.as_secs_f64() * 1000.,
                socket_ms = send_time.as_secs_f64() * 1000.,
                writable_wait_ms = (after.elapsed - before.elapsed).as_secs_f64() * 1000.,
                dropped = frame_drops.dropped,
                "paced video frame delayed"
            );
        }
        let mut performance = s.stats.performance.lock().unwrap();
        performance.record_timing(
            sent,
            Timing {
                period,
                encode: frame.latency,
                host: frame.processing,
                age: frame.age,
                sent: micros(sent.saturating_duration_since(frame.claimed)),
            },
            frame_bytes as u64,
        );
        let stamps = frame.claim.filter(|_| !unrecoverable).map(|claim| {
            // A streamed frame is encoded when its last unit is in hand, which can be
            // after its first block was sent; its first unit and early blocks go with it.
            let mut stamps = claim.sent(
                frame.last_polled,
                frame.packetized,
                first_sent.unwrap_or(sent),
                sent,
            );
            stamps.prepared = prepared;
            if frame.stream.is_some() && !frame.whole {
                stamps = stamps.with_streamed(frame.polled, frame.early_blocks);
            }
            stamps
        });
        if let Some(stamps) = &stamps {
            performance.record_stages(stamps, frame.processing);
        }
        drop(performance);
        if let Some(stamps) = &stamps {
            s.record_sent(frame.wire_frame, frame.timestamp, stamps, start);
        }
        if Instant::now() >= self.link_due {
            self.link_due = Instant::now() + Duration::from_secs(2);
        }
    }

    /// One part off the queue: a whole frame, or one block of a streamed one.
    fn part(&mut self, frame: &Prepared, sending: &mut Option<Sending>) -> Result<()> {
        // A streamed frame the host dropped part way leaves its sender state
        // behind; the next frame's first part starts over.
        if frame.stream.is_none_or(|part| part.first) {
            if let Some(prev) = sending.take() {
                self.batch.end_frame();
                let drops = self.batch.drops_since(prev.drops_before);
                recovery::abandon_incomplete_streamed(
                    &self.s,
                    &mut self.send_loss,
                    prev.wire_frame,
                    prev.lost.unrecoverable(),
                    prev.sent_packets > drops.dropped as usize,
                    drops,
                );
            }
            *sending = Some(self.begin(frame));
        }
        let Some(cur) = sending.as_mut() else {
            // The start of this frame was never seen.
            return Ok(());
        };
        if self.send_blocks(frame, cur)? {
            return Ok(());
        }
        if frame.stream.is_some_and(|part| !part.last) {
            return Ok(());
        }
        if let Some(cur) = sending.take() {
            self.finish(frame, cur);
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    shared: &Slot,
    socket: Arc<ReplySocket>,
    s: Arc<Session>,
    c: Config,
    h: Shared,
    start: Instant,
    pacing_due: Instant,
    send_loss: SendLossRecovery,
    jitter: Option<SendJitter>,
    watch: Arc<LinkWatch>,
) -> Result<()> {
    run_with(
        shared,
        socket,
        s,
        c,
        h,
        start,
        pacing_due,
        send_loss,
        SendDrop::from_env(),
        jitter,
        watch,
    )
}

/// [`run`] with the test loss given instead of read from the environment.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_with(
    shared: &Slot,
    socket: Arc<ReplySocket>,
    s: Arc<Session>,
    c: Config,
    h: Shared,
    start: Instant,
    pacing_due: Instant,
    send_loss: SendLossRecovery,
    send_drop: Option<SendDrop>,
    jitter: Option<SendJitter>,
    watch: Arc<LinkWatch>,
) -> Result<()> {
    let mut transport = Transport::new(
        shared, socket, s, c, h, start, pacing_due, send_loss, send_drop, jitter, watch,
    )?;
    let idle_timer = Timer::new()?;
    let mut sending = None;
    shared.transmit_with_idle(&idle_timer, |frame| match frame {
        Some(frame) => {
            transport.part(frame, &mut sending)?;
            Ok(transport.idle_wait())
        }
        None => transport.idle(),
    })
}

#[cfg(test)]
impl Slot {
    pub(super) fn transmit(
        &self,
        mut send: impl FnMut(Option<&Prepared>) -> Result<bool>,
    ) -> Result<()> {
        let idle_timer = Timer::new()?;
        self.transmit_with_idle(&idle_timer, |frame| {
            Ok(if send(frame)? {
                IdleWait::Poll
            } else {
                IdleWait::Park
            })
        })
    }
}

#[test]
fn only_timed_waits_arm_the_ready_event_and_wake_without_a_frame() {
    let slot = Slot {
        state: Mutex::new(super::tests::empty_state()),
        recovery_lead_nanos: AtomicU64::new(slot::NO_RECOVERY_LEAD),
        slabs: SlabPool::default(),
        changed: Condvar::new(),
        ready_changed: Condvar::new(),
        ready_signal: Signal::new().unwrap(),
        stop: AtomicBool::new(false),
        stop_signal: Signal::new().unwrap(),
        stream_id: "idle-wait".into(),
    };
    let timer = Timer::new().unwrap();
    slot.wake_transport();
    assert!(
        !timer
            .until_or_signal(
                Instant::now() + Duration::from_millis(2),
                &slot.ready_signal
            )
            .unwrap()
    );
    // The pending wake takes us from Park to a timed wait. Wake the second
    // time as soon as the slot lock is released, even before the OS wait.
    let mut calls = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !slot.state.lock().unwrap().timed_wait {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            slot.wake_transport();
        });
        slot.transmit_with_idle(&timer, |frame| {
            assert!(frame.is_none());
            assert!(!slot.state.lock().unwrap().timed_wait);
            calls += 1;
            if calls == 2 {
                assert!(Instant::now() < deadline, "timed wait missed the wake");
                slot.stop();
            }
            Ok(IdleWait::Until(deadline))
        })
        .unwrap();
    });
    assert_eq!(calls, 2);
}

/// An ordinary picture that fits a 208 KiB socket skips the cap. A recovery picture of the same
/// size does not, and starts only where the cap would have let it.
#[test]
fn only_ordinary_pictures_skip_the_small_buffer_cap() {
    const CAP: u64 = 79_872_000;
    let fixture = crate::state::test_support::Fixture::new();
    let session = Session::new(
        fixture.launch(
            fixture.client(0),
            butterpollo_session::session::Role::Stream,
        ),
        butterpollo_media_policy::rtsp::Negotiated {
            client_recv_buf_kib: 208,
            pyrowave_client_link_mbps: 1000,
            ..Default::default()
        },
    );
    session.bitrate.store(20_000, Ordering::Release);
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer = receiver.local_addr().unwrap();
    let sender = super::tests::streaming_sender(session.clone(), 0, 0);
    let picture = |idr: bool, after_invalidation: bool| {
        let mut encoded = super::tests::keyframe(40);
        encoded.idr = idr;
        encoded.after_invalidation = after_invalidation;
        sender
            .submit(vec![encoded], peer, Duration::ZERO, &mut Default::default())
            .unwrap();
        super::tests::take_prepared(&sender)
    };
    let slot = sender.slot.clone();
    let start = Instant::now();
    let mut transport = Transport::new(
        &slot,
        Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
        session,
        fixture.host.config.read().unwrap().clone(),
        fixture.host.clone(),
        start,
        start,
        Default::default(),
        None,
        None,
        Default::default(),
    )
    .unwrap();

    let ordinary = picture(false, false);
    let (_, wire) = ordinary.planned_frame.unwrap();
    let mut cur = transport.begin(&ordinary);
    assert_eq!((cur.bps, cur.capped_bps), (800_000_000, Some(CAP)));
    let began = Instant::now();
    assert!(!transport.send_blocks(&ordinary, &mut cur).unwrap());
    transport.finish(&ordinary, cur);
    let capped = Duration::from_secs_f64(wire as f64 * 8. / CAP as f64);

    for (idr, after_invalidation) in [(false, true), (true, false)] {
        let recovery = picture(idr, after_invalidation);
        let cur = transport.begin(&recovery);
        assert_eq!(cur.capped_bps, None, "idr {idr}");
        assert!(cur.bps <= CAP, "idr {idr}: {}", cur.bps);
        assert!(
            transport.pacer.due() + network_pacing::SEND_SLACK >= began + capped,
            "idr {idr} starts before the picture ahead of it would have left at the cap"
        );
        transport.finish(&recovery, cur);
    }
}

/// Records what the second path is given.
#[cfg(test)]
#[derive(Default)]
struct Copies(Mutex<Vec<Vec<u8>>>);
#[cfg(test)]
impl butterpollo_session::multilink::MediaCopy for Copies {
    fn video(&self, _: Picture, datagrams: &[u8], stride: usize) {
        let packets = datagrams.chunks_exact(stride).map(<[u8]>::to_vec);
        self.0.lock().unwrap().extend(packets);
    }
    fn audio(&self, _: &[u8]) {}
    fn counts(&self) -> butterpollo_session::multilink::Counts {
        Default::default()
    }
    fn health(&self) -> butterpollo_session::multilink::Health {
        Default::default()
    }
    fn report(
        &self,
        _: butterpollo_session::multilink::Health,
        _: butterpollo_session::multilink::CopySettings,
    ) {
    }
    fn client_report(&self, _: butterpollo_session::multilink::Report) {}
    fn worth(&self) -> Option<butterpollo_session::multilink::Report> {
        None
    }
    fn need(&self, _: butterpollo_session::multilink::Need) {}
    fn ease(&self, _: bool) -> Option<u32> {
        None
    }
}

/// The second path gets the encrypted datagrams of the main one, byte for byte, FEC
/// included, and all of a picture the main socket gave up on. Only the main path counts.
#[test]
fn the_second_path_gets_every_datagram_of_the_main_one() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = Session::new(
        fixture.launch(
            fixture.client(0),
            butterpollo_session::session::Role::Stream,
        ),
        butterpollo_media_policy::rtsp::Negotiated::default(),
    );
    session.bitrate.store(20_000, Ordering::Release);
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let copies = Arc::new(Copies::default());
    let handoff = super::tests::handoff(super::tests::packetizer(Some([9; 16])));
    let sender = Sender::packetizer(session.clone(), Instant::now(), handoff, false).unwrap();
    let picture = || {
        let encoded = super::tests::keyframe(40);
        sender
            .submit(vec![encoded], peer, Duration::ZERO, &mut Default::default())
            .unwrap();
        super::tests::take_prepared(&sender)
    };
    let slot = sender.slot.clone();
    let start = Instant::now();
    let mut transport = Transport::new(
        &slot,
        Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
        session.clone(),
        fixture.host.config.read().unwrap().clone(),
        fixture.host.clone(),
        start,
        start,
        Default::default(),
        None,
        None,
        Default::default(),
    )
    .unwrap();
    let send = |transport: &mut Transport, frame: &Prepared| {
        let mut cur = transport.begin(frame);
        assert!(!transport.send_blocks(frame, &mut cur).unwrap());
        let given_up = cur.given_up;
        transport.finish(frame, cur);
        given_up
    };
    let take = || std::mem::take(&mut *copies.0.lock().unwrap());

    let before = picture();
    send(&mut transport, &before);
    assert!(take().is_empty(), "no second path, no copies");
    let packets: usize = before.counts.iter().sum();
    let mut buffer = [0; 2048];
    for _ in 0..packets {
        receiver.recv(&mut buffer).unwrap();
    }

    session.set_second_path(Some(copies.clone()));
    let frame = picture();
    let packets: usize = frame.counts.iter().sum();
    let sent_before = session.stats.packets.load(Ordering::Relaxed);
    assert!(!send(&mut transport, &frame));
    let main: Vec<Vec<u8>> = (0..packets)
        .map(|_| {
            let size = receiver.recv(&mut buffer).unwrap();
            buffer[..size].to_vec()
        })
        .collect();
    assert_eq!(take(), main);
    assert_eq!(
        session.stats.packets.load(Ordering::Relaxed) - sent_before,
        packets as u64
    );

    // The main socket refuses everything, as with its route gone.
    transport.outage = SendOutage::parse("5000:4999");
    transport.start = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
    let refused = picture();
    let packets: usize = refused.counts.iter().sum();
    assert!(send(&mut transport, &refused));
    assert_eq!(take().len(), packets);

    session.set_second_path(None);
    send(&mut transport, &picture());
    assert!(take().is_empty());
}
