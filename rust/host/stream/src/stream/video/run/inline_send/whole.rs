//! Inline conventional whole-frame packetization, paced batch send, and slow-send logging.

use super::super::super::*;
use super::{InlineSender, PacketSlab, SendContext};
use butterpollo_session::multilink::Picture;

/// A frame that holds the stream thread this long is logged with where the time went, at
/// most every five seconds.
const SLOW_SEND: Duration = Duration::from_millis(100);

/// Stack-dispatched block builder avoiding per-frame `Box<dyn FnMut>` allocation
/// across GF(2^8) and pooled GF(2^16) whole-frame sends.
enum WholeBlockIter<G8, G16> {
    Gf8(G8),
    Gf16(G16),
}

impl<G8, G16> WholeBlockIter<G8, G16>
where
    G8: FnMut(&mut PacketSlab) -> Result<usize>,
    G16: FnMut(&mut PacketSlab) -> Result<usize>,
{
    fn next_block(&mut self, out: &mut PacketSlab) -> Result<usize> {
        match self {
            Self::Gf8(next) => next(out),
            Self::Gf16(next) => next(out),
        }
    }
}

impl InlineSender {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_whole_frame(
        &mut self,
        ctx: &SendContext<'_>,
        mut frame: butterpollo_win_graphics::encoder::Encoded,
        peer: SocketAddr,
        call_latency: Duration,
        processing_started: Instant,
        polled: Instant,
        precomputed_pace: Option<super::RoutePace>,
    ) -> Result<()> {
        let micros = |d: Duration| d.as_micros().min(u128::from(u64::MAX)) as u64;
        let frame_started = Instant::now();
        let encode = frame.latency.unwrap_or(call_latency);
        let latency = micros(encode);
        ctx.s.stats.latency_us.store(latency, Ordering::Relaxed);
        let claimed = polled.checked_sub(encode).unwrap_or(polled);
        let captured = frame.presentation.unwrap_or(claimed);
        let age = micros(claimed.saturating_duration_since(captured));
        let claim = ctx
            .claims
            .borrow_mut()
            .take(frame.presentation, frame.ready_at);
        let stamp_started = Instant::now();
        let stamp = self
            .present_stamper
            .as_mut()
            .map_or(captured, |stamper| {
                stamper.stamp(captured, &ctx.prepared.output())
            })
            .max(self.last_stamp + Duration::from_nanos(11_112));
        let stamp_time = stamp_started.elapsed();
        self.last_stamp = stamp;
        // Wrap like the previous host; a saturating cast
        // froze the clock after 13.25 hours.
        let timestamp =
            (stamp.saturating_duration_since(self.start).as_secs_f64() * 90000.) as u64 as u32;
        if frame.bytes.is_empty() {
            return Ok(());
        }
        let payload_bytes = frame.bytes.len();
        self.packetizer.fec_percent = ctx
            .s
            .video_fec_percent(frame.idr || frame.after_invalidation, payload_bytes);
        let wire_frame = self.packetizer.frame;
        // Frame Warp tags the frame by the number the client decodes it as.
        ctx.s
            .frame_warp
            .tag(wire_frame, claim.as_ref().map(|claim| claim.presented));
        let header_bytes =
            butterpollo_media_policy::pyrowave::frame_header_bytes(ctx.s.config.capture_timing);
        let capture_start_us = ctx.s.config.capture_timing.then(|| {
            butterpollo_media_policy::clock_sync::capture_timestamp_us(Some(self.start), captured)
        });
        let packet_bytes =
            self.packetizer.packet_size + 16 + if self.packetizer.key.is_some() { 32 } else { 0 };
        // Only the small-buffer rule asks for the picture's size.
        let wire_bytes = butterpollo_media_policy::network_pacing::recv_burst_limit_bytes(
            ctx.s.config.client_recv_buf_kib,
        )
        .map(|_| {
            butterpollo_media_policy::network_pacing::frame_wire_bytes(
                &self.packetizer,
                payload_bytes,
                super::peer_wire_overhead(peer),
                ctx.s.config.fec_gf16,
                header_bytes,
            )
        });
        let (bps, capped_bps, link_time) = self.select_route_and_pace(
            ctx,
            peer,
            wire_frame,
            frame.idr,
            frame.idr || frame.after_invalidation,
            wire_bytes,
            precomputed_pace,
        );
        // A frame beyond Moonlight's packet limit (very high
        // bitrates) costs that frame and a keyframe, not the
        // session.
        let packetize_started = Instant::now();
        let processing = micros(packetize_started.saturating_duration_since(processing_started));
        let options = ctx
            .s
            .frame_options(frame.ltr_marked, packetize_started)
            .with_capture_start(capture_start_us);
        let fec_limited;
        let send_layout: butterpollo_media_policy::packet::InlineBlocks<(usize, usize)>;
        let (packet_count, mut next_block) = if ctx.s.config.fec_gf16 {
            fec_limited = false;
            let fec = butterpollo_media_policy::fec_gf16::Gf16Fec::of(&self.packetizer);
            let built = self.packetizer.gf16_blocks_slab_with_options(
                &frame.bytes[..],
                frame.idr,
                frame.after_invalidation,
                timestamp,
                processing,
                fec,
                options,
            );
            if let Err(error) = &built {
                tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                ctx.s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within the packet limit.", butterpollo_session::session::EVENT_PERIOD);
                ctx.s.request_host_keyframe();
                drop(built);
                crate::stream::dvr::tap_encoded_owned(ctx.s, &mut frame);
                self.next_wire_frame.set(u64::from(self.packetizer.frame));
                return Ok(());
            }
            let (total_packets, gf_blocks, next) = built?;
            send_layout = gf_blocks;
            (total_packets, WholeBlockIter::Gf16(next))
        } else {
            let plan = self
                .packetizer
                .conventional_plan_for_header(frame.bytes.len(), header_bytes);
            fec_limited = plan.limited(self.packetizer.fec_percent);
            send_layout = plan.layout;
            let prepared_blocks = self
                .packetizer
                .conventional_blocks_slab_planned_with_options(
                    &frame.bytes,
                    frame.idr,
                    frame.after_invalidation,
                    timestamp,
                    processing,
                    &plan,
                    options,
                );
            if let Err(error) = &prepared_blocks {
                tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                ctx.s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within Moonlight's packet limit.", butterpollo_session::session::EVENT_PERIOD);
                ctx.s.request_host_keyframe();
                drop(prepared_blocks);
                crate::stream::dvr::tap_encoded_owned(ctx.s, &mut frame);
                self.next_wire_frame.set(u64::from(self.packetizer.frame));
                return Ok(());
            }
            let (count, next) = prepared_blocks?;
            (count, WholeBlockIter::Gf8(next))
        };
        let mut packetize_time = packetize_started.elapsed();
        tracing::trace!(
            target: "pacing",
            stream_id = %ctx.s.launch.id,
            frame = wire_frame,
            bytes = frame.bytes.len(),
            presentation = ?frame.presentation,
            "packetized picture"
        );
        // A keyframe, as at the start of every stream, may be too
        // large for FEC; only ordinary frames make this worth showing.
        if !frame.idr
            && fec_limited
            && self
                .fec_reported
                .is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1))
        {
            self.fec_reported = Some(Instant::now());
            ctx.s.launch.warnings.event("network_fec", "FEC was reduced or omitted for large video frames because they exceed Moonlight's four-block limit. Packet loss in those frames is harder to recover; lower bitrate or resolution to keep full FEC protection.", butterpollo_session::session::EVENT_PERIOD);
        }
        let drops_before = self.batch.drops();
        let waits_before = self.batch.waits;
        let mut pacing_wait = Duration::ZERO;
        let mut send_time = Duration::ZERO;
        let mut batches = 0;
        let mut first_send = None;
        let mut last_send = None;
        let mut first_sent = None;
        let mut lost = butterpollo_media_policy::stream_policy::SendLoss::new(send_layout);
        let mut abandoned = 0;
        let mut sent_packets = 0;
        let mut sent_bytes = 0;
        // The frame's batches share one wait for a full socket.
        self.batch.begin_frame_with_enobufs(
            butterpollo_media_policy::network_pacing::frame_send_wait(ctx.stream_period),
            butterpollo_media_policy::network_pacing::enobufs_frame_wait(
                wire_frame,
                ctx.stream_period,
            ),
        );
        let max_batch = butterpollo_media_policy::network_pacing::recv_buf_batch_cap(
            ctx.s.config.client_recv_buf_kib,
            self.batch_kb * 1024,
        );
        let budget =
            butterpollo_media_policy::network_pacing::startup_batch_payload_limit_for_period(
                wire_frame,
                bps,
                packet_bytes,
                crate::video_send::peer_is_ipv6(peer.ip()),
                max_batch,
                ctx.stream_period,
            );
        'blocks: loop {
            let block_started = Instant::now();
            let block_count = match next_block.next_block(&mut self.packets) {
                Ok(count) => count,
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                    ctx.s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within Moonlight's packet limit.", butterpollo_session::session::EVENT_PERIOD);
                    ctx.s.request_host_keyframe();
                    drop(next_block);
                    crate::stream::dvr::tap_encoded_owned(ctx.s, &mut frame);
                    self.next_wire_frame.set(u64::from(self.packetizer.frame));
                    return Ok(());
                }
            };
            packetize_time += block_started.elapsed();
            if block_count == 0 {
                break;
            }
            self.next_wire_frame
                .set(u64::from(wire_frame.wrapping_add(1)));
            ctx.s
                .stats
                .video_frame
                .store(u64::from(wire_frame) + 1, Ordering::Release);
            let stride = self.packets.stride();
            let mut offset = 0;
            while offset < block_count {
                if ctx.s.stopping() || ctx.h.stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                let pacer_due = self.network_pacer.due();
                if pacer_due > Instant::now() {
                    // Sliced waits, so a stop is honoured promptly instead
                    // of at the pacer's deadline.
                    let wait_started = Instant::now();
                    if Self::wait_paced(ctx, &self.stop_signal, pacer_due)? {
                        return Ok(());
                    }
                    pacing_wait += wait_started.elapsed();
                }
                let count = butterpollo_win_io::net::Batch::slab_count(
                    block_count - offset,
                    stride,
                    budget,
                );
                let chunk = self.packets.range_bytes(offset, count);
                let send_started = Instant::now();
                let batch_before = self.batch.drops();
                let (bytes, sent_count, sent_mask) = crate::video_send::recovery::send_slab_masked(
                    &mut self.batch,
                    &ctx.m.video,
                    chunk,
                    stride,
                    peer,
                    self.send_outage
                        .filter(|outage| outage.active(self.start, Instant::now())),
                    self.send_drop.as_mut(),
                )?;
                if let Some(path) = ctx.s.second_path() {
                    let picture = Picture {
                        number: wire_frame,
                        period: ctx.stream_period,
                        data: count,
                        planned: 0,
                    };
                    path.video(picture, chunk, stride);
                }
                let finished = Instant::now();
                super::record_inline_sent(
                    ctx.s,
                    &mut self.network_pacer,
                    &mut self.recv_burst,
                    (chunk, stride),
                    (bytes, sent_count, sent_mask),
                    peer,
                    (bps, capped_bps),
                    send_started,
                    finished,
                );
                first_sent.get_or_insert(finished);
                send_time += finished.duration_since(send_started);
                if self.trace_send {
                    first_send.get_or_insert(send_started);
                    last_send = Some(finished);
                    batches += 1;
                }
                offset += count;
                sent_packets += count;
                sent_bytes += bytes;
                ctx.s
                    .stats
                    .packets
                    .fetch_add(sent_count as u64, Ordering::Relaxed);
                ctx.s.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                // The socket refused more of this frame than FEC
                // repairs: the client cannot decode it. Stop
                // spending the link on it, and make the next
                // frame the keyframe the client will wait for.
                let batch_drops = self.batch.drops_since(batch_before);
                let non_route_unrecoverable = lost.sent_with_route(
                    count,
                    batch_drops.dropped as usize,
                    batch_drops.route_unavailable as usize,
                );
                if non_route_unrecoverable || batch_drops.route_unavailable > 0 {
                    abandoned = packet_count - sent_packets;
                    crate::video_send::recovery::on_block_unrecoverable(
                        ctx.s,
                        &mut self.send_loss,
                        Instant::now(),
                        ctx.stream_period,
                        lost.reached_socket(),
                        non_route_unrecoverable,
                        batch_drops,
                    );
                    break 'blocks;
                }
            }
        }
        drop(next_block);
        crate::stream::dvr::tap_encoded_owned(ctx.s, &mut frame);
        self.packets.trim_for_pool();
        self.batch.end_frame();
        let frame_drops = self.batch.drops_since(drops_before);
        let (link_packets, link_bytes) =
            super::link_sent(peer, sent_packets, frame_drops.dropped, sent_bytes);
        ctx.s.record_link_sent(wire_frame, link_packets, link_bytes);
        let non_route_unrecoverable = lost.unrecoverable();
        let unrecoverable = non_route_unrecoverable || frame_drops.route_unavailable > 0;
        crate::video_send::recovery::finish_frame_drops(
            ctx.s,
            &mut self.send_loss,
            crate::video_send::recovery::FrameDrop {
                wire_frame,
                idr: frame.idr,
                non_route_unrecoverable,
                reached_socket: link_packets > 0,
                abandoned,
                drops: frame_drops,
            },
        );
        let (frame_bytes, wire_bytes) =
            super::attempted_wire_bytes(sent_packets, packet_bytes, peer);
        crate::video_send::report_oversized(ctx.s, &self.batch, drops_before.oversized);
        ctx.s.stats.frames.fetch_add(1, Ordering::Relaxed);
        let sent = Instant::now();
        crate::video_send::recovery::report(
            ctx.s,
            ctx.c,
            crate::video_send::recovery::RecoveryFrame {
                frame: wire_frame,
                idr: frame.idr,
                after_invalidation: frame.after_invalidation,
                payload_bytes,
                cap_bytes: frame.frame_cap_bytes,
                cap_target_bytes: frame.frame_cap_target,
                reencoded: frame.reencoded,
                fec_limited,
                wire_bytes,
                pace_bps: bps,
                elapsed: sent.saturating_duration_since(frame_started),
                lost: unrecoverable,
            },
        );
        if let (Some(first), Some(last), Some(before), Some(after)) =
            (first_send, last_send, waits_before, self.batch.waits)
        {
            tracing::trace!(
                target: "pacing",
                frame = self.packetizer.frame.wrapping_sub(1),
                packets = sent_packets,
                batches,
                pacing_wait_us = micros(pacing_wait),
                send_us = micros(send_time),
                first_send_us = micros(first.saturating_duration_since(self.start)),
                last_send_us = micros(last.saturating_duration_since(self.start)),
                writable_waits = after.count - before.count,
                writable_wait_us = micros(after.elapsed - before.elapsed),
                dropped = frame_drops.dropped,
                stream_id = %ctx.s.launch.id,
                "send"
            );
        }
        {
            let mut performance = ctx.s.stats.performance.lock().unwrap();
            performance.record_timing(
                sent,
                butterpollo_media_policy::performance::Timing {
                    period: ctx.stream_period,
                    encode: latency,
                    host: processing,
                    age,
                    sent: micros(sent.saturating_duration_since(claimed)),
                },
                frame_bytes,
            );
            // A frame abandoned on send never had its last packet sent.
            if let Some(claim) = claim.filter(|_| !unrecoverable) {
                let stamps =
                    claim.sent(polled, packetize_started, first_sent.unwrap_or(sent), sent);
                performance.record_stages(&stamps, processing);
                ctx.s
                    .record_sent(wire_frame, timestamp, &stamps, self.start);
            }
        }
        let record_time = sent.elapsed();
        let took = frame_started.elapsed();
        if took >= SLOW_SEND
            && self
                .slow_send_reported
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            self.slow_send_reported = Some(Instant::now());
            let ms = |d: Duration| (d.as_secs_f64() * 10_000.).round() / 10.;
            tracing::warn!(
                frame_ms = ms(took),
                socket_ms = ms(send_time),
                pacing_ms = ms(pacing_wait),
                timestamp_ms = ms(stamp_time),
                packetize_ms = ms(packetize_time),
                timings_ms = ms(record_time),
                link_ms = ms(link_time),
                packets = sent_packets,
                bytes = frame_bytes,
                pacing_bps = bps,
                idr = frame.idr,
                "a video frame held the stream thread while it was sent; socket_ms is time in Windows' send calls (network driver and adapter), the other parts are the host's own work"
            );
        }
        Ok(())
    }
}
