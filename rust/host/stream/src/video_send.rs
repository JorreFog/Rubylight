//! Ordered conventional output with separate packetization and paced sending.
mod early;
pub(crate) mod link_watch;
mod mtu;
pub(crate) mod recovery;
mod slot;
mod streamed;
mod transport;
use crate::state::{Session, Shared};
use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{
    packet::{ConventionalPlan, InlineBlocks, PacketSlab, SlabPool, VideoPacketizer},
    performance::{Claim, Claims},
};
use butterpollo_win_graphics::{
    encoder::{Encoded, Unit},
    timing::Signal,
};
use butterpollo_win_io::net::ReplySocket;
pub(crate) use mtu::{
    TUNNEL_OVERHEAD, check_route_mtu, oversized_warning, peer_is_ipv6, peer_wire_overhead,
    reached_socket, report_oversized, tunnel_capped_packet_size,
};
#[cfg(test)]
use mtu::{mtu_carries, mtu_warning, tunnel_capped_packet_size_with_outer};
use slot::{Frame, Part, Prepared, Slot, State};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

/// Where the stream thread's own sends left off. A sender started after them
/// continues their frame, packet and IV numbering and their pacing.
pub struct Handoff {
    pub packetizer: VideoPacketizer,
    pub present_stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
    pub last_stamp: Instant,
    pub pacing_due: Instant,
    pub send_loss: butterpollo_media_policy::stream_policy::SendLossRecovery,
    /// FEC blocks per streamed frame; 0 when the stream does not stream.
    /// A rebuilt encoder's count follows through [`Sender::follow_slice_blocks`].
    pub slice_blocks: usize,
    /// Slices per frame the encoder was asked for.
    pub slices: usize,
    /// `BUTTERPOLLO_TEST_SEND_JITTER`'s stalls, for the paced sender.
    pub send_jitter: Option<butterpollo_media_policy::stream_policy::SendJitter>,
    /// The stream's route, shared with the encode loop.
    pub link: Arc<link_watch::LinkWatch>,
}
/// The priority the paced sender runs at. With `video_send_mmcss_only`,
/// MMCSS's boost alone, as the input thread has it: the thread priority
/// [`Priority::new`] sets after it cancels the boost.
///
/// Deliberately kept conditional: the setting is the measurement toggle for
/// this thread (off by default, and measured not better under full CPU load
/// when it was introduced), so the default arm stays `Priority::new` and the
/// setting keeps its meaning. Switching the sender to `Priority::input`
/// unconditionally would retire the setting and silently change that
/// measured default; the packetizer thread in this file already always
/// takes the boost, on its own reasoning.
///
/// [`Priority::new`]: butterpollo_win_graphics::capture::Priority::new
pub(crate) fn send_priority(mmcss_only: bool) -> butterpollo_win_graphics::capture::Priority {
    if mmcss_only {
        butterpollo_win_graphics::capture::Priority::input()
    } else {
        butterpollo_win_graphics::capture::Priority::new()
    }
}
pub struct Sender {
    slot: Arc<Slot>,
    worker: Option<thread::JoinHandle<()>>,
    transport: Option<thread::JoinHandle<()>>,
    /// FEC blocks the next streamed frame is planned for.
    slice_blocks: AtomicUsize,
}
impl Sender {
    pub fn new(
        socket: Arc<ReplySocket>,
        s: Arc<Session>,
        c: Config,
        h: Shared,
        start: Instant,
        handoff: Handoff,
    ) -> Result<Self> {
        let mut handoff = handoff;
        let pacing_due = handoff.pacing_due;
        let send_loss = std::mem::take(&mut handoff.send_loss);
        let jitter = handoff.send_jitter.take();
        let link = handoff.link.clone();
        let mmcss_only = c.boolean("video_send_mmcss_only", false);
        let early_blocks = c.boolean("video_send_early_blocks", true);
        let mut sender =
            Self::packetizer_with(s.clone(), start, handoff, mmcss_only, early_blocks)?;
        let shared = sender.slot.clone();
        let weak_slot = Arc::downgrade(&shared);
        s.set_keepawake_wake(Some(Arc::new(move || {
            if let Some(slot) = weak_slot.upgrade() {
                slot.wake_transport();
            }
        })));
        let clear_session = s.clone();
        sender.transport = Some(thread::Builder::new().name("video-send".into()).spawn(
            move || {
                struct ClearWake(Arc<Session>);
                impl Drop for ClearWake {
                    fn drop(&mut self) {
                        self.0.set_keepawake_wake(None);
                    }
                }
                let _clear_wake = ClearWake(clear_session);
                let _priority = send_priority(mmcss_only);
                let mut guard = slot::FinishOnDrop::new(&shared, "video-send");
                let result = transport::run(
                    &shared, socket, s, c, h, start, pacing_due, send_loss, jitter, link,
                );
                guard.finish(result);
            },
        )?);
        Ok(sender)
    }

    /// A packetizer that hands over whole frames only, for tests that take
    /// its frames in place of a paced sender.
    #[cfg(test)]
    fn packetizer(
        s: Arc<Session>,
        start: Instant,
        handoff: Handoff,
        mmcss_only: bool,
    ) -> Result<Self> {
        Self::packetizer_with(s, start, handoff, mmcss_only, false)
    }

    /// With `early_blocks`, a whole frame goes to an idle paced sender block
    /// by block, each as it is built (`video_send_early_blocks`).
    fn packetizer_with(
        s: Arc<Session>,
        start: Instant,
        handoff: Handoff,
        mmcss_only: bool,
        early_blocks: bool,
    ) -> Result<Self> {
        let Handoff {
            mut packetizer,
            mut present_stamper,
            mut last_stamp,
            slice_blocks,
            slices,
            ..
        } = handoff;
        // A tunnelled peer's packets ride inside the tunnel sealing on a
        // punched path with no PMTU discovery, and the route MTU check below
        // sees only this PC's (loopback) side: cap the packetizer here so
        // the outer packet fits on IPv4 or an IPv4->IPv6 roam (see
        // `mtu::tunnel_capped_packet_size`).
        packetizer.packet_size = tunnel_capped_packet_size(
            packetizer.packet_size,
            packetizer.key.is_some(),
            s.launch.peer,
        );
        let next_wire_frame = packetizer.frame;
        let sender = Self::spawn(s.launch.id.clone(), next_wire_frame, move |shared| {
            // `video-packetize` never spin-waits (it blocks on a Condvar when idle),
            // so MMCSS Games+HIGH (priority 18) keeps FEC+AEAD responsive under 99% CPU
            // game load without starving DWM.
            let _priority = butterpollo_win_graphics::capture::Priority::input();
            let _ = mmcss_only;
            let mut fec_reported = None;
            let mut streams = streamed::Streams::new(slices);
            // Frames skipped while a streamed frame was open, owed to the next one.
            let mut owed = 0u32;
            let mut owed_discontinuity = false;
            shared.run(|queued| {
                let Frame {
                    encoded: mut frame, peer, claimed, polled, latency: encode,
                    processing_started, skipped, dvr_discontinuity, claim, slice_blocks,
                } = queued;
                owed = owed.wrapping_add(skipped);
                owed_discontinuity |= dvr_discontinuity;
                if frame.unit != Unit::Whole && !streamed::begins(frame.unit) {
                    // A later unit of the streamed frame: its blocks go out as they complete.
                    if !streams.is_open() && std::mem::take(&mut owed_discontinuity) {
                        crate::stream::dvr::signal_discontinuity(&s);
                    }
                    let last = streamed::is_last(frame.unit);
                    streams.unit_with_meta(
                        shared, &s, &mut packetizer, std::mem::take(&mut frame.bytes), frame.unit,
                        last, polled, encode, &mut fec_reported,
                    )?;
                    shared.state.lock().unwrap().streaming = streams.is_open();
                    return Ok(streams.next_wire_frame(&packetizer));
                }
                // A frame that begins while another is open means the other lost its last unit.
                if streams.is_open() {
                    streams.interrupted(&s, &mut packetizer);
                    shared.state.lock().unwrap().streaming = false;
                }
                packetizer.frame = packetizer.frame.wrapping_add(std::mem::take(&mut owed));
                if std::mem::take(&mut owed_discontinuity)
                    && (!frame.idr || frame.bytes.is_empty())
                {
                    crate::stream::dvr::signal_discontinuity(&s);
                }
                let captured = frame.presentation.unwrap_or(claimed);
                let stamp = present_stamper.as_mut().map_or(captured, |stamper| {
                    stamper.stamp(captured, &s.output.read().unwrap())
                }).max(last_stamp + Duration::from_nanos(11_112));
                last_stamp = stamp;
                let timestamp = (stamp.saturating_duration_since(start).as_secs_f64() * 90000.) as u64 as u32;
                let header_bytes = butterpollo_media_policy::pyrowave::frame_header_bytes(s.config.capture_timing);
                let capture_start_us = s.config.capture_timing.then(|| {
                    butterpollo_media_policy::clock_sync::capture_timestamp_us(Some(start), captured)
                });
                if frame.unit != Unit::Whole {
                    // The first unit of a streamed frame.
                    let packetized = Instant::now();
                    packetizer.fec_percent = s.frame_fec_percent(false);
                    // Frame Warp tags the frame by the number the client decodes it as.
                    s.frame_warp.tag(packetizer.frame, claim.as_ref().map(|claim| claim.presented));
                    streams.begin(
                        &s,
                        &mut packetizer,
                        streamed::Start {
                            peer,
                            claimed,
                            polled,
                            packetized,
                            processing: micros(
                                packetized.saturating_duration_since(processing_started),
                            ),
                            age: micros(claimed.saturating_duration_since(captured)),
                            claim,
                            timestamp,
                            capture_start_us,
                            ltr_marked: frame.ltr_marked,
                            cap: frame.frame_cap_bytes,
                            blocks: slice_blocks,
                        },
                    );
                    streams.set_presentation(frame.presentation);
                    let last = streamed::is_last(frame.unit);
                    streams.unit_with_meta(
                        shared, &s, &mut packetizer, std::mem::take(&mut frame.bytes), frame.unit,
                        last, polled, encode, &mut fec_reported,
                    )?;
                    shared.state.lock().unwrap().streaming = streams.is_open();
                    return Ok(streams.next_wire_frame(&packetizer));
                }
                if frame.bytes.is_empty() {
                    return Ok(packetizer.frame);
                }
                let payload_bytes = frame.bytes.len();
                packetizer.fec_percent = s.video_fec_percent(frame.idr || frame.after_invalidation, payload_bytes);
                let wire_frame = packetizer.frame;
                s.frame_warp.tag(wire_frame, claim.as_ref().map(|claim| claim.presented));
                let wire = packetizer.clone();
                // Punktfunk's GameStream boundary: this loop's capture/encode
                // tick through entry to packetization, before the paced sender.
                // A backlog at this packetizer remains part of the measurement.
                let packetized = Instant::now();
                let processing = micros(packetized.saturating_duration_since(processing_started));
                let options = s
                    .frame_options(frame.ltr_marked, packetized)
                    .with_capture_start(capture_start_us);
                let idr = frame.idr;
                let after_invalidation = frame.after_invalidation;
                let frame_cap_bytes = frame.frame_cap_bytes;
                let cap_target_bytes = frame.frame_cap_target;
                let reencoded = frame.reencoded;
                if s.config.fec_gf16 {
                    let fec = butterpollo_media_policy::fec_gf16::Gf16Fec::of(&packetizer);
                    let gf16_details =
                        |blocks: InlineBlocks<PacketSlab>,
                         counts: InlineBlocks<usize>,
                         layout: InlineBlocks<(usize, usize)>,
                         stream: Option<Part>,
                         frame_wire_bytes: Option<usize>,
                         planned_frame: Option<(usize, usize)>| Prepared {
                            blocks, counts, layout,
                            packetizer: wire.clone(), wire_frame, idr,
                            after_invalidation, frame_cap_bytes,
                            cap_target_bytes, reencoded,
                            fec_limited: false, payload_bytes, peer, claimed, polled,
                            last_polled: polled, early_blocks: 0, packetized,
                            prepared: Instant::now(), latency: micros(encode), processing,
                            age: micros(claimed.saturating_duration_since(captured)), claim, timestamp,
                            stream, whole: true, frame_wire_bytes, planned_frame,
                        };
                    let early = early_blocks
                        && shared.state.lock().unwrap().try_open_whole(wire_frame);
                    if early {
                        let dropped = early::send_gf16(
                            shared, &mut packetizer, &frame, timestamp, processing, fec, options, peer,
                            |blocks, counts, block, part, planned| {
                                gf16_details(
                                    blocks,
                                    counts,
                                    InlineBlocks::one(block),
                                    Some(part),
                                    planned.map(|(_, wire_bytes)| wire_bytes),
                                    planned,
                                )
                            },
                        );
                        crate::stream::dvr::tap_encoded_owned(&s, &mut frame);
                        if let Some(error) = dropped? {
                            shared.abandon_whole();
                            tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                            s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within the packet limit.", butterpollo_session::session::EVENT_PERIOD);
                            s.request_host_keyframe();
                            return Ok(packetizer.frame);
                        }
                        tracing::trace!(target: "pacing", stream_id = %s.launch.id,
                            frame = wire_frame, presentation = ?frame.presentation,
                            "packetized picture with GF(2^16) FEC block by block");
                        return Ok(packetizer.frame);
                    }
                    let mut blocks: InlineBlocks<PacketSlab> = InlineBlocks::new();
                    let mut counts: InlineBlocks<usize> = InlineBlocks::new();
                    let mut layout: InlineBlocks<(usize, usize)> = InlineBlocks::new();
                    let prepared = (|| -> Result<()> {
                        let (_, gf_blocks, mut next) = packetizer.gf16_blocks_slab_with_options(
                            &frame.bytes,
                            frame.idr,
                            frame.after_invalidation,
                            timestamp,
                            processing,
                            fec,
                            options,
                        )?;
                        let block_count = gf_blocks.len();
                        layout = gf_blocks;
                        for _ in 0..block_count {
                            blocks.push(shared.take_slab());
                        }
                        for slab in blocks.iter_mut() {
                            let count = next(slab)?;
                            counts.push(count);
                        }
                        Ok(())
                    })();
                    crate::stream::dvr::tap_encoded_owned(&s, &mut frame);
                    if let Err(error) = prepared {
                        tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                        s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within the packet limit.", butterpollo_session::session::EVENT_PERIOD);
                        s.request_host_keyframe();
                        shared.recycle_slabs(blocks);
                        return Ok(packetizer.frame);
                    }
                    let wire_per_packet = early::datagram(&wire)
                        + peer_wire_overhead(peer_is_ipv6(peer.ip()), peer);
                    let planned_packets: usize = counts.iter().sum();
                    let planned = Some((planned_packets, planned_packets * wire_per_packet));
                    tracing::trace!(target: "pacing", stream_id = %s.launch.id,
                        frame = wire_frame, presentation = ?frame.presentation,
                        "packetized picture with GF(2^16) FEC");
                    shared.enqueue(gf16_details(blocks, counts, layout, None, None, planned))?;
                    return Ok(packetizer.frame);
                }
                let plan = packetizer.conventional_plan_for_header(payload_bytes, header_bytes);
                let fec_limited = plan.limited(packetizer.fec_percent);
                let details =
                    |blocks: InlineBlocks<PacketSlab>,
                     counts: InlineBlocks<usize>,
                     layout: InlineBlocks<(usize, usize)>,
                     stream: Option<Part>,
                     frame_wire_bytes: Option<usize>,
                     planned_frame: Option<(usize, usize)>| Prepared {
                        blocks, counts, layout,
                        packetizer: wire.clone(), wire_frame, idr,
                        after_invalidation, frame_cap_bytes,
                        cap_target_bytes, reencoded, fec_limited,
                        payload_bytes, peer, claimed, polled, last_polled: polled,
                        early_blocks: 0, packetized,
                        prepared: Instant::now(), latency: micros(encode), processing,
                        age: micros(claimed.saturating_duration_since(captured)), claim, timestamp,
                        stream, whole: true, frame_wire_bytes, planned_frame,
                    };
                // Each block goes to the paced sender as it is built, even while
                // the previous frame is still transmitting: the packetizer
                // blocks harmlessly in `Slot::enqueue` on its own thread until
                // the sender takes the block.
                let early = early_blocks
                    && shared.state.lock().unwrap().try_open_whole(wire_frame);
                if early {
                    let dropped = early::send(shared, &mut packetizer, &frame, timestamp, processing, &plan.layout, &plan, options, peer, |blocks, counts, block, part, planned| {
                        details(
                            blocks,
                            counts,
                            InlineBlocks::one(block),
                            Some(part),
                            planned.map(|(_, wire_bytes)| wire_bytes),
                            planned,
                        )
                    });
                    crate::stream::dvr::tap_encoded_owned(&s, &mut frame);
                    if let Some(error) = dropped? {
                        shared.abandon_whole();
                        tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                        s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within Moonlight's packet limit.", butterpollo_session::session::EVENT_PERIOD);
                        s.request_host_keyframe();
                        return Ok(packetizer.frame);
                    }
                    if !frame.idr && fec_limited
                        && fec_reported.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1))
                    {
                        fec_reported = Some(Instant::now());
                        s.launch.warnings.event("network_fec", "FEC was reduced or omitted for large video frames because they exceed Moonlight's four-block limit. Packet loss in those frames is harder to recover; lower bitrate or resolution to keep full FEC protection.", butterpollo_session::session::EVENT_PERIOD);
                    }
                    tracing::trace!(target: "pacing", stream_id = %s.launch.id,
                        frame = wire_frame, bytes = payload_bytes, presentation = ?frame.presentation,
                        "packetized picture block by block");
                    return Ok(packetizer.frame);
                }
                let mut blocks: InlineBlocks<PacketSlab> =
                    (0..plan.layout.len()).map(|_| shared.take_slab()).collect();
                let mut counts = InlineBlocks::new();
                let prepared = (|| -> Result<()> {
                    let (_, mut next) = packetizer.conventional_blocks_slab_planned_with_options(
                        &frame.bytes, frame.idr, frame.after_invalidation, timestamp, processing,
                        &plan, options,
                    )?;
                    for block in blocks.iter_mut() {
                        let count = next(block)?;
                        if count == 0 { break; }
                        counts.push(count);
                    }
                    Ok(())
                })();
                crate::stream::dvr::tap_encoded_owned(&s, &mut frame);
                // Any block the layout over-counted goes back to the pool.
                if prepared.is_ok() && blocks.len() > counts.len() {
                    let unused = blocks.split_off(counts.len());
                    shared.recycle_slabs(unused);
                }
                if let Err(error) = prepared {
                    tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                    s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within Moonlight's packet limit.", butterpollo_session::session::EVENT_PERIOD);
                    s.request_host_keyframe();
                    shared.recycle_slabs(blocks);
                    return Ok(packetizer.frame);
                }
                if !frame.idr && fec_limited
                    && fec_reported.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1))
                {
                    fec_reported = Some(Instant::now());
                    s.launch.warnings.event("network_fec", "FEC was reduced or omitted for large video frames because they exceed Moonlight's four-block limit. Packet loss in those frames is harder to recover; lower bitrate or resolution to keep full FEC protection.", butterpollo_session::session::EVENT_PERIOD);
                }
                let wire_per_packet = early::datagram(&wire)
                    + peer_wire_overhead(peer_is_ipv6(peer.ip()), peer);
                let planned_packets: usize = counts.iter().sum();
                let planned = Some((planned_packets, planned_packets * wire_per_packet));
                tracing::trace!(target: "pacing", stream_id = %s.launch.id,
                    frame = wire_frame, bytes = payload_bytes, presentation = ?frame.presentation,
                    "packetized picture");
                shared.enqueue(details(blocks, counts, plan.layout, None, None, planned))?;
                Ok(packetizer.frame)
            })
        })?;
        sender.follow_slice_blocks(slice_blocks);
        Ok(sender)
    }

    /// Plan the streamed frames submitted from now on for `blocks` FEC
    /// blocks, as a rebuilt encoder's slice delivery says; frames already
    /// submitted keep the count they were submitted with.
    pub fn follow_slice_blocks(&self, blocks: usize) {
        self.slice_blocks.store(blocks, Ordering::Relaxed);
    }

    fn spawn(
        stream_id: String,
        next_wire_frame: u32,
        run: impl FnOnce(&Slot) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let slot = Arc::new(Slot {
            state: Mutex::new(State {
                pending: None,
                sending: false,
                sending_keyframe: false,
                ready: None,
                transmitting: false,
                transmitting_frame: None,
                transmitting_keyframe: false,
                transmitting_remaining: None,
                recovery_lead: None,
                timed_wait: false,
                streaming: false,
                whole_open: false,
                whole_open_frame: None,
                next_wire_frame,
                skipped: 0,
                dvr_discontinuity: false,
                wake_idle: false,
                error: None,
            }),
            recovery_lead_nanos: AtomicU64::new(slot::NO_RECOVERY_LEAD),
            slabs: SlabPool::default(),
            changed: Condvar::new(),
            ready_changed: Condvar::new(),
            ready_signal: Signal::new()?,
            stop: AtomicBool::new(false),
            stop_signal: Signal::new()?,
            stream_id,
        });
        let shared = slot.clone();
        let worker = thread::Builder::new()
            .name("video-packetize".into())
            .spawn(move || {
                let mut guard = slot::FinishOnDrop::new(&shared, "video-packetize");
                let result = run(&shared);
                guard.finish(result);
            })?;
        Ok(Self {
            slot,
            worker: Some(worker),
            transport: None,
            slice_blocks: AtomicUsize::new(0),
        })
    }

    #[cfg(test)]
    pub fn submit(
        &self,
        frames: Vec<Encoded>,
        peer: SocketAddr,
        latency: Duration,
        claims: &mut Claims,
    ) -> Result<()> {
        self.submit_tick(frames, peer, latency, claims, Instant::now() - latency)
    }
    /// Keeps the output tick separate from each picture's original claim.
    /// As in Punktfunk, asynchronous output is timed from the tick that polls
    /// it, while the actual encoder duration and picture age stay separate.
    pub fn submit_tick(
        &self,
        frames: Vec<Encoded>,
        peer: SocketAddr,
        latency: Duration,
        claims: &mut Claims,
        processing_started: Instant,
    ) -> Result<()> {
        self.submit_tick_marked(
            frames.into_iter().map(|encoded| (encoded, false)),
            peer,
            latency,
            claims,
            processing_started,
        )
    }

    pub(crate) fn submit_tick_marked(
        &self,
        frames: impl IntoIterator<Item = (Encoded, bool)>,
        peer: SocketAddr,
        latency: Duration,
        claims: &mut Claims,
        processing_started: Instant,
    ) -> Result<()> {
        let polled = Instant::now();
        // Declared before the guard, so they drop after the lock is released.
        let mut slab_spills: Vec<InlineBlocks<PacketSlab>> = Vec::new();
        let result = (|| -> Result<()> {
            let mut state = self.slot.state.lock().unwrap();
            state.backlog()?;
            for (encoded, dvr_discontinuity) in frames {
                // One claim per picture: a streamed frame takes it with its first unit.
                let claim = match encoded.unit {
                    Unit::Whole | Unit::Slice { index: 0 } | Unit::Last { index: 0 } => {
                        claims.take(encoded.presentation, encoded.ready_at)
                    }
                    _ => None,
                };
                let latency = encoded.latency.unwrap_or(latency);
                // Stamp every output from this poll before any capacity wait.
                let claimed = polled.checked_sub(latency).unwrap_or(polled);
                // A keyframe goes out next, not after the frame waiting before it.
                if encoded.idr && state.skip_pending(&mut slab_spills) {
                    tracing::debug!(stream_id=%self.slot.stream_id, "video frame queued before a keyframe skipped");
                    self.slot.skipped();
                }
                while state.pending.is_some() && !self.slot.stop.load(Ordering::Acquire) {
                    state = self.slot.changed.wait(state).unwrap();
                    state.backlog()?;
                }
                state.backlog()?;
                if self.slot.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                state.pending = Some(Frame {
                    encoded,
                    peer,
                    claimed,
                    polled,
                    latency,
                    processing_started,
                    skipped: 0,
                    dvr_discontinuity,
                    claim,
                    slice_blocks: self.slice_blocks.load(Ordering::Relaxed),
                });
                tracing::trace!(target: "pacing", pending=usize::from(state.pending.is_some()),
                    sending=usize::from(state.sending), inventory=state.backlog()?,
                    stream_id=%self.slot.stream_id, "send queue");
                self.slot.changed.notify_all();
            }
            Ok(())
        })();
        self.slot.recycle_slabs(slab_spills.into_iter().flatten());
        result
    }
    pub fn backlog(&self) -> Result<usize> {
        self.slot.state.lock().unwrap().backlog()
    }
    pub fn claim_backlog(&self, recovery_lead: Option<Duration>) -> Result<usize> {
        let mut state = self.slot.state.lock().unwrap();
        self.slot.set_recovery_lead(&mut state, recovery_lead);
        state.claim_backlog(recovery_lead)
    }
    pub fn wait_for_capacity(
        &self,
        limit: usize,
        timeout: Duration,
        recovery_lead: Option<Duration>,
    ) -> Result<()> {
        let mut state = self.slot.state.lock().unwrap();
        self.slot.set_recovery_lead(&mut state, recovery_lead);
        let (state, _) = self
            .slot
            .changed
            .wait_timeout_while(state, timeout, |state| {
                state
                    .claim_backlog(recovery_lead)
                    .is_ok_and(|backlog| backlog >= limit)
                    && !self.slot.stop.load(Ordering::Acquire)
            })
            .unwrap();
        state.backlog()?;
        Ok(())
    }
    /// For a keyframe request: drops the frame waiting to be sent, which the
    /// client would discard, so the keyframe is claimed without waiting for
    /// it. Returns the backlog left.
    pub fn skip_pending(&self) -> Result<usize> {
        // Declared before the guard, so they drop after the lock is released.
        let mut slab_spills: Vec<InlineBlocks<PacketSlab>> = Vec::new();
        let result = (|| -> Result<usize> {
            let mut state = self.slot.state.lock().unwrap();
            state.backlog()?;
            if state.skip_pending(&mut slab_spills) {
                tracing::debug!(stream_id=%self.slot.stream_id, "video frame queued before a keyframe request skipped");
                self.slot.skipped();
            }
            state.backlog()
        })();
        self.slot.recycle_slabs(slab_spills.into_iter().flatten());
        result
    }
    /// Recreated encoders must start after every accepted output, including
    /// frames whose packetization has not yet advanced the wire index.
    pub fn next_wire_frame(&self) -> Result<u64> {
        let mut state = self.slot.state.lock().unwrap();
        while state.backlog()? != 0 && !self.slot.stop.load(Ordering::Acquire) {
            state = self.slot.changed.wait(state).unwrap();
        }
        Ok(u64::from(state.next_wire_frame.wrapping_add(state.skipped)))
    }
}
impl Drop for Sender {
    fn drop(&mut self) {
        self.slot.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(transport) = self.transport.take() {
            let _ = transport.join();
        }
    }
}

#[cfg(test)]
mod tests;
