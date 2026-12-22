//! Tests for when a picture that has stopped changing is sent again.

use super::*;

const MS: Duration = Duration::from_millis(1);

fn at_rate(rate_millihz: u32) -> Negotiated {
    Negotiated {
        rate_millihz,
        ..Default::default()
    }
}
fn vrr(rate_millihz: u32) -> Negotiated {
    Negotiated {
        vrr_low_latency: true,
        ..at_rate(rate_millihz)
    }
}
fn pyrowave(rate_millihz: u32) -> Negotiated {
    Negotiated {
        codec: 3,
        ..at_rate(rate_millihz)
    }
}
/// The gaps between the resends of a picture that changed once at the start of
/// a session, in milliseconds, each encoded `late` after it was due.
fn gaps(stream: &Negotiated, minimum: &str, desktop: bool, late: Duration) -> Vec<f64> {
    let start = Instant::now();
    let mut still = StillRefresh::new(start, stream, minimum, desktop);
    let mut last = start + MS * 100;
    still.changed(last);
    let mut gaps = vec![];
    while last - start < MS * 10_100 {
        let begin = still.due() + late;
        still.resent(begin);
        gaps.push((begin - last).as_secs_f64() * 1000.);
        last = begin;
    }
    gaps
}
fn close(gap: f64, expected: f64) -> bool {
    (gap - expected).abs() < 0.01
}

#[test]
fn an_unset_rate_starts_at_the_stream_rate_and_ends_at_two_a_second() {
    // Zero, unreadable and infinite values are automatic too.
    for minimum in ["", "0", "fast", "inf", "-20", "nan"] {
        for fps in [30, 60, 120, 240] {
            let gaps = gaps(&at_rate(fps * 1000), minimum, false, Duration::ZERO);
            let period = 1000. / f64::from(fps);
            assert!(close(gaps[0], period), "{fps} fps: {}", gaps[0]);
            assert!(close(gaps[gaps.len() - 1], 500.), "{fps} fps");
            for pair in gaps.windows(2) {
                assert!(pair[1] >= pair[0] - 0.01 && pair[1] <= pair[0] * 1.2);
            }
            assert!(gaps.len() < 80, "{fps} fps: {} resends", gaps.len());
        }
    }
    // Half a second apart is the most, on a stream slower than that too.
    let slow = gaps(&at_rate(500), "", false, Duration::ZERO);
    assert!(slow.iter().all(|gap| close(*gap, 500.)), "{slow:?}");
}

#[test]
fn a_rate_the_user_set_holds_for_as_long_as_the_picture_is_still() {
    for (stream, minimum, expected) in [
        (at_rate(60_000), "20", 50.),
        (at_rate(60_000), "12.5", 80.),
        // As the console shows a quoted value.
        (at_rate(60_000), "\"30\"", 1000. / 30.),
        (at_rate(120_000), " \"12.5\" ", 80.),
        (vrr(120_000), "20", 50.),
        (pyrowave(120_000), "20", 50.),
        // At most the stream rate, at least one a second.
        (at_rate(60_000), "144", 1000. / 60.),
        (at_rate(59_940), "60", 1000. / 59.94),
        (vrr(120_000), "120", 1000. / 120.),
        (at_rate(60_000), "0.2", 1000.),
        (at_rate(500), "20", 1000.),
    ] {
        for desktop in [false, true] {
            let gaps = gaps(&stream, minimum, desktop, Duration::ZERO);
            assert!(
                gaps.iter().all(|gap| close(*gap, expected)),
                "{minimum:?} on {} mHz: {gaps:?}",
                stream.fps_millihz()
            );
        }
    }
}

#[test]
fn a_vrr_display_gets_at_most_48_a_second_and_a_vrr_desktop_keeps_them() {
    for rate in [120_000, 60_000, 48_000] {
        let game = gaps(&vrr(rate), "", false, Duration::ZERO);
        assert!(close(game[0], 1000. / 48.), "{rate} mHz: {}", game[0]);
        assert!(close(game[game.len() - 1], 500.), "{rate} mHz");
        let desktop = gaps(&vrr(rate), "", true, Duration::ZERO);
        assert!(desktop.iter().all(|gap| close(*gap, 1000. / 48.)));
    }
    // Never above the stream rate.
    let film = gaps(&vrr(24_000), "", true, Duration::ZERO);
    assert!(film.iter().all(|gap| close(*gap, 1000. / 24.)));
}

#[test]
fn pyrowave_resends_a_whole_frame_and_so_only_a_few() {
    let resends = gaps(&pyrowave(120_000), "", false, Duration::ZERO);
    assert!(close(resends[0], 1000. / 120.));
    let first_second = resends
        .iter()
        .scan(0., |at, gap| {
            *at += gap;
            Some(*at)
        })
        .take_while(|at| *at < 1_000.)
        .count();
    assert!(first_second <= 8, "{first_second} in the first second");
    assert!(close(resends[resends.len() - 1], 500.));
}

#[test]
fn a_running_source_gets_no_resend_until_a_picture_is_late() {
    let start = Instant::now();
    for (stream, minimum) in [
        (at_rate(60_000), ""),
        (at_rate(60_000), "60"),
        (at_rate(120_000), ""),
        (vrr(120_000), ""),
        (pyrowave(120_000), "120"),
    ] {
        let mut still = StillRefresh::new(start, &stream, minimum, true);
        assert!(close(still.hold().as_secs_f64() * 1000., 66.667));
        still.changed(start);
        // 20 fps games, 24 fps film on a 60 Hz display and 120 fps games alike.
        let mut at = start;
        for interval in [[50_000, 50_000], [33_333, 50_000], [8_333, 8_333]] {
            for i in 0..100 {
                let jitter = 500 * (noise(i, 3) * 4.) as u64;
                at += Duration::from_micros(interval[i % 2] + jitter);
                still.changed(at);
                assert_eq!(still.due(), at + still.hold());
            }
        }
        // A picture after a pause may be the only one: sharpened at once.
        let after = start + MS * 60_000;
        still.changed(after);
        assert!(still.due() < after + MS * 21, "{:?}", still.due() - after);
    }
    // On the beat of the pictures before it, also where 60 ms is off it.
    for (rate, hold) in [(90_000, 66.667), (144_000, 62.5), (240_000, 62.5)] {
        let still = StillRefresh::new(start, &at_rate(rate), "", false);
        let ms = still.hold().as_secs_f64() * 1000.;
        assert!(close(ms, hold), "{rate} mHz: {ms}");
    }
    // A stream slower than that waits for the next picture.
    let slow = StillRefresh::new(start, &at_rate(10_000), "", false);
    assert_eq!(slow.hold(), MS * 100);
    // A rate the user set below 20 a second is not exceeded.
    let rare = StillRefresh::new(start, &at_rate(60_000), "5", false);
    assert_eq!(rare.hold(), MS * 200);
}

#[test]
fn a_new_rate_shows_itself_on_a_still_picture() {
    // Nightjar's desktop clients take back a rate they asked for unless six
    // frames in a row come within 15 % of one frame at it.
    for fps in [30, 60, 90, 120, 240] {
        let resends = gaps(&at_rate(fps * 1000), "", false, Duration::ZERO);
        let period = 1000. / f64::from(fps);
        let run = resends.iter().take_while(|gap| **gap < period * 1.15);
        assert!(run.count() >= 6, "{fps} fps: {:?}", &resends[..8]);
    }
}

#[test]
fn a_game_below_a_new_rate_shows_it_to_an_older_client_and_then_goes_alone() {
    let start = Instant::now();
    let period = |fps: f64| Duration::from_secs_f64(1. / fps);
    for (stream, games) in [
        (at_rate(120_000), [45., 60., 90., 110.]),
        (at_rate(60_000), [24., 30., 45., 50.]),
        (vrr(120_000), [40., 60., 80., 115.]),
    ] {
        let rate = f64::from(stream.fps_millihz()) / 1000.;
        for game in games {
            let mut still = StillRefresh::new(start, &stream, "", false).show_rate(start);
            // As the session loop does it: on the beat, a new picture waits for it.
            let mut sent = vec![];
            let mut resent = start;
            for frame in 0..180 {
                let at = start + period(game).mul_f64(frame as f64 + 0.2 * noise(frame, 3));
                while still.due() <= at {
                    resent = still.due();
                    still.resent(resent);
                    sent.push(resent);
                }
                let begin = still.beat().unwrap_or(at);
                still.changed(begin);
                sent.push(begin);
            }
            let steps = sent.windows(2).map(|pair| pair[1] - pair[0]);
            let shown = steps.take_while(|step| step.abs_diff(period(rate)) <= MS / 100);
            let name = format!("{game} fps on {rate}");
            assert!(shown.count() >= 6, "{name}: {:?}", &sent[..8]);
            let last = start + period(rate) * 8 + period(game);
            assert!(resent <= last, "{name}: {:?}", resent - start);
        }
    }
}

#[test]
fn the_wake_up_time_of_each_resend_does_not_add_up() {
    // Each resend begins 0.3 ms after it was due. Counted from there, a 180
    // fps stream got about 170 of its 180 a second (#110).
    let resends = gaps(&at_rate(180_000), "180", false, Duration::from_micros(300));
    let seconds = resends.iter().sum::<f64>() / 1000.;
    let rate = resends.len() as f64 / seconds;
    assert!((179.5..=180.5).contains(&rate), "{rate} a second");
}

#[test]
fn a_resend_that_was_held_up_is_not_made_up_for() {
    let start = Instant::now();
    let mut still = StillRefresh::new(start, &at_rate(60_000), "60", false);
    still.changed(start);
    // The encoder stalled for 300 ms.
    let begin = start + MS * 300;
    still.resent(begin);
    assert!((still.due() - begin).as_secs_f64() > 0.0166);
}

#[test]
fn a_keyframe_of_a_still_picture_is_sharpened_again() {
    let start = Instant::now();
    let mut still = StillRefresh::new(start, &at_rate(60_000), "", false);
    still.changed(start);
    while still.due() < start + MS * 8_000 {
        still.resent(still.due());
    }
    let keyframe = start + MS * 7_600;
    still.changed(keyframe);
    assert!(still.due() - keyframe < MS * 17);
}
