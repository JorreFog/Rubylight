use super::*;
/// Twice the stream rate, on Linux four times.
fn default_refresh(stream: u32) -> Rate {
    Rate(stream * if cfg!(target_os = "linux") { 4 } else { 2 })
}

#[test]
fn advertised_limiter_flags_follow_manual_virtual_policy_and_fractional_limits() {
    for (text, virtual_display, expected) in [
        ("", false, (false, true, 0)),
        ("", true, (true, true, 0)),
        ("virtual_display_refresh=disabled", true, (false, false, 0)),
        (
            "frame_limiter_enable=true\nframe_limiter_fps_limit=59.94",
            false,
            (true, true, 59940),
        ),
        ("frame_limiter_enable=always", false, (true, true, 0)),
        ("frame_limiter_enable=auto", true, (true, true, 0)),
        ("frame_limiter_enable=false", true, (false, false, 0)),
        ("frame_limiter_enable=off", true, (false, false, 0)),
    ] {
        assert_eq!(
            advertised(&Config::parse(text).unwrap(), virtual_display),
            expected,
            "{text}"
        );
    }
}

#[test]
fn frame_limiter_off_disables_rtss_while_preserving_virtual_display_refresh() {
    for text in ["frame_limiter_enable=false", "frame_limiter_enable=off"] {
        let config = Config::parse(text).unwrap();
        assert_eq!(limiter_mode(&config), LimiterMode::Off, "{text}");
        let vdisp = Policy::resolve(&config, Rate(120_000), true, "game-provided", true)
            .unwrap()
            .with_vrr(&config, true, false);
        assert!(
            !vdisp.enabled,
            "{text} must disable RTSS on virtual displays"
        );
        assert_eq!(vdisp.provider, Provider::None, "{text}");
        assert_eq!(
            vdisp.display_rate,
            default_refresh(120_000),
            "{text} keeps the virtual display refresh"
        );
        let vrr = Policy::resolve(&config, Rate(120_000), true, "none", false)
            .unwrap()
            .with_vrr(&config, true, true);
        assert!(
            !vrr.enabled,
            "{text} must disable RTSS on VRR virtual displays"
        );
        assert_eq!(vrr.display_rate, Rate(1_000_000));
        let phys = Policy::resolve(&config, Rate(120_000), false, "game-provided", true).unwrap();
        assert!(
            !phys.enabled,
            "{text} must disable RTSS on physical monitors"
        );
    }
}
#[test]
fn automatic_capture_prefers_wgc_on_physical_and_virtual_displays() {
    for text in ["", "capture=", "capture=auto", "capture= Auto "] {
        let config = Config::parse(text).unwrap();
        let original = config.values.clone();
        for virtual_display in [false, true] {
            for generation in ["none", "game-provided"] {
                for rate in [Rate(59940), Rate(60000), Rate(120000)] {
                    for vrr in [false, true] {
                        let policy =
                            Policy::resolve(&config, rate, virtual_display, generation, false)
                                .unwrap()
                                .with_vrr(&config, virtual_display, vrr);
                        assert_eq!(policy.capture, "wgc", "{text}, {generation}");
                        assert_eq!(policy.rate, rate);
                    }
                }
            }
        }
        assert_eq!(config.values, original);
    }
}
#[test]
fn explicit_capture_choices_survive_virtual_display_and_framegen_policy() {
    for (setting, expected) in [
        ("ddx", "ddx"),
        (" DDX ", "ddx"),
        ("dda", "ddx"),
        (" DDA ", "ddx"),
        ("dxgi", "dxgi"),
        ("DXGI", "dxgi"),
        ("wgc", "wgc"),
        ("WGC", "wgc"),
        // Retired Vibepollo spelling resolves to plain WGC.
        ("wgcc", "wgc"),
        (" WGCC ", "wgc"),
        // Rubylight's own display driver pushes the frames.
        ("idd-push", "idd-push"),
        (" IDD-Push ", "idd-push"),
    ] {
        let config = Config::parse(&format!("capture={setting}")).unwrap();
        let original = config.values.clone();
        for virtual_display in [false, true] {
            for generation in ["none", "game-provided"] {
                for vrr in [false, true] {
                    let policy =
                        Policy::resolve(&config, Rate(59940), virtual_display, generation, true)
                            .unwrap()
                            .with_vrr(&config, virtual_display, vrr);
                    assert_eq!(policy.capture, expected, "{setting}, {generation}");
                }
            }
        }
        assert_eq!(config.values, original);
    }
}
#[test]
fn vrr_virtual_display_uses_fixed_1000_hz_without_changing_stream_rate() {
    let c = Config::default();
    let p = Policy::resolve(&c, Rate(119880), true, "none", false)
        .unwrap()
        .with_vrr(&c, true, true);
    assert_eq!(p.display_rate, Rate(1_000_000));
    assert_eq!(p.rate, Rate(119880));
    assert_eq!(p.capture, "wgc");
    let c = Config::parse("virtual_display_refresh=disabled\ncapture=ddx").unwrap();
    let p = Policy::resolve(&c, Rate(119880), true, "none", false)
        .unwrap()
        .with_vrr(&c, true, true);
    assert_eq!(p.display_rate, Rate(119880));
    assert_eq!(p.capture, "ddx");
    let c = Config::parse("virtual_display_refresh=fixed-1000-hz").unwrap();
    let p = Policy::resolve(&c, Rate(59940), false, "none", false)
        .unwrap()
        .with_vrr(&c, false, true);
    assert_eq!(p.display_rate, Rate(59940));
}
#[test]
fn vrr_respects_explicit_480_hz_virtual_display_refresh() {
    for value in ["480hz", "480", "fixed-480hz", "8x"] {
        let c = Config::parse(&format!("virtual_display_refresh={value}")).unwrap();
        let p = Policy::resolve(&c, Rate(120_000), true, "none", false)
            .unwrap()
            .with_vrr(&c, true, true);
        assert_eq!(p.display_rate, Rate(480_000), "{value}");
        assert_eq!(p.rate, Rate(120_000), "{value}");
        assert_eq!(p.capture, "wgc", "{value}");
    }
}
#[test]
fn a_device_display_mode_keeps_the_streams_limiter_rate() {
    for (setting, limit) in [("", 116_000), ("frame_limiter_fps_limit=58", 58_000)] {
        for (mode, display) in [
            ("legacy", 120_000),
            ("enabled", 240_000),
            ("fixed-1000hz", 1_000_000),
            ("disabled", 60_000),
        ] {
            let c = Config::parse(&format!("{setting}\nvirtual_display_refresh={mode}")).unwrap();
            for virtual_display in [false, true] {
                let mut p =
                    Policy::resolve(&c, Rate(116_000), virtual_display, "none", false).unwrap();
                p.display_rate = display_rate(Rate(60_000), virtual_display, virtual_refresh(&c));
                assert_eq!(p.rate, Rate(limit));
                assert_eq!(
                    p.display_rate,
                    Rate(if virtual_display { display } else { 60_000 })
                );
                let p = p.with_vrr(&c, virtual_display, true);
                assert_eq!(p.rate, Rate(limit));
                assert_eq!(p.rate.rational(), (limit / 1000, 1));
                assert_eq!(
                    p.display_rate,
                    Rate(if virtual_display && mode != "disabled" {
                        1_000_000
                    } else {
                        60_000
                    })
                );
            }
        }
    }
}
#[test]
fn quoted_frame_rates_are_read_like_the_console_shows_them() {
    assert_eq!(Rate::parse("\"59.94\"").unwrap(), Rate(59940));
    assert_eq!(Rate::parse(" \" 120 \" ").unwrap(), Rate(120_000));
    assert!(Rate::parse("\"59.9400\"").is_err());
    let c = Config::parse(
        "frame_limiter_enable=true\nframe_limiter_provider=rtss\nframe_limiter_fps_limit=\"30\"",
    )
    .unwrap();
    assert_eq!(advertised(&c, false), (true, true, 30_000));
    let p = Policy::resolve(&c, Rate(60_000), false, "none", false).unwrap();
    assert_eq!(p.rate, Rate(30_000));
    let c =
        Config::parse("dd_refresh_rate_option=manual\ndd_manual_refresh_rate=\"119.88\"").unwrap();
    assert_eq!(
        crate::display_policy::display_request_rate(&c, 1920, 1080, Rate(60_000), false, false)
            .unwrap()
            .refresh,
        Some(119_880)
    );
}
#[test]
fn fractional_rate_round_trip_and_bounds() {
    assert_eq!(Rate::parse("59.940").unwrap().rational(), (2997, 50));
    assert_eq!(Rate::parse("119.880").unwrap().rounded(), 120);
    assert_eq!(Rate(0).rational(), (0, 1));
    for bad in [
        "NaN",
        "-1",
        "1000.001",
        "59.9400",
        "1e2",
        "1.2.3",
        "4294967296",
    ] {
        assert!(Rate::parse(bad).is_err());
    }
}
#[test]
fn inherited_framegen_keeps_explicit_capture_and_sync_contract() {
    let mut c = Config::parse(
        "capture=ddx\nrtss_frame_limit_type=back_edge_sync\nrtss_allow_virtual_display_override=1",
    )
    .unwrap();
    // Explicit global `rtss_frame_limit_type` takes precedence over virtual-display auto-selection (Rubylight#144).
    let p = Policy::resolve(&c, Rate(59940), true, "game-provided", false).unwrap();
    assert_eq!(p.display_rate, default_refresh(59_940));
    assert_eq!(p.sync_limiter, 2);
    assert!(!p.automatic_sync);
    assert_eq!(p.capture, "ddx");
    c.values
        .insert("virtual_display_refresh".into(), "enabled".into());
    assert_eq!(
        Policy::resolve(&c, Rate(59940), true, "game-provided", false)
            .unwrap()
            .display_rate,
        Rate(239_760)
    );
}

#[test]
fn explicit_global_rtss_sync_mode_overrides_virtual_display_auto() {
    // Explicit Front edge sync stays Front edge sync even on an NVIDIA virtual display (Rubylight#144).
    let fes = Config::parse("rtss_frame_limit_type=front edge sync").unwrap();
    let p = Policy::resolve(&fes, Rate(60_000), true, "none", false).unwrap();
    assert!(!p.automatic_sync);
    assert_eq!(p.clone().for_gpu(true).sync_limiter, SYNC_FRONT_EDGE);
    assert_eq!(p.for_gpu(false).sync_limiter, SYNC_FRONT_EDGE);

    // Explicit Asynchronous stays Async (0) even on a virtual display (nightjar#275).
    let async_cfg = Config::parse("rtss_frame_limit_type=async").unwrap();
    let p = Policy::resolve(&async_cfg, Rate(60_000), true, "none", false).unwrap();
    assert!(!p.automatic_sync);
    assert_eq!(p.clone().for_gpu(true).sync_limiter, 0);
    assert_eq!(p.for_gpu(false).sync_limiter, 0);

    // Explicit "auto" (or unset) keeps automatic Reflex on NVIDIA and Front edge sync on AMD.
    for text in ["", "rtss_frame_limit_type=auto"] {
        let auto_cfg = Config::parse(text).unwrap();
        let p = Policy::resolve(&auto_cfg, Rate(60_000), true, "none", false).unwrap();
        assert!(p.automatic_sync, "{text:?}");
        assert_eq!(p.clone().for_gpu(true).sync_limiter, SYNC_REFLEX);
        assert_eq!(p.for_gpu(false).sync_limiter, SYNC_FRONT_EDGE);
    }
}
/// A display mode's refresh ends at 1000 Hz (`Config`'s display-mode limits). Twice or four
/// times a faster stream's rate asked for more, and the stream did not start.
#[test]
fn a_multiple_of_the_stream_rate_stops_at_1000_hz() {
    use VirtualRefresh::{Disabled, Enabled, Legacy, Vrr};
    for (rate, mode, display) in [
        (60_000, Legacy, 120_000),
        (240_000, Legacy, 480_000),
        (500_000, Legacy, 1_000_000),
        (540_000, Legacy, 1_000_000),
        (60_000, Enabled, 240_000),
        (250_000, Enabled, 1_000_000),
        (360_000, Enabled, 1_000_000),
        (540_000, Vrr, 1_000_000),
        (540_000, Disabled, 540_000),
    ] {
        assert_eq!(
            display_rate(Rate(rate), true, mode),
            Rate(display),
            "{rate} {mode:?}"
        );
        // A monitor keeps the stream's rate.
        assert_eq!(display_rate(Rate(rate), false, mode), Rate(rate));
    }
    // The default, through the policy a stream gets.
    let c = Config::default();
    let p = Policy::resolve(&c, Rate(540_000), true, "none", false).unwrap();
    assert_eq!(p.display_rate, Rate(1_000_000));
}
/// The automatic cap of a virtual display follows the display's refresh; one the user asked
/// for, a monitor's and a virtual display left at the stream's rate do not.
#[test]
fn only_the_automatic_virtual_display_cap_follows_the_display() {
    let resolve = |text: &str, virtual_display: bool| {
        let c = Config::parse(text).unwrap();
        Policy::resolve(&c, Rate(60_000), virtual_display, "none", false).unwrap()
    };
    let automatic = resolve("", true);
    assert!(automatic.enabled && automatic.follows_display);
    let with_rate = resolve("frame_limiter_fps_limit=59.94", true);
    assert!(with_rate.enabled && with_rate.follows_display);
    let asked_for = resolve("frame_limiter_enable=true", true);
    assert!(asked_for.enabled && !asked_for.follows_display);
    let off = resolve("virtual_display_refresh=disabled", true);
    assert!(!off.enabled && !off.follows_display);
    let monitor = resolve("", false);
    assert!(!monitor.enabled && !monitor.follows_display);
    let monitor_asked = resolve("frame_limiter_enable=true", false);
    assert!(monitor_asked.enabled && !monitor_asked.follows_display);
}
/// A host without RTSS (or with `frame_limiter_provider = none`) does not report an automatic
/// virtual-display cap nothing applies; the display's refresh paces the game instead. A cap the
/// user asked for keeps failing visibly.
#[test]
fn only_an_available_provider_keeps_the_automatic_cap() {
    let resolve = |text: &str, virtual_display: bool, available: bool| {
        let c = Config::parse(text).unwrap();
        Policy::resolve(&c, Rate(144_000), virtual_display, "none", false)
            .unwrap()
            .with_provider_available(available)
    };
    let automatic = resolve("virtual_display_refresh=1000hz", true, false);
    assert!(!automatic.enabled && !automatic.follows_display);
    let with_rtss = resolve("virtual_display_refresh=1000hz", true, true);
    assert!(with_rtss.enabled && with_rtss.follows_display);
    // `frame_limiter_enable` is the user's own cap: it stays and says it was not applied.
    let asked = resolve(
        "frame_limiter_enable=true\nvirtual_display_refresh=1000hz",
        true,
        false,
    );
    assert!(asked.enabled && !asked.follows_display);
    // A monitor stream has no automatic cap to stand down.
    let monitor = resolve("", false, false);
    assert!(!monitor.enabled && !monitor.follows_display);
}
/// A cap needs a display at one and a half times its rate or more: the modes the host sets
/// (twice, four times, 1000 Hz) leave room, a game's own 60 Hz mode under a 60 fps cap none.
#[test]
fn a_cap_suits_only_a_display_well_above_it() {
    let cap = Rate(60_000);
    for display in [1_000_000, 240_000, 120_000, 119_880, 90_000] {
        assert!(cap_suits_display(cap, Rate(display)), "{display}");
    }
    for display in [89_999, 75_000, 60_000, 59_000, 30_000] {
        assert!(!cap_suits_display(cap, Rate(display)), "{display}");
    }
    // A 120 fps stream on a display a game set to 120 or 144 Hz.
    assert!(!cap_suits_display(Rate(120_000), Rate(144_000)));
    assert!(cap_suits_display(Rate(120_000), Rate(240_000)));
    // The largest rates do not overflow.
    assert!(!cap_suits_display(Rate(u32::MAX), Rate(u32::MAX)));
}
/// Reflex came back with NVENC: an NVIDIA stream that syncs RTSS itself uses Reflex, and a
/// chosen Reflex mode holds on NVIDIA and becomes front edge sync elsewhere.
#[test]
fn rtss_reflex_follows_the_streams_gpu() {
    let auto = Config::default();
    let p = Policy::resolve(&auto, Rate(60_000), true, "none", false).unwrap();
    assert!(p.automatic_sync);
    assert_eq!(p.clone().for_gpu(true).sync_limiter, SYNC_REFLEX);
    assert_eq!(p.for_gpu(false).sync_limiter, SYNC_FRONT_EDGE);
    // A monitor stream without frame generation keeps the configured mode.
    let p = Policy::resolve(&auto, Rate(60_000), false, "none", false).unwrap();
    assert!(!p.automatic_sync);
    assert_eq!(p.for_gpu(true).sync_limiter, 0);
    for spelling in ["nvidia-reflex", "nvidia reflex", "Reflex"] {
        let c = Config::parse(&format!("rtss_frame_limit_type={spelling}")).unwrap();
        let p = Policy::resolve(&c, Rate(60_000), false, "none", false).unwrap();
        assert_eq!(p.sync_limiter, SYNC_REFLEX);
        assert_eq!(p.clone().for_gpu(true).sync_limiter, SYNC_REFLEX);
        assert_eq!(p.for_gpu(false).sync_limiter, SYNC_FRONT_EDGE);
    }
    // An explicit mode is kept on virtual displays too.
    let c = Config::parse("rtss_frame_limit_type=back-edge-sync").unwrap();
    let p = Policy::resolve(&c, Rate(60_000), true, "none", false).unwrap();
    assert_eq!(p.for_gpu(true).sync_limiter, 2);
}
#[test]
fn virtual_refresh_reads_vibepollo_spellings() {
    for (value, mode) in [
        ("2x", VirtualRefresh::Legacy),
        ("fixed_2x", VirtualRefresh::Legacy),
        ("480hz", VirtualRefresh::Hz480),
        ("480", VirtualRefresh::Hz480),
        ("fixed-480hz", VirtualRefresh::Hz480),
        ("8x", VirtualRefresh::Hz480),
        ("No", VirtualRefresh::Disabled),
        ("disable", VirtualRefresh::Disabled),
        ("smoother", VirtualRefresh::Enabled),
        ("1000hz", VirtualRefresh::Vrr),
        ("sideways", DEFAULT_VIRTUAL_REFRESH),
    ] {
        let c = Config::parse(&format!("virtual_display_refresh={value}")).unwrap();
        assert_eq!(virtual_refresh(&c), mode, "{value}");
    }
    assert_eq!(virtual_refresh(&Config::default()), DEFAULT_VIRTUAL_REFRESH);
    let default = Policy::resolve(&Config::default(), Rate(60_000), true, "none", false).unwrap();
    assert_eq!(default.display_rate, default_refresh(60_000));
    let c = Config::parse("virtual_display_refresh=fixed-2x").unwrap();
    let p = Policy::resolve(&c, Rate(60000), true, "none", false).unwrap();
    assert_eq!(p.display_rate, Rate(120000));
    let c480 = Config::parse("virtual_display_refresh=480hz").unwrap();
    let p480 = Policy::resolve(&c480, Rate(60_000), true, "none", false).unwrap();
    assert_eq!(p480.display_rate, Rate(480_000));
    assert!(p480.enabled && p480.follows_display);
    assert_eq!(
        display_rate(Rate(60_000), false, VirtualRefresh::Hz480),
        Rate(60_000)
    );
    assert_eq!(advertised(&c480, true), (true, true, 0));
    let unsupported = Config::parse("virtual_display_refresh=120hz").unwrap();
    assert_eq!(virtual_refresh(&unsupported), DEFAULT_VIRTUAL_REFRESH);
}

#[test]
fn rate_144hz_policy_resolves_exact_integer_cap_and_display_refresh() {
    let stream = Rate::from_client(144);
    assert_eq!(stream, Rate(144_000));
    assert_eq!(stream.rational(), (144, 1));
    assert_eq!(stream.rounded(), 144);

    let defaults = Config::default();
    let vdd = Policy::resolve(&defaults, stream, true, "none", false).unwrap();
    assert!(vdd.enabled);
    assert!(vdd.follows_display);
    assert_eq!(vdd.rate, Rate(144_000));
    assert_eq!(vdd.rate.rational(), (144, 1));
    assert_eq!(vdd.display_rate, default_refresh(144_000));
    assert!(cap_suits_display(vdd.rate, vdd.display_rate));
    assert_eq!(vdd.clone().for_gpu(false).sync_limiter, SYNC_FRONT_EDGE);
    assert_eq!(vdd.clone().for_gpu(true).sync_limiter, SYNC_REFLEX);

    // VRR virtual display raises refresh to 1000 Hz while keeping the 144/1 cap.
    let vrr = vdd.clone().with_vrr(&defaults, true, true);
    assert_eq!(vrr.display_rate, Rate(1_000_000));
    assert_eq!(vrr.rate.rational(), (144, 1));
    assert!(cap_suits_display(vrr.rate, vrr.display_rate));

    // An explicit async choice selects SyncLimiter=0 cleanly.
    let async_cfg = Config::parse("rtss_frame_limit_type=async").unwrap();
    let async_vdd = Policy::resolve(&async_cfg, stream, true, "none", false)
        .unwrap()
        .for_gpu(false);
    assert_eq!(async_vdd.rate.rational(), (144, 1));
    assert_eq!(async_vdd.sync_limiter, 0);

    // At 144 Hz display refresh (physical or 144 Hz mode), a 144 fps cap stands down so display
    // V-Sync paces frames without drifting against RTSS.
    assert!(!cap_suits_display(Rate(144_000), Rate(144_000)));
}

mod queue_clamp_tests {
    use super::super::*;

    #[test]
    fn engages_at_high_gpu_load_when_rendered_fps_dips_below_nominal() {
        let nominal = Rate(120_000);
        // Exactly at 97% GPU busy and at/below 96% of nominal engages at 97% of rendered FPS.
        assert_eq!(
            queue_clamp_rate(nominal, 115_200, Some(97)),
            Some(Rate(111_744))
        );
        assert_eq!(
            queue_clamp_rate(nominal, 90_000, Some(99)),
            Some(Rate(87_300))
        );
        // Floor clamp at 30_000 millihz even when 97% of rendered FPS would be lower.
        assert_eq!(
            queue_clamp_rate(nominal, 30_500, Some(98)),
            Some(Rate(30_000))
        );
        assert_eq!(
            queue_clamp_rate(nominal, 30_000, Some(97)),
            Some(Rate(30_000))
        );
    }

    #[test]
    fn returns_none_without_gpu_saturation_or_sustainable_dip() {
        let nominal = Rate(120_000);
        assert_eq!(queue_clamp_rate(nominal, 90_000, None), None);
        assert_eq!(queue_clamp_rate(nominal, 90_000, Some(96)), None);
        assert_eq!(queue_clamp_rate(nominal, 90_000, Some(92)), None);
        // Above 96% of nominal or at/above 97% headroom threshold stays unclamped.
        assert_eq!(queue_clamp_rate(nominal, 115_201, Some(99)), None);
        assert_eq!(queue_clamp_rate(nominal, 116_400, Some(99)), None);
        // Below 30 fps (e.g. menu/loading screen) does not clamp.
        assert_eq!(queue_clamp_rate(nominal, 29_999, Some(100)), None);
        // Nominal <= 30 fps leaves no room above the 30 fps floor.
        assert_eq!(queue_clamp_rate(Rate(30_000), 30_000, Some(100)), None);
    }

    #[test]
    fn step_holds_across_hysteresis_band_and_restores_nominal_when_headroom_returns() {
        let nominal = Rate(120_000);
        // Engage from unclamped state.
        let clamped = queue_clamp_step(nominal, None, 90_000, Some(98)).unwrap();
        assert_eq!(clamped, Rate(87_300));
        // Holding at our own cap with GPU busy in 93..=96% or >=97% does not spiral or flap.
        assert_eq!(
            queue_clamp_step(nominal, Some(clamped), 87_300, Some(95)),
            Some(clamped)
        );
        assert_eq!(
            queue_clamp_step(nominal, Some(clamped), 87_300, Some(98)),
            Some(clamped)
        );
        // Further sustainable GPU-bound drop tightens the cap.
        let tighter = queue_clamp_step(nominal, Some(clamped), 70_000, Some(99)).unwrap();
        assert_eq!(tighter, Rate(67_900));
        // Headroom returns via GPU busy < 93, missing telemetry, or rendered >= 97% of nominal.
        assert_eq!(
            queue_clamp_step(nominal, Some(tighter), 68_000, Some(92)),
            None
        );
        assert_eq!(queue_clamp_step(nominal, Some(tighter), 68_000, None), None);
        assert_eq!(
            queue_clamp_step(nominal, Some(tighter), 116_400, Some(96)),
            None
        );
        assert_eq!(
            queue_clamp_step(nominal, Some(tighter), 20_000, Some(99)),
            None
        );
    }
}
