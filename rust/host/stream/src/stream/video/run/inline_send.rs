//! Inline video frame packetization and lazy handoff to the dedicated `video_send` thread.

mod sliced;
mod whole;

use super::super::*;
use butterpollo_media_policy::packet::PacketSlab;

/// Borrowed context for sending encoded frames from the session loop.
pub(super) struct SendContext<'a> {
    pub(super) m: &'a Media,
    pub(super) h: &'a Shared,
    pub(super) s: &'a Arc<Session>,
    pub(super) c: &'a Config,
    pub(super) timer: &'a butterpollo_win_graphics::timing::Timer,
    pub(super) progress: &'a crate::stall_watch::Progress,
    pub(super) prepared: &'a Arc<crate::display_session::Ready>,
    pub(super) claims: &'a std::cell::RefCell<butterpollo_media_policy::performance::Claims>,
    pub(super) pyrowave_sender: &'a Option<crate::pyrowave_send::Sender>,
    pub(super) webrtc_sender: &'a Option<Box<dyn crate::webrtc_bridge::WebRtcVideoSink>>,
    pub(super) stream_period: Duration,
}

/// Route selection, bitrate pace, and refresh timestamp for inline sends.
pub(super) struct RoutePace {
    route: butterpollo_win_io::net::Link,
    pace: crate::video_send::recovery::Pace,
    link_time: Duration,
}

/// Inline video send path and its lazy handoff into `crate::video_send::Sender`.
pub(in super::super) struct InlineSender {
    pub(super) packetizer: VideoPacketizer,
    pub(super) next_wire_frame: std::cell::Cell<u64>,
    pub(super) start: Instant,
    pub(super) present_stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
    pub(super) last_stamp: Instant,
    pub(super) batch: butterpollo_win_io::net::Batch,
    pub(super) packets: PacketSlab,
    pub(super) trace_send: bool,
    pub(super) network_pacer: butterpollo_media_policy::network_pacing::Pacer,
    /// Which pictures skip the pace cap of a client with a small receive buffer.
    pub(super) recv_burst: butterpollo_media_policy::network_pacing::RecvBurst,
    pub(super) link: Option<butterpollo_win_io::net::Link>,
    pub(super) routed: Option<SocketAddr>,
    pub(super) pacing_report_due: Instant,
    pub(super) reported_pacing: Option<u64>,
    pub(super) link_watch: Arc<crate::video_send::link_watch::LinkWatch>,
    pub(super) fec_reported: Option<Instant>,
    pub(super) slow_send_reported: Option<Instant>,
    pub(super) send_outage: Option<butterpollo_media_policy::stream_policy::SendOutage>,
    pub(super) video_sender: std::cell::OnceCell<crate::video_send::Sender>,
    pub(super) send_thread: bool,
    pub(super) send_jitter: Option<butterpollo_media_policy::stream_policy::SendJitter>,
    pub(super) send_jitter_set: bool,
    pub(super) sender_decided: bool,
    pub(super) inline_paced: bool,
    pub(super) send_loss: butterpollo_media_policy::stream_policy::SendLossRecovery,
    pub(super) delivery: slices::Delivery,
    pub(super) slice_route: slices::Route,
    pub(super) streaming: Option<slices::Streaming>,
    pub(super) slice_spare: Vec<Vec<u8>>,
    pub(super) streaming_presentation: Option<Instant>,
    pub(super) streaming_overflow: Vec<Vec<u8>>,
    /// A partial sliced/joined frame was discarded by the router before reaching DVR.
    pub(super) pending_dvr_discontinuity: bool,
    pub(super) send_drop: Option<butterpollo_media_policy::stream_policy::SendDrop>,
    pub(super) batch_kb: usize,
    pub(super) pacing_config: crate::video_send::recovery::PacingConfig,
    /// Wakes a paced wait early once a stop has been observed, as the
    /// sender thread's slot signal does; `None` when the event could not
    /// be created (the wait then polls the stop flags between slices).
    pub(super) stop_signal: Option<butterpollo_win_graphics::timing::Signal>,
    /// Unreached tail packets in the aborted block of the current streamed frame.
    pub(super) abandoned_in_block: usize,
}

/// How long one paced wait runs before the stop flags are checked again:
/// a session stop noticed only at the pacer's deadline would hold the
/// send (and the teardown joining it) for the whole remaining wait.
const PACING_SLICE: Duration = Duration::from_millis(2);

impl InlineSender {
    /// Wait for the pacer's `due`, in slices, so a stop is honoured
    /// within [`PACING_SLICE`] instead of at the deadline: true when the
    /// session is stopping (the signal is set for any later wait, as the
    /// sender thread's slot does on stop). The final slice lands on
    /// `due`, so the paced rate is unchanged. Takes the stop signal field
    /// instead of `&self`, so callers holding disjoint field borrows (the
    /// packetizer borrowed by a block builder, a streamed frame) can wait
    /// without borrowing the whole sender.
    pub(super) fn wait_paced(
        ctx: &SendContext<'_>,
        stop_signal: &Option<butterpollo_win_graphics::timing::Signal>,
        due: Instant,
    ) -> Result<bool> {
        Self::wait_paced_with(ctx.s, ctx.h, ctx.timer, stop_signal, due)
    }

    pub(super) fn wait_paced_with(
        s: &Session,
        h: &Shared,
        timer: &butterpollo_win_graphics::timing::Timer,
        stop_signal: &Option<butterpollo_win_graphics::timing::Signal>,
        due: Instant,
    ) -> Result<bool> {
        loop {
            if s.stopping() || h.stop.load(Ordering::Acquire) {
                if let Some(signal) = stop_signal {
                    let _ = signal.set();
                }
                return Ok(true);
            }
            let now = Instant::now();
            if due <= now {
                return Ok(false);
            }
            let wake = due.min(now + PACING_SLICE);
            match stop_signal {
                Some(signal) => {
                    timer.until_paced_or_signal(wake, signal)?;
                }
                None => timer.until_paced(wake),
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        s: &Session,
        c: &Config,
        encoder: &Option<Encoder>,
        workers: &Workers,
        _automatic_pacing: bool,
        packetizer: VideoPacketizer,
        next_wire_frame: std::cell::Cell<u64>,
        start: Instant,
        present_stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
        trace_send: bool,
    ) -> Self {
        let mut batch = butterpollo_win_io::net::Batch::default();
        batch.dont_fragment = crate::stream::video_refuses_fragmentation();
        batch.waits = trace_send.then(Default::default);
        let send_thread = config::video_send_thread(c);
        // A test send jitter stalls only the sender thread's paced sends,
        // which a stall never holds back from capture.
        let send_jitter = butterpollo_media_policy::stream_policy::SendJitter::from_env();
        if let Some(jitter) = &send_jitter {
            let ignored_by = if workers.pyrowave_sender.is_some() {
                Some("pyrowave")
            } else if workers.webrtc_sender.is_some() {
                Some("webrtc")
            } else if !send_thread {
                Some("video_send_thread=false")
            } else {
                None
            };
            jitter.warn(ignored_by);
        }
        let send_jitter_set = send_jitter.is_some();
        // `video_slice_delivery`: AMF returns a P-frame in slices and
        // they are sent in FEC blocks as they arrive, here or on the
        // sender thread. Off for the rest of the session after a
        // frame passes its byte cap. The block count follows the
        // encoder, which `auto` builds from the picture size.
        let delivery = slices::Delivery::new(if s.config.fec_gf16 {
            0
        } else {
            encoder
                .as_ref()
                .map_or(0, |e| usize::from(e.slice_delivery()))
        });
        tracing::info!(
            client = %s.launch.client.name,
            slice_blocks = delivery.blocks(),
            "video slice delivery"
        );
        let stop_signal = match butterpollo_win_graphics::timing::Signal::new() {
            Ok(signal) => Some(signal),
            Err(error) => {
                tracing::warn!(%error, "the inline pacer's stop signal is unavailable; pacing polls the stop flags instead");
                None
            }
        };
        Self {
            packetizer,
            next_wire_frame,
            start,
            present_stamper,
            last_stamp: start,
            batch,
            packets: PacketSlab::new(),
            trace_send,
            network_pacer: butterpollo_media_policy::network_pacing::Pacer::new(Instant::now()),
            recv_burst: butterpollo_media_policy::network_pacing::RecvBurst::new(
                s.config.client_recv_buf_kib,
                Instant::now(),
            ),
            link: None,
            routed: None,
            pacing_report_due: Instant::now(),
            reported_pacing: None,
            link_watch: Arc::new(crate::video_send::link_watch::LinkWatch::default()),
            fec_reported: None,
            slow_send_reported: None,
            send_outage: butterpollo_media_policy::stream_policy::SendOutage::from_env(),
            video_sender: std::cell::OnceCell::new(),
            send_thread,
            send_jitter,
            send_jitter_set,
            sender_decided: false,
            inline_paced: false,
            send_loss: butterpollo_media_policy::stream_policy::SendLossRecovery::default(),
            delivery,
            slice_route: slices::Route::default(),
            streaming: None,
            slice_spare: Vec::new(),
            streaming_presentation: None,
            streaming_overflow: Vec::new(),
            pending_dvr_discontinuity: false,
            send_drop: butterpollo_media_policy::stream_policy::SendDrop::from_env(),
            batch_kb: 64,
            pacing_config: crate::video_send::recovery::PacingConfig::from_config(c, false),
            stop_signal,
            abandoned_in_block: 0,
        }
    }

    /// Updates route/link state on roams, computes the current pacing budget,
    /// emits link/pacing diagnostics, and returns `(bps, capped_bps, link_lookup_duration)`.
    /// `wire_bytes` is the picture's size on the wire where it is known; `capped_bps` the cap it
    /// skipped because it fits the client's small receive buffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn select_route_and_pace(
        &mut self,
        ctx: &SendContext<'_>,
        peer: SocketAddr,
        wire_frame: u32,
        idr: bool,
        recovery_frame: bool,
        wire_bytes: Option<u64>,
        precomputed: Option<RoutePace>,
    ) -> (u64, Option<u64>, Duration) {
        // A client that roamed takes another route.
        if crate::video_send::recovery::new_route(&mut self.routed, peer) {
            self.link = None;
        }
        let first_link = self.link.is_none();
        let RoutePace {
            route,
            pace,
            link_time,
        } = match precomputed {
            Some(cached) => cached,
            None => {
                let link_started = Instant::now();
                let route = self.link_watch.get(peer);
                let link_time = link_started.elapsed();
                let pace = crate::video_send::recovery::pace_with(
                    ctx.s,
                    self.pacing_config,
                    &self.packetizer,
                    ctx.stream_period,
                    peer,
                    route,
                );
                RoutePace {
                    route,
                    pace,
                    link_time,
                }
            }
        };
        let burst_bps = pace.burst_bps.filter(|_| !recovery_frame);
        let pace = if recovery_frame {
            crate::video_send::recovery::recovery_pace_with(
                ctx.s,
                self.pacing_config,
                &self.packetizer,
                ctx.stream_period,
                peer,
                route,
            )
        } else {
            pace
        };
        self.link = Some(route);
        if first_link {
            crate::video_send::recovery::warn_if_client_link_below_stream(ctx.s, route);
        }
        let configured_kbps = self.pacing_config.manual_pacing_kbps;
        let (bps, capped_bps) = crate::video_send::recovery::picture_pace(
            ctx.s,
            pace,
            burst_bps,
            wire_bytes,
            (wire_frame, idr),
            Instant::now(),
            &mut self.recv_burst,
            &mut self.network_pacer,
        );
        // The stream's own rate, which a burst does not change.
        let stream_bps = capped_bps.unwrap_or(bps);
        if Instant::now() >= self.pacing_report_due {
            self.pacing_report_due = Instant::now() + Duration::from_secs(2);
            crate::video_send::recovery::report_selected_pacing(
                ctx.s,
                route,
                stream_bps,
                pace.needed,
                configured_kbps,
                &mut self.reported_pacing,
            );
        }
        self.inline_paced |=
            butterpollo_media_policy::network_pacing::paced(stream_bps, pace.needed);
        (bps, capped_bps, link_time)
    }

    pub(super) fn send_frames(
        &mut self,
        ctx: &SendContext<'_>,
        output: Vec<butterpollo_win_graphics::encoder::Encoded>,
        peer: SocketAddr,
        call_latency: Duration,
        source: &Source,
        processing_started: Instant,
    ) -> Result<()> {
        ctx.progress.mark(crate::stall_watch::Phase::Send);
        if !output.is_empty() {
            ctx.s.launch.warnings.clear("encoder_recovery");
            source.device_recovered(&source.warnings);
        }
        if let Some(sender) = ctx.pyrowave_sender {
            crate::stream::dvr::tap_video(ctx.s, &output);
            return sender.submit(
                output,
                peer,
                call_latency,
                processing_started,
                &mut ctx.claims.borrow_mut(),
            );
        }
        if let Some(sender) = ctx.webrtc_sender {
            crate::stream::dvr::tap_video(ctx.s, &output);
            return sender.submit(
                ctx.s,
                output,
                call_latency,
                processing_started,
                &mut ctx.claims.borrow_mut(),
            );
        }
        let mut cached_pace = self.maybe_handoff(ctx, &output, peer)?;
        let output = self.route_slices(ctx.s, output);
        if let Some(sender) = self.video_sender.get() {
            return sender.submit_tick_marked(
                output,
                peer,
                call_latency,
                &mut ctx.claims.borrow_mut(),
                processing_started,
            );
        }
        let polled = Instant::now();
        for (frame, discontinuity_before) in output {
            if discontinuity_before && (!frame.idr || frame.bytes.is_empty()) {
                crate::stream::dvr::signal_discontinuity(ctx.s);
            }
            if frame.unit != butterpollo_win_graphics::encoder::Unit::Whole {
                self.send_sliced_unit(
                    ctx,
                    frame,
                    peer,
                    call_latency,
                    processing_started,
                    polled,
                    &mut cached_pace,
                )?;
            } else {
                self.send_whole_frame(
                    ctx,
                    frame,
                    peer,
                    call_latency,
                    processing_started,
                    polled,
                    cached_pace.take(),
                )?;
            }
        }
        Ok(())
    }

    fn maybe_handoff(
        &mut self,
        ctx: &SendContext<'_>,
        output: &[butterpollo_win_graphics::encoder::Encoded],
        peer: SocketAddr,
    ) -> Result<Option<RoutePace>> {
        // A large picture or feedback can make even a fast
        // route block capture. Hand off before that frame sends.
        let automatic_pacing = ctx.s.automatic_pacing_enabled();
        let wifi_keepawake = ctx.s.wifi_keepawake_ms() > 0;
        let loss_paced =
            self.send_thread && self.video_sender.get().is_none() && ctx.s.keyframe_loss_active();
        // A streamed frame stays on this path until its last unit.
        // Note: `video_send_thread = false` keeps sends on the stream thread and does
        // not hand off to `video_send::Sender` (so live `RLKA` GapKeepAwake requires
        // `video_send_thread = true`, the default).
        if !(self.send_thread
            && self.video_sender.get().is_none()
            && !slices::open(&self.slice_route, &self.streaming)
            && (!self.sender_decided
                || !output.is_empty()
                || self.inline_paced
                || loss_paced
                || automatic_pacing
                || wifi_keepawake))
        {
            return Ok(None);
        }
        let mid_stream = self.sender_decided;
        self.sender_decided = true;
        let link_started = Instant::now();
        let route = self.link_watch.get(peer);
        let link_time = link_started.elapsed();
        self.packetizer.fec_percent = ctx.s.fec_percent();
        let bitrate = ctx.s.bitrate.load(Ordering::Relaxed);
        let pace = crate::video_send::recovery::pace_with(
            ctx.s,
            self.pacing_config,
            &self.packetizer,
            ctx.stream_period,
            peer,
            route,
        );
        let crate::video_send::recovery::Pace { bps, needed, .. } = pace;
        let steady_fec = self.packetizer.fec_percent;
        let outer_ipv6 = crate::video_send::peer_is_ipv6(peer.ip());
        let tunnel_overhead = if crate::network::tunnelled_ip(peer.ip()) {
            crate::video_send::TUNNEL_OVERHEAD
        } else {
            0
        };
        let large_frame = output.iter().any(|frame| {
            self.packetizer.fec_percent = ctx
                .s
                .video_fec_percent(frame.idr || frame.after_invalidation, frame.bytes.len());
            let wire =
                butterpollo_media_policy::network_pacing::video_frame_wire_rate_bps_for_header(
                    &self.packetizer,
                    frame.bytes.len(),
                    ctx.stream_period,
                    outer_ipv6,
                    ctx.s.config.fec_gf16,
                    tunnel_overhead,
                    butterpollo_media_policy::pyrowave::frame_header_bytes(
                        ctx.s.config.capture_timing,
                    ),
                );
            butterpollo_media_policy::network_pacing::paced(bps, wire)
        });
        self.packetizer.fec_percent = steady_fec;
        if std::mem::take(&mut self.inline_paced)
            || loss_paced
            || large_frame
            || automatic_pacing
            || self.send_jitter_set
            || wifi_keepawake
            || butterpollo_media_policy::network_pacing::paced(bps, needed)
        {
            self.link = Some(route);
            // The sender knows of no burst, so its first picture waits for them here.
            self.recv_burst.hold(&mut self.network_pacer);
            // The sender continues the inline sends' frame,
            // packet and IV numbering; nothing sends inline
            // after this.
            let handoff = crate::video_send::Handoff {
                packetizer: self.packetizer.clone(),
                present_stamper: self.present_stamper.take(),
                last_stamp: self.last_stamp,
                pacing_due: self.network_pacer.due(),
                send_loss: std::mem::take(&mut self.send_loss),
                slice_blocks: self.delivery.blocks(),
                slices: ctx.s.config.slices as usize,
                send_jitter: self.send_jitter.take(),
                link: self.link_watch.clone(),
            };
            let _ = self.video_sender.set(crate::video_send::Sender::new(
                ctx.m.video.clone(),
                ctx.s.clone(),
                ctx.c.clone(),
                ctx.h.clone(),
                self.start,
                handoff,
            )?);
            tracing::info!(
                pacing_bps = bps,
                bitrate_kbps = bitrate,
                wire_budget_bps = needed,
                automatic_pacing,
                large_frame,
                send_jitter = self.send_jitter_set,
                mid_stream,
                wire_frame = self.packetizer.frame,
                "video frames are sent on their own thread for current or adaptive pacing"
            );
            return Ok(None);
        }
        Ok(Some(RoutePace {
            route,
            pace,
            link_time,
        }))
    }

    fn route_slices(
        &mut self,
        s: &Session,
        output: Vec<butterpollo_win_graphics::encoder::Encoded>,
    ) -> Vec<(butterpollo_win_graphics::encoder::Encoded, bool)> {
        // Units of a sliced frame: stream them here, or join them
        // into the whole frame the other paths send.
        if !output
            .iter()
            .any(|frame| frame.unit != butterpollo_win_graphics::encoder::Unit::Whole)
            && !self.slice_route.active()
        {
            return output
                .into_iter()
                .map(|frame| {
                    let disc = std::mem::take(&mut self.pending_dvr_discontinuity);
                    (frame, disc)
                })
                .collect();
        }
        let threaded = self.video_sender.get().is_some();
        self.delivery.sync(&s.stats);
        self.packetizer.fec_percent = s.frame_fec_percent(false);
        let mut routed = Vec::with_capacity(output.len());
        for frame in output {
            let header_bytes =
                butterpollo_media_policy::pyrowave::frame_header_bytes(s.config.capture_timing);
            let result = self.slice_route.route(frame, |first| {
                self.delivery.streams()
                    && first.frame_cap_bytes.is_some_and(|cap| {
                        self.packetizer.streamable_for_header(
                            self.delivery.blocks(),
                            cap as usize,
                            header_bytes,
                        )
                    })
            });
            // On the sender thread, it sees the new frame begin and drops the old one itself.
            if result.interrupted && !threaded {
                // Its index is consumed if no block left, or the client sees no gap.
                if let Some(st) = &self.streaming {
                    self.batch.end_frame();
                    if st.sent.packets > 0 {
                        let frame_drops = self.batch.drops_since(st.sent.drops_at_start);
                        crate::video_send::recovery::abandon_incomplete_streamed(
                            s,
                            &mut self.send_loss,
                            st.wire_frame,
                            st.sent.lost.unrecoverable(),
                            st.sent.packets > frame_drops.dropped as usize,
                            frame_drops,
                        );
                    }
                }
                for buf in self.streaming_overflow.drain(..) {
                    butterpollo_win_graphics::frame_pool::give(buf);
                }
                self.streaming_presentation = None;
                let next = slices::drop_frame(
                    &mut self.streaming,
                    &mut self.packetizer,
                    &mut self.slice_spare,
                );
                s.launch.warnings.event(
                    "network_frame",
                    "A streamed video frame lost its last slice; requesting a recovery frame.",
                    butterpollo_session::session::EVENT_PERIOD,
                );
                s.request_host_keyframe();
                self.next_wire_frame.set(u64::from(next));
                self.pending_dvr_discontinuity = true;
            }
            if result.discarded {
                self.pending_dvr_discontinuity = true;
            }
            if let Some(frame) = result.frame {
                let disc = std::mem::take(&mut self.pending_dvr_discontinuity);
                routed.push((frame, disc));
            }
        }
        routed
    }
}

/// Returns `(frame_bytes, wire_bytes)` for the `sent_packets` actually
/// attempted (excluding unreached abandoned blocks), matching `sliced` and `whole`.
/// Wire bytes count each datagram's headers for this peer, tunnel sealing
/// included ([`crate::video_send::peer_wire_overhead`]).
pub(super) fn attempted_wire_bytes(
    sent_packets: usize,
    packet_bytes: usize,
    peer: SocketAddr,
) -> (u64, u64) {
    let frame_bytes = (sent_packets * packet_bytes) as u64;
    let overhead = peer_wire_overhead(peer);
    let wire = frame_bytes.saturating_add((sent_packets as u64).saturating_mul(overhead as u64));
    (frame_bytes, wire)
}

/// Per-datagram header bytes for `peer` on the outer wire.
fn peer_wire_overhead(peer: SocketAddr) -> usize {
    crate::video_send::peer_wire_overhead(crate::video_send::peer_is_ipv6(peer.ip()), peer)
}

/// What of a frame reached the socket for link-rate accounting, with this
/// peer's wire overhead (tunnel sealing included) per packet.
pub(super) fn link_sent(
    peer: SocketAddr,
    offered: usize,
    refused: u64,
    bytes: usize,
) -> (usize, u64) {
    crate::video_send::reached_socket(offered, refused, bytes, peer)
}

/// Records only the packets that actually reached the socket (identified by
/// `sent_mask` for congestion tracking at pre-send `send_at`, and `sent_count`
/// clamped to the batch size for network pacing at post-send `finished`),
/// matching `video_send::transport`. `capped_bps` is the cap the picture skipped.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_inline_sent(
    session: &Session,
    pacer: &mut butterpollo_media_policy::network_pacing::Pacer,
    recv_burst: &mut butterpollo_media_policy::network_pacing::RecvBurst,
    (packets, stride): (&[u8], usize),
    (sent_bytes, sent_count, sent_mask): (usize, usize, u64),
    peer: SocketAddr,
    (bps, capped_bps): (u64, Option<u64>),
    send_at: Instant,
    finished: Instant,
) {
    let count = packets.len() / stride;
    let sent = sent_count.min(count);
    let ipv6 = crate::video_send::peer_is_ipv6(peer.ip());
    let wire_overhead = crate::video_send::peer_wire_overhead(ipv6, peer);
    if sent_mask != 0
        && let Some(ledger) = session.transport_ledger_for(peer)
    {
        ledger.record_slab_mask(packets, stride, count, sent_mask, wire_overhead, send_at);
    }
    let extra =
        wire_overhead.saturating_sub(butterpollo_media_policy::network_pacing::overhead(ipv6));
    let paced_bytes = sent_bytes.saturating_add(sent.saturating_mul(extra));
    pacer.sent(finished, paced_bytes, sent, ipv6, bps);
    recv_burst.sent(finished, paced_bytes, sent, ipv6, capped_bps);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use butterpollo_session::session::Role;

    fn test_packets(count: usize) -> Vec<u8> {
        let mut bytes = vec![0; 1024 * count];
        for (index, packet) in bytes.as_chunks_mut::<1024>().0.iter_mut().enumerate() {
            packet[0] = 0x80;
            packet[2..4].copy_from_slice(&((index + 1) as u16).to_be_bytes());
        }
        bytes
    }

    #[test]
    fn partial_batch_send_records_only_packets_that_reached_the_socket() {
        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        session.transport_sent.enable(false);
        let now = Instant::now();
        let mut pacer = butterpollo_media_policy::network_pacing::Pacer::new(now);
        let mut recv_burst = butterpollo_media_policy::network_pacing::RecvBurst::new(0, now);
        // Construct 4 synthetic RTP-like packets with sequence numbers 1..=4.
        let packets = test_packets(4);
        let peer = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 47998);
        // Simulate an interior drop where packets 0 and 2 left the socket (mask 0b0101),
        // while packets 1 and 3 were dropped.
        record_inline_sent(
            &session,
            &mut pacer,
            &mut recv_burst,
            (&packets, 1024),
            (2048, 2, 0b0101),
            peer,
            (80_000_000, None),
            now,
            now,
        );
        // SendLedger must record exact packet ids 1 and 3 (indices 0 and 2), not 1 and 2.
        let now_us = session.transport_sent.micros(now);
        assert!(session.transport_sent.lookup(1, now_us).is_some());
        assert!(session.transport_sent.lookup(2, now_us).is_none());
        assert!(session.transport_sent.lookup(3, now_us).is_some());
        assert!(session.transport_sent.lookup(4, now_us).is_none());
        // Pacer due time must reflect 2 packets' overhead, not 4.
        let expected_wire = 2048 + 2 * butterpollo_media_policy::network_pacing::overhead(false);
        let expected_ns = (expected_wire as f64 * 8.0 / 80_000_000.0 * 1e9) as u64;
        let actual_ns = pacer.due().saturating_duration_since(now).as_nanos() as u64;
        assert!(
            actual_ns.abs_diff(expected_ns) <= 2_000,
            "expected ~{expected_ns} ns for 2 packets, got {actual_ns} ns"
        );
        // Zero sent packets must not advance the pacer.
        let due_before = pacer.due();
        record_inline_sent(
            &session,
            &mut pacer,
            &mut recv_burst,
            (&packets, 1024),
            (0, 0, 0),
            peer,
            (80_000_000, None),
            now,
            now,
        );
        assert_eq!(pacer.due(), due_before);
    }

    #[test]
    fn record_inline_sent_counts_tunnel_overhead_for_ledger_and_pacer() {
        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        session.transport_sent.enable(false);
        let now = Instant::now();
        let mut pacer = butterpollo_media_policy::network_pacing::Pacer::new(now);
        let mut recv_burst = butterpollo_media_policy::network_pacing::RecvBurst::new(0, now);
        let packets = test_packets(2);
        let tunnel_peer: SocketAddr = "127.77.1.2:47998".parse().unwrap();
        record_inline_sent(
            &session,
            &mut pacer,
            &mut recv_burst,
            (&packets, 1024),
            (2048, 2, 0b11),
            tunnel_peer,
            (80_000_000, None),
            now,
            now,
        );
        let now_us = session.transport_sent.micros(now);
        let entry = session.transport_sent.lookup(1, now_us).unwrap();
        let expected_packet_wire = 1024
            + butterpollo_media_policy::network_pacing::overhead(false)
            + crate::video_send::TUNNEL_OVERHEAD;
        assert_eq!(entry.1, expected_packet_wire as u32);
        let expected_wire = 2 * expected_packet_wire;
        let expected_ns = (expected_wire as f64 * 8.0 / 80_000_000.0 * 1e9) as u64;
        let actual_ns = pacer.due().saturating_duration_since(now).as_nanos() as u64;
        assert!(
            actual_ns.abs_diff(expected_ns) <= 2_000,
            "expected ~{expected_ns} ns with tunnel overhead, got {actual_ns} ns"
        );
    }

    #[test]
    fn attempted_wire_bytes_excludes_abandoned_tail_packets() {
        let peer = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0);
        let overhead_v4 = peer_wire_overhead(peer) as u64;
        let (frame_bytes, wire_bytes) = attempted_wire_bytes(3, 1040, peer);
        assert_eq!(frame_bytes, 3 * 1040);
        assert_eq!(wire_bytes, 3 * (1040 + overhead_v4));
    }

    #[test]
    fn route_slices_marks_dvr_discontinuity_on_interrupted_join_and_orphan_slices() {
        use butterpollo_win_graphics::encoder::{Encoded, Unit};

        let encoded = |unit: Unit, bytes: &[u8]| Encoded {
            framing: None,
            bytes: bytes.to_vec(),
            unit,
            idr: false,
            after_invalidation: false,
            ltr_marked: false,
            frame_cap_bytes: Some(1000),
            reencoded: false,
            frame_cap_target: None,
            latency: None,
            ready_at: None,
            presentation: None,
        };

        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        let workers = Workers::new(&session);
        let packetizer = VideoPacketizer {
            sequence: 1,
            iv_counter: 0,
            frame: 1,
            packet_size: 1024,
            fec_percent: 20,
            min_fec: 2,
            key: None,
        };
        let mut sender = InlineSender::new(
            &session,
            &Config::default(),
            &None,
            &workers,
            false,
            packetizer.clone(),
            std::cell::Cell::new(1),
            Instant::now(),
            None,
            false,
        );

        // 1. Inline Mode::Join interrupted by a Whole frame (even when no slice is in `output`):
        // fast-path must NOT bypass `slice_route`, and the Whole frame gets `discontinuity = true`.
        assert!(
            sender
                .route_slices(&session, vec![encoded(Unit::Slice { index: 0 }, b"part")])
                .is_empty()
        );
        let out = sender.route_slices(&session, vec![encoded(Unit::Whole, b"next")]);
        assert_eq!(out.len(), 1);
        assert!(
            out[0].1,
            "interrupted joined frame must mark discontinuity on next frame"
        );

        // 2. Orphan slice in idle mode defers discontinuity onto the following frame.
        assert!(
            sender
                .route_slices(&session, vec![encoded(Unit::Slice { index: 2 }, b"orphan")])
                .is_empty()
        );
        let out = sender.route_slices(&session, vec![encoded(Unit::Whole, b"after")]);
        assert_eq!(out.len(), 1);
        assert!(out[0].1);

        // 3. Threaded mode (`video_sender.is_some()`): an interrupted Mode::Join still flags the
        // following frame for packetizer-ordered discontinuity, and `submit_tick_marked` emits it
        // in DVR order.
        let dvr_rx = session.dvr.arm().unwrap();
        let socket = Arc::new(
            butterpollo_win_io::net::ReplySocket::new(
                std::net::UdpSocket::bind("127.0.0.1:0").unwrap(),
            )
            .unwrap(),
        );
        let handoff = crate::video_send::Handoff {
            packetizer,
            present_stamper: None,
            last_stamp: Instant::now(),
            pacing_due: Instant::now(),
            send_loss: Default::default(),
            slice_blocks: 0,
            slices: 2,
            send_jitter: None,
            link: Default::default(),
        };
        let _ = sender.video_sender.set(
            crate::video_send::Sender::new(
                socket,
                session.clone(),
                Config::default(),
                f.host.clone(),
                Instant::now(),
                handoff,
            )
            .unwrap(),
        );
        assert!(
            sender
                .route_slices(&session, vec![encoded(Unit::Slice { index: 0 }, b"join")])
                .is_empty()
        );
        let out = sender.route_slices(&session, vec![encoded(Unit::Whole, b"p-after-join")]);
        assert_eq!(out.len(), 1);
        assert!(out[0].1);
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = receiver.local_addr().unwrap();
        sender
            .video_sender
            .get()
            .unwrap()
            .submit_tick_marked(
                out,
                peer,
                Duration::ZERO,
                &mut butterpollo_media_policy::performance::Claims::default(),
                Instant::now(),
            )
            .unwrap();
        // Wait until packetizer processes the submitted frame and emits both the discontinuity
        // marker and the frame into DVR.
        assert_eq!(
            sender
                .video_sender
                .get()
                .unwrap()
                .next_wire_frame()
                .unwrap(),
            2
        );
        let items: Vec<_> = dvr_rx.try_iter().collect();
        assert_eq!(
            items.len(),
            2,
            "expected discontinuity marker + frame: {items:?}"
        );
        assert!(matches!(
            items[0],
            butterpollo_session::session::dvr_tap::TapItem::Video {
                seq: 0,
                unit: butterpollo_session::session::dvr_tap::TapUnit::Slice(u32::MAX),
                ..
            }
        ));
        assert!(matches!(
            items[1],
            butterpollo_session::session::dvr_tap::TapItem::Video {
                seq: 1,
                unit: butterpollo_session::session::dvr_tap::TapUnit::Whole,
                ..
            }
        ));
    }
}
