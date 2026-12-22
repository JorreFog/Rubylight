//! QoS, transport feedback, clock sync, HDR metadata, host timings, pipeline rates, and
//! congestion/link-rate control loop ticks.

use super::super::*;
use super::haptics::FEEDBACK_CHANNEL;
use super::peer::ControlPeer;
use super::socket::ControlSocket;

/// Whether `0x5538` link notices were offered to this stream in DESCRIBE:
/// `crate::rtsp_server::offers_link_notice` there is `link_rate_adaptation()
/// || congestion_control()` on the host configuration. A session holds no
/// `Config`, so read the controllers started from that same configuration
/// instead: the link-rate controller runs unless it is `Off`, and congestion
/// control counts only when it runs for real, not as the shadow A/B run.
fn link_notices_offered(s: &Session) -> bool {
    let link_on =
        s.link_rate.lock().unwrap().rate.state() != butterpollo_media_policy::link_rate::State::Off;
    link_on || {
        let congestion = s.congestion.lock().unwrap();
        congestion.active() && !congestion.shadow()
    }
}

/// Whether a `0x5538` subscription arriving now must be refused: the stream
/// has sent a frame, so its bitrate controllers were configured at stream
/// start, and this stream's were never offered in DESCRIBE
/// ([`link_notices_offered`]). Before the first frame the controllers may
/// not be configured yet (a client subscribes as its stream starts, while
/// this host is still setting the stream up), so the subscription is taken
/// and [`tick_and_send_qos`] suppresses any limited notice while no
/// controller runs.
fn subscription_refused(s: &Session) -> bool {
    s.stats.frames.load(Ordering::Relaxed) > 0 && !link_notices_offered(s)
}

/// Dispatches QoS, recovery, timing, and feedback control packets. Returns `true` if `kind`
/// was handled.
pub(super) fn handle_qos_packet(
    peer: &rusty_enet::Peer<ControlSocket>,
    p: &ControlPeer,
    s: &Arc<Session>,
    kind: u16,
    payload: &[u8],
    clock_syncs: &mut Vec<(PeerID, u16, Instant, Vec<u8>)>,
) -> bool {
    match kind {
        0x0200 => s.record_control_ping(Instant::now(), payload),
        // SS_RFI_REQUEST: first frame, a reserved word, last
        // frame, reserved words; older clients sent two
        // 64-bit indices, whose low words sit at the same
        // offsets. Requiring 8 bytes turned every request
        // into a keyframe.
        0x0301 if payload.len() >= 12 => {
            s.request_invalidation(
                u64::from(u32::from_le_bytes(payload[..4].try_into().unwrap())),
                u64::from(u32::from_le_bytes(payload[8..12].try_into().unwrap())),
            );
        }
        0x0301 => s.request_invalidation(0, 0),
        0x0302 => s.request_client_keyframe(),
        // SS_LTR_FRAME_ACK: the client decoded a long-term reference frame.
        butterpollo_media_policy::ltr::LTR_FRAME_ACK_MESSAGE_TYPE => {
            s.acknowledge_reference(payload)
        }
        // This dispatch receives only client-to-host packets;
        // 0x5502 in the other direction is controller feedback.
        0x5502 => s.record_fec_status(payload),
        // Per-packet arrival feedback, unreliable and dropped when invalid.
        butterpollo_media_policy::congestion::TRANSPORT_FEEDBACK_MESSAGE_TYPE => {
            if !s.record_transport_feedback(payload) {
                tracing::trace!(bytes = payload.len(), "transport feedback ignored");
            }
        }
        butterpollo_media_policy::statistical_fec::FEC_REPORT_MESSAGE_TYPE => {
            match s.record_fec_report(payload) {
                Ok((report, used)) => tracing::debug!(
                    seq = report.seq,
                    data = report.data_shards,
                    parity = report.parity_shards,
                    missing = report.missing_shards,
                    unrecovered = report.unrecovered_blocks,
                    interval_ms = report.interval_ms,
                    used,
                    "fec report"
                ),
                Err(error) => {
                    tracing::debug!(%error, "fec report refused")
                }
            }
        }
        butterpollo_media_policy::phase_sync::REPORT_MESSAGE_TYPE => {
            let mut sync = s.phase_sync.lock().unwrap();
            if !sync.enabled() {
                tracing::trace!("phase lock report ignored while disabled");
            } else if butterpollo_media_policy::phase_sync::PhaseSync::is_release(payload) {
                sync.release();
                tracing::debug!("phase lock released by client");
            } else {
                match sync.on_payload(Instant::now(), payload) {
                    Some(report) => {
                        #[cfg(target_os = "linux")]
                        s.client_refresh.report(&report);
                        // Otherwise the lock itself places the pictures, and the game's
                        // limit has no say in when they arrive.
                        #[cfg(target_os = "linux")]
                        if sync.standing_aside() {
                            s.limit_phase
                                .lock()
                                .unwrap()
                                .report(&report, Instant::now());
                        }
                        tracing::debug!(
                            lead_ns = report.lead_ns,
                            spread_ns = report.spread_ns,
                            period_ns = report.period_ns,
                            frames = report.frames,
                            "phase lock report"
                        );
                    }
                    None => tracing::debug!(len = payload.len(), "invalid phase lock report"),
                }
            }
        }
        // Deferred until the socket is unheld so `host_send_us` matches actual send time.
        butterpollo_media_policy::clock_sync::CLOCK_SYNC_MESSAGE_TYPE => {
            clock_syncs.push((peer.id(), kind, p.seen, payload.to_vec()));
        }
        // Vibepollo / Nonary Moonlight capture-clock request (`0x5510`, exact 8 bytes LE,
        // only when `x-ml-video.captureTiming:1` was negotiated in ANNOUNCE).
        butterpollo_media_policy::clock_sync::CAPTURE_CLOCK_REQUEST_MESSAGE_TYPE
            if s.config.capture_timing
                && payload.len()
                    == butterpollo_media_policy::clock_sync::CAPTURE_CLOCK_REQUEST_BYTES =>
        {
            clock_syncs.push((peer.id(), kind, p.seen, payload.to_vec()));
        }
        butterpollo_media_policy::host_timing::HOST_TIMING_MESSAGE_TYPE => {
            match s.host_timings.on_request(payload) {
                Some(enabled) => tracing::info!(
                    client = %s.launch.client.name,
                    enabled,
                    "host timing reports"
                ),
                None => tracing::debug!(len = payload.len(), "invalid host timing request"),
            }
        }
        butterpollo_media_policy::link_notice::LINK_NOTICE_MESSAGE_TYPE => {
            if subscription_refused(s) {
                tracing::debug!(
                    client = %s.launch.client.name,
                    "link notice request ignored: 0x5538 was not offered in DESCRIBE"
                );
            } else {
                match s.link_notices.on_request(payload) {
                    Some(enabled) => tracing::info!(
                        client = %s.launch.client.name,
                        enabled,
                        "link notices"
                    ),
                    None => {
                        tracing::debug!(len = payload.len(), "invalid link notice request")
                    }
                }
            }
        }
        butterpollo_media_policy::pipeline_rates::PIPELINE_RATES_MESSAGE_TYPE => {
            let counts = s.pipeline_counts();
            match s.pipeline_rates.on_request(Instant::now(), payload, counts) {
                Some(enabled) => tracing::info!(
                    client = %s.launch.client.name,
                    enabled,
                    "pipeline rate reports"
                ),
                None => tracing::debug!(len = payload.len(), "invalid pipeline rates request"),
            }
        }
        _ => return false,
    }
    true
}

/// Sends deferred clock-sync replies after the control socket is unheld so `host_send_us`
/// matches the actual send time.
pub(super) fn send_clock_syncs(
    host: &mut Host<ControlSocket>,
    peers: &mut HashMap<PeerID, ControlPeer>,
    clock_syncs: &mut Vec<(PeerID, u16, Instant, Vec<u8>)>,
) {
    for (peer_id, kind, received_at, payload) in clock_syncs.drain(..) {
        let Some(p) = peers.get_mut(&peer_id) else {
            continue;
        };
        let Some(s) = p.session.clone().filter(|s| !s.stopping()) else {
            continue;
        };
        let epoch = *s.media_epoch.read().unwrap();
        if kind == butterpollo_media_policy::clock_sync::CAPTURE_CLOCK_REQUEST_MESSAGE_TYPE {
            if let Some(reply) = butterpollo_media_policy::clock_sync::capture_clock_reply(
                epoch,
                received_at,
                &payload,
            ) && let Ok(message) = p.encrypt(
                &s,
                butterpollo_media_policy::clock_sync::CAPTURE_CLOCK_REPLY_MESSAGE_TYPE,
                &reply,
            ) {
                let _ = host.peer_mut(peer_id).send(
                    0,
                    &Packet::new(message, PacketKind::AlwaysUnreliable { sequenced: false }),
                );
            }
        } else if let Some(reply) =
            butterpollo_media_policy::clock_sync::reply(epoch, received_at, &payload)
            && let Ok(message) = p.encrypt(&s, kind, &reply)
        {
            let _ = host.peer_mut(peer_id).send(
                FEEDBACK_CHANNEL,
                &Packet::new(message, PacketKind::AlwaysUnreliable { sequenced: false }),
            );
        }
    }
}

/// Sends queued HDR metadata, timing/rate reports, and ticks adaptive FEC, pacing, link
/// rate, congestion control, and link notices for `peer_id`.
pub(super) fn tick_and_send_qos(
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    poll_feedback: bool,
) {
    // Sent once the encoder has the display's metadata, as
    // Sunshine does, and again only if it changes. Moonlight
    // for Xbox sets the TV's HDMI mode on every message, so an
    // earlier one with placeholder values switched it twice
    // (issue #11). The revision is read first, so a write that
    // lands after this pass leaves the number moved and the
    // next pass re-reads.
    let revision = s.hdr_revision.load(Ordering::Acquire);
    if revision != p.hdr_seen {
        let hdr_active = s.hdr_active();
        // Disabled (`0x010e(0)`) carries all-zero payload bytes, matching Sunshine, so an
        // SDR stream sends `0x010e(0)` once on startup and subsequent DXGI display
        // luminance/EDID updates while in SDR never re-send redundant `0x010e(0)` packets
        // (which trigger HDMI mode re-checks on TV/Xbox clients).
        let metadata = s
            .hdr_metadata
            .read()
            .unwrap()
            .map(|m| if hdr_active { m.wire(true) } else { [0; 27] });
        match metadata {
            // Nothing to send, or the client has it: this revision is done.
            None => p.hdr_seen = revision,
            Some(metadata) if p.hdr_metadata == Some(metadata) => {
                p.hdr_seen = revision;
            }
            // Seen only once it was sent: a failed one is retried next pass.
            Some(metadata) => {
                if let Ok(message) = p.encrypt(s, 0x010e, &metadata)
                    && host
                        .peer_mut(peer_id)
                        .send(0, &Packet::new(message, PacketKind::Reliable))
                        .is_ok()
                {
                    p.hdr_metadata = Some(metadata);
                    p.hdr_seen = revision;
                }
            }
        }
    }
    // Present-to-sent reports for a client that asked (0x5536).
    // Unreliable: a lost one costs the client those samples only.
    if s.host_timings.queued() {
        while let Some(report) = s.host_timings.take_report() {
            if let Ok(message) = p.encrypt(
                s,
                butterpollo_media_policy::host_timing::HOST_TIMING_MESSAGE_TYPE,
                &report,
            ) {
                let _ = host.peer_mut(peer_id).send(
                    0,
                    &Packet::new(message, PacketKind::AlwaysUnreliable { sequenced: false }),
                );
            }
        }
    }
    // Pipeline frame rates for a client that asked (0x553D); unreliable
    // like the timing reports, as the next one replaces a lost one.
    if s.pipeline_rates.queued() {
        let rates = s
            .pipeline_rates
            .take(Instant::now(), || s.pipeline_counts());
        if let Some(report) = rates
            && let Ok(message) = p.encrypt(
                s,
                butterpollo_media_policy::pipeline_rates::PIPELINE_RATES_MESSAGE_TYPE,
                &report,
            )
        {
            let _ = host.peer_mut(peer_id).send(
                0,
                &Packet::new(message, PacketKind::AlwaysUnreliable { sequenced: false }),
            );
        }
    }
    if poll_feedback && let Some((old, new)) = s.tick_fec(Instant::now()) {
        tracing::info!(
            client = %s.launch.client.name,
            old_percent = old,
            new_percent = new,
            "adaptive fec"
        );
    }
    if poll_feedback
        && let Some(step) =
            s.tick_automatic_pacing_step(Instant::now(), host.peer(peer_id).round_trip_time())
    {
        if step.reason_changed {
            tracing::info!(
                client = %s.launch.client.name,
                old_bps = step.old_bps,
                new_bps = step.new_bps,
                reason = step.reason.as_str(),
                "automatic video burst pacing; encoder bitrate unchanged"
            );
        } else {
            tracing::debug!(
                client = %s.launch.client.name,
                old_bps = step.old_bps,
                new_bps = step.new_bps,
                reason = step.reason.as_str(),
                "automatic video burst pacing; encoder bitrate unchanged"
            );
        }
    }
    if poll_feedback {
        s.tick_link_rate(Instant::now(), host.peer(peer_id).round_trip_time());
        let (change, applied) =
            s.tick_congestion(Instant::now(), host.peer(peer_id).round_trip_time());
        if let Some(change) = change {
            log_congestion_change(s, &change, applied);
        }
    }
    // The bitrate notice for a client that asked (0x5538): reliable, so
    // the overlay is not left stale, and at most one a second. A limited
    // notice goes only while a bitrate controller runs for this stream,
    // what DESCRIBE offered (see [`subscription_refused`]); a return to
    // full always goes, so adaptation turned off mid-stream does not
    // strand the client on "limited".
    if s.link_notices.queued() {
        let notice = s.link_notices.take(Instant::now());
        if let Some(notice) = notice
            && !(!link_notices_offered(s)
                && butterpollo_media_policy::link_notice::LinkNotice::decode(&notice)
                    .is_some_and(|notice| notice.limited()))
        {
            match p.encrypt(
                s,
                butterpollo_media_policy::link_notice::LINK_NOTICE_MESSAGE_TYPE,
                &notice,
            ) {
                Ok(message) => {
                    if let Err(e) = host
                        .peer_mut(peer_id)
                        .send(0, &Packet::new(message, PacketKind::Reliable))
                    {
                        tracing::warn!(error = %e, "link notice not sent");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "link notice not encrypted");
                }
            }
        }
    }
}

/// A congestion control decision, for the log: a cut is a warning, a release information.
fn log_congestion_change(
    s: &Session,
    change: &butterpollo_media_policy::congestion::Change,
    applied: Option<(u32, u32)>,
) {
    use butterpollo_media_policy::congestion::ChangeKind;
    let (old_kbps, new_kbps) = applied.unwrap_or((0, 0));
    let shadow = s.congestion.lock().unwrap().shadow();
    macro_rules! line {
        ($level:ident) => {
            tracing::$level!(
                client = %s.launch.client.name,
                kind = change.kind.name(),
                from_kbps = change.from_bps / 1000,
                to_kbps = change.to_bps / 1000,
                acked_kbps = change.acked_bps / 1000,
                loss_permille = (change.loss * 1000.0).round() as u32,
                old_kbps,
                new_kbps,
                shadow,
                "congestion control"
            )
        };
    }
    match change.kind {
        ChangeKind::Overuse | ChangeKind::Loss => line!(warn),
        ChangeKind::Restored | ChangeKind::Stale => line!(info),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::rtsp::Negotiated;
    use butterpollo_session::session::Role;

    /// A `0x5538` subscription follows what DESCRIBE offered: only while a
    /// host bitrate controller runs for the stream (link-rate adaptation or
    /// congestion control for real, not the shadow A/B run).
    #[test]
    fn link_notices_follow_the_offered_controllers() {
        let f = crate::state::test_support::Fixture::new();
        let s = Session::new(f.launch(f.client(0), Role::Stream), Negotiated::default());
        assert!(!link_notices_offered(&s), "no controller configured yet");

        s.configure_congestion(false, 0, false);
        assert!(!link_notices_offered(&s));

        s.configure_congestion(true, 0, false);
        assert!(link_notices_offered(&s), "congestion control runs");

        s.configure_congestion(true, 0, true);
        assert!(
            !link_notices_offered(&s),
            "the shadow measure-only run is not offered in DESCRIBE"
        );

        // Before the first frame the controllers may not be configured yet,
        // so an early subscription is taken (sending is gated instead);
        // once the stream is sending, nothing offered means refused.
        assert!(!subscription_refused(&s));
        s.stats
            .frames
            .store(1, std::sync::atomic::Ordering::Relaxed);
        assert!(subscription_refused(&s));
        s.configure_congestion(true, 0, false);
        assert!(!subscription_refused(&s), "congestion control runs");
    }
}
