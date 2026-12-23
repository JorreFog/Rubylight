//! Tests for link-rate control, link notices, warnings, and congestion control.
use super::super::link::{LinkReport, link_notice, mbps, note_link_change};
use super::*;

#[test]
fn a_burst_of_lost_frames_lowers_the_bitrate_and_says_so() {
    let (s, end) = link_session(60, true);
    assert_eq!(s.info()["link_rate"]["state"], "full");
    lose_frames(&s, 50..=54);
    let (from, to) = s
        .tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
        .expect("the controller lowers the bitrate");
    assert_eq!(from, 20_000);
    assert!((20_000 * 40 / 100..20_000 * 85 / 100).contains(&to), "{to}");
    assert_eq!(s.bitrate.load(Ordering::Acquire), to);
    let info = s.info();
    assert_eq!(info["link_rate"]["state"], "limited");
    let warning = info["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == LINK_WARNING)
        .expect("the console gets a warning")
        .clone();
    assert!(
        warning["message"].as_str().unwrap().contains("Mbps"),
        "{warning}"
    );
    // Later ticks do not change the warning or the bitrate while it holds.
    assert_eq!(
        s.tick_link_rate(end + Duration::from_millis(300), Duration::from_millis(10)),
        None
    );
}
/// 2026-10-29 sweep (r-def): eleven invalidation requests for one lost
/// frame cut the bitrate for 26 s; three separate losses still do.
#[test]
fn a_clients_repeated_invalidations_for_one_loss_count_once() {
    let (s, end) = link_session(60, true);
    for last in 45..=55 {
        s.request_invalidation(45, last);
    }
    assert_eq!(
        s.tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10)),
        None
    );
    assert_eq!(s.info()["link_rate"]["state"], "full");
    let (s, end) = link_session(60, true);
    for first in [20, 35, 50] {
        s.request_invalidation(first, first + 3);
        s.request_invalidation(first, first + 4);
    }
    let (_, to) = s
        .tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
        .expect("three losses lower the bitrate");
    assert!(to < 20_000, "{to}");
}
/// 2026-10-29: a PyroWave stream to a phone on Wi-Fi lost about a quarter
/// of its packets for the whole stream and nothing lowered its bitrate.
/// Review 2026-10-29: only a lost coarse block (block 0) loses the picture;
/// detail blocks carry no parity while it moves, and one lost packet there
/// only blurs part of it.
#[test]
fn lost_pyrowave_frames_lower_the_bitrate_too() {
    let s = Session::new(
        launch("link-rate-pyrowave", Role::Stream),
        Negotiated {
            codec: 3,
            pyrowave_records: true,
            bitrate_kbps: 397_464,
            configured_bitrate_kbps: 400_000,
            ..Default::default()
        },
    );
    s.configure_link_rate(true, 0);
    assert_eq!(s.info()["link_rate"]["state"], "full");
    let end = Instant::now();
    for frame in 1..=60u32 {
        let at = end - Duration::from_millis(17 * u64::from(60 - frame));
        s.record_link_sent_at(frame, 600, 840_000, at);
    }
    s.stats.video_frame.store(70, Ordering::Release);
    let block = |frame, block| {
        let mut report = fec_report(frame, 7, 1);
        report[19] = block;
        report[20] = 3;
        report
    };
    for frame in 40..=49 {
        s.record_fec_status(&block(frame, 1));
        s.record_fec_status(&block(frame, 2));
    }
    assert_eq!(
        s.tick_link_rate(end + Duration::from_millis(100), Duration::from_millis(10)),
        None,
        "lost detail blocks are not lost pictures"
    );
    for frame in 50..=54 {
        s.record_fec_status(&block(frame, 0));
    }
    let (from, to) = s
        .tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
        .expect("the controller lowers the PyroWave bitrate");
    assert_eq!(from, 397_464);
    assert!(
        (397_464 * 40 / 100..397_464 * 85 / 100).contains(&to),
        "{to}"
    );
    assert_eq!(s.bitrate.load(Ordering::Acquire), to);
    assert_eq!(s.info()["link_rate"]["state"], "limited");
}
/// Review 2026-10-29: 1080p120 at 200 Mbps is under PyroWave's 373 Mbps
/// floor. Its warning must not call the user's bitrate the lowest at which
/// PyroWave keeps a usable picture: this link loses PyroWave at that rate,
/// and HEVC or AV1 will hold up better. Its WARN line comes once.
#[test]
fn a_pyrowave_stream_with_no_room_under_it_is_told_to_use_hevc_or_av1() {
    let s = Session::new(
        launch("link-rate-pyrowave-no-room", Role::Stream),
        Negotiated {
            codec: 3,
            pyrowave_records: true,
            width: 1920,
            height: 1080,
            fps: 120,
            bitrate_kbps: 200_000,
            configured_bitrate_kbps: 200_000,
            ..Default::default()
        },
    );
    s.configure_link_rate(true, 0);
    let end = Instant::now();
    for frame in 1..=60u32 {
        let at = end - Duration::from_millis(8 * u64::from(60 - frame));
        s.record_link_sent_at(frame, 300, 420_000, at);
    }
    s.stats.video_frame.store(70, Ordering::Release);
    lose_frames(&s, 50..=54);
    let (_, cut) = s
        .tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
        .expect("loss cuts a stream with no room under it");
    assert!((100_000..200_000).contains(&cut), "{cut}");
    assert_eq!(s.info()["link_rate"]["state"], "limited");
    // More loss: it stops at half its bitrate, and since PyroWave has no
    // usable picture that low the warning names HEVC and AV1.
    // The reports are stamped with the real clock, so every round stays
    // within the 2 s evidence window of it.
    for round in 0..2u32 {
        let first = 64 + round * 30;
        // Past the last change's fence (500 ms).
        let from = end + Duration::from_millis(650 * u64::from(round) + 800);
        // Frames the size of the bitrate now in effect, 8 ms apart: an
        // encoder that follows the cuts.
        let bytes = s.bitrate.load(Ordering::Acquire);
        for frame in first..=first + 16 {
            let at = from + Duration::from_millis(8 * u64::from(frame - first));
            s.record_link_sent_at(frame, bytes as usize / 1_400, u64::from(bytes), at);
        }
        s.stats
            .video_frame
            .store(u64::from(first + 26), Ordering::Release);
        lose_frames(&s, first + 6..=first + 10);
        s.tick_link_rate(from + Duration::from_millis(150), Duration::from_millis(10));
    }
    assert_eq!(s.info()["link_rate"]["state"], "floor");
    let message = link_warning(&s).expect("the link warning");
    assert!(
        message.contains("loses PyroWave video at 100 Mbps"),
        "{message}"
    );
    assert!(message.contains("HEVC or AV1"), "{message}");
    assert!(!message.contains("lowest bitrate"), "{message}");
    // The floor again after a quiet spell is INFO, not a second WARN.
    let floor = butterpollo_media_policy::link_rate::Change {
        kind: butterpollo_media_policy::link_rate::ChangeKind::Floor,
        reason: "unrecoverable_frames",
        from_kbps: 200_000,
        to_kbps: 200_000,
        delivered_kbps: 0,
        evidence: butterpollo_media_policy::link_rate::Evidence::default(),
    };
    let mut link = s.link_rate.lock().unwrap();
    assert!(!note_link_change(&mut link, end, floor).warned);
    // A PyroWave stream with room under it warns at every floor, as before.
    let mut room = butterpollo_media_policy::link_control::LinkControl::new(
        butterpollo_media_policy::link_rate::LinkRate::new(
            true,
            &Negotiated {
                codec: 3,
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 400_000,
                ..Default::default()
            },
            0,
            20,
        ),
        0,
    );
    for _ in 0..2 {
        let report = note_link_change(&mut room, end, floor);
        assert!(report.warned && !report.no_room);
    }
}
/// The floor warning of a PyroWave stream with room under it names the
/// floor as the lowest rate at which PyroWave keeps a usable picture.
#[test]
fn a_pyrowave_floor_warning_names_its_floor_and_hevc_or_av1() {
    let s = Session::new(
        launch("link-rate-pyrowave-floor", Role::Stream),
        Negotiated {
            codec: 3,
            bitrate_kbps: 400_000,
            ..Default::default()
        },
    );
    s.announce_link_change(LinkReport {
        change: butterpollo_media_policy::link_rate::Change {
            kind: butterpollo_media_policy::link_rate::ChangeKind::Floor,
            reason: "unrecoverable_frames",
            from_kbps: 186_624,
            to_kbps: 186_624,
            delivered_kbps: 0,
            evidence: butterpollo_media_policy::link_rate::Evidence::default(),
        },
        was_limited: true,
        warned: true,
        no_room: false,
        ceiling_kbps: 400_000,
        loss_share: 0.,
        lowest_kbps: 186_624,
        log_info: false,
    });
    let message = link_warning(&s).expect("the link warning");
    assert!(
        message.contains("the lowest bitrate at which PyroWave keeps a usable picture"),
        "{message}"
    );
    assert!(message.contains("Use HEVC or AV1"), "{message}");
}
/// Review 2026-10-29: a PyroWave client's keyframe requests are no
/// evidence of loss, even from a client that sends no FEC status; only
/// lost coarse blocks are.
#[test]
fn pyrowave_keyframe_requests_lower_nothing() {
    let s = Session::new(
        launch("link-rate-pyrowave-requests", Role::Stream),
        Negotiated {
            codec: 3,
            pyrowave_records: true,
            bitrate_kbps: 400_000,
            configured_bitrate_kbps: 400_000,
            ..Default::default()
        },
    );
    s.configure_link_rate(true, 0);
    let end = Instant::now();
    for frame in 1..=60u32 {
        let at = end - Duration::from_millis(17 * u64::from(60 - frame));
        s.record_link_sent_at(frame, 600, 840_000, at);
    }
    s.stats.video_frame.store(70, Ordering::Release);
    for _ in 0..10 {
        s.request_client_keyframe();
    }
    assert_eq!(
        s.tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10)),
        None
    );
    assert_eq!(s.info()["link_rate"]["state"], "full");
}
#[test]
fn a_client_that_asked_is_told_when_the_bitrate_is_lowered_and_when_it_is_back() {
    use butterpollo_media_policy::link_notice::{LinkReason, LinkState};
    let (s, end) = link_session(60, true);
    ask_for_notices(&s);
    let at = end + Duration::from_millis(200);
    assert_eq!(notice_at(&s, at), None, "nothing to say at the full rate");
    lose_frames(&s, 50..=54);
    let (_, to) = s
        .tick_link_rate(at, Duration::from_millis(10))
        .expect("the controller lowers the bitrate");
    let notice = notice_at(&s, at).expect("the step down is announced");
    assert_eq!(notice.state, LinkState::Limited);
    assert_eq!(notice.reason, LinkReason::Network);
    assert_eq!((notice.ceiling_kbps, notice.current_kbps), (20_000, to));
    assert_eq!(notice_at(&s, at + Duration::from_millis(8)), None, "once");
    // A reconfigure puts the requested bitrate back and the client hears it.
    s.rebuild_link_rate(&s.config, true, 0);
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    let notice = notice_at(&s, at + Duration::from_secs(1)).expect("the return is announced");
    assert_eq!(notice.state, LinkState::Full);
    assert_eq!(notice.reason, LinkReason::None);
    assert_eq!((notice.ceiling_kbps, notice.current_kbps), (20_000, 20_000));
}
#[test]
fn a_client_that_did_not_ask_is_told_nothing() {
    let (s, end) = link_session(60, true);
    lose_frames(&s, 50..=54);
    let at = end + Duration::from_millis(200);
    s.tick_link_rate(at, Duration::from_millis(10))
        .expect("the controller lowers the bitrate");
    assert_eq!(notice_at(&s, at), None);
    assert_eq!(notice_at(&s, at + Duration::from_secs(5)), None);
}
#[test]
fn a_client_that_takes_the_bitrate_over_is_told_it_is_no_longer_lowered() {
    use butterpollo_media_policy::link_notice::LinkState;
    let (s, end) = link_session(60, true);
    ask_for_notices(&s);
    lose_frames(&s, 50..=54);
    let at = end + Duration::from_millis(200);
    s.tick_link_rate(at, Duration::from_millis(10)).unwrap();
    assert_eq!(notice_at(&s, at).unwrap().state, LinkState::Limited);
    s.set_client_bitrate(12_000);
    let notice = notice_at(&s, at + Duration::from_secs(1)).expect("cleared");
    assert_eq!(notice.state, LinkState::Full);
    assert_eq!((notice.ceiling_kbps, notice.current_kbps), (12_000, 12_000));
}
#[test]
fn every_controller_change_has_its_notice() {
    use butterpollo_media_policy::link_notice::{LinkReason, LinkState};
    use butterpollo_media_policy::link_rate::{Change, ChangeKind, Evidence};
    for (kind, state, reason) in [
        (
            ChangeKind::StepDown,
            LinkState::Limited,
            LinkReason::Network,
        ),
        (ChangeKind::Probe, LinkState::Limited, LinkReason::Network),
        (
            ChangeKind::ProbeFailed,
            LinkState::Limited,
            LinkReason::Network,
        ),
        (ChangeKind::Floor, LinkState::Floor, LinkReason::Network),
        (
            ChangeKind::EncoderFloor,
            LinkState::Floor,
            LinkReason::Network,
        ),
        (ChangeKind::Full, LinkState::Full, LinkReason::None),
    ] {
        let to_kbps = if kind == ChangeKind::Full {
            20_000
        } else {
            5_000
        };
        let notice = link_notice(&LinkReport {
            change: Change {
                kind,
                reason: "test",
                from_kbps: 10_000,
                to_kbps,
                delivered_kbps: 0,
                evidence: Evidence::default(),
            },
            was_limited: true,
            warned: false,
            no_room: false,
            ceiling_kbps: 20_000,
            loss_share: 0.,
            lowest_kbps: 5_000,
            log_info: false,
        });
        assert_eq!(
            (
                notice.state,
                notice.reason,
                notice.ceiling_kbps,
                notice.current_kbps
            ),
            (state, reason, 20_000, to_kbps),
            "{kind:?}"
        );
    }
}
#[test]
fn a_healthy_session_keeps_its_bitrate_and_has_no_warning() {
    let (s, end) = link_session(120, true);
    // Frames that FEC repaired are not loss the controller acts on.
    for frame in (10..120).step_by(7) {
        s.record_fec_status(&fec_report(frame, 9, 1));
    }
    for ms in (0..3000).step_by(8) {
        assert_eq!(
            s.tick_link_rate(end + Duration::from_millis(ms), Duration::from_millis(10)),
            None
        );
    }
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    let info = s.info();
    assert_eq!(info["link_rate"]["state"], "full");
    assert!(
        info["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["code"] != LINK_WARNING)
    );
}
#[test]
fn the_controller_is_off_when_disabled() {
    let (s, end) = link_session(60, false);
    lose_frames(&s, 50..=54);
    assert_eq!(
        s.tick_link_rate(end + Duration::from_millis(200), Duration::ZERO),
        None
    );
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    assert_eq!(s.info()["link_rate"]["state"], "off");
}
#[test]
fn a_client_that_sets_the_bitrate_clears_the_warning_and_restores_nothing() {
    let (s, end) = link_session(60, true);
    lose_frames(&s, 50..=54);
    s.tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
        .unwrap();
    assert!(
        s.launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == LINK_WARNING)
    );
    s.set_client_bitrate(12_000);
    assert_eq!(s.bitrate.load(Ordering::Acquire), 12_000);
    assert!(
        s.launch
            .warnings
            .snapshot()
            .iter()
            .all(|w| w.code != LINK_WARNING)
    );
    assert_eq!(s.info()["link_rate"]["reason"], "client_controlled");
    lose_frames(&s, 55..=59);
    assert_eq!(
        s.tick_link_rate(end + Duration::from_secs(1), Duration::from_millis(10)),
        None
    );
    assert_eq!(s.bitrate.load(Ordering::Acquire), 12_000);
    // A reconfigure keeps the client in charge and does not bring back the
    // bitrate the host had lowered.
    s.rebuild_link_rate(&s.config, true, 0);
    assert_eq!(s.bitrate.load(Ordering::Acquire), 12_000);
    assert_eq!(s.info()["link_rate"]["reason"], "client_controlled");
}
#[test]
fn a_keyframe_the_host_abandoned_is_not_counted_again_as_network_loss() {
    // Two 300-packet keyframes in two loss windows: every packet of both
    // is missing at the client, 7 % of what was sent in each window.
    for abandoned in [true, false] {
        let s = Session::new(
            launch("link-abandoned", Role::Stream),
            Negotiated {
                bitrate_kbps: 20_000,
                configured_bitrate_kbps: 20_000,
                ..Default::default()
            },
        );
        s.configure_link_rate(true, 0);
        s.configure_keyframe_loss(true);
        s.stats.video_frame.store(500, Ordering::Release);
        let base = Instant::now();
        let rtt = Duration::from_millis(10);
        assert_eq!(s.tick_link_rate(base, rtt), None);
        let mut cut = None;
        for window in 0..2u32 {
            let first = 1 + window * 41;
            for frame in first..first + 40 {
                let at = base
                    + Duration::from_millis(
                        u64::from(window) * 600 + u64::from(frame - first) * 10,
                    );
                s.record_link_sent_at(frame, 100, 112_600, at);
            }
            let keyframe = first + 40;
            s.record_link_sent_at(
                keyframe,
                300,
                337_800,
                base + Duration::from_millis(u64::from(window) * 600 + 400),
            );
            if abandoned {
                s.keyframe_loss.lock().unwrap().sending(keyframe, true);
                s.keyframe_abandoned(keyframe);
            }
            s.record_fec_status(&fec_block(keyframe, 0, 2, 125, 0));
            s.record_fec_status(&fec_block(keyframe, 1, 2, 125, 0));
            cut = s.tick_link_rate(
                base + Duration::from_millis(u64::from(window + 1) * 600),
                rtt,
            );
        }
        assert_eq!(
            cut.is_some(),
            !abandoned,
            "abandoned {abandoned}: {}",
            s.link_rate_snapshot()
        );
        if abandoned {
            assert_eq!(s.link_rate_snapshot()["state"], "full");
        }
    }
}
#[test]
fn the_warning_and_the_console_agree_on_the_bitrate_and_nothing_is_said_under_the_lock() {
    let (s, end) = link_session(60, true);
    lose_frames(&s, 50..=54);
    // The change is worked out under the lock; the warning is not set
    // until the lock is released.
    let now = end + Duration::from_millis(200);
    let mut link = s.link_rate.lock().unwrap();
    link.drain(&s.link_sent);
    link.rate
        .tick(
            now,
            Duration::from_millis(10),
            s.fec_percent(),
            s.stream_mode().period(),
            20_000,
            true,
        )
        .expect("the controller lowers the bitrate");
    let change = link.rate.take_change().unwrap();
    let report = note_link_change(&mut link, now, change);
    drop(link);
    assert_eq!(link_warning(&s), None);
    s.announce_link_change(report);
    let message = link_warning(&s).expect("the console gets a warning");
    let lowest = s.link_rate.lock().unwrap().lowest_kbps;
    // "As low as", never a bare "lowered the bitrate to X", which the
    // badge's current rate would contradict once the host probes upward.
    assert!(
        message.contains(&format!("as low as {} so far", mbps(lowest))),
        "{message}"
    );
    assert!(!message.contains("bitrate to"), "{message}");
    assert!(message.contains("20 Mbps"), "{message}");
}
#[test]
fn an_encoder_floor_says_so_without_claiming_the_lowest_bitrate_is_too_high() {
    let s = Session::new(launch("link-floor", Role::Stream), Negotiated::default());
    let change = butterpollo_media_policy::link_rate::Change {
        kind: butterpollo_media_policy::link_rate::ChangeKind::EncoderFloor,
        reason: "encoder_floor",
        from_kbps: 9_000,
        to_kbps: 14_000,
        delivered_kbps: 17_000,
        evidence: Default::default(),
    };
    let mut link = s.link_rate.lock().unwrap();
    let report = note_link_change(&mut link, Instant::now(), change);
    drop(link);
    s.announce_link_change(report);
    let message = link_warning(&s).unwrap();
    assert!(message.contains("14 Mbps"), "{message}");
    assert!(message.contains("does not go lower"), "{message}");
    assert!(!message.contains("cannot carry even"), "{message}");
}
#[test]
fn a_queue_cut_says_the_network_held_video_back_not_that_packets_were_lost() {
    let s = Session::new(launch("link-queue", Role::Stream), Negotiated::default());
    let change = butterpollo_media_policy::link_rate::Change {
        kind: butterpollo_media_policy::link_rate::ChangeKind::StepDown,
        reason: "queue",
        from_kbps: 36_000,
        to_kbps: 31_700,
        delivered_kbps: 0,
        evidence: Default::default(),
    };
    let mut link = s.link_rate.lock().unwrap();
    let report = note_link_change(&mut link, Instant::now(), change);
    drop(link);
    s.announce_link_change(report);
    let message = link_warning(&s).expect("the console gets a warning");
    assert!(
        message.contains("holding video back in a growing queue"),
        "{message}"
    );
    assert!(!message.contains("lost"), "{message}");
    assert!(message.contains("as low as"), "{message}");
}
#[test]
fn keyframe_requests_count_only_for_a_client_that_sends_no_fec_status() {
    for reports_fec in [false, true] {
        let (s, end) = link_session(60, true);
        if reports_fec {
            s.record_fec_status(&fec_report(40, 10, 2));
        }
        for _ in 0..4 {
            s.request_client_keyframe();
        }
        let cut = s.tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10));
        assert_eq!(cut.is_some(), !reports_fec, "reports_fec {reports_fec}");
    }
}
#[test]
fn arrival_feedback_turns_the_ledger_on_and_a_client_bitrate_turns_it_off() {
    let s = Session::new(
        launch("congestion", Role::Stream),
        Negotiated {
            bitrate_kbps: 20_000,
            configured_bitrate_kbps: 20_000,
            ..Default::default()
        },
    );
    let report = butterpollo_media_policy::congestion::TransportFeedback {
        base: 0,
        stride: 1,
        entries: vec![0, 10, 20],
        ..Default::default()
    }
    .encode()
    .unwrap();
    // Off: reports are ignored and the sender records nothing.
    assert!(!s.congestion_active());
    assert!(!s.record_transport_feedback(&report));
    assert!(!s.transport_sent.live());
    assert_eq!(s.info()["congestion"]["state"], "off");
    s.configure_congestion(true, 0, false);
    assert!(s.congestion_active());
    assert!(!s.transport_sent.live());
    assert!(s.record_transport_feedback(&report));
    assert!(s.transport_sent.live());
    assert!(!s.record_transport_feedback(&[0; 3]));
    s.transport_sent
        .record(&[vec![0u8; 100]], 28, Instant::now());
    assert_eq!(s.congestion_snapshot()["reports"], 1);
    // No limit before it learned anything: the bitrate stays.
    let (change, applied) = s.tick_congestion(Instant::now(), Duration::from_millis(10));
    assert!(change.is_none() && applied.is_none());
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    assert_eq!(s.adaptive_pacing_bps(50_000_000), 50_000_000);
    s.set_client_bitrate(12_000);
    assert!(!s.congestion_active());
    assert!(!s.transport_sent.live());
    assert!(!s.record_transport_feedback(&report));
    // The takeover outlives a rebuilt stream.
    s.rebuild_congestion(&s.config, true, 0, false);
    assert!(!s.congestion_active());
}

/// An armed controller (offered 0x5547 under `delay`, or in shadow mode —
/// never at the default adaptive-bitrate setting) applies nothing until the
/// client's first valid report arrives:
/// no limit, no pace, no send ledger. A client that never sends feedback —
/// stock Moonlight — streams exactly as with no controller, while the
/// first valid report arms the ledger and the gate opens.
#[test]
fn an_armed_congestion_controller_applies_nothing_until_feedback_arrives() {
    let s = Session::new(
        launch("congestion-armed", Role::Stream),
        Negotiated {
            bitrate_kbps: 20_000,
            configured_bitrate_kbps: 20_000,
            ..Default::default()
        },
    );
    let report = butterpollo_media_policy::congestion::TransportFeedback {
        base: 0,
        stride: 1,
        entries: vec![0, 10, 20],
        ..Default::default()
    }
    .encode()
    .unwrap();
    s.configure_congestion(true, 0, false);
    assert!(s.congestion_active(), "offered and armed");
    assert_eq!(s.congestion_snapshot()["feedback_seen"], false);
    // Before any report: no limit, no pace, bitrate untouched, no ledger.
    let (change, applied) = s.tick_congestion(Instant::now(), Duration::from_millis(10));
    assert!(change.is_none() && applied.is_none());
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    assert_eq!(s.adaptive_pacing_bps(50_000_000), 50_000_000);
    assert!(!s.transport_sent.live());
    // An invalid report does not open the gate either, and does not turn
    // the send ledger on.
    assert!(!s.record_transport_feedback(&[0; 3]));
    assert!(!s.transport_sent.live());
    assert_eq!(s.congestion_snapshot()["feedback_seen"], false);
    let (change, applied) = s.tick_congestion(Instant::now(), Duration::from_millis(10));
    assert!(change.is_none() && applied.is_none());
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    // The first valid report turns the ledger on and opens the gate; the
    // tick still holds the requested rate (nothing learned yet).
    assert!(s.record_transport_feedback(&report));
    assert!(s.transport_sent.live());
    assert_eq!(s.congestion_snapshot()["feedback_seen"], true);
    let (change, applied) = s.tick_congestion(Instant::now(), Duration::from_millis(10));
    assert!(change.is_none() && applied.is_none());
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
}

fn cut_for_recovery() -> (Arc<Session>, Instant, u32) {
    let s = Session::new(
        launch("capped-probe", Role::Stream),
        Negotiated {
            bitrate_kbps: 100_000,
            configured_bitrate_kbps: 100_000,
            ..Default::default()
        },
    );
    s.configure_link_rate(true, 0);
    s.configure_congestion(true, 0, false);
    let now = Instant::now();
    s.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
    for _ in 0..3 {
        s.link_request();
    }
    let (_, cut) = s.tick_link_rate(now, Duration::from_millis(3)).unwrap();
    (s, now, cut)
}

fn congestion_reports(s: &Session, now: Instant) -> impl FnMut(Instant) + '_ {
    use butterpollo_media_policy::congestion::TransportFeedback;
    use rubylight_protocol::transport_feedback::NOT_RECEIVED;

    // Start the send ledger. First induce a loss cut, then hold the cap
    // with feedback between the loss and growth thresholds.
    let mut report = TransportFeedback {
        stride: 1,
        entries: vec![0],
        ..Default::default()
    };
    assert!(s.record_transport_feedback_at(&report.encode().unwrap(), now));
    let packets: Vec<_> = (0..100u16)
        .map(|id| {
            let mut packet = [0; 1200];
            packet[2..4].copy_from_slice(&id.to_be_bytes());
            packet
        })
        .collect();
    move |at| {
        s.transport_sent.record(&packets, 28, at);
        report.seq += 1;
        report.base_arrival_us = at.duration_since(now).as_micros() as u32;
        report.entries = vec![0; 100];
        report.entries[..if report.seq == 1 { 63 } else { 10 }].fill(NOT_RECEIVED);
        assert!(s.record_transport_feedback_at(&report.encode().unwrap(), at));
    }
}

#[test]
fn a_congestion_cap_cannot_confirm_link_probes_or_release_an_untested_rate() {
    use butterpollo_media_policy::congestion::{ChangeKind, STALE_US};

    // Exercise both ordinary recovery and the verification of a shifted RTT floor.
    for (rtt_ms, cap_during_probe) in [(3, false), (3, true), (12, false), (12, true)] {
        let (s, mut now, cut) = cut_for_recovery();
        let rtt = Duration::from_millis(rtt_ms);
        let active = |at| {
            let kbps = u64::from(s.bitrate.load(Ordering::Acquire));
            s.stats.frames.fetch_add(6, Ordering::Relaxed);
            s.stats.bytes.fetch_add(kbps * 100 / 8, Ordering::Relaxed);
            s.record_control_ping(at, &[4, 0, 0, 0, 0, 0, 0, 0]);
            s.tick_link_rate(at, rtt);
        };
        if cap_during_probe {
            for _ in 0..350 {
                now += Duration::from_millis(100);
                active(now);
                if s.bitrate.load(Ordering::Acquire) > cut {
                    break;
                }
            }
        }
        let target = s.bitrate.load(Ordering::Acquire);
        assert_eq!(target > cut, cap_during_probe);
        let mut report = congestion_reports(&s, now);
        for _ in 1..=700 {
            now += Duration::from_millis(100);
            report(now);
            active(now);
            s.tick_congestion(now, rtt);
        }
        let cap = s.bitrate.load(Ordering::Acquire);
        assert!((68_000..cut).contains(&cap), "cap {cap}, cut {cut}");
        assert_eq!(s.link_rate_snapshot()["state"], "limited");
        assert_eq!(
            s.link_rate_snapshot()["probes"],
            u32::from(cap_during_probe)
        );
        now += Duration::from_micros(STALE_US);
        let (change, _) = s.tick_congestion(now, rtt);
        assert_eq!(change.unwrap().kind, ChangeKind::Stale);
        assert_eq!(s.bitrate.load(Ordering::Acquire), target);
        for _ in 0..600 {
            now += Duration::from_millis(100);
            active(now);
        }
        assert_eq!(s.link_rate_snapshot()["state"], "full");
        assert_eq!(s.bitrate.load(Ordering::Acquire), 100_000);
    }
}

// Host feedback runs every 8 ms, independently of the 60 fps sender.
fn recovery_tick(
    s: &Session,
    start: Instant,
    ms: u64,
    rtt_ms: u64,
    active: bool,
) -> Option<(u32, u32)> {
    let now = start + Duration::from_millis(ms);
    if active && ms * 60 / 1_000 != (ms - 8) * 60 / 1_000 {
        let kbps = u64::from(s.bitrate.load(Ordering::Acquire));
        s.stats.frames.fetch_add(1, Ordering::Relaxed);
        s.stats.bytes.fetch_add(kbps * 125 / 60, Ordering::Relaxed);
    }
    s.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
    s.tick_link_rate(now, Duration::from_millis(rtt_ms))
}

#[test]
fn a_cap_on_the_final_probe_cannot_release_an_unsent_rate_when_feedback_expires() {
    use butterpollo_media_policy::congestion::ChangeKind;

    let (s, start, cut) = cut_for_recovery();
    let rtt = Duration::from_millis(3);
    let mut highest = cut;
    let final_ms = (8..60_000)
        .step_by(8)
        .find(|&ms| {
            if let Some((_, 100_000)) = recovery_tick(&s, start, ms, 3, true) {
                return true;
            }
            s.tick_congestion(start + Duration::from_millis(ms), rtt);
            highest = highest.max(s.bitrate.load(Ordering::Acquire));
            false
        })
        .expect("final probe");
    assert_eq!(highest, 97_731);

    // The host runs congestion control after link rate, before sending at the new rate.
    let mut report = congestion_reports(&s, start + Duration::from_millis(final_ms - 8));
    let mut stale = None;
    for offset in (0..=71_000).step_by(8) {
        let ms = final_ms + offset;
        let now = start + Duration::from_millis(ms);
        if offset > 0 {
            recovery_tick(&s, start, ms, 3, true);
        }
        if offset <= 70_000 && offset % 80 == 0 {
            report(now);
        }
        let (change, _) = s.tick_congestion(now, rtt);
        if change.is_some_and(|c| c.kind == ChangeKind::Stale) {
            stale = Some(ms);
            break;
        }
        let cap = s.bitrate.load(Ordering::Acquire);
        assert_eq!(cap, 68_217, "at {offset} ms");
    }
    let stale = stale.expect("congestion feedback expired");
    assert!(stale > final_ms + 70_000);
    assert_eq!(s.link_rate_snapshot()["state"], "limited");
    assert_eq!(s.link_rate_snapshot()["current_kbps"], highest);
    assert_eq!(s.bitrate.load(Ordering::Acquire), highest);
    for ms in (stale + 8..=stale + 30_000).step_by(8) {
        recovery_tick(&s, start, ms, 3, true);
        s.tick_congestion(start + Duration::from_millis(ms), rtt);
        if ms < stale + 2_000 {
            assert_eq!(s.bitrate.load(Ordering::Acquire), highest);
        }
    }
    assert_eq!(s.link_rate_snapshot()["state"], "full");
    assert_eq!(s.bitrate.load(Ordering::Acquire), 100_000);
}

#[test]
fn an_idle_200_ms_rtt_spike_inside_a_busy_sample_does_not_fail_verification() {
    let (s, start, _) = cut_for_recovery();
    let probe = (8..40_000)
        .step_by(8)
        .find(|&ms| recovery_tick(&s, start, ms, 12, true).is_some())
        .expect("verification probe");
    let target = s.bitrate.load(Ordering::Acquire);
    for ms in (probe + 8..=probe + 200).step_by(8) {
        recovery_tick(&s, start, ms, 15, false);
    }
    assert_eq!(s.bitrate.load(Ordering::Acquire), target);
    for ms in (probe + 208..=probe + 120_200).step_by(8) {
        recovery_tick(&s, start, ms, 12, true);
    }
    assert_eq!(s.link_rate_snapshot()["failed_probes"], 0);
    assert_eq!(s.link_rate_snapshot()["state"], "full");
    assert_eq!(s.bitrate.load(Ordering::Acquire), 100_000);
}

#[test]
fn congestion_notices_stay_synced_with_link_rate_ramp_up_and_effective_ceiling() {
    use butterpollo_media_policy::congestion::{STALE_US, TransportFeedback};
    use butterpollo_media_policy::link_notice::{INTERVAL, LinkReason, LinkState};

    let feed_report =
        |s: &Session, seq: u32, base: u16, at: Instant, arrival_us: u32, lost: bool| {
            let packets: Vec<Vec<u8>> = (0..120u16)
                .map(|i| {
                    let mut p = vec![0u8; 1_200];
                    p[2..4].copy_from_slice(&base.wrapping_add(i).to_be_bytes());
                    p
                })
                .collect();
            s.transport_sent.record(&packets, 28, at);
            let report = TransportFeedback {
                base,
                stride: 1,
                seq,
                base_arrival_us: arrival_us,
                entries: (0..120u16)
                    .map(|i| {
                        if lost {
                            rubylight_protocol::transport_feedback::NOT_RECEIVED
                        } else {
                            i * 10
                        }
                    })
                    .collect(),
                ..Default::default()
            }
            .encode()
            .unwrap();
            assert!(s.record_transport_feedback_at(&report, at));
        };

    // Part 1: Congestion restoring/going stale while LinkRate is still Limited must NOT emit
    // `Full`, and must report Congestion's effective ceiling (15_000), not stale `config` (20_000).
    let (s, end) = link_session(60, true);
    s.configure_link_rate(true, 15_000);
    s.configure_congestion(true, 15_000, false);
    ask_for_notices(&s);
    for frame in 1..=60u32 {
        let at = end - Duration::from_millis(17 * u64::from(60 - frame));
        s.record_link_sent_at(frame, 18, 25_000, at);
    }
    lose_frames(&s, 50..=54);
    let t0 = end + Duration::from_millis(200);
    let (_, link_cut) = s
        .tick_link_rate(t0, Duration::from_millis(10))
        .expect("LinkRate limits the stream");
    let first_notice = notice_at(&s, t0).expect("LinkRate limited notice");
    assert_eq!(first_notice.state, LinkState::Limited);
    assert_eq!(first_notice.ceiling_kbps, 15_000);
    assert_eq!(first_notice.current_kbps, link_cut);

    // Seed congestion ledger and trigger a deeper Congestion loss cut.
    let seed_report = TransportFeedback {
        base: 0,
        stride: 1,
        seq: 1,
        base_arrival_us: 1_000,
        entries: vec![0],
        ..Default::default()
    }
    .encode()
    .unwrap();
    assert!(s.record_transport_feedback_at(&seed_report, t0));
    feed_report(&s, 2, 100, t0 + Duration::from_millis(50), 50_000, true);
    let (change, _) = s.tick_congestion(t0 + Duration::from_millis(60), Duration::from_millis(10));
    assert_eq!(
        change.expect("congestion loss cut").kind,
        butterpollo_media_policy::congestion::ChangeKind::Loss
    );
    let cut_notice = notice_at(&s, t0 + INTERVAL).expect("congestion cut notice");
    assert_eq!(cut_notice.state, LinkState::Limited);
    assert_eq!(cut_notice.reason, LinkReason::Network);
    assert_eq!(cut_notice.ceiling_kbps, 15_000);

    // Congestion goes stale while LinkRate is STILL Limited -> must stay Limited, never Full.
    let stale_at = t0 + Duration::from_millis(60) + Duration::from_micros(STALE_US + 50_000);
    let (stale_change, _) = s.tick_congestion(stale_at, Duration::from_millis(10));
    assert_eq!(
        stale_change.expect("congestion stale").kind,
        butterpollo_media_policy::congestion::ChangeKind::Stale
    );
    let after_stale = notice_at(&s, stale_at + INTERVAL);
    if let Some(notice) = after_stale {
        assert_eq!(
            notice.state,
            LinkState::Limited,
            "Congestion Stale must not clear LinkRate's Limited notice: {notice:?}"
        );
        assert_eq!(notice.ceiling_kbps, 15_000);
        assert_eq!(notice.current_kbps, link_cut);
    }

    // Part 2: When LinkRate is Full and Congestion ramps up via AIMD, updated Limited notices
    // are emitted along the ramp using Congestion's effective ceiling, followed by Full at top.
    let s2 = Session::new(
        launch("congestion-ramp-notices", Role::Stream),
        Negotiated {
            bitrate_kbps: 20_000,
            configured_bitrate_kbps: 20_000,
            ..Default::default()
        },
    );
    s2.configure_link_rate(true, 15_000);
    s2.configure_congestion(true, 15_000, false);
    ask_for_notices(&s2);
    let mut t = Instant::now() + Duration::from_millis(50);
    let seed = TransportFeedback {
        base: 0,
        stride: 1,
        seq: 1,
        base_arrival_us: 1_000,
        entries: vec![0],
        ..Default::default()
    }
    .encode()
    .unwrap();
    assert!(s2.record_transport_feedback_at(&seed, t));
    // Trigger a steep loss cut (100% lost -> ~50% cut from 15_000 -> ~7_500).
    t += Duration::from_millis(50);
    feed_report(&s2, 2, 100, t, 50_000, true);
    let (loss_change, _) = s2.tick_congestion(t, Duration::from_millis(10));
    assert_eq!(
        loss_change.expect("loss cut").kind,
        butterpollo_media_policy::congestion::ChangeKind::Loss
    );
    let initial_cut = notice_at(&s2, t).expect("initial limited notice");
    assert_eq!(initial_cut.state, LinkState::Limited);
    assert_eq!(initial_cut.ceiling_kbps, 15_000);
    assert!(initial_cut.current_kbps < 10_000, "{initial_cut:?}");

    // Feed clean reports past the RTT fence (at 50 ms cadence, ~23 Mbps acked so recovery is not
    // app-limited) so AIMD ramps up significantly before restoring to Full.
    let mut base = 300u16;
    let mut arrival = 100_000u32;
    let mut saw_ramp_notice = false;
    let mut saw_full = false;
    for seq in 3u32..303 {
        t += Duration::from_millis(50);
        arrival = arrival.wrapping_add(50_000);
        feed_report(&s2, seq, base, t, arrival, false);
        base = base.wrapping_add(120);
        s2.tick_congestion(t, Duration::from_millis(10));
        if let Some(notice) = notice_at(&s2, t) {
            match notice.state {
                LinkState::Limited => {
                    assert_eq!(notice.ceiling_kbps, 15_000);
                    if notice.current_kbps > initial_cut.current_kbps {
                        saw_ramp_notice = true;
                    }
                }
                LinkState::Full => {
                    saw_full = true;
                    break;
                }
                LinkState::Floor => panic!("unexpected floor notice: {notice:?}"),
            }
        }
    }
    if !saw_full
        && let Some(notice) = notice_at(&s2, t + INTERVAL)
        && notice.state == LinkState::Full
    {
        saw_full = true;
    }
    assert!(
        saw_ramp_notice,
        "AIMD ramp-up must emit updated Limited notices before reaching Full"
    );
    assert!(
        saw_full,
        "once both LinkRate and Congestion are Full, Full notice must be emitted"
    );
}

#[test]
fn gf16_and_pyrowave_gf16_unrecoverable_fec_status_cuts_link_rate() {
    use butterpollo_media_policy::link_notice::{INTERVAL, LinkState};
    use rubylight_wire::fec_status::Status;

    for (name, codec, parity, percentage) in [
        ("gf16-oversized-link-cut", 1u8, 300u16, 20u8),
        ("pyrowave-gf16-zero-parity-link-cut", 3u8, 0u16, 0u8),
    ] {
        let s = Session::new(
            launch(name, Role::Stream),
            Negotiated {
                codec,
                fec_gf16: true,
                pyrowave_records: codec == 3,
                bitrate_kbps: 20_000,
                configured_bitrate_kbps: 20_000,
                moonlight_features: butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE,
                ..Default::default()
            },
        );
        s.configure_link_rate(true, 0);
        ask_for_notices(&s);
        let end = Instant::now();
        for frame in 1..=60 {
            let at = end - Duration::from_millis(17 * u64::from(60 - frame));
            s.record_link_sent_at(frame, 1500 + usize::from(parity), 2_000_000, at);
        }
        s.stats.video_frame.store(70, Ordering::Release);
        for frame in 50..=54 {
            let report = Status {
                frame,
                highest_received: 1499 + parity,
                next_contiguous: 0,
                missing_before_highest: 400 + parity,
                data: 1500,
                parity,
                received_data: 1100,
                received_parity: 0,
                percentage,
                block: 0,
                blocks: 1,
            }
            .encode();
            s.record_fec_status(&report);
        }
        let (from, to) = s
            .tick_link_rate(end + Duration::from_millis(200), Duration::from_millis(10))
            .expect("GF(2^16) unrecoverable burst must cut LinkRate");
        assert_eq!(from, 20_000, "{name}");
        assert!(to < 20_000, "{name}: {to}");
        let notice = notice_at(&s, end + INTERVAL).expect("LinkState::Limited notice");
        assert_eq!(notice.state, LinkState::Limited, "{name}");
    }
}

#[test]
fn queued_sends_to_the_old_video_peer_do_not_cut_the_new_paths_bitrate() {
    use butterpollo_media_policy::congestion::TransportFeedback;
    use rubylight_protocol::transport_feedback::NOT_RECEIVED;

    let old: SocketAddr = "127.0.0.1:47998".parse().unwrap();
    for new in ["127.0.0.2:47998", "127.0.0.1:47999"] {
        let new: SocketAddr = new.parse().unwrap();
        let s = Session::new(
            launch("queued-roam", Role::Stream),
            Negotiated {
                bitrate_kbps: 40_000,
                configured_bitrate_kbps: 40_000,
                ..Default::default()
            },
        );
        s.configure_congestion(true, 0, false);
        let report = |seq, entries| {
            TransportFeedback {
                seq,
                base: 1,
                stride: 1,
                entries,
                ..Default::default()
            }
            .encode()
            .unwrap()
        };
        assert!(s.record_transport_feedback(&report(1, vec![0])));
        assert!(!s.take_new_path(old));
        assert!(s.transport_ledger_for(old).is_some());
        s.roamed(new.ip(), Instant::now());
        assert!(s.transport_ledger_for(old).is_none());
        assert!(s.take_new_path(new));
        s.new_network_path();
        s.rebuild_congestion(&s.config, true, 0, false);

        // Both batches reach the socket after the timestamp fence. Only the
        // last 100 packets went to the peer that sent this arrival report.
        let sent = Instant::now() + Duration::from_millis(5);
        for (peer, ids) in [(old, 1..=150u16), (new, 151..=250)] {
            let packets: Vec<_> = ids
                .map(|id| {
                    let mut packet = [0; 100];
                    packet[2..4].copy_from_slice(&id.to_be_bytes());
                    packet
                })
                .collect();
            if let Some(ledger) = s.transport_ledger_for(peer) {
                ledger.record(&packets, 28, sent);
            }
        }
        let mut arrivals = vec![NOT_RECEIVED; 150];
        arrivals.extend(0..100);
        let now = sent + Duration::from_millis(20);
        assert!(s.record_transport_feedback_at(&report(2, arrivals), now));
        s.tick_congestion(now, Duration::from_millis(5));
        assert_eq!(s.bitrate.load(Ordering::Acquire), 40_000, "{new}");
        let stats = s.congestion_snapshot();
        assert_eq!(stats["packets"], 100);
        assert_eq!(stats["unmatched"], 150);
        assert_eq!(stats["lost"], 0);
    }
}

#[test]
fn roaming_invalidates_old_sends_and_keeps_transport_sequence_order() {
    use butterpollo_media_policy::congestion::TransportFeedback;
    let (s, _) = link_session(30, true);
    s.configure_congestion(true, 0, false);
    let report = |seq, base| {
        TransportFeedback {
            seq,
            base,
            stride: 1,
            entries: vec![rubylight_protocol::transport_feedback::NOT_RECEIVED; 100],
            ..Default::default()
        }
        .encode()
        .unwrap()
    };
    let packets = |base: u16| {
        (0..100u16)
            .map(|id| {
                let mut p = [0; 100];
                p[2..4].copy_from_slice(&(base + id).to_be_bytes());
                p
            })
            .collect::<Vec<_>>()
    };
    assert!(s.record_transport_feedback(&report(7, 0)));
    let old = Instant::now();
    s.transport_sent.record(&packets(100), 28, old);
    assert!(
        s.transport_sent
            .lookup(100, s.transport_sent.micros(old))
            .is_some()
    );
    s.roamed("127.0.0.2".parse().unwrap(), Instant::now());
    s.new_network_path();
    s.rebuild_congestion(&s.config, true, 0, false);
    let now = Instant::now() + Duration::from_millis(5);
    assert!(
        s.transport_sent
            .lookup(100, s.transport_sent.micros(now))
            .is_none()
    );
    // An old batch that finished publishing after the reset is fenced too.
    s.transport_sent.record(&packets(100), 28, old);
    assert!(!s.record_transport_feedback_at(&report(8, 100), now));
    s.transport_sent.record(&packets(200), 28, now);
    assert!(!s.record_transport_feedback_at(&report(7, 200), now));
    assert!(!s.record_transport_feedback_at(&report(6, 200), now));
    assert_eq!(s.congestion_snapshot()["feedback_seen"], false);
    assert_eq!(
        s.tick_congestion(now, Duration::from_millis(5)),
        (None, None)
    );
    assert_eq!(s.adaptive_pacing_bps(FAST), FAST);
    assert_eq!(s.bitrate.load(Ordering::Acquire), 20_000);
    assert!(s.record_transport_feedback_at(&report(9, 200), now));
    assert_eq!(s.congestion_snapshot()["feedback_seen"], true);
}

/// While the second path stands in, the encoder runs at a lower rate and the main path brings
/// nothing. Neither lowers the bitrate, then or afterwards; loss after it still does.
#[test]
fn a_pause_that_the_second_path_covers_does_not_lower_the_bitrate() {
    for covered in [true, false] {
        let s = Session::new(
            launch("eased", Role::Stream),
            Negotiated {
                bitrate_kbps: 100_000,
                configured_bitrate_kbps: 100_000,
                ..Default::default()
            },
        );
        s.configure_link_rate(true, 0);
        s.configure_congestion(true, 0, false);
        let rtt = Duration::from_millis(3);
        let mut now = Instant::now();
        let mut report = congestion_reports(&s, now);
        s.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
        s.set_eased(covered);
        let lose = |now: &mut Instant, report: &mut dyn FnMut(Instant)| {
            for _ in 0..4 {
                *now += Duration::from_millis(100);
                s.link_request();
                report(*now);
                s.record_control_ping(*now, &[4, 0, 0, 0, 0, 0, 0, 0]);
                s.tick_link_rate(*now, rtt);
                s.tick_congestion(*now, rtt);
            }
            s.bitrate.load(Ordering::Acquire)
        };
        let bitrate = lose(&mut now, &mut report);
        assert_eq!(bitrate == 100_000, covered, "{bitrate}");
        if !covered {
            continue;
        }
        s.set_eased(false);
        s.tick_link_rate(now, rtt);
        s.tick_congestion(now, rtt);
        assert_eq!(s.bitrate.load(Ordering::Acquire), 100_000);
        // Past the fence.
        now += Duration::from_secs(2);
        s.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
        for _ in 0..3 {
            let mut link = s.link_rate.lock().unwrap();
            link.rate.on_keyframe_request(true, now);
        }
        s.tick_link_rate(now, rtt);
        s.tick_congestion(now, rtt);
        assert!(s.bitrate.load(Ordering::Acquire) < 100_000);
    }
}
