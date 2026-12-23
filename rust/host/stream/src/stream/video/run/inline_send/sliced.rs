//! Inline block-by-block send path for sliced P-frames (`video_slice_delivery`).

use super::super::super::*;
use super::{InlineSender, SendContext};
use butterpollo_session::multilink::Picture;

/// Unsent packet count for an abandoned sliced frame: uses the full-frame
/// packet plan less `sent_packets`, floored by the unreached packets still
/// sitting in the aborted block (`abandoned_in_block`).
fn sliced_abandoned_count(
    packetizer: &VideoPacketizer,
    payload_bytes: usize,
    header_bytes: usize,
    sent_packets: usize,
    abandoned_in_block: usize,
    abandoned: bool,
) -> usize {
    if !abandoned {
        return 0;
    }
    let planned_packets: usize = packetizer
        .conventional_plan_for_header(payload_bytes, header_bytes)
        .layout
        .iter()
        .map(|(data, parity)| data + parity)
        .sum();
    planned_packets
        .saturating_sub(sent_packets)
        .max(abandoned_in_block)
}

impl InlineSender {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_sliced_unit(
        &mut self,
        ctx: &SendContext<'_>,
        mut frame: butterpollo_win_graphics::encoder::Encoded,
        peer: SocketAddr,
        call_latency: Duration,
        processing_started: Instant,
        polled: Instant,
        cached_pace: &mut Option<super::RoutePace>,
    ) -> Result<()> {
        let micros = |d: Duration| d.as_micros().min(u128::from(u64::MAX)) as u64;
        // One unit of a P-frame sent block by block.
        let last = matches!(
            frame.unit,
            butterpollo_win_graphics::encoder::Unit::Last { .. }
        );
        if matches!(
            frame.unit,
            butterpollo_win_graphics::encoder::Unit::Slice { index: 0 }
                | butterpollo_win_graphics::encoder::Unit::Last { index: 0 }
        ) {
            for buf in self.streaming_overflow.drain(..) {
                butterpollo_win_graphics::frame_pool::give(buf);
            }
            self.streaming_presentation = frame.presentation;
            let started = Instant::now();
            let encode = frame.latency.unwrap_or(call_latency);
            let claimed = polled.checked_sub(encode).unwrap_or(polled);
            let captured = frame.presentation.unwrap_or(claimed);
            let age = micros(claimed.saturating_duration_since(captured));
            let claim = ctx
                .claims
                .borrow_mut()
                .take(frame.presentation, frame.ready_at);
            let stamp = self
                .present_stamper
                .as_mut()
                .map_or(captured, |stamper| {
                    stamper.stamp(captured, &ctx.prepared.output())
                })
                .max(self.last_stamp + Duration::from_nanos(11_112));
            self.last_stamp = stamp;
            let timestamp =
                (stamp.saturating_duration_since(self.start).as_secs_f64() * 90000.) as u64 as u32;
            self.packetizer.fec_percent = ctx.s.frame_fec_percent(false);
            let wire_frame = self.packetizer.frame;
            ctx.s
                .frame_warp
                .tag(wire_frame, claim.as_ref().map(|claim| claim.presented));
            self.abandoned_in_block = 0;
            // Slices are a 4K stream's, whose pictures do not fit a small receive buffer, and
            // the size is unknown when the first block leaves: these keep the cap.
            let (bps, ..) = self.select_route_and_pace(
                ctx,
                peer,
                wire_frame,
                false,
                false,
                None,
                cached_pace.take(),
            );
            let packetize_started = Instant::now();
            let processing =
                micros(packetize_started.saturating_duration_since(processing_started));
            let cap = frame.frame_cap_bytes.unwrap_or(0) as usize;
            let blocks = self.delivery.blocks();
            let header_bytes =
                butterpollo_media_policy::pyrowave::frame_header_bytes(ctx.s.config.capture_timing);
            let capture_start_us = ctx.s.config.capture_timing.then(|| {
                butterpollo_media_policy::clock_sync::capture_timestamp_us(
                    Some(self.start),
                    captured,
                )
            });
            // Ask before the buffer moves: `streamed_in` drops it,
            // capacity and all, when it refuses the frame.
            let streamed = if self
                .packetizer
                .streamable_for_header(blocks, cap, header_bytes)
            {
                self.packetizer.streamed_in_with_options(
                    std::mem::take(&mut self.slice_spare),
                    timestamp,
                    processing,
                    blocks,
                    blocks.max(ctx.s.config.slices as usize),
                    cap,
                    ctx.s
                        .frame_options(frame.ltr_marked, packetize_started)
                        .with_capture_start(capture_start_us),
                )
            } else {
                Err(anyhow::anyhow!(
                    "video frame cannot be streamed in {blocks} blocks"
                ))
            };
            self.streaming = match streamed {
                Ok(streamed) => Some(slices::Streaming {
                    frame: streamed,
                    wire_frame,
                    timestamp,
                    claim,
                    claimed,
                    age,
                    started,
                    packetize_started,
                    first_polled: polled,
                    last_polled: polled,
                    payload_bytes: 0,
                    processing,
                    bps,
                    sent: slices::Sent::new(self.batch.drops()),
                    failed: false,
                }),
                Err(error) => {
                    self.delivery.turn_off();
                    tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                    ctx.s.launch.warnings.event(
                        "network_frame",
                        "Encoded video frame dropped; requesting a recovery frame.",
                        butterpollo_session::session::EVENT_PERIOD,
                    );
                    ctx.s.request_host_keyframe();
                    self.next_wire_frame
                        .set(u64::from(slices::refuse_frame(&mut self.packetizer)));
                    None
                }
            };
        }
        let Some(st) = self.streaming.as_mut() else {
            crate::stream::dvr::tap_encoded_owned(ctx.s, &mut frame);
            return Ok(());
        };
        st.unit(polled, frame.bytes.len());
        if !st.failed
            && !st.sent.abandoned
            && self.push_sliced_unit(
                ctx.s,
                ctx.h,
                &ctx.m.video,
                ctx.timer,
                ctx.stream_period,
                peer,
                std::mem::take(&mut frame.bytes),
                last,
            )?
        {
            return Ok(());
        }
        if !frame.bytes.is_empty() && ctx.s.dvr.is_armed() {
            self.streaming_overflow
                .push(std::mem::take(&mut frame.bytes));
        }
        if !last {
            return Ok(());
        }
        let Some(st) = self.streaming.take() else {
            return Ok(());
        };
        self.batch.end_frame();
        if st.failed {
            if st.sent.packets > 0 {
                let frame_drops = self.batch.drops_since(st.sent.drops_at_start);
                crate::video_send::recovery::abandon_incomplete_streamed(
                    ctx.s,
                    &mut self.send_loss,
                    st.wire_frame,
                    st.sent.lost.unrecoverable(),
                    st.sent.packets > frame_drops.dropped as usize,
                    frame_drops,
                );
            }
            self.slice_spare = crate::stream::dvr::tap_streamed_pieces_or_recycle(
                ctx.s,
                st.frame,
                std::mem::take(&mut self.streaming_overflow),
                self.streaming_presentation.take(),
            );
            return Ok(());
        }
        // The last unit is out: account for the frame as for a whole one.
        let slices::Streaming {
            frame: streamed,
            wire_frame,
            timestamp,
            claim,
            claimed,
            age,
            started,
            packetize_started,
            first_polled,
            last_polled,
            payload_bytes,
            processing,
            bps,
            sent,
            ..
        } = st;
        let frame_drops = self.batch.drops_since(sent.drops_at_start);
        let non_route_unrecoverable = sent.lost.unrecoverable();
        let unrecoverable = non_route_unrecoverable || frame_drops.route_unavailable > 0;
        let (link_packets, link_bytes) =
            super::link_sent(peer, sent.packets, frame_drops.dropped, sent.bytes);
        ctx.s.record_link_sent(wire_frame, link_packets, link_bytes);
        let header_bytes =
            butterpollo_media_policy::pyrowave::frame_header_bytes(ctx.s.config.capture_timing);
        let abandoned = sliced_abandoned_count(
            &self.packetizer,
            payload_bytes,
            header_bytes,
            sent.packets,
            std::mem::take(&mut self.abandoned_in_block),
            sent.abandoned,
        );
        crate::video_send::recovery::finish_frame_drops(
            ctx.s,
            &mut self.send_loss,
            crate::video_send::recovery::FrameDrop {
                wire_frame,
                idr: false,
                non_route_unrecoverable,
                reached_socket: link_packets > 0,
                abandoned,
                drops: frame_drops,
            },
        );
        crate::video_send::report_oversized(ctx.s, &self.batch, sent.drops_at_start.oversized);
        // As the whole-frame path judges it, from the frame's size, so an
        // abandoned frame reports as well as a finished one.
        let fec_limited = streamed.fec_limited()
            || self
                .packetizer
                .fec_limited_for_header(payload_bytes, header_bytes);
        if fec_limited
            && self
                .fec_reported
                .is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1))
        {
            self.fec_reported = Some(Instant::now());
            ctx.s.launch.warnings.event("network_fec", "FEC was reduced or omitted for large video frames because they exceed Moonlight's four-block limit. Packet loss in those frames is harder to recover; lower bitrate or resolution to keep full FEC protection.", butterpollo_session::session::EVENT_PERIOD);
        }
        let latency = micros(frame.latency.unwrap_or(call_latency));
        ctx.s.stats.latency_us.store(latency, Ordering::Relaxed);
        ctx.s.stats.frames.fetch_add(1, Ordering::Relaxed);
        let packet_bytes =
            self.packetizer.packet_size + 16 + if self.packetizer.key.is_some() { 32 } else { 0 };
        let (frame_bytes, wire_bytes) =
            super::attempted_wire_bytes(sent.packets, packet_bytes, peer);
        let finished = Instant::now();
        crate::video_send::recovery::report(
            ctx.s,
            ctx.c,
            crate::video_send::recovery::RecoveryFrame {
                frame: wire_frame,
                idr: false,
                after_invalidation: false,
                payload_bytes,
                cap_bytes: frame.frame_cap_bytes,
                cap_target_bytes: frame.frame_cap_target,
                reencoded: frame.reencoded,
                fec_limited,
                wire_bytes,
                pace_bps: bps,
                elapsed: finished.saturating_duration_since(started),
                lost: unrecoverable,
            },
        );
        {
            let mut performance = ctx.s.stats.performance.lock().unwrap();
            performance.record_timing(
                finished,
                butterpollo_media_policy::performance::Timing {
                    period: ctx.stream_period,
                    encode: latency,
                    host: processing,
                    age,
                    sent: micros(finished.saturating_duration_since(claimed)),
                },
                frame_bytes,
            );
            if let Some(claim) = claim.filter(|_| !unrecoverable) {
                let stamps = slices::stamps(
                    &claim,
                    (first_polled, last_polled),
                    streamed.early_blocks(),
                    packetize_started,
                    sent.first_sent,
                    finished,
                );
                performance.record_stages(&stamps, processing);
                ctx.s
                    .record_sent(wire_frame, timestamp, &stamps, self.start);
            }
        }
        self.slice_spare = crate::stream::dvr::tap_streamed_pieces_or_recycle(
            ctx.s,
            streamed,
            std::mem::take(&mut self.streaming_overflow),
            self.streaming_presentation.take(),
        );
        Ok(())
    }

    /// Pushes one streamed unit through `StreamedFrame::push` and aborts
    /// remaining blocks immediately if the stream stops, fails, or abandons
    /// the frame after unrecoverable packet loss. Returns `Ok(true)` when
    /// stopped so the caller returns early.
    #[allow(clippy::too_many_arguments)]
    fn push_sliced_unit(
        &mut self,
        s: &Session,
        h: &Shared,
        socket: &butterpollo_win_io::net::ReplySocket,
        timer: &butterpollo_win_graphics::timing::Timer,
        stream_period: Duration,
        peer: SocketAddr,
        unit: Vec<u8>,
        last: bool,
    ) -> Result<bool> {
        if s.stopping() || h.stop.load(Ordering::Acquire) {
            return Ok(true);
        }
        let Some(st) = self.streaming.as_mut() else {
            return Ok(false);
        };
        let mut stopped = false;
        let mut fatal = None;
        let mut abandoned_in_block = 0usize;
        let slices::Streaming {
            frame: streamed,
            sent,
            bps,
            wire_frame,
            ..
        } = st;
        let (bps, wire_frame) = (*bps, *wire_frame);
        let pushed = streamed.push_slab(
            &mut self.packetizer,
            unit,
            last,
            &mut self.packets,
            |slab, block| {
                if s.stopping() || h.stop.load(Ordering::Acquire) {
                    stopped = true;
                    anyhow::bail!("video stream stopped");
                }
                if fatal.is_some() || sent.abandoned {
                    anyhow::bail!("streamed video frame send aborted");
                }
                sent.lost.push_block(block.data, block.parity);
                if block.index == 0 {
                    // The frame's batches share one wait for a full socket.
                    self.batch.begin_frame_with_enobufs(
                        butterpollo_media_policy::network_pacing::frame_send_wait(stream_period),
                        butterpollo_media_policy::network_pacing::enobufs_frame_wait(
                            wire_frame,
                            stream_period,
                        ),
                    );
                    self.next_wire_frame
                        .set(u64::from(wire_frame.wrapping_add(1)));
                    s.stats
                        .video_frame
                        .store(u64::from(wire_frame) + 1, Ordering::Release);
                }
                let stride = slab.stride();
                let mut offset = 0;
                let budget = {
                    let max_batch = butterpollo_media_policy::network_pacing::recv_buf_batch_cap(
                        s.config.client_recv_buf_kib,
                        self.batch_kb * 1024,
                    );
                    butterpollo_media_policy::network_pacing::startup_batch_payload_limit_for_period(
                        wire_frame,
                        bps,
                        stride,
                        crate::video_send::peer_is_ipv6(peer.ip()),
                        max_batch,
                        stream_period,
                    )
                };
                while offset < slab.len() {
                    if s.stopping() || h.stop.load(Ordering::Acquire) {
                        stopped = true;
                        anyhow::bail!("video stream stopped");
                    }
                    let pacer_due = self.network_pacer.due();
                    if pacer_due > Instant::now() {
                        // Sliced waits, so a stop is honoured promptly
                        // instead of at the pacer's deadline.
                        match InlineSender::wait_paced_with(
                            s,
                            h,
                            timer,
                            &self.stop_signal,
                            pacer_due,
                        ) {
                            Ok(true) => {
                                stopped = true;
                                anyhow::bail!("video stream stopped");
                            }
                            Ok(false) => {}
                            Err(error) => {
                                fatal = Some(error);
                                anyhow::bail!("inline sliced pacer wait failed");
                            }
                        }
                    }
                    let count = butterpollo_win_io::net::Batch::slab_count(slab.len() - offset, stride, budget);
                    let chunk = slab.range_bytes(offset, count);
                    let send_started = Instant::now();
                    let batch_before = self.batch.drops();
                    let result = crate::video_send::recovery::send_slab_masked(
                        &mut self.batch,
                        socket,
                        chunk,
                        stride,
                        peer,
                        self.send_outage.filter(|outage| outage.active(self.start, Instant::now())),
                        self.send_drop.as_mut(),
                    );
                    let (bytes, sent_count, sent_mask) = match result {
                        Ok(triple) => triple,
                        Err(error) => {
                            fatal = Some(error);
                            anyhow::bail!("inline sliced send failed");
                        }
                    };
                    if let Some(path) = s.second_path() {
                        let picture = Picture {
                            number: wire_frame,
                            period: stream_period,
                            data: block.data.saturating_sub(offset),
                            planned: 0,
                        };
                        path.video(picture, chunk, stride);
                    }
                    let now = Instant::now();
                    super::record_inline_sent(
                        s,
                        &mut self.network_pacer,
                        &mut self.recv_burst,
                        (chunk, stride),
                        (bytes, sent_count, sent_mask),
                        peer,
                        (bps, None),
                        send_started,
                        now,
                    );
                    sent.first_sent.get_or_insert(now);
                    offset += count;
                    sent.packets += count;
                    sent.bytes += bytes;
                    s.stats
                        .packets
                        .fetch_add(sent_count as u64, Ordering::Relaxed);
                    s.stats.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                    // As for a whole frame: once the socket refused more
                    // than FEC repairs, stop spending the link on it.
                    let batch_drops = self.batch.drops_since(batch_before);
                    let non_route_unrecoverable = sent.lost.sent_with_route(
                        count,
                        batch_drops.dropped as usize,
                        batch_drops.route_unavailable as usize,
                    );
                    if non_route_unrecoverable || batch_drops.route_unavailable > 0 {
                        crate::video_send::recovery::on_block_unrecoverable(
                            s,
                            &mut self.send_loss,
                            Instant::now(),
                            stream_period,
                            sent.lost.reached_socket(),
                            non_route_unrecoverable,
                            batch_drops,
                        );
                        sent.abandoned = true;
                        abandoned_in_block = slab.len() - offset;
                        anyhow::bail!("streamed video block unrecoverable");
                    }
                }
                Ok(())
            },
        );
        self.packets.trim_for_pool();
        if stopped {
            return Ok(true);
        }
        if let Some(error) = fatal {
            return Err(error);
        }
        if !st.sent.abandoned
            && let Err(error) = pushed
        {
            st.failed = true;
            if let Some(overflow) = slices::note_failure(&self.delivery, &s.stats, &error) {
                slices::report_overflow(s, st.wire_frame, overflow);
            } else {
                tracing::warn!(error = %format!("{error:#}"), "encoded video frame dropped; requesting a recovery frame");
                s.launch.warnings.event("network_frame", "Encoded video frame dropped; requesting a recovery frame. Lower bitrate or resolution to stay within Moonlight's packet limit.", butterpollo_session::session::EVENT_PERIOD);
            }
            s.request_host_keyframe();
            self.next_wire_frame.set(u64::from(self.packetizer.frame));
        }
        if abandoned_in_block > 0 {
            self.abandoned_in_block = abandoned_in_block;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use butterpollo_session::session::Role;
    use std::net::UdpSocket;

    fn test_inline_sender(session: &Arc<Session>, send_drop: Option<&str>) -> InlineSender {
        let packetizer = VideoPacketizer {
            sequence: 100,
            iv_counter: 0,
            frame: 1,
            packet_size: 1024,
            fec_percent: 20,
            min_fec: 2,
            key: None,
        };
        let workers = Workers::new(session);
        let mut sender = InlineSender::new(
            session,
            &Config::default(),
            &None,
            &workers,
            false,
            packetizer,
            std::cell::Cell::new(1),
            Instant::now(),
            None,
            false,
        );
        sender.send_drop =
            send_drop.and_then(butterpollo_media_policy::stream_policy::SendDrop::parse);
        sender
    }

    fn seed_streaming(sender: &mut InlineSender, blocks: usize, cap: usize) {
        let now = Instant::now();
        let streamed = sender
            .packetizer
            .streamed_in(Vec::new(), 9000, 500, blocks, blocks, cap)
            .unwrap();
        sender.streaming = Some(slices::Streaming {
            frame: streamed,
            wire_frame: sender.packetizer.frame,
            timestamp: 9000,
            claim: None,
            claimed: now,
            age: 0,
            started: now,
            packetize_started: now,
            first_polled: now,
            last_polled: now,
            payload_bytes: 0,
            processing: 0,
            bps: 100_000_000,
            sent: slices::Sent::new(sender.batch.drops()),
            failed: false,
        });
    }

    #[test]
    fn abandoned_sliced_frame_aborts_remaining_blocks_immediately() {
        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        let socket = butterpollo_win_io::net::ReplySocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let timer = butterpollo_win_graphics::timing::Timer::new().unwrap();
        let mut sender = test_inline_sender(&session, Some("100:5"));
        // 300 shards at 1008 bytes exceeds 1 block (max 212 data shards at 20% FEC)
        // and splits across 2 blocks inside a single Last unit.
        seed_streaming(&mut sender, 2, 400 * 1008);

        let stopped = sender
            .push_sliced_unit(
                &session,
                &f.host,
                &socket,
                &timer,
                Duration::from_millis(16),
                receiver.local_addr().unwrap(),
                vec![0x5Au8; 300 * 1008],
                true,
            )
            .unwrap();
        assert!(!stopped);
        let st = sender.streaming.as_ref().unwrap();
        assert!(st.sent.abandoned);
        assert!(!st.failed);
        assert!(sender.abandoned_in_block > 0);
        let abandoned = sliced_abandoned_count(
            &sender.packetizer,
            300 * 1008,
            butterpollo_media_policy::pyrowave::frame_header_bytes(session.config.capture_timing),
            st.sent.packets,
            sender.abandoned_in_block,
            st.sent.abandoned,
        );
        assert!(abandoned >= sender.abandoned_in_block);
        assert_eq!(
            st.frame.blocks_built(),
            1,
            "block 1 must never be FEC-encoded after block 0 is abandoned"
        );
        assert_eq!(
            session.stats.send_loss_recoveries.load(Ordering::Relaxed),
            1
        );
        assert!(
            session
                .launch
                .warnings
                .snapshot()
                .iter()
                .all(|w| w.code != "network_frame"),
            "abandoned block loss must not emit packet-limit failure warning"
        );
    }

    #[test]
    fn push_sliced_unit_trims_oversized_packet_buffer_and_tracks_roaming_routes() {
        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        let socket = butterpollo_win_io::net::ReplySocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let timer = butterpollo_win_graphics::timing::Timer::new().unwrap();
        let mut sender = test_inline_sender(&session, None);
        let limit = butterpollo_media_policy::packet::RECYCLED_SLAB_MAX_BYTES;
        sender.packets.prepare(limit / 1024 + 64, 1024);
        assert!(sender.packets.capacity_bytes() > limit);
        seed_streaming(&mut sender, 2, 100 * 1008);
        assert!(
            !sender
                .push_sliced_unit(
                    &session,
                    &f.host,
                    &socket,
                    &timer,
                    Duration::from_millis(16),
                    receiver.local_addr().unwrap(),
                    vec![0x11u8; 4096],
                    true,
                )
                .unwrap()
        );
        assert!(sender.packets.capacity_bytes() <= limit);

        // Roaming updates `routed` and resets cached `link` before re-resolving for the new peer.
        let p1 = receiver.local_addr().unwrap();
        let p2: SocketAddr = "127.0.0.1:48000".parse().unwrap();
        assert!(crate::video_send::recovery::new_route(
            &mut sender.routed,
            p1
        ));
        assert!(!crate::video_send::recovery::new_route(
            &mut sender.routed,
            p1
        ));
        assert!(crate::video_send::recovery::new_route(
            &mut sender.routed,
            p2
        ));
        assert_eq!(sender.routed, Some(p2));
    }

    #[test]
    fn stopped_and_fatal_sliced_frame_abort_remaining_blocks_immediately() {
        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        let socket = butterpollo_win_io::net::ReplySocket::bind("127.0.0.1:0").unwrap();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let timer = butterpollo_win_graphics::timing::Timer::new().unwrap();

        // 1a. Already-stopped session returns `Ok(true)` before encoding block 0.
        let session_stop = f.session(f.client(u32::MAX), Role::Stream);
        session_stop.stop();
        let mut stopped_sender = test_inline_sender(&session_stop, None);
        seed_streaming(&mut stopped_sender, 2, 400 * 1008);
        assert!(
            stopped_sender
                .push_sliced_unit(
                    &session_stop,
                    &f.host,
                    &socket,
                    &timer,
                    Duration::from_millis(16),
                    receiver.local_addr().unwrap(),
                    vec![0x33u8; 300 * 1008],
                    true,
                )
                .unwrap()
        );
        assert_eq!(
            stopped_sender
                .streaming
                .as_ref()
                .unwrap()
                .frame
                .blocks_built(),
            0
        );

        // 1b. Stop signaled mid-block during `wait_paced_with` aborts block 1 immediately.
        let session_mid = f.session(f.client(u32::MAX), Role::Stream);
        let mut mid_sender = test_inline_sender(&session_mid, None);
        seed_streaming(&mut mid_sender, 2, 400 * 1008);
        mid_sender
            .network_pacer
            .sent(Instant::now(), 1_000_000, 100, false, 1_000);
        let stop_sess = session_mid.clone();
        let stopped_mid = std::thread::scope(|scope| {
            let stopper = scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                stop_sess.stop();
            });
            let res = mid_sender.push_sliced_unit(
                &session_mid,
                &f.host,
                &socket,
                &timer,
                Duration::from_millis(16),
                receiver.local_addr().unwrap(),
                vec![0x33u8; 300 * 1008],
                true,
            );
            stopper.join().unwrap();
            res
        })
        .unwrap();
        assert!(stopped_mid);
        assert_eq!(
            mid_sender.streaming.as_ref().unwrap().frame.blocks_built(),
            1,
            "block 1 must never be FEC-encoded after block 0 stops in wait_paced_with"
        );

        // 2. Fatal socket send error (`WSAEAFNOSUPPORT` on IPv4 socket -> IPv6 peer)
        // on block 0 returns Err and aborts block 1 immediately.
        let mut fatal_sender = test_inline_sender(&session, None);
        seed_streaming(&mut fatal_sender, 2, 400 * 1008);
        let invalid_peer: SocketAddr = "[::1]:12345".parse().unwrap();
        let res = fatal_sender.push_sliced_unit(
            &session,
            &f.host,
            &socket,
            &timer,
            Duration::from_millis(16),
            invalid_peer,
            vec![0x44u8; 300 * 1008],
            true,
        );
        assert!(res.is_err());
        assert_eq!(
            fatal_sender
                .streaming
                .as_ref()
                .unwrap()
                .frame
                .blocks_built(),
            1,
            "block 1 must never be FEC-encoded after block 0 socket error"
        );
    }
}
