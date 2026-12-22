use super::*;
use butterpollo_session::session::Role;
use std::time::Instant;

/// #59: a keyframe's line says whether AMF re-encoded it, the cap the host
/// asked for and whether it lost FEC; keyframes past FEC are counted.
#[test]
fn recovery_keyframes_count_the_ones_past_fec() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated::default(),
    );
    let config = Config::default();
    let frame = |idr: bool, fec_limited: bool| RecoveryFrame {
        frame: 1001,
        idr,
        after_invalidation: !idr,
        payload_bytes: 1_908_217,
        cap_bytes: Some(1_166_893),
        cap_target_bytes: Some(1_166_893),
        reencoded: true,
        fec_limited,
        wire_bytes: 1_960_000,
        pace_bps: 800_000_000,
        elapsed: Duration::from_millis(20),
        lost: false,
    };
    let past_fec = || {
        session
            .stats
            .keyframes_past_fec
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    report(&session, &config, frame(true, true));
    assert_eq!(past_fec(), 1);
    report(&session, &config, frame(true, false));
    report(&session, &config, frame(false, true));
    assert_eq!(past_fec(), 1);
    assert_eq!(session.info()["keyframes_past_fec"], 1);
    // Log coalescing during a recovery storm must never drop keyframes_past_fec accounting.
    for _ in 0..20 {
        report(&session, &config, frame(true, true));
    }
    assert_eq!(past_fec(), 21);
    assert_eq!(
        session.log_recovery_frame(Instant::now()),
        None,
        "burst recovery frame INFO logs are coalesced"
    );
}

/// Review 2026-11-07: an IPv4 client on a dual-stack socket arrives
/// IPv4-mapped; its wire budget has the IPv4 headers the pacer charges.
#[test]
fn a_mapped_ipv4_client_has_the_ipv4_wire_budget() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let route = Link::default();
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated::default(),
    );
    session
        .bitrate
        .store(40_000, std::sync::atomic::Ordering::Release);
    let config = Config::default();
    let budget = |peer: &str| {
        pace(
            &session,
            &config,
            &packetizer,
            period,
            peer.parse().unwrap(),
            route,
        )
        .needed
    };
    let ipv4 = budget("192.0.2.9:12345");
    assert!(budget("[2001:db8::9]:12345") > ipv4);
    assert_eq!(budget("[::ffff:192.0.2.9]:12345"), ipv4);
}

/// A roam routes the first picture sent to the new address, even when a picture
/// queued before it went to the old one after the roam.
#[test]
fn a_route_follows_the_address_it_sends_to() {
    let (old, new): (SocketAddr, SocketAddr) = (
        "192.0.2.1:9".parse().unwrap(),
        "198.51.100.4:9".parse().unwrap(),
    );
    let mut routed = None;
    assert!(new_route(&mut routed, old), "the first picture");
    assert!(!new_route(&mut routed, old));
    // The session roamed, but this picture was already queued for `old`.
    assert!(!new_route(&mut routed, old));
    assert!(
        new_route(&mut routed, new),
        "the first picture on the new path"
    );
    assert!(!new_route(&mut routed, new));
    assert!(new_route(&mut routed, old), "a roam back");
}

#[test]
fn a_clients_link_hint_caps_the_startup_pace_for_conventional_codecs() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        ..Default::default()
    };
    // A 1 GbE host: stock Moonlight (no hint) and a 1 GbE or 2.5 GbE
    // client stay at 800 Mbps; a 100 Mbps client is paced at 80.
    for (hint, expected) in [
        (0, 800_000_000),
        (1000, 800_000_000),
        (2500, 800_000_000),
        (100, 80_000_000),
    ] {
        let session = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                pyrowave_client_link_mbps: hint,
                ..Default::default()
            },
        );
        session
            .bitrate
            .store(40_000, std::sync::atomic::Ordering::Release);
        session.configure_keyframe_loss(true);
        let config = Config::default();
        assert_eq!(
            pace(&session, &config, &packetizer, period, peer, route).bps,
            expected,
            "hint {hint}"
        );
        assert_eq!(
            preview_pace(&session, &config, &packetizer, period, peer, route).bps,
            expected,
            "hint {hint}"
        );
        // The hint was about the path a roaming client left.
        session.roamed("198.51.100.4".parse().unwrap(), Instant::now());
        assert_eq!(
            pace(&session, &config, &packetizer, period, peer, route).bps,
            800_000_000,
            "hint {hint} after a roam"
        );
    }
}

fn link_stream(fixture: &crate::state::test_support::Fixture) -> std::sync::Arc<Session> {
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            pyrowave_client_link_mbps: 2500,
            ..Default::default()
        },
    );
    session
        .bitrate
        .store(400_000, std::sync::atomic::Ordering::Release);
    session.configure_keyframe_loss(true);
    session
}

/// `pacing_follow_client_link`: a 10 GbE host and a 2.5 GbE client that
/// advertises its wired link are paced at 2 Gbps by default and drop back
/// to 800 Mbps when explicitly opted out.
#[test]
fn following_the_client_link_lifts_the_wired_ceiling() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 10_000_000_000,
        ..Default::default()
    };
    let session = link_stream(&fixture);
    let mut config = Config::default();
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        2_000_000_000
    );
    config
        .values
        .insert("pacing_follow_client_link".into(), "false".into());
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        800_000_000
    );
}

#[test]
fn conventional_codecs_follow_confirmed_multi_gigabit_link_by_default_and_respect_explicit_false() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 10_000_000_000,
        ..Default::default()
    };
    // Conventional codecs (H.264/HEVC/AV1) follow confirmed >1 GbE wired
    // client links by default so 250-500+ Mbps IDR/P-frames drain quickly,
    // and respect explicit opt-out back to the 800 Mbps wired cap.
    for codec in [0u8, 1, 2] {
        let conventional = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec,
                pyrowave_client_link_mbps: 2500,
                ..Default::default()
            },
        );
        conventional
            .bitrate
            .store(400_000, std::sync::atomic::Ordering::Release);
        conventional.configure_keyframe_loss(true);
        let mut config = Config::default();
        assert_eq!(
            pace(&conventional, &config, &packetizer, period, peer, route).bps,
            2_000_000_000,
            "codec {codec} default"
        );
        config
            .values
            .insert("pacing_follow_client_link".into(), "false".into());
        assert_eq!(
            pace(&conventional, &config, &packetizer, period, peer, route).bps,
            800_000_000,
            "codec {codec} opted out"
        );
    }
}

#[test]
fn a_client_link_hint_below_the_bitrate_floors_the_pace_at_one_point_one_times_it() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        ..Default::default()
    };
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            pyrowave_client_link_mbps: 100,
            ..Default::default()
        },
    );
    session
        .bitrate
        .store(150_000, std::sync::atomic::Ordering::Release);
    session.configure_keyframe_loss(true);
    let config = Config::default();
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        165_000_000
    );
    assert_eq!(
        preview_pace(&session, &config, &packetizer, period, peer, route).bps,
        165_000_000
    );
    // A lighter stream is capped by the link as before.
    session
        .bitrate
        .store(50_000, std::sync::atomic::Ordering::Release);
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        80_000_000
    );
}

/// A 40 Mbps stream on a wired 1 GbE host route, as a client that does or
/// does not report a wireless route. `configure` is what the stream start
/// calls; it decides whether the adaptive controller owns the stream.
fn wireless_hint_stream(
    fixture: &crate::state::test_support::Fixture,
    settings: &str,
    codec: u8,
    client_wireless: bool,
) -> (std::sync::Arc<Session>, Config, bool) {
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec,
            client_wireless,
            ..Default::default()
        },
    );
    session
        .bitrate
        .store(40_000, std::sync::atomic::Ordering::Release);
    let config = Config::parse(settings).unwrap();
    let keyframe_loss = configure(&session, &config);
    session.configure_keyframe_loss(keyframe_loss);
    (session, config, keyframe_loss)
}

#[test]
fn the_wireless_hint_sets_the_route_pace_only_when_no_controller_owns_the_stream() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let needed = network_pacing::video_wire_rate_bps(&packetizer, 40_000, period, false);
    let wifi = network_pacing::rate_bps(0, 40_000, route.bps, true, needed);
    assert_eq!(wifi, 120_000_000);
    // No controller: the hint paces like a Wi-Fi host, without it 800 Mbps.
    for (settings, codec) in [
        ("wireless_adaptive_pacing=false", 1),
        ("", 3),
        (
            "pacing_max_bitrate_kbps=0\nwireless_adaptive_pacing=false",
            0,
        ),
    ] {
        for (hint, expected) in [(true, wifi), (false, 800_000_000)] {
            let (session, config, _) = wireless_hint_stream(&fixture, settings, codec, hint);
            assert!(!session.automatic_pacing_enabled(), "{settings}");
            let what = format!("{settings} codec {codec} hint {hint}");
            assert_eq!(
                pace(&session, &config, &packetizer, period, peer, route).bps,
                expected,
                "{what}"
            );
            assert_eq!(
                preview_pace(&session, &config, &packetizer, period, peer, route).bps,
                expected,
                "{what}"
            );
        }
    }
    // A manual limit keeps its own policy with or without the hint.
    let (session, config, _) =
        wireless_hint_stream(&fixture, "pacing_max_bitrate_kbps=300000", 1, true);
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        300_000_000
    );
    // The controller owns it: unknown-link wireless clients cap their ceiling at
    // 4x stream bitrate instead of ratcheting to the wired port speed, while
    // wired `host_adaptive_pacing` and known-link streams keep 800 Mbps.
    let (owned, owned_config, owned_keyframe_loss) = wireless_hint_stream(&fixture, "", 1, true);
    let (host_opt_in, host_config, _) =
        wireless_hint_stream(&fixture, "host_adaptive_pacing=true", 1, false);
    assert!(owned.automatic_pacing_enabled() && host_opt_in.automatic_pacing_enabled());
    assert!(!owned.client_wireless_sets_route_pacing());
    assert!(!owned_keyframe_loss);
    let seed = pace(&owned, &owned_config, &packetizer, period, peer, route);
    assert_eq!(seed.bps, 80_000_000);
    assert_eq!(
        seed.bps,
        pace(&host_opt_in, &host_config, &packetizer, period, peer, route).bps
    );
    assert_eq!(
        preview_pace(&owned, &owned_config, &packetizer, period, peer, route).bps,
        seed.bps
    );
    assert_eq!(
        owned.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
        160_000
    );
    assert_eq!(
        host_opt_in.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
        800_000
    );
    // The encoder's recovery-frame cap is what `host_adaptive_pacing`
    // streams get, not the smaller one of a Wi-Fi host.
    let cap = |s: &Session, c: &Config| {
        let pace = preview_pace(s, c, &packetizer, period, peer, route);
        network_pacing::recovery_frame_cap(pace.bps, 40_000, period, 20, 1392, false)
    };
    assert_eq!(cap(&owned, &owned_config), cap(&host_opt_in, &host_config));
    // A client that reports a 1 Gbps link speed keeps the known-link ceiling
    // until a roam clears the initial link hint.
    let known = fixture.launch(fixture.client(0), Role::Stream);
    let known = Session::new(
        known,
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            client_wireless: true,
            pyrowave_client_link_mbps: 1000,
            ..Default::default()
        },
    );
    known
        .bitrate
        .store(40_000, std::sync::atomic::Ordering::Release);
    configure(&known, &owned_config);
    pace(&known, &owned_config, &packetizer, period, peer, route);
    assert_eq!(
        known.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
        800_000
    );
    known.roamed(peer.ip(), std::time::Instant::now());
    assert!(!known.client_wireless());
    pace(&known, &owned_config, &packetizer, period, peer, route);
    assert_eq!(
        known.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
        800_000
    );
    // PyroWave is not owned by the controller unless it is opted in.
    let (pyrowave, _, _) = wireless_hint_stream(&fixture, "", 3, true);
    assert!(pyrowave.client_wireless_sets_route_pacing());
    let (pyrowave, _, _) = wireless_hint_stream(&fixture, "host_adaptive_pacing=true", 3, true);
    assert!(!pyrowave.client_wireless_sets_route_pacing());
}

/// A game below the stream's rate gets bigger pictures only as far as the pace
/// the sender really uses sends them within `RAISE_DELAY`.
#[test]
fn bigger_pictures_follow_the_pace_the_sender_uses() {
    let fixture = crate::state::test_support::Fixture::new();
    let mut packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let mut raised = |session: &Session, config: &Config| {
        packetizer.fec_percent = session.fec_percent();
        let sent = pace(session, config, &packetizer, period, peer, route);
        // The encoder's packetizer has the parity of recovery pictures.
        packetizer.fec_percent = 80;
        let kbps = raised_kbps(
            session,
            PacingConfig::from_config(config, false),
            &packetizer,
            40_000,
            period,
            peer,
            route,
        );
        let expected = network_pacing::raised_kbps(40_000, sent.needed, sent.bps, period);
        assert_eq!(kbps, expected, "at {} bps", sent.bps);
        kbps
    };
    let plain = "wireless_adaptive_pacing=false";
    let (wired, config, _) = wireless_hint_stream(&fixture, plain, 1, false);
    assert!(raised(&wired, &config) >= 80_000);
    let (wifi, config, _) = wireless_hint_stream(&fixture, plain, 1, true);
    let on_wifi = raised(&wifi, &config);
    assert!((45_000..52_000).contains(&on_wifi), "{on_wifi}");
    // The controller of a Wi-Fi client starts at a slower pace yet.
    let (adaptive, config, _) = wireless_hint_stream(&fixture, "", 1, true);
    assert!(raised(&adaptive, &config) < on_wifi);
    // A rate the user set, on a wired link too.
    let (manual, config, _) =
        wireless_hint_stream(&fixture, "pacing_max_bitrate_kbps=60000", 1, false);
    assert!(raised(&manual, &config) < on_wifi);
    // A client with a small receive buffer.
    let small = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            client_recv_buf_kib: 256,
            ..Default::default()
        },
    );
    small
        .bitrate
        .store(40_000, std::sync::atomic::Ordering::Release);
    let config = Config::parse(plain).unwrap();
    small.configure_keyframe_loss(configure(&small, &config));
    assert!(raised(&small, &config) < on_wifi);
}

#[test]
fn the_first_picture_and_live_loss_use_the_same_pace_as_sending() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(fixture.client(0), Role::Stream);
    session
        .bitrate
        .store(54_000, std::sync::atomic::Ordering::Release);
    session.configure_keyframe_loss(true);
    let config = Config::default();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 119.88);
    let peer = "127.0.0.1:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        ..Default::default()
    };
    let fast = preview_pace(&session, &config, &packetizer, period, peer, route);
    assert_eq!(fast.bps, 800_000_000);
    // The first keyframe and the client's requests around it are the
    // stream's start; a keyframe lost after that is what slows it.
    session.keyframe_loss.lock().unwrap().sending_at(
        1,
        true,
        Instant::now()
            - butterpollo_media_policy::keyframe_loss::STARTUP_WINDOW
            - Duration::from_millis(50),
    );
    session.request_recovery_keyframe();
    // Queries while waiting for capture must not consume the decoder's
    // finite keyframe history or count a picture as sent.
    session.keyframe_loss_bps(fast.bps, 162_000_000, 2, true);
    for _ in 0..100 {
        assert_eq!(
            preview_pace(&session, &config, &packetizer, period, peer, route).bps,
            fast.bps
        );
    }
    session.request_recovery_keyframe();
    let slow = preview_pace(&session, &config, &packetizer, period, peer, route);
    assert_eq!(slow.bps, 162_000_000);
    let cap = |bps| network_pacing::recovery_frame_cap(bps, 54_000, period, 20, 1392, false);
    assert!(cap(slow.bps) < cap(fast.bps));
    session.configure_remembered_keyframe_loss(true, true);
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        slow.bps
    );
}

#[test]
fn per_frame_packetizer_fec_swings_do_not_churn_adaptive_pacing_floor() {
    let fixture = crate::state::test_support::Fixture::new();
    let (session, config, _) = wireless_hint_stream(&fixture, "", 1, true);
    assert!(session.automatic_pacing_enabled());
    let period = Duration::from_secs_f64(1. / 60.);
    let peer = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let mut packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: session.fec_percent(),
        min_fec: 2,
        key: Some([0; 16]),
    };
    let baseline = pace(&session, &config, &packetizer, period, peer, route);
    // Simulate per-frame statistical / recovery-IDR FEC changes on the packetizer.
    for per_frame_fec in [5, 10, 20, 40, 80] {
        packetizer.fec_percent = per_frame_fec;
        let next = pace(&session, &config, &packetizer, period, peer, route);
        assert_eq!(next.needed, baseline.needed, "fec={per_frame_fec}");
        assert_eq!(next.bps, baseline.bps, "fec={per_frame_fec}");
        let recovery = recovery_pace_with(
            &session,
            PacingConfig::from_config(&config, false),
            &packetizer,
            period,
            peer,
            route,
        );
        assert_eq!(
            recovery.needed,
            network_pacing::video_wire_rate_bps_for(
                &packetizer,
                40_000,
                period,
                false,
                session.config.fec_gf16,
            ),
            "recovery must use actual parity, fec={per_frame_fec}"
        );
    }
}

#[test]
fn recovery_estimate_includes_existing_pacing_debt_and_remaining_wire_bytes() {
    let now = Instant::now();
    assert_eq!(
        recovery_remaining(now, now + Duration::from_millis(1), 50_000, 80_000_000),
        Duration::from_millis(6)
    );
    assert_eq!(
        recovery_remaining(now, now - Duration::from_millis(20), 50_000, 80_000_000),
        Duration::from_millis(5)
    );
    assert_eq!(
        recovery_remaining(now, now + Duration::from_millis(1), 0, 80_000_000),
        Duration::from_millis(1)
    );
}

fn loss_fec_report(frame: u32) -> [u8; 21] {
    let mut report = [0u8; 21];
    report[..4].copy_from_slice(&frame.to_be_bytes());
    for (offset, word) in [(4, 11u16), (10, 10), (12, 2), (14, 7), (16, 1)] {
        report[offset..offset + 2].copy_from_slice(&word.to_be_bytes());
    }
    report[18] = 20;
    report[20] = 1;
    report
}

#[test]
fn wired_auto_configures_loss_handoff_and_reports_adaptive_loss_reason() {
    use std::sync::atomic::Ordering;

    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "192.0.2.9:12345".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };

    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            bitrate_kbps: 40_000,
            client_wireless: false,
            moonlight_features: butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE,
            ..Default::default()
        },
    );
    let config = Config::default();
    let keyframe_loss = configure(&session, &config);
    assert!(keyframe_loss);
    session.configure_keyframe_loss(keyframe_loss);
    assert!(!session.automatic_pacing_enabled());
    assert_eq!(pacing_reason(&session, &config), "route pacing");

    // Provisional Startup latch stays on KeyframeLoss until confirmed.
    session.keyframe_loss.lock().unwrap().sending_at(
        1,
        true,
        Instant::now() - Duration::from_millis(700),
    );
    session.stats.video_frame.store(2, Ordering::Release);
    session.record_fec_status(&loss_fec_report(1));
    assert!(session.keyframe_loss_active());
    assert!(!session.automatic_pacing_enabled());
    assert_ne!(
        pacing_reason(&session, &config),
        "adaptive packet pacing after video loss"
    );
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        120_000_000
    );

    // Sustained client-reported loss activates adaptive pacing and its recovery reason.
    session.stats.video_frame.store(13, Ordering::Release);
    for frame in 10..=12 {
        session.record_fec_status(&loss_fec_report(frame));
    }
    assert!(session.automatic_pacing_enabled());
    assert_eq!(
        pacing_reason(&session, &config),
        "adaptive packet pacing after video loss"
    );
    assert_eq!(
        pace(&session, &config, &packetizer, period, peer, route).bps,
        80_000_000
    );
    let start = Instant::now();
    session.tick_automatic_pacing_step(start, Duration::from_millis(2));
    for step in 1..=20u64 {
        let now = start + Duration::from_millis(500 * step);
        let frames = 30 * step;
        session.stats.frames.store(frames, Ordering::Relaxed);
        session.stats.packets.store(frames * 70, Ordering::Relaxed);
        session
            .stats
            .bytes
            .store(frames * 83_334, Ordering::Relaxed);
        session
            .stats
            .video_frame
            .store(frames + 1, Ordering::Release);
        session.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
        session.tick_automatic_pacing_step(now, Duration::from_millis(2));
    }
    assert!(pace(&session, &config, &packetizer, period, peer, route).bps > 80_000_000);
    report(
        &session,
        &config,
        RecoveryFrame {
            frame: 20,
            idr: true,
            after_invalidation: false,
            payload_bytes: 100_000,
            cap_bytes: None,
            cap_target_bytes: None,
            reencoded: false,
            fec_limited: false,
            wire_bytes: 120_000,
            pace_bps: 80_000_000,
            elapsed: Duration::from_millis(2),
            lost: false,
        },
    );

    // Off, Fixed, PyroWave, and legacy clients without FEC_STATUS_FEATURE do not hand over.
    for (label, text, codec, features) in [
        (
            "off",
            "packet_pacing=off",
            1,
            butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE,
        ),
        (
            "fixed",
            "packet_pacing=80000",
            1,
            butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE,
        ),
        (
            "pyrowave",
            "",
            3,
            butterpollo_media_policy::rtsp::FEC_STATUS_FEATURE,
        ),
        ("legacy", "", 1, 0),
    ] {
        let cfg = Config::parse(text).unwrap();
        let s = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec,
                bitrate_kbps: 40_000,
                client_wireless: false,
                moonlight_features: features,
                ..Default::default()
            },
        );
        let kf = configure(&s, &cfg);
        s.configure_keyframe_loss(kf);
        s.stats.video_frame.store(13, Ordering::Release);
        for frame in 10..=12 {
            s.record_fec_status(&loss_fec_report(frame));
        }
        assert!(!s.automatic_pacing_enabled(), "{label}");
        assert_ne!(
            pacing_reason(&s, &cfg),
            "adaptive packet pacing after video loss",
            "{label}"
        );
    }
}

#[test]
fn small_client_recv_buf_caps_wired_and_adaptive_pacing_while_large_buf_is_untouched() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_nanos(16_666_667);
    let peer: SocketAddr = "192.168.1.50:47998".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let make_session = |recv_buf_kib: u32, cfg: &Config| {
        let s = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec: 1,
                bitrate_kbps: 40_000,
                client_recv_buf_kib: recv_buf_kib,
                ..Default::default()
            },
        );
        s.bitrate
            .store(40_000, std::sync::atomic::Ordering::Release);
        configure(&s, cfg);
        s
    };

    // Route pacing (default wired) and opt-in adaptive pacing both cap 256 KiB clients to ~98.3 Mbps.
    for cfg_text in ["", "host_adaptive_pacing=true\n"] {
        let cfg = Config::parse(cfg_text).unwrap();
        let small = make_session(256, &cfg);
        let large = make_session(2816, &cfg);
        let unknown = make_session(0, &cfg);

        let p_small = pace(&small, &cfg, &packetizer, period, peer, route);
        let p_large = pace(&large, &cfg, &packetizer, period, peer, route);
        let p_unknown = pace(&unknown, &cfg, &packetizer, period, peer, route);

        assert_eq!(
            p_large.bps, p_unknown.bps,
            "healthy 2816 KiB untouched ({cfg_text})"
        );
        assert!(
            p_small.bps <= 98_304_000,
            "256 KiB pace {} should be capped <= 98.3 Mbps ({cfg_text})",
            p_small.bps
        );
        if cfg_text.is_empty() {
            assert_eq!(p_large.bps, 800_000_000);
            assert_eq!(p_small.bps, 98_304_000);
        } else {
            // Adaptive pacing's ceiling itself is capped at 98_304 Kbps so it cannot probe to 290 Mbps.
            assert_eq!(
                small.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
                98_304
            );
            assert_eq!(
                large.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
                800_000
            );
        }
    }
}

#[test]
fn only_the_small_buffer_cap_may_be_skipped_by_a_burst() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_nanos(16_666_667);
    let peer: SocketAddr = "192.0.2.9:47998".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let stream = |recv_buf_kib: u32, link_mbps: u32, bitrate_kbps: u32, settings: &str| {
        let s = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec: 1,
                bitrate_kbps,
                client_recv_buf_kib: recv_buf_kib,
                pyrowave_client_link_mbps: link_mbps,
                ..Default::default()
            },
        );
        s.bitrate
            .store(bitrate_kbps, std::sync::atomic::Ordering::Release);
        let config = Config::parse(settings).unwrap();
        let guard = configure(&s, &config);
        s.configure_keyframe_loss(guard);
        (s, config)
    };
    for (kib, link, kbps, settings, bps, burst) in [
        (208, 1000, 25_000, "", 79_872_000, Some(800_000_000)),
        (256, 1000, 30_000, "", 98_304_000, Some(800_000_000)),
        // A port the client cannot name may be a 100 Mbps one. One it names sets the pace.
        (256, 0, 30_000, "", 98_304_000, None),
        (256, 100, 30_000, "", 80_000_000, None),
        // An average picture is too close to half of 208 KiB.
        (208, 1000, 40_000, "", 79_872_000, None),
        // Nothing to skip: a large or unknown buffer, a manual limit, a controller.
        (1024, 1000, 25_000, "", 800_000_000, None),
        (0, 1000, 25_000, "", 800_000_000, None),
        (
            208,
            1000,
            25_000,
            "pacing_max_bitrate_kbps=300000",
            300_000_000,
            None,
        ),
        (
            208,
            1000,
            25_000,
            "host_adaptive_pacing=true",
            79_872_000,
            None,
        ),
    ] {
        let (s, config) = stream(kib, link, kbps, settings);
        let chosen = pace(&s, &config, &packetizer, period, peer, route);
        assert_eq!(chosen.burst_bps, burst, "{kib} KiB {settings}");
        if settings != "host_adaptive_pacing=true" {
            assert_eq!(chosen.bps, bps, "{kib} KiB {settings}");
        }
    }
    // A client that moved may be on Wi-Fi now: its port's speed no longer counts.
    let (s, config) = stream(208, 1000, 25_000, "");
    s.roamed("198.51.100.4".parse().unwrap(), Instant::now());
    let moved = pace(&s, &config, &packetizer, period, peer, route);
    assert_eq!((moved.bps, moved.burst_bps), (79_872_000, None));
    // A loss latch keeps its own pace, whatever fits the buffer.
    let (s, config) = stream(208, 1000, 25_000, "");
    s.configure_remembered_keyframe_loss(true, true);
    assert!(s.keyframe_loss_active() || s.automatic_pacing_enabled());
    assert_eq!(
        pace(&s, &config, &packetizer, period, peer, route).burst_bps,
        None
    );
}

/// An 8 Mbps stream stays on the inline sender, which used to spread even these pictures at the
/// small-buffer cap.
#[test]
fn a_low_bitrate_picture_skips_the_small_buffer_cap_and_a_recovery_waits_for_it() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_nanos(16_666_667);
    let peer: SocketAddr = "192.0.2.9:47998".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    let session = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            bitrate_kbps: 8_000,
            client_recv_buf_kib: 208,
            pyrowave_client_link_mbps: 1000,
            ..Default::default()
        },
    );
    session
        .bitrate
        .store(8_000, std::sync::atomic::Ordering::Release);
    let config = Config::default();
    let guard = configure(&session, &config);
    session.configure_keyframe_loss(guard);
    let chosen = pace(&session, &config, &packetizer, period, peer, route);
    let (cap, burst) = (chosen.bps, chosen.burst_bps.unwrap());
    assert!(!network_pacing::paced(cap, chosen.needed), "stays inline");
    assert!(burst > cap);

    let now = Instant::now();
    let mut pacer = network_pacing::Pacer::new(now);
    let mut recv_burst = network_pacing::RecvBurst::new(208, now);
    let wire = network_pacing::frame_wire_bytes(
        &packetizer,
        16_000,
        network_pacing::overhead(false),
        false,
        butterpollo_media_policy::pyrowave::BASE_FRAME_HEADER_BYTES,
    );
    let (bps, capped) = picture_pace(
        &session,
        chosen,
        chosen.burst_bps,
        Some(wire),
        (5, false),
        now,
        &mut recv_burst,
        &mut pacer,
    );
    assert_eq!((bps, capped), (burst, Some(cap)));
    pacer.sent(now, wire as usize, 0, false, bps);
    recv_burst.sent(now, wire as usize, 0, false, capped);
    let at_the_cap = Duration::from_secs_f64(wire as f64 * 8. / cap as f64);
    assert!(pacer.due() < now + at_the_cap / 2);

    // A recovery picture keeps the cap and starts where it did before bursts.
    let (bps, capped) = picture_pace(
        &session,
        chosen,
        None,
        Some(wire),
        (6, true),
        now,
        &mut recv_burst,
        &mut pacer,
    );
    assert!(bps <= cap);
    assert_eq!(capped, None);
    assert!(pacer.due() + Duration::from_micros(10) >= now + at_the_cap);
    // So does one whose size is not known when it starts.
    let unknown = picture_pace(
        &session,
        chosen,
        chosen.burst_bps,
        None,
        (7, false),
        now,
        &mut recv_burst,
        &mut pacer,
    );
    assert_eq!(unknown.1, None);
}

/// A 40 Mbps conventional stream whose services see an internet play tunnel's inner
/// loopback: `configure` must classify it from the tunnel, not from the loopback address.
fn tunnelled_stream(
    fixture: &crate::state::test_support::Fixture,
    link_hint_mbps: u32,
) -> std::sync::Arc<Session> {
    tunnelled_stream_with_fec(fixture, link_hint_mbps, false)
}

fn tunnelled_stream_with_fec(
    fixture: &crate::state::test_support::Fixture,
    link_hint_mbps: u32,
    fec_gf16: bool,
) -> std::sync::Arc<Session> {
    let mut launch = fixture.launch(fixture.client(0), Role::Stream);
    launch.peer = "127.77.10.20".parse().unwrap();
    let session = Session::new(
        launch,
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            bitrate_kbps: 40_000,
            pyrowave_client_link_mbps: link_hint_mbps,
            fec_gf16,
            ..Default::default()
        },
    );
    session
        .bitrate
        .store(40_000, std::sync::atomic::Ordering::Release);
    session
}

fn pacing_packetizer() -> VideoPacketizer {
    VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    }
}

/// Astra: a tunnelled conventional stream rides this PC's WAN whatever local NIC the
/// client advertises. A 1 GbE or 2.5 GbE client link, followed by default, must not lift it
/// to the wired 800 Mbps ceiling (or 2 Gbps), and the loss controller must not compete with
/// adaptive pacing for the same stream.
#[test]
fn a_tunnelled_stream_keeps_the_wan_pace_over_a_fast_client_link() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "127.77.10.20:47998".parse().unwrap();
    let route = Link {
        bps: 10_000_000_000,
        wireless: false,
        ..Default::default()
    };
    for hint in [0, 1000, 2500] {
        let session = tunnelled_stream(&fixture, hint);
        let config = Config::default();
        let keyframe_loss = configure(&session, &config);
        session.configure_keyframe_loss(keyframe_loss);
        // Adaptive pacing owns the tunnelled stream; the loss latch does not compete.
        assert!(session.automatic_pacing_enabled(), "hint {hint}");
        assert!(!keyframe_loss, "hint {hint}");
        let pace = pace(&session, &config, &packetizer, period, peer, route);
        // Seeded at twice the encoder bitrate, held under the unmeasured-link Wi-Fi rate
        // (3x the bitrate), never the wired 800 Mbps to 2 Gbps ceiling.
        assert_eq!(pace.bps, 80_000_000, "hint {hint}");
        assert_eq!(
            pace.needed,
            network_pacing::video_wire_rate_bps_with_extra(
                &packetizer,
                40_000,
                period,
                false,
                session.config.fec_gf16,
                crate::video_send::TUNNEL_OVERHEAD,
            )
        );
        assert_eq!(pace.safe, 120_000_000, "hint {hint}");
        assert_eq!(
            preview_pace(&session, &config, &packetizer, period, peer, route).bps,
            pace.bps,
            "hint {hint}"
        );
        assert_eq!(
            session.automatic_pacing.lock().unwrap().snapshot()["ceiling_kbps"],
            120_000,
            "hint {hint}"
        );
        // An IDR or repair frame stays under the same WAN ceiling.
        assert_eq!(
            recovery_pace_with(
                &session,
                PacingConfig::from_config(&config, false),
                &packetizer,
                period,
                peer,
                route
            )
            .bps,
            80_000_000,
            "hint {hint}"
        );
    }
}

/// The same fast client link on a LAN stream keeps following it (2 Gbps on a 10 GbE host,
/// 800 Mbps on a 1 GbE host): only the tunnelled WAN classification changes pacing.
#[test]
fn a_lan_stream_still_follows_a_fast_client_link() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_secs_f64(1. / 60.);
    let config = Config::default();
    for (hint, host, expected) in [
        (2500, 10_000_000_000, 2_000_000_000),
        (2500, 1_000_000_000, 800_000_000),
        (0, 1_000_000_000, 800_000_000),
    ] {
        let session = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec: 1,
                bitrate_kbps: 40_000,
                pyrowave_client_link_mbps: hint,
                ..Default::default()
            },
        );
        session
            .bitrate
            .store(40_000, std::sync::atomic::Ordering::Release);
        let keyframe_loss = configure(&session, &config);
        session.configure_keyframe_loss(keyframe_loss);
        let route = Link {
            bps: host,
            wireless: false,
            ..Default::default()
        };
        let peer: SocketAddr = "198.51.100.20:47998".parse().unwrap();
        assert_eq!(
            pace(&session, &config, &packetizer, period, peer, route).bps,
            expected,
            "hint {hint} host {host}"
        );
    }
}

/// The keyframe after a picture this PC's adapter refused goes out at half the route's pace;
/// ordinary pictures and a fixed `packet_pacing` keep theirs.
#[test]
fn a_keyframe_after_a_refused_picture_goes_easy_on_the_adapter() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "198.51.100.20:47998".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    for (settings, before, after) in [
        ("", 800_000_000, 400_000_000),
        ("packet_pacing=300000", 300_000_000, 300_000_000),
    ] {
        let session = Session::new(
            fixture.launch(fixture.client(0), Role::Stream),
            butterpollo_media_policy::rtsp::Negotiated {
                codec: 1,
                bitrate_kbps: 40_000,
                ..Default::default()
            },
        );
        session
            .bitrate
            .store(40_000, std::sync::atomic::Ordering::Release);
        let config = Config::parse(settings).unwrap();
        let keyframe_loss = configure(&session, &config);
        session.configure_keyframe_loss(keyframe_loss);
        let recovery = || {
            recovery_pace_with(
                &session,
                PacingConfig::from_config(&config, false),
                &packetizer,
                period,
                peer,
                route,
            )
            .bps
        };
        assert_eq!(recovery(), before, "{settings}");
        session.send_refusal.refused(Instant::now());
        assert_eq!(recovery(), after, "{settings}");
        assert_eq!(
            pace(&session, &config, &packetizer, period, peer, route).bps,
            before,
            "{settings}"
        );
    }
}

/// Fixed `packet_pacing` keeps its manual cap, and `off` keeps software pacing disabled.
#[test]
fn tunnelled_pacing_preserves_manual_caps_and_disabled_software_pacing() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "127.77.10.20:47998".parse().unwrap();
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    for (settings, expected) in [
        ("packet_pacing=300000", 300_000_000),
        ("packet_pacing=off", 800_000_000),
    ] {
        let session = tunnelled_stream(&fixture, 2500);
        let config = Config::parse(settings).unwrap();
        let keyframe_loss = configure(&session, &config);
        session.configure_keyframe_loss(keyframe_loss);
        assert_eq!(
            pace(&session, &config, &packetizer, period, peer, route).bps,
            expected,
            "{settings}"
        );
        assert_eq!(
            preview_pace(&session, &config, &packetizer, period, peer, route).bps,
            expected,
            "{settings}"
        );
    }
}

/// An IPv4 tunnel loopback can ride an IPv6 punched outer path: recovery's wire budget must
/// count the outer family (IPv6's 86-byte headers) and tunnel sealing (40 bytes) rather than
/// the loopback's IPv4 or plain Ethernet headers.
#[test]
fn a_tunnelled_stream_budgets_for_its_outer_ipv6_path() {
    let fixture = crate::state::test_support::Fixture::new();
    let packetizer = pacing_packetizer();
    let period = Duration::from_secs_f64(1. / 60.);
    let peer: SocketAddr = "127.77.10.20:47998".parse().unwrap();
    assert_eq!(
        RouteScope::of(peer.ip()),
        RouteScope::Tunnelled,
        "an inner IPv4 loopback"
    );
    let route = Link {
        bps: 1_000_000_000,
        wireless: false,
        ..Default::default()
    };
    for fec_gf16 in [false, true] {
        let session = tunnelled_stream_with_fec(&fixture, 0, fec_gf16);
        assert_eq!(session.config.fec_gf16, fec_gf16);
        let config = Config::default();
        configure(&session, &config);
        let pacing = PacingConfig::from_config(&config, false);
        let budget = |outer_ipv6: bool| {
            select_with_outer(
                &session,
                pacing,
                &packetizer,
                period,
                peer,
                route,
                outer_ipv6,
                |base, _| base,
            )
            .needed
        };
        let ipv4 = budget(false);
        let ipv6 = budget(true);
        assert_eq!(
            ipv4,
            network_pacing::video_wire_rate_bps_with_extra(
                &packetizer,
                40_000,
                period,
                false,
                fec_gf16,
                crate::video_send::TUNNEL_OVERHEAD,
            ),
            "fec_gf16={fec_gf16}"
        );
        assert_eq!(
            ipv6,
            network_pacing::video_wire_rate_bps_with_extra(
                &packetizer,
                40_000,
                period,
                true,
                fec_gf16,
                crate::video_send::TUNNEL_OVERHEAD,
            ),
            "fec_gf16={fec_gf16}"
        );
        assert!(
            ipv6 > ipv4,
            "fec_gf16={fec_gf16}: IPv4 {ipv4} must not carry IPv6's outer headers"
        );
    }
}

/// Tunnel sealing adds exactly 40 bytes per wire packet to both conventional
/// and GF(2^16) demands. A one-second period keeps the bps arithmetic exact.
#[test]
fn tunnelled_wire_demand_adds_exactly_40_bytes_per_packet_for_both_fec_layouts() {
    let period = Duration::from_secs(1);
    let stream_kbps: u32 = 1_000;
    let packetizer = pacing_packetizer();
    let payload = (f64::from(stream_kbps) * 125. * period.as_secs_f64()).ceil() as usize;
    let conventional_packets: usize = packetizer
        .conventional_plan(payload)
        .layout
        .iter()
        .map(|(data, parity)| data + parity)
        .sum();
    let slice = butterpollo_media_policy::fec_gf16::slice_bytes(packetizer.packet_size).unwrap();
    let total_shards =
        (payload + butterpollo_media_policy::pyrowave::BASE_FRAME_HEADER_BYTES).div_ceil(slice);
    let gf16_packets: usize = butterpollo_media_policy::fec_gf16::plan(
        total_shards,
        butterpollo_media_policy::fec_gf16::Gf16Fec::of(&packetizer),
    )
    .unwrap()
    .iter()
    .map(|block| block.data + block.parity)
    .sum();
    for (fec_gf16, packets) in [(false, conventional_packets), (true, gf16_packets)] {
        let per_packet_extra = (packets * crate::video_send::TUNNEL_OVERHEAD * 8) as u64;
        let base = network_pacing::video_wire_rate_bps_for(
            &packetizer,
            stream_kbps,
            period,
            false,
            fec_gf16,
        );
        let tunnelled = network_pacing::video_wire_rate_bps_with_extra(
            &packetizer,
            stream_kbps,
            period,
            false,
            fec_gf16,
            crate::video_send::TUNNEL_OVERHEAD,
        );
        assert_eq!(
            tunnelled - base,
            per_packet_extra,
            "fec_gf16={fec_gf16}, packets={packets}: exactly 40 B/packet"
        );
        let frame_base = network_pacing::video_frame_wire_rate_bps(
            &packetizer,
            payload,
            period,
            false,
            fec_gf16,
        );
        let frame_tunnelled = network_pacing::video_frame_wire_rate_bps_with_extra(
            &packetizer,
            payload,
            period,
            false,
            fec_gf16,
            crate::video_send::TUNNEL_OVERHEAD,
        );
        assert_eq!(
            frame_tunnelled - frame_base,
            per_packet_extra,
            "frame fec_gf16={fec_gf16}: exactly 40 B/packet"
        );
    }
}

mod route_unavailable;
