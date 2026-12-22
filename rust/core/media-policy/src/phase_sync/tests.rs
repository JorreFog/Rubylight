use super::*;

fn report(period_ns: u32, lead_ns: i32) -> Vec<u8> {
    Report {
        frames: 60,
        period_ns,
        lead_ns,
        spread_ns: 200_000,
    }
    .encode()
    .to_vec()
}

#[test]
fn nominal_until_the_first_report() {
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    let nominal = Duration::from_nanos(8_333_333);
    assert!(!sync.locked(now));
    assert_eq!(sync.interval(now, nominal), None);
}

#[test]
fn follows_the_client_period_and_lets_go_after_the_timeout() {
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    let nominal = Duration::from_nanos(8_333_333);
    // A client whose 120 Hz is a little slower than the host's, at the target margin.
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    assert!(sync.on_payload(now, &report(8_334_000, lead)).is_some());
    assert!(sync.locked(now));
    assert_eq!(
        sync.interval(now, nominal),
        Some(Duration::from_nanos(8_334_000))
    );
    // Still locked just before the timeout, released at it.
    let later = now + PhaseSync::TIMEOUT;
    assert!(sync.locked(later - Duration::from_millis(1)));
    assert!(!sync.locked(later));
    assert_eq!(sync.interval(later, nominal), None);
}

#[test]
fn keeps_the_stream_rate_the_user_chose() {
    let now = Instant::now();
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    // 60 fps to a 120 Hz phone: every second refresh, not 120 fps.
    let mut sync = PhaseSync::default();
    sync.on_payload(now, &report(8_334_000, lead));
    assert_eq!(
        sync.interval(now, Duration::from_nanos(16_666_667)),
        Some(Duration::from_nanos(16_668_000))
    );
    // 120 fps to a 60 Hz phone, and 90 fps to a 120 Hz phone: no lock.
    let mut sync = PhaseSync::default();
    sync.on_payload(now, &report(16_666_667, lead));
    assert_eq!(sync.interval(now, Duration::from_nanos(8_333_333)), None);
    let mut sync = PhaseSync::default();
    sync.on_payload(now, &report(8_333_333, lead));
    assert_eq!(sync.interval(now, Duration::from_nanos(11_111_111)), None);
}

#[test]
fn a_game_capped_at_the_stream_rate_is_claimed_as_it_arrives() {
    // A Shield TV at 60 Hz, a game capped at 60 fps by RTSS: the lock held its frames for
    // the client's refresh, up to 12 ms as the clocks drifted, and the game's present to
    // the TV's render took 8-11 ms longer at the median while it held. The lock now
    // always stands aside for such a source.
    let now = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    // Frames a refresh early at the client: the plain lock would hold them.
    let early = (SIXTY / 2) as i32;
    let capped = |frames: usize, picture: u64, mean: u64| {
        let mut sync = PhaseSync::default();
        let (picture, mean) = (Duration::from_nanos(picture), Duration::from_nanos(mean));
        for _ in 0..frames {
            sync.set_source(Some(picture), Some(mean), sixty);
        }
        sync.on_payload(now, &report(SIXTY as u32, early));
        sync
    };
    let mut sync = capped(30, SIXTY, SIXTY);
    assert!(sync.standing_aside());
    assert_eq!(sync.interval(now, sixty), None);
    assert_eq!(sync.aside_changed(), Some(true));
    assert_eq!(sync.aside_changed(), None);
    // A slower game too (50 fps at 60), one whose median the capture reads fast, and one
    // on a 144 Hz desktop (pictures 13.9 and 20.8 ms apart).
    for (picture, mean) in [
        (20_000_000, 20_000_000),
        (SIXTY * 15 / 16, SIXTY),
        (13_888_889, SIXTY),
    ] {
        assert_eq!(capped(30, picture, mean).interval(now, sixty), None);
    }
    // Not before the source has held for 30 frames: the hold is never kept on purpose.
    assert!(capped(29, SIXTY, SIXTY).interval(now, sixty).unwrap() > sixty);
    assert!(capped(30, SIXTY, SIXTY).standing_aside());
    // A faster source keeps the lock: the host takes a later picture, not an older one.
    // A 64 fps game at 60 fps as well, whose mean is faster than the stream's.
    assert!(capped(30, GAME, GAME).interval(now, sixty).is_some());
    let fast = SIXTY * 15 / 16;
    assert!(capped(30, fast, fast).interval(now, sixty).is_some());
    // Nor without a lock.
    let mut sync = PhaseSync::default();
    for _ in 0..30 {
        sync.set_source(Some(sixty), Some(sixty), sixty);
    }
    assert!(!sync.standing_aside());
}

#[test]
fn the_lock_starts_over_when_it_steers_again() {
    // While it stands aside the lock keeps taking reports, and with frames a refresh
    // early that it no longer steers, its correction ran to its clamp within seconds:
    // back in charge, it would have moved frames through the client's refresh at about
    // 10 ms a second. It starts over instead, and only after the source has left the
    // stream rate for 120 frames, so a source near the threshold does not restart it on
    // every flicker.
    let mut now = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    let mut sync = PhaseSync::default();
    for _ in 0..30 {
        sync.set_source(Some(sixty), Some(sixty), sixty);
    }
    for _ in 0..40 {
        sync.on_payload(now, &report(SIXTY as u32, (SIXTY / 2) as i32));
        assert_eq!(sync.interval(now, sixty), None);
        now += Duration::from_millis(500);
    }
    assert_eq!(sync.aside_changed(), Some(true));
    // 144 fps content: the host can take earlier pictures again.
    let content = Duration::from_nanos(6_944_444);
    for _ in 1..PhaseSync::LEAVE_RATE_FRAMES {
        sync.set_source(Some(content), Some(content), sixty);
        assert_eq!(sync.interval(now, sixty), None);
    }
    assert_eq!(sync.aside_changed(), None);
    sync.set_source(Some(content), Some(content), sixty);
    assert_eq!(sync.interval(now, sixty), None, "locking again");
    assert_eq!(sync.aside_changed(), None);
    assert!(sync.reporting(now));
    // Frames at the margin: the client's own period, with no correction left over.
    let margin = PhaseLock::DEFAULT_MARGIN_NS as i32;
    sync.on_payload(now, &report(SIXTY as u32, margin));
    assert_eq!(sync.interval(now, sixty), Some(sixty));
    assert_eq!(sync.aside_changed(), Some(false));
}

#[test]
fn the_lock_outlasts_a_still_picture_but_not_a_client_that_went_quiet() {
    let start = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    let mut sync = PhaseSync::default();
    // The client reports only while frames keep coming, and a still picture is
    // sent again just twice a second.
    sync.on_payload(
        start,
        &report(SIXTY as u32, PhaseLock::DEFAULT_MARGIN_NS as i32),
    );
    let mut now = start;
    for _ in 0..120 {
        now += Duration::from_millis(500);
        sync.resent(now);
    }
    assert_eq!(sync.interval(now, sixty), Some(sixty));
    // It moves again, but no report comes.
    now += PhaseSync::TIMEOUT + Duration::from_millis(1);
    assert_eq!(sync.interval(now, sixty), None);
    // A resend does not bring back a lock that ran out.
    sync.resent(now);
    assert!(!sync.reporting(now));
}

#[test]
fn a_report_made_of_resends_keeps_the_lock_and_teaches_it_nothing() {
    let mut now = Instant::now();
    let half_second = Duration::from_millis(500);
    let sixty = Duration::from_nanos(SIXTY);
    let margin = report(SIXTY as u32, PhaseLock::DEFAULT_MARGIN_NS as i32);
    let early = report(SIXTY as u32, (SIXTY / 2) as i32);
    let mut sync = PhaseSync::default();
    sync.on_payload(now, &margin);
    // A blinking caret for half a minute: most frames of a report are resends.
    for _ in 0..60 {
        now += half_second;
        for ago in 0..20 {
            sync.resent(now - Duration::from_millis(20) * ago);
        }
        assert!(sync.on_payload(now, &early).is_some());
        assert_eq!(sync.interval(now, sixty), Some(sixty));
    }
    // A few among the 60 frames of a report do not hide what the others say,
    // nor do those of a still picture before the frames it covers.
    for (resends, ago) in [(7, 0), (20, 600)] {
        now += half_second * 2;
        for _ in 0..resends {
            sync.resent(now - Duration::from_millis(ago));
        }
        sync.on_payload(now, &early);
        assert!(
            sync.interval(now, sixty).unwrap() > sixty,
            "{resends} resends"
        );
        sync.reset();
        sync.on_payload(now, &margin);
    }
}

#[test]
fn a_lower_client_refresh_never_slows_the_stream() {
    // An LTPO panel resting at 60, 48, 30 or 24 Hz reports that rate, not its top
    // one. A 120 fps stream is no whole number of those refreshes: no lock, so the
    // host keeps 120 fps instead of dropping to 60, 40 or 20.
    let now = Instant::now();
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    let nominal = Duration::from_nanos(8_333_333);
    for hz in [60, 48, 40, 30, 24] {
        let mut sync = PhaseSync::default();
        assert!(
            sync.on_payload(now, &report(1_000_000_000 / hz, lead))
                .is_some()
        );
        assert_eq!(sync.interval(now, nominal), None, "{hz} Hz");
    }
    // Whatever the phase correction asks for, a locked interval stays within half
    // to twice the stream period: 60 to 240 fps for a 120 fps stream.
    for (period, stream) in [
        (8_334_000, 8_333_333u64),
        (4_166_667, 8_333_333),
        (8_334_000, 16_666_667),
    ] {
        for lead in [-(period as i32) / 2, 0, period as i32 / 2] {
            let mut sync = PhaseSync::default();
            sync.on_payload(now, &report(period, lead));
            for _ in 0..200 {
                let interval = sync.interval(now, Duration::from_nanos(stream)).unwrap();
                assert!(interval.as_nanos() as u64 >= stream / 2);
                assert!(interval.as_nanos() as u64 <= stream * 2);
            }
        }
    }
}

const SIXTY: u64 = 16_666_667;
const GAME: u64 = 8_333_333;

/// The interval after a report with frames at the client's latch (below the margin),
/// once the source has given `frames` frames of (median, mean) picture intervals in
/// turn: longer when frames move a picture later, shorter when the lock asks for
/// earlier ones.
fn after_frames_at_the_latch(
    client_ns: u64,
    stream_ns: u64,
    pictures: &[(u64, u64)],
    frames: usize,
) -> Duration {
    let now = Instant::now();
    let nominal = Duration::from_nanos(stream_ns);
    let mut sync = PhaseSync::default();
    for frame in 0..frames {
        let (picture, mean) = pictures[frame % pictures.len()];
        let (picture, mean) = (Duration::from_nanos(picture), Duration::from_nanos(mean));
        sync.set_source(Some(picture), Some(mean), nominal);
    }
    sync.on_payload(now, &report(client_ns as u32, 0));
    sync.interval(now, nominal).unwrap()
}

#[test]
fn a_game_at_twice_the_stream_rate_never_asks_for_earlier_frames() {
    // The host takes every second picture of a 120 fps game at 60 fps and cannot take
    // the one before, so frames below the margin go a picture later instead of asking
    // for shorter intervals that never bring them earlier: on a 60 Hz client, and a
    // 240 Hz source at 120 fps on a 120 Hz client. Every third picture of a 180 fps
    // source moves the same way.
    let sixty = Duration::from_nanos(SIXTY);
    assert!(after_frames_at_the_latch(SIXTY, SIXTY, &[(GAME, GAME)], 30) > sixty);
    let desktop = [(4_166_667, 4_166_667)];
    assert!(after_frames_at_the_latch(GAME, GAME, &desktop, 30) > Duration::from_nanos(GAME));
    assert!(after_frames_at_the_latch(SIXTY, SIXTY, &[(5_555_556, 5_555_556)], 30) > sixty);
    // Not before the source has held for 30 frames, nor on the host's own grid.
    assert!(after_frames_at_the_latch(SIXTY, SIXTY, &[(GAME, GAME)], 29) < sixty);
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    sync.set_source(None, None, sixty);
    sync.on_payload(now, &report(SIXTY as u32, 0));
    assert!(sync.interval(now, sixty).unwrap() < sixty);
}

#[test]
fn a_source_the_host_can_take_earlier_pictures_of_keeps_the_plain_lock() {
    // The pacer takes the picture before whenever it came at least 3/4 of a stream
    // interval after the last claim: 144 fps content at 60 fps (2.4 pictures a frame),
    // 120 fps content at 90 fps on a 90 Hz client, and 240 Hz content at 60 fps (4
    // pictures a frame), and 125 fps content at 120 fps (its median and mean read 8.0 ms).
    // The lock asks for earlier frames there.
    for (client_ns, stream_ns, picture) in [
        (SIXTY, SIXTY, 6_944_444),
        (11_111_111, 11_111_111, GAME),
        (GAME, GAME, 8_000_000),
        (SIXTY, SIXTY, 4_166_667),
    ] {
        let interval = after_frames_at_the_latch(client_ns, stream_ns, &[(picture, picture)], 300);
        assert!(
            interval < Duration::from_nanos(stream_ns),
            "{client_ns} {stream_ns} {picture}: {interval:?}"
        );
    }
    // A 120 fps game capped at 120 fps (a median read at 8.0 ms, the mean at the cap) has
    // no earlier picture: its frames are claimed as they arrive, as early as they come.
    let now = Instant::now();
    let nominal = Duration::from_nanos(GAME);
    let mut sync = PhaseSync::default();
    for _ in 0..300 {
        sync.set_source(
            Some(Duration::from_nanos(8_000_000)),
            Some(nominal),
            nominal,
        );
    }
    sync.on_payload(now, &report(GAME as u32, 0));
    assert_eq!(sync.interval(now, nominal), None);
}

#[test]
fn a_median_between_two_picture_intervals_keeps_the_plain_lock() {
    // A source between 120 and 240 fps: the median flips between 8.33 and 4.17 ms while
    // the mean stays near 6.25 ms, so neither reading is the source's interval.
    let sixty = Duration::from_nanos(SIXTY);
    let flipping = [(GAME, 6_250_000), (4_166_667, 6_250_000)];
    assert!(after_frames_at_the_latch(SIXTY, SIXTY, &flipping, 300) < sixty);
    // A median that agrees with the mean only every other frame never holds 30 frames.
    let flipping = [(GAME, GAME), (4_166_667, GAME)];
    assert!(after_frames_at_the_latch(SIXTY, SIXTY, &flipping, 300) < sixty);
}

#[test]
fn a_game_with_second_compositions_moves_a_picture_at_a_time() {
    // WGC delivers each picture of a 120 fps game with a second composition 0.1 or
    // 1 ms later, so the mean of all captures reads about 4.2 ms; in some sessions
    // every fourth picture has a third 3.5 ms later, which splits it in two. The
    // pictures' own median and mean still read 8.3 ms and the host moves a picture
    // at a time.
    for third in [false, true] {
        let now = Instant::now();
        let sixty = Duration::from_nanos(SIXTY);
        let mut cadence = crate::capture_policy::Freshness::default();
        let mut sync = PhaseSync::default();
        for frame in 0..120u64 {
            let start = 1_000_000_000 + frame * GAME + frame * 7_919 % 400_000;
            cadence.observe(start, 100_000);
            cadence.observe(start + [100_000, 1_000_000][(frame % 2) as usize], 100_000);
            if third && frame % 4 == 1 {
                cadence.observe(start + 3_500_000, 100_000);
            }
            let ns = |nanos: Option<u64>| nanos.map(Duration::from_nanos);
            if frame % 2 == 0 {
                sync.set_source(
                    ns(cadence.picture_interval()),
                    ns(cadence.picture_mean_interval()),
                    sixty,
                );
            }
        }
        assert!(
            cadence.mean_interval().unwrap() < 5_000_000,
            "third={third}"
        );
        assert_eq!(sync.pictures, Some(2), "third={third}");
        sync.on_payload(now, &report(SIXTY as u32, 0));
        assert!(sync.interval(now, sixty).unwrap() > sixty, "third={third}");
    }
}

#[test]
fn a_reset_forgets_the_source() {
    let now = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    let game = Some(Duration::from_nanos(GAME));
    let mut sync = PhaseSync::default();
    for _ in 0..30 {
        sync.set_source(game, game, sixty);
    }
    sync.reset();
    sync.set_source(None, None, sixty);
    sync.on_payload(now, &report(SIXTY as u32, 0));
    assert!(sync.interval(now, sixty).unwrap() < sixty);
}

#[test]
fn a_reset_lets_go_until_the_next_report() {
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    let nominal = Duration::from_nanos(8_333_333);
    sync.on_payload(now, &report(8_334_000, 0));
    assert!(sync.locked(now));
    sync.reset();
    assert!(!sync.locked(now));
    assert_eq!(sync.interval(now, nominal), None);
    sync.on_payload(now, &report(8_334_000, 0));
    assert!(sync.locked(now));
}

#[test]
fn rejects_malformed_payloads() {
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    assert!(sync.on_payload(now, &[1, 0, 0]).is_none());
    let mut wrong_version = report(8_333_333, 0);
    wrong_version[0] = 99;
    assert!(sync.on_payload(now, &wrong_version).is_none());
    // A 120 Hz report claiming a slack beyond one refresh is implausible.
    let mut implausible = report(8_333_333, 0);
    implausible[8..12].copy_from_slice(&20_000_000i32.to_le_bytes());
    assert!(sync.on_payload(now, &implausible).is_none());
    assert!(!sync.locked(now));
    assert_eq!(sync.interval(now, Duration::from_nanos(8_333_333)), None);
}

#[test]
fn logs_about_every_ten_seconds_while_locked() {
    let now = Instant::now();
    let mut sync = PhaseSync::default();
    assert!(!sync.log_due(now));
    sync.on_payload(now, &report(8_333_333, 0));
    assert!(sync.log_due(now));
    assert!(!sync.log_due(now + Duration::from_secs(1)));
    sync.on_payload(now + Duration::from_secs(9), &report(8_333_333, 0));
    assert!(sync.log_due(now + Duration::from_secs(10)));
}

#[test]
fn a_client_holding_each_frame_for_several_refreshes_locks_at_the_stream_period() {
    // Fractional V-Sync: a client showing each frame for 2, 3 or 4 refreshes of its
    // 120 Hz panel reports that many refreshes as its period, the stream's own; one
    // showing them at every refresh reports the refresh. Both lock, at the stream rate.
    let now = Instant::now();
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    for (client, stream) in [
        (16_666_667u32, 16_666_667u64),
        (25_000_000, 25_000_000),
        (33_333_333, 33_333_333),
        (8_333_333, 16_666_667),
        (8_333_333, 25_000_000),
    ] {
        let mut sync = PhaseSync::default();
        assert!(
            sync.on_payload(now, &report(client, lead)).is_some(),
            "{client} for {stream}"
        );
        let interval = sync.interval(now, Duration::from_nanos(stream)).unwrap();
        let off = (interval.as_nanos() as i64 - stream as i64).abs();
        assert!(off <= 2_000, "{client} for {stream}: {interval:?}");
    }
}

#[test]
fn fps_limit_below_screen_refresh_is_not_overridden_by_phase_lock() {
    // Regression for Rubylight #176: Balanced with FPS limit requests (screen_hz - 1), e.g.
    // 89 fps on 90 Hz, 239 on 240 Hz, or 479 on 480 Hz. PhaseSync must leave those streams
    // at their requested rate while still locking fractional broadcast rates (0.1% off,
    // within the 0.2% / 2000 ppm tolerance).
    let now = Instant::now();
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    for (client_hz, stream_fps) in [
        (60u32, 59u64),
        (90, 89),
        (120, 119),
        (144, 143),
        (200, 199),
        (240, 239),
        (360, 359),
        (480, 479),
    ] {
        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(1_000_000_000 / client_hz, lead));
        let nominal = Duration::from_nanos(1_000_000_000 / stream_fps);
        assert_eq!(
            sync.interval(now, nominal),
            None,
            "{stream_fps} fps on {client_hz} Hz must not lock"
        );
    }
    for (client_ns, stream_ns) in [
        (16_666_667u32, 16_683_350u64), // 59.94 fps on 60 Hz
        (8_333_333, 8_341_675),         // 119.88 fps on 120 Hz
        (8_341_675, 16_666_667),        // 60 fps on 119.88 Hz (2x)
        (4_166_667, 4_170_837),         // 239.76 fps on 240 Hz
        (2_083_333, 2_085_419),         // 479.52 fps on 480 Hz
    ] {
        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(client_ns, lead));
        assert!(
            sync.interval(now, Duration::from_nanos(stream_ns))
                .is_some(),
            "{stream_ns} ns on {client_ns} ns must still lock"
        );
    }
}

#[test]
fn disabling_phase_sync_ignores_reports_and_starts_clean_on_reenable() {
    let mut now = Instant::now();
    let mut sync = PhaseSync::default();
    let nominal = Duration::from_nanos(8_333_333);
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;

    assert!(sync.enabled());
    assert!(sync.on_payload(now, &report(8_333_333, lead)).is_some());
    assert!(sync.interval(now, nominal).is_some());

    // Disable mid-stream: existing lock clears, and heavily drifted reports arriving
    // while disabled must neither lock nor accumulate `trim_ns`.
    sync.set_enabled(false);
    assert!(!sync.enabled());
    assert!(!sync.locked(now));
    assert_eq!(sync.interval(now, nominal), None);
    for _ in 0..40 {
        now += Duration::from_millis(500);
        assert!(sync.on_payload(now, &report(8_333_333, 0)).is_none());
        assert_eq!(sync.interval(now, nominal), None);
    }

    // Re-enable mid-stream: stays unlocked until a fresh report arrives, and starts
    // with zero carried-over trim (a centered report lands at nominal period).
    sync.set_enabled(true);
    assert!(sync.enabled());
    assert!(!sync.locked(now));
    assert_eq!(sync.interval(now, nominal), None);
    now += Duration::from_millis(500);
    assert!(sync.on_payload(now, &report(8_333_333, lead)).is_some());
    let interval = sync
        .interval(now, nominal)
        .expect("locks cleanly on fresh report after re-enable");
    assert_eq!(interval, nominal);
}

#[test]
fn alternating_source_candidates_never_commit_step_mode_and_stand_aside_keeps_step() {
    let now = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    let mut sync = PhaseSync::default();
    let pic_2x = Some(Duration::from_nanos(SIXTY / 2));
    let pic_3x = Some(Duration::from_nanos(SIXTY / 3));
    for i in 0..120 {
        let p = if i % 2 == 0 { pic_2x } else { pic_3x };
        sync.set_source(p, p, sixty);
    }
    assert_eq!(
        sync.pictures, None,
        "alternating 2x/3x candidates must never accumulate votes"
    );

    // Establish 2x step mode, enter stand-aside, then exit stand-aside: step_ns must stay active
    // even if a report arrives before the next set_source call.
    for _ in 0..30 {
        sync.set_source(pic_2x, pic_2x, sixty);
    }
    assert_eq!(sync.pictures, Some(2));
    sync.on_payload(
        now,
        &report(SIXTY as u32, PhaseLock::DEFAULT_MARGIN_NS as i32),
    );
    for _ in 0..30 {
        sync.set_source(Some(sixty), Some(sixty), sixty);
    }
    assert!(sync.standing_aside());
    assert_eq!(sync.interval(now, sixty), None);
    for _ in 0..120 {
        sync.set_source(pic_2x, pic_2x, sixty);
    }
    assert!(!sync.standing_aside());
    // Exiting stand-aside resets the filter without wiping step_ns.
    assert_eq!(sync.interval(now, sixty), None);
    sync.on_payload(now, &report(SIXTY as u32, 0));
    let next = sync
        .interval(now, sixty)
        .expect("locks on first report after stand-aside");
    assert!(
        next > sixty + Duration::from_millis(6),
        "must remain in discrete step mode (move later by +8.33 ms, not continuous earlier pull): {next:?}"
    );
}

#[test]
fn explicit_fractional_high_hz_caps_are_not_overridden_while_broadcast_rates_still_lock() {
    let now = Instant::now();
    let lead = PhaseLock::DEFAULT_MARGIN_NS as i32;
    // 359 fps cap on 359.64 Hz panel and 479 fps cap on 479.52 Hz panel must NOT lock.
    for (client_ns, stream_fps) in [
        (2_780_558u32, 359u64), // 359.64 Hz panel, 359 fps cap
        (2_085_419u32, 479u64), // 479.52 Hz panel, 479 fps cap
    ] {
        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(client_ns, lead));
        let nominal = Duration::from_nanos(1_000_000_000 / stream_fps);
        assert_eq!(
            sync.interval(now, nominal),
            None,
            "{stream_fps} fps cap on {client_ns} ns panel must not lock"
        );
    }
    // True broadcast rates (359.64 fps on 360 Hz, 479.52 fps on 480 Hz) still lock cleanly.
    for (client_ns, stream_ns) in [(2_777_778u32, 2_780_558u64), (2_083_333u32, 2_085_419u64)] {
        let mut sync = PhaseSync::default();
        sync.on_payload(now, &report(client_ns, lead));
        assert!(
            sync.interval(now, Duration::from_nanos(stream_ns))
                .is_some()
        );
    }
}

#[test]
fn combined_pacer_and_phase_sync_hold_exact_rate_and_release_promptly_for_vrr() {
    use crate::stream_policy::{Pace, Pacer};
    use rubylight_protocol::phase_lock::SlackWindow;

    // 1) In the 90–98.44% source band (125->120, 250->240, 500->480), Pacer's 1% credit refill
    // bonus + lend_grace previously pushed actual claim rate ~1% above PhaseSync's target.
    // With set_phase_locked(true), claim rate must match the client refresh rate accurately.
    for (source_hz, target_hz) in [(125.0f64, 120.0f64), (250.0, 240.0), (500.0, 480.0)] {
        let origin = Instant::now();
        let target_ns = (1e9 / target_hz).round() as u64;
        let source_ns = (1e9 / source_hz).round() as u64;
        let nominal = Duration::from_nanos(target_ns);
        let mut sync = PhaseSync::default();
        let mut pacer = Pacer::new(origin, nominal).with_spacing(0.5);
        let mut window = SlackWindow::default();
        let mut claims = 0u64;
        let mut last_report_t = 0u64;
        let total_ns = 4_000_000_000u64;
        let mut next_source = source_ns;
        let mut latest_pic = 0u64;
        let mut t = 0u64;
        while t < total_ns {
            if latest_pic == 0 || t >= next_source {
                t = next_source;
                latest_pic = t;
                next_source += source_ns;
            }
            let now = origin + Duration::from_nanos(t);
            let presented = origin + Duration::from_nanos(latest_pic);
            match pacer.decide(now, presented, Some(Duration::from_nanos(source_ns))) {
                Pace::Claim => {
                    pacer.claimed(now);
                    claims += 1;
                    let slack =
                        (target_ns as i64 - (t as i64 % target_ns as i64)) % target_ns as i64;
                    window.push(slack, target_ns as i64);
                    if t.saturating_sub(last_report_t) >= 500_000_000
                        && let Some(rep) = window.report_over(10, (t - last_report_t) as i64)
                    {
                        sync.on_payload(now, &rep.encode());
                        last_report_t = t;
                    }
                    if let Some(interval) = sync.interval(now, nominal) {
                        pacer.set_phase_locked(now, true);
                        pacer.set_period(now, interval);
                    }
                    t = next_source;
                }
                Pace::WaitUntil(at) => {
                    let wake = at.saturating_duration_since(origin).as_nanos() as u64;
                    t = wake.min(next_source);
                }
            }
        }
        let measured_fps = claims as f64 / (total_ns as f64 / 1e9);
        assert!(
            (measured_fps - target_hz).abs() <= 0.6,
            "{source_hz}->{target_hz}: claimed {measured_fps:.2} fps instead of ~{target_hz} fps"
        );
    }

    // 2) VRR-launched Pacer (spacing = 0.5) enforces >= 0.75 spacing while phase-locked, and
    // explicit Report::RELEASE drops PhaseSync immediately and restores 0.5 spacing without
    // waiting for the 3 s timeout.
    let origin = Instant::now();
    let sixty = Duration::from_nanos(SIXTY);
    let mut sync = PhaseSync::default();
    let mut pacer = Pacer::new(origin, sixty).with_spacing(0.5);
    sync.on_payload(
        origin,
        &report(SIXTY as u32, PhaseLock::DEFAULT_MARGIN_NS as i32),
    );
    let locked_interval = sync.interval(origin, sixty).expect("locks on report");
    pacer.set_phase_locked(origin, true);
    pacer.set_period(origin, locked_interval);
    pacer.claimed(origin);
    // At 0.6 * sixty after claim: rejected because phase-locked spacing is 0.75.
    let early = origin + Duration::from_nanos(SIXTY * 6 / 10);
    assert!(
        !matches!(pacer.decide(early, early, None), Pace::Claim),
        "phase-locked VRR pacer must enforce 0.75 spacing"
    );

    // Client restores VRR and sends Report::RELEASE: host releases at once (no 3 s wait) and
    // restores 0.5 spacing.
    let release_at = origin + Duration::from_millis(20);
    assert!(PhaseSync::is_release(&Report::RELEASE.encode()));
    assert_eq!(sync.on_payload(release_at, &Report::RELEASE.encode()), None);
    assert!(!sync.locked(release_at));
    assert_eq!(sync.interval(release_at, sixty), None);
    pacer.set_phase_locked(release_at, false);
    pacer.set_period(release_at, sixty);
    pacer.claimed(release_at);
    // Advance credit and verify 0.6 * sixty is allowed again once VRR spacing 0.5 is restored.
    let vrr_claim = release_at + Duration::from_nanos(SIXTY * 2);
    pacer.claimed(vrr_claim);
    let vrr_early = vrr_claim + Duration::from_nanos(SIXTY * 6 / 10);
    assert!(
        matches!(pacer.decide(vrr_early, vrr_early, None), Pace::Claim),
        "releasing phase lock must restore VRR 0.5 spacing immediately"
    );
}

#[test]
fn phase_sync_480hz_multi_refresh_lost_report_never_applies_wrong_sign_correction() {
    // Regression: on a 480 Hz physical display (2,083,333 ns) with +1,200 ppm drift and one lost
    // UDP report (1.0 s = 480 physical refreshes), 60 fps and 120 fps streams span 8 and 4
    // physical refreshes per stream frame. PhaseSync must rebaseline rather than apply negative
    // post-drain corrections.
    let period_480 = 2_083_333i64;
    for (fps, frames_per_win) in [(480u64, 240u16), (120, 60), (60, 30)] {
        let nominal_ns = 1_000_000_000 / fps as i64;
        let nominal = Duration::from_nanos(nominal_ns as u64);
        let drift_per_frame = nominal_ns * 1_200 / 1_000_000;
        let mut sync = PhaseSync::default();
        let mut now = Instant::now();
        let mut lead = 694_444i64;
        let initial = Report {
            frames: frames_per_win,
            period_ns: period_480 as u32,
            lead_ns: lead as i32,
            spread_ns: 50_000,
        };
        sync.on_payload(now, &initial.encode());
        // Two 500 ms windows (1.0 s = 480 physical refreshes) with one lost report in between.
        for _ in 0..(2 * usize::from(frames_per_win)) {
            let applied = sync
                .interval(now, nominal)
                .expect("phase sync stays locked");
            let applied_ns = applied.as_nanos() as i64;
            lead = (lead + drift_per_frame - (applied_ns - nominal_ns)).rem_euclid(period_480);
            if lead > period_480 / 2 {
                lead -= period_480;
            }
            now += nominal;
        }
        let resumed = Report {
            frames: frames_per_win,
            period_ns: period_480 as u32,
            lead_ns: lead as i32,
            spread_ns: 50_000,
        };
        sync.on_payload(now, &resumed.encode());
        // Drain proportional steering over one window and inspect the steady post-drain rate.
        let mut steady_ns = nominal_ns;
        for _ in 0..usize::from(frames_per_win) {
            steady_ns = sync.interval(now, nominal).unwrap().as_nanos() as i64;
            now += nominal;
        }
        let expected_base = (nominal_ns / period_480) * period_480;
        assert!(
            steady_ns >= expected_base,
            "{fps} fps on 480 Hz lost report produced wrong-sign correction ({} ns/frame)",
            steady_ns - expected_base
        );
    }
}
