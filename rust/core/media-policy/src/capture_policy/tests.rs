use super::*;
/// The decision as the capture worker makes it: the Capture method setting, the open
/// backend, whether the target is the display, the time without a picture, what is in
/// front of that display and whether Windows reports an exclusive-fullscreen app.
fn switches(
    capture: &str,
    backend: &str,
    display: bool,
    idle: Duration,
    in_front: InFront,
    exclusive_fullscreen: bool,
) -> bool {
    duplication_for_fullscreen(
        automatic_capture(capture),
        backend,
        display,
        idle,
        in_front,
        exclusive_fullscreen,
    )
}
#[test]
fn only_an_automatic_stream_moves_to_duplication_for_an_exclusive_fullscreen_app() {
    let stalled = FULLSCREEN_STALL;
    // The reported case: Automatic, WGC of the display, an exclusive-fullscreen emulator
    // covering it and no picture for 2 s.
    assert!(switches(
        "auto",
        "wgc",
        true,
        stalled,
        InFront::Covering,
        true
    ));
    assert!(switches(
        "",
        "wgc",
        true,
        stalled + Duration::from_secs(30),
        InFront::Covering,
        true
    ));
    // An explicit method is the user's choice, including for the one-reconnect
    // Windows Graphics Capture against Desktop Duplication comparison.
    for explicit in ["wgc", "ddx", "dxgi", "dda", "idd-push", "amd"] {
        assert!(
            !switches(explicit, "wgc", true, stalled, InFront::Covering, true),
            "{explicit}"
        );
    }
    for automatic in ["", "auto", " AUTO ", "Auto", "other", "WGCX"] {
        assert!(automatic_capture(automatic), "{automatic}");
    }
    for explicit in ["wgc", "ddx", "dxgi", "dda", "idd-push", "amd"] {
        assert!(!automatic_capture(explicit), "{explicit}");
    }
    // An unrecognised value is Automatic to the frame limiter, which opens the
    // normal WGC path: the fullscreen fallback follows it rather than treating
    // it as a method the user named.
    assert!(switches(
        "other",
        "wgc",
        true,
        stalled,
        InFront::Covering,
        true
    ));
    // A budget for a mode change, a busy GPU or a game leaving fullscreen.
    assert!(!switches(
        "auto",
        "wgc",
        true,
        stalled - Duration::from_millis(1),
        InFront::Covering,
        true
    ));
}
#[test]
fn a_static_desktop_a_paused_borderless_game_and_a_window_never_qualify() {
    let stalled = FULLSCREEN_STALL;
    // An idle desktop: Windows reports the shell window (Progman) as the foreground
    // window, and WGC sends nothing for a desktop that does not change.
    assert!(!switches(
        "auto",
        "wgc",
        true,
        stalled,
        InFront::Nothing,
        true
    ));
    // A paused or loading borderless game keeps its picture without presenting, and
    // Windows reports no exclusive-fullscreen app for a borderless window.
    assert!(!switches(
        "auto",
        "wgc",
        true,
        stalled,
        InFront::Covering,
        false
    ));
    // Another program's window beside the streamed display, while some other app is in
    // exclusive fullscreen.
    assert!(!switches(
        "auto",
        "wgc",
        true,
        stalled,
        InFront::Partial,
        true
    ));
    // One app's window is captured by WGC whatever runs, and only a display can be
    // duplicated; the display driver's push and Desktop Duplication read it already.
    assert!(!switches(
        "auto",
        "wgc",
        false,
        stalled,
        InFront::Covering,
        true
    ));
    for backend in ["ddx", "idd-push", "amd", "closed"] {
        assert!(!switches(
            "auto",
            backend,
            true,
            stalled,
            InFront::Covering,
            true
        ));
    }
}
#[test]
fn compositions_tell_a_focus_change_only_by_dirty_rectangles_inside_it() {
    // A game window at (100, 50)-(1380, 770) on the second display of a
    // desktop whose first display is 2560 wide.
    let display = [2560, 0, 2560 + 1920, 1080];
    let game = focus_on_display([2660, 50, 3940, 770], display);
    assert_eq!(game, Some([100, 50, 1380, 770]));
    // A window half off the display is clipped to it; one on another
    // display is no focus window here.
    assert_eq!(
        focus_on_display([4000, 900, 5000, 1300], display),
        Some([1440, 900, 1920, 1080])
    );
    assert_eq!(focus_on_display([0, 0, 2560, 1440], display), None);
    // Another window animating beside the game.
    assert_eq!(focus_changed(&[[1500, 0, 1900, 400]], game), Some(false));
    // A rectangle touching the game's edge does not overlap it.
    assert_eq!(focus_changed(&[[1380, 0, 1900, 400]], game), Some(false));
    // Any rectangle inside the game changes it.
    assert_eq!(
        focus_changed(&[[1500, 0, 1900, 400], [600, 300, 700, 400]], game),
        Some(true)
    );
    // No dirty rectangles (a forced repaint, or Windows before 11 24H2)
    // or no focus window on the display cannot tell.
    assert_eq!(focus_changed(&[], game), None);
    assert_eq!(focus_changed(&[[1500, 0, 1900, 400]], None), None);
    // A dropped composition's focus change survives into the published one.
    assert_eq!(merge_focus(Some(true), Some(false)), Some(true));
    assert_eq!(merge_focus(Some(false), Some(true)), Some(true));
    assert_eq!(merge_focus(None, Some(false)), Some(false));
    assert_eq!(merge_focus(Some(false), None), Some(false));
    assert_eq!(merge_focus(None, None), None);
}
#[test]
fn static_capture_sleeps_longer_only_without_a_pending_gpu_handoff() {
    let poll = Duration::from_micros(500);
    assert_eq!(
        notification_wait_interval(Duration::ZERO, false, poll),
        poll
    );
    assert_eq!(
        notification_wait_interval(Duration::from_millis(99), false, poll),
        poll
    );
    assert_eq!(
        notification_wait_interval(Duration::from_millis(100), false, poll),
        Duration::from_millis(10)
    );
    assert_eq!(
        notification_wait_interval(Duration::from_secs(1), true, poll),
        poll
    );
    // A signal-less polling backend rechecks an idle source every millisecond.
    assert_eq!(polling_wait_interval(Duration::ZERO, poll), poll);
    assert_eq!(polling_wait_interval(Duration::from_millis(99), poll), poll);
    assert_eq!(
        polling_wait_interval(Duration::from_millis(100), poll),
        Duration::from_millis(1)
    );
    assert_eq!(
        polling_wait_interval(Duration::from_secs(1), Duration::from_millis(5)),
        Duration::from_millis(1)
    );
    assert_eq!(
        event_driven_wait_interval(false, poll),
        Duration::from_millis(10)
    );
    assert_eq!(event_driven_wait_interval(true, poll), poll);
    assert_eq!(
        event_driven_wait_interval(false, Duration::from_millis(25)),
        Duration::from_millis(25)
    );
}
#[test]
fn another_window_extends_the_focus_picture_only_while_the_focus_changes() {
    let ms = 1_000_000;
    let mut cadence = Freshness::default();
    // A focus window changing every 150 ms (typing) does not animate:
    // another window's updates stay pictures of their own.
    for at in [100, 250] {
        cadence.observe_focus(at * ms, ms, Some(true));
        cadence.observe_focus((at + 4) * ms, ms, Some(false));
        assert!(!cadence.extends_picture());
        assert_eq!(cadence.picture_start(), Some((at + 4) * ms));
    }
    // Nor does one that repaints in short bursts (a terminal printing a
    // line): two repaints 12 ms apart.
    cadence.observe_focus(400 * ms, ms, Some(true));
    cadence.observe_focus(412 * ms, ms, Some(true));
    cadence.observe_focus(416 * ms, ms, Some(false));
    assert!(!cadence.extends_picture());
    assert_eq!(cadence.picture_start(), Some(416 * ms));
    // A game at 60 Hz animates once its frames have come for 500 ms.
    for frame in 0..32 {
        cadence.observe_focus((1000 + 16 * frame) * ms, ms, Some(true));
    }
    cadence.observe_focus(1500 * ms, ms, Some(false));
    assert!(!cadence.extends_picture());
    cadence.observe_focus(1512 * ms, ms, Some(true));
    let game = cadence.picture_start();
    assert_eq!(game, Some(1512 * ms));
    // The duplicate composition and another window's updates extend it.
    cadence.observe_focus(1513 * ms, ms, Some(true));
    assert!(!cadence.extends_picture());
    for at in [1517, 1521, 1525] {
        cadence.observe_focus(at * ms, ms, Some(false));
        assert!(cadence.extends_picture());
        assert_eq!(cadence.picture_start(), game);
    }
    // A focus change soon after another window's update is a new picture.
    cadence.observe_focus(1526 * ms, ms, Some(true));
    assert!(!cadence.extends_picture());
    assert_eq!(cadence.picture_start(), Some(1526 * ms));
    cadence.observe_focus(1566 * ms, ms, Some(false));
    assert!(cadence.extends_picture());
    // Once the focus window is still, every update is a picture again.
    cadence.observe_focus(1627 * ms, ms, Some(false));
    assert!(!cadence.extends_picture());
    assert_eq!(cadence.picture_start(), Some(1627 * ms));
    // Without dirty regions nothing changes.
    cadence.observe_focus(1631 * ms, ms, None);
    assert!(!cadence.extends_picture());
    assert_eq!(cadence.picture_start(), Some(1631 * ms));
    // A hitch longer than 50 ms starts the 500 ms over.
    cadence.observe_focus(1700 * ms, ms, Some(true));
    cadence.observe_focus(1716 * ms, ms, Some(true));
    cadence.observe_focus(1720 * ms, ms, Some(false));
    assert!(!cadence.extends_picture());
}
fn learned(interval: u64) -> Freshness {
    let mut cadence = Freshness::default();
    for frame in 0..=16 {
        cadence.observe(frame * interval, 500_000);
    }
    cadence
}
#[test]
fn cached_statistics_match_the_original_policy_across_cadence_changes_and_resets() {
    fn reference(cadence: &Freshness, age: u64, normal: u64) -> u64 {
        if cadence.count < 8 {
            return normal;
        }
        let mut intervals = cadence.intervals;
        intervals[..cadence.count].sort_unstable();
        let source = intervals[cadence.count / 2];
        if source < 3_000_000
            || intervals[0] < source.saturating_mul(7) / 8
            || intervals[cadence.count - 1] > source.saturating_mul(9) / 8
        {
            return normal;
        }
        let mut delays = cadence.delays;
        delays[..cadence.count].sort_unstable();
        let expected = source.saturating_add(delays[(cadence.count - 1) / 10]);
        let early = expected.saturating_sub(1_000_000);
        if age < early {
            normal.min(early - age)
        } else if age <= expected.saturating_add(500_000) {
            normal.min(100_000)
        } else {
            normal
        }
    }
    let mut cadence = Freshness::default();
    let mut captured = 1_000_000_000u64;
    for frame in 0..2000u64 {
        let period = [16_666_667, 8_333_333, 2_000_000, 20_000_000][(frame / 40 % 4) as usize];
        captured = match frame % 97 {
            0 => captured.saturating_sub(50_000_000),
            1 => captured,
            2 => captured + 600_000_000,
            _ => captured + period + (frame % 5) * 10_000,
        };
        cadence.observe(captured, (frame % 17) * 100_000);
        let mut intervals = cadence.intervals;
        intervals[..cadence.count].sort_unstable();
        assert_eq!(
            cadence.median_interval(),
            (cadence.count >= 4).then(|| intervals[cadence.count / 2])
        );
        for age in [0, period - 1_000_000, period, period + 2_000_000, u64::MAX] {
            for normal in [50_000, 1_000_000, 10_000_000] {
                assert_eq!(
                    cadence.poll_wait(age, normal),
                    reference(&cadence, age, normal)
                );
            }
        }
    }
}
#[test]
fn a_second_composition_of_a_picture_does_not_shorten_the_picture_interval() {
    // WGC on a 240 Hz VRR display: each frame of a 120 Hz game arrives
    // with another composition 0.1 or 1 ms later; in some sessions every
    // fourth frame has a third 3.5 ms later.
    for third in [false, true] {
        let mut cadence = Freshness::default();
        for frame in 0..200u64 {
            let jitter = (frame.wrapping_mul(2_654_435_761) >> 7) % 600_000;
            let mut start = 1_000_000_000 + frame * 8_333_333 + jitter;
            cadence.observe(start, 100_000);
            let second = start + [100_000, 1_000_000][(frame * 5 % 3).min(1) as usize];
            cadence.observe(second, 100_000);
            if third && frame % 4 == 1 {
                start += 3_500_000;
                cadence.observe(start, 100_000);
            }
            if frame >= 20 {
                let picture = cadence.picture_interval().unwrap();
                assert!(
                    (7_833_333..=8_833_333).contains(&picture),
                    "third={third} frame {frame}: {picture}"
                );
                assert_eq!(cadence.picture_start(), Some(start));
                assert!(cadence.median_interval().unwrap() < 7_500_000);
                // The mean of all captures halves; the pictures' own mean, with a
                // picture split by a third composition counted once, still agrees
                // with their median, so step mode can tell the cadence.
                let mean = cadence.picture_mean_interval().unwrap();
                assert!(
                    mean.abs_diff(picture) <= picture / 16,
                    "third={third} frame {frame}: {mean} {picture}"
                );
                assert!(cadence.mean_interval().unwrap() < 5_000_000);
            }
        }
    }
    // 160 fps on the 240 Hz display: pictures one and two refreshes apart
    // in turn. Their mean stays apart from the median, so step mode stays off.
    let mut alternating = Freshness::default();
    let mut at = 1_000_000_000u64;
    for picture in 0..64u64 {
        at += [4_166_667, 8_333_333][(picture % 2) as usize];
        alternating.observe(at, 100_000);
        alternating.observe(at + 100_000, 100_000);
    }
    let median = alternating.picture_interval().unwrap();
    let mean = alternating.picture_mean_interval().unwrap();
    assert!(mean.abs_diff(median) > median / 8, "{median} {mean}");
    // The 1000 Hz virtual display's own refresh is no picture cadence.
    let mut display = Freshness::default();
    for tick in 0..100 {
        display.observe(tick * 1_000_000, 100_000);
    }
    assert_eq!(display.picture_interval(), None);
    assert_eq!(display.median_interval(), Some(1_000_000));
    // A source without paired compositions has the same median either way.
    let mut cadence = Freshness::default();
    for frame in 0..100u64 {
        cadence.observe(frame * 16_666_667 + frame * 7_919 % 900_000, 100_000);
        assert_eq!(cadence.picture_interval(), cadence.median_interval());
    }
    // A restart starts the picture history over.
    cadence.observe(1, 100_000);
    assert_eq!(cadence.picture_interval(), None);
    assert_eq!(cadence.picture_start(), Some(1));
}
#[test]
fn high_refresh_captures_count_source_pictures_without_chaining_below_two_ms() {
    let ms = 1_000_000;
    // 1000 Hz virtual display (1 ms spacing): picture_interval stays None for
    // pacing, but source_fps counting must not collapse to 1 picture total.
    let mut hz1000 = Freshness::default();
    let mut counted = 0u64;
    for tick in 0..1000u64 {
        hz1000.observe(tick * ms, 100_000);
        if hz1000.new_source_picture() {
            counted += 1;
        }
    }
    assert_eq!(hz1000.picture_interval(), None);
    assert_eq!(counted, 500);

    // 576 Hz virtual display (1.736 ms spacing): every second capture crosses
    // the 2 ms merge window instead of chaining indefinitely.
    let mut hz576 = Freshness::default();
    let mut counted = 0u64;
    for tick in 0..576u64 {
        hz576.observe(tick * 1_736_111, 100_000);
        if hz576.new_source_picture() {
            counted += 1;
        }
    }
    assert_eq!(hz576.picture_interval(), None);
    assert_eq!(counted, 288);

    // WGC 60 Hz game with a second composition 0.5 ms later (and even a third
    // 1.2 ms after the first) still counts once per game frame.
    let mut wgc = Freshness::default();
    let mut counted = 0u64;
    for frame in 0..60u64 {
        let base = 1_000_000_000 + frame * 16_666_667;
        for offset in [0, 500_000, 1_200_000] {
            wgc.observe(base + offset, 100_000);
            if wgc.new_source_picture() {
                counted += 1;
            }
        }
    }
    assert_eq!(counted, 60);

    // Identical timestamps never double-count; a capture within 2 ms of the
    // previous one belongs to the same picture.
    let mut edge = Freshness::default();
    edge.observe(10 * ms, 100_000);
    assert!(edge.new_source_picture());
    edge.observe(10 * ms, 100_000);
    assert!(!edge.new_source_picture());
    edge.observe(16 * ms, 100_000);
    assert!(edge.new_source_picture());
    edge.observe(17 * ms, 100_000);
    assert!(!edge.new_source_picture());

    // Background window updates beside an animating focus window do not count.
    let mut focused = Freshness::default();
    for frame in 0..40u64 {
        focused.observe_focus((1000 + 16 * frame) * ms, 100_000, Some(true));
        assert!(focused.new_source_picture());
    }
    let mut bg_counted = 0u64;
    for offset in [4, 8, 12] {
        focused.observe_focus((1000 + 16 * 39 + offset) * ms, 100_000, Some(false));
        if focused.new_source_picture() {
            bg_counted += 1;
        }
    }
    assert_eq!(bg_counted, 0);
}
#[test]
fn predictive_polling_is_bounded_and_static_or_irregular_sources_use_normal_waits() {
    let mut cadence = learned(8_333_333);
    assert_eq!(cadence.poll_wait(2_000_000, 1_000_000), 1_000_000);
    assert_eq!(cadence.poll_wait(7_500_000, 1_000_000), 333_333);
    assert_eq!(cadence.poll_wait(8_000_000, 1_000_000), 100_000);
    assert_eq!(cadence.poll_wait(10_000_000, 1_000_000), 1_000_000);
    assert_eq!(cadence.poll_wait(1_000_000_000, 1_000_000), 1_000_000);
    cadence.observe(16 * 8_333_333 + 20_000_000, 500_000);
    assert_eq!(cadence.poll_wait(8_000_000, 1_000_000), 1_000_000);
    assert_eq!(
        Freshness::default().poll_wait(8_000_000, 1_000_000),
        1_000_000
    );
    assert_eq!(
        learned(1_000_000).poll_wait(1_000_000, 1_000_000),
        1_000_000
    );
}
#[test]
fn publication_preserves_static_updates_and_a_waiting_encode_slot() {
    assert_eq!(
        publication_deadline(20_000_000, 3_000_000, 8_333_333, 0),
        Some(19_750_000)
    );
    assert_eq!(
        publication_deadline(20_000_000, 19_000_000, 8_333_333, 0),
        None
    );
    assert_eq!(
        publication_deadline(20_000_000, 21_000_000, 8_333_333, 0),
        None
    );
    assert_eq!(
        publication_deadline(20_000_000, 3_000_000, 12_001_000, 0),
        None
    );
    assert_eq!(publication_deadline(0, 3, 1, 0), None);
    let mut history = Intervals::default();
    for time in [0, 8_000_000, 16_000_000, 24_000_000] {
        assert_eq!(history.observe(time), 0);
    }
    assert_eq!(history.observe(32_000_000), 8_000_000);
    assert_eq!(history.observe(432_000_000), 8_000_000);
}

#[test]
fn automatic_stream_returns_to_wgc_when_exclusive_fullscreen_exits() {
    let wait = FULLSCREEN_EXIT;
    // Still exclusive and covering: stay on Desktop Duplication.
    assert!(!return_to_wgc_from_duplication(
        true,
        "ddx",
        "wgc",
        true,
        InFront::Covering,
        wait + Duration::from_secs(1),
        false,
    ));
    // Exited before FULLSCREEN_EXIT debounce: wait before switching back.
    assert!(!return_to_wgc_from_duplication(
        true,
        "ddx",
        "wgc",
        false,
        InFront::Nothing,
        wait - Duration::from_millis(1),
        false,
    ));
    // Exited past FULLSCREEN_EXIT (or switched to borderless): return to WGC.
    assert!(return_to_wgc_from_duplication(
        true,
        "ddx",
        "wgc",
        false,
        InFront::Covering,
        wait,
        false,
    ));
    // On capture error recovery: return immediately when neither active nor covering.
    assert!(return_to_wgc_from_duplication(
        true,
        "ddx",
        "wgc",
        false,
        InFront::Nothing,
        Duration::ZERO,
        true,
    ));
    assert!(!return_to_wgc_from_duplication(
        true,
        "ddx",
        "wgc",
        true,
        InFront::Covering,
        Duration::ZERO,
        true,
    ));
    // Explicit Desktop Duplication streams never switch to WGC.
    for kind in ["ddx", "dxgi", "dda"] {
        assert!(!return_to_wgc_from_duplication(
            true,
            "ddx",
            kind,
            false,
            InFront::Nothing,
            wait,
            true,
        ));
    }
}

#[test]
fn pointer_only_updates_on_animating_desktop_do_not_split_pictures() {
    let mut cadence = Freshness::default();
    let frame_ns = 8_333_333u64;
    for frame in 0..20u64 {
        let ts = 1_000_000_000 + frame * frame_ns;
        cadence.observe_capture(ts, 100_000, None, true);
        assert!(cadence.new_source_picture());
        // Interleave cursor-only updates 3 ms after the frame while animating.
        cadence.observe_capture(ts + 3_000_000, 100_000, None, false);
        assert!(!cadence.new_source_picture());
        assert!(!cadence.extends_picture());
    }
    assert_eq!(cadence.picture_interval(), Some(frame_ns));
    assert_eq!(cadence.picture_mean_interval(), Some(frame_ns));

    // Once the desktop has been static past FOCUS_ANIMATING, cursor updates still count
    // for the frame rate shown, but never as pictures of the desktop.
    let picture = cadence.picture_start();
    let idle_cursor = 1_000_000_000 + 20 * frame_ns + 80_000_000;
    for i in 0..100 {
        cadence.observe_capture(idle_cursor + i * 8_000_000, 100_000, None, false);
        assert!(cadence.new_source_picture());
        assert_eq!(cadence.picture_start(), picture);
        assert_eq!(cadence.picture_interval(), Some(frame_ns));
    }
}

#[test]
fn a_late_frame_and_the_early_ones_after_it_leave_the_sustained_rate_alone() {
    const FRAME: u64 = 16_666_667;
    let mut cadence = Freshness::default();
    let mut at = 1_000_000_000;
    let mut observe = |cadence: &mut Freshness, interval: u64| {
        at += interval;
        cadence.observe_focus(at, 100_000, Some(true));
        at
    };
    for _ in 0..16 {
        observe(&mut cadence, FRAME);
        assert_eq!(cadence.sustained_interval(), None);
    }
    // A 60 fps limited game that hitches once a second and presents its next
    // six frames early: over 16 frames it looks faster than 60 fps.
    let (mut recent, mut sustained) = (u64::MAX, u64::MAX);
    for _ in 0..20 {
        let hitch = [40_000_000].into_iter().chain([12_777_778; 6]);
        for interval in [FRAME; 53].into_iter().chain(hitch) {
            observe(&mut cadence, interval);
            recent = recent.min(cadence.mean_interval().unwrap());
            sustained = sustained.min(cadence.sustained_interval().unwrap());
        }
    }
    assert!(recent < FRAME * 95 / 100, "{recent}");
    assert!(sustained > FRAME * 98 / 100, "{sustained}");
    // Nor do a stall and another window's updates next to the game's frames.
    let before = cadence.sustained_interval().unwrap();
    let resumed = observe(&mut cadence, 2_000_000_000);
    assert_eq!(cadence.sustained_interval(), Some(before));
    let mut frame = resumed;
    for i in 0..240 {
        frame += FRAME;
        cadence.observe_focus(frame, 100_000, Some(true));
        if i >= 60 {
            cadence.observe_focus(frame + 5_000_000, 100_000, Some(false));
            assert!(cadence.extends_picture());
        }
    }
    let after = cadence.sustained_interval().unwrap();
    assert!(after.abs_diff(FRAME) < FRAME / 200, "{after}");
    // 62 fps is known for faster than 60 in about a second, 120 at once.
    for (interval, within) in [(1_000_000_000 / 62, 50..75), (FRAME / 2, 1..4)] {
        let mut cadence = Freshness::default();
        for frame in 0..120 {
            cadence.observe(frame * FRAME, 100_000);
        }
        let known = (1..).find(|frames| {
            cadence.observe(119 * FRAME + frames * interval, 100_000);
            cadence.sustained_interval().unwrap() < FRAME * 98 / 100
        });
        assert!(within.contains(&known.unwrap()), "{interval} ns: {known:?}");
    }
}

#[test]
fn a_composition_captured_twice_with_one_timestamp_keeps_the_history() {
    const FRAME: u64 = 16_666_667;
    let mut cadence = Freshness::default();
    let mut counted = 0;
    let mut observe = |cadence: &mut Freshness, at: u64, focus: Option<bool>| {
        cadence.observe_focus(at, 100_000, focus);
        counted += u32::from(cadence.new_source_picture());
    };
    for frame in 1..=120 {
        let at = frame * FRAME;
        observe(&mut cadence, at, Some(true));
        assert!(!cadence.extends_picture());
        // Another window changed in the same composition.
        observe(&mut cadence, at, Some(false));
        assert_eq!(cadence.picture_start(), Some(at));
        if frame > 40 {
            assert!(cadence.extends_picture());
            // And in one of its own, half way to the game's next frame.
            observe(&mut cadence, at + FRAME / 2, Some(false));
            assert!(cadence.extends_picture());
            assert_eq!(cadence.picture_start(), Some(at));
        }
    }
    assert_eq!(counted, 120);
    for interval in [
        cadence.picture_interval(),
        cadence.picture_mean_interval(),
        cadence.sustained_interval(),
    ] {
        assert!(interval.unwrap().abs_diff(FRAME) <= 1, "{interval:?}");
    }
    // The game's change can also be in the second capture of the two.
    let next = 121 * FRAME;
    cadence.observe_focus(next, 100_000, Some(false));
    assert!(!cadence.new_source_picture());
    cadence.observe_focus(next, 100_000, Some(true));
    assert!(cadence.new_source_picture());
    assert_eq!(cadence.picture_start(), Some(next));
    assert!(cadence.picture_interval().unwrap().abs_diff(FRAME) <= 1);
}

#[test]
fn a_game_that_hitches_is_still_the_window_that_animates() {
    const FRAME: u64 = 16_666_667;
    // A game that has run for two seconds, and a window that has for 0.3.
    for (frames, hitch, known) in [(120, 200, true), (120, 300, false), (18, 60, false)] {
        let mut cadence = Freshness::default();
        let mut at = 0;
        for _ in 0..frames {
            at += FRAME;
            cadence.observe_focus(at, 100_000, Some(true));
        }
        at += hitch * 1_000_000;
        cadence.observe_focus(at, 100_000, Some(true));
        cadence.observe_focus(at + FRAME, 100_000, Some(true));
        cadence.observe_focus(at + FRAME * 3 / 2, 100_000, Some(false));
        assert_eq!(cadence.extends_picture(), known, "{frames}, {hitch} ms");
    }
}

#[test]
fn the_rate_over_a_second_counts_pictures_not_compositions() {
    const FRAME: u64 = 16_666_667;
    let mut cadence = Freshness::default();
    // Without labels, a second composition 1.2 ms after each frame.
    for frame in 1..=120 {
        for at in [frame * FRAME, frame * FRAME + 1_200_000] {
            cadence.observe(at, 100_000);
        }
    }
    let sustained = cadence.sustained_interval().unwrap();
    assert!(sustained.abs_diff(FRAME) <= 1, "{sustained}");
    // An uncapped menu on a 1000 Hz display has no pictures to count: its rate
    // is unknown, not the game's from before.
    for tick in 1..=20 {
        cadence.observe(121 * FRAME + tick * 1_000_000, 100_000);
    }
    assert_eq!(cadence.sustained_interval(), None);
}

#[test]
fn cursor_publications_keep_unsubmitted_desktops_fresh_per_stream() {
    // Desktop 8 was replaced by a pointer snapshot of 8. Only the faster
    // consumer already encoded it. A dropped submission doesn't advance 7.
    assert!(desktop_changed(false, 8, 7));
    assert!(!desktop_changed(false, 8, 8));
    assert!(desktop_changed(false, 8, 0));
    assert!(desktop_changed(false, 0, 0));
    assert!(desktop_changed(true, 8, 8));
}

#[test]
fn idd_hardware_cursor_respects_client_cursor_and_keeps_separation_always_on() {
    let cfg = butterpollo_config::config::Config::default();
    assert!(idd_hardware_cursor(&cfg));
    let off = butterpollo_config::config::Config::parse("client_cursor = false\n").unwrap();
    assert!(!idd_hardware_cursor(&off));
    let on = butterpollo_config::config::Config::parse("client_cursor = true\n").unwrap();
    assert!(idd_hardware_cursor(&on));

    // `#222` / `nightjar#262` / `#216`: `idd-push` keeps hardware cursor separation armed
    // unconditionally whenever the driver supports it (matching Desktop Duplication `ddx`);
    // Trackpad/classic streams composite `image.cursor` in the encoder GPU instead of
    // dynamically disarming IddCx mid-stream.
    for config_client_cursor in [false, true] {
        for client_cursor_active in [false, true] {
            for frame_warp_active in [false, true] {
                assert!(idd_hardware_cursor_for_stream(
                    config_client_cursor,
                    client_cursor_active,
                    frame_warp_active,
                ));
            }
        }
    }
}
