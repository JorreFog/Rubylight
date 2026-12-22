//! Tests for polled capture source phase, missed refreshes, and late frame notices.

use super::*;

/// A pacer whose claims follow the learned source phase, with the client's
/// Phase Lock steering: without it, a source faster than the stream is claimed
/// on its clock.
fn phase_locked(pacer: Pacer) -> Pacer {
    let mut pacer = pacer.with_source_phase(true).with_spacing(0.75);
    pacer.set_phase_locked(Instant::now(), true);
    pacer
}
/// Claims of such a stream from `captures` (ms), each published on the
/// capture worker's 0.5 ms poll: (claim, presented, published).
fn simulate_polled(period: f64, captures: &[f64]) -> Vec<(f64, f64, f64)> {
    simulate_noticed(period, captures, |_| 0.08, phase_locked)
}
/// As `simulate_polled`, each capture reaching the poll `notice(index)` ms
/// after its present.
fn simulate_noticed(
    period: f64,
    captures: &[f64],
    notice: impl Fn(usize) -> f64,
    configure: impl Fn(Pacer) -> Pacer,
) -> Vec<(f64, f64, f64)> {
    let start = Instant::now();
    let ns = |ms: f64| (ms * 1e6).round() as u64;
    let at = |ms: f64| start + Duration::from_nanos(ns(ms));
    let ms = |instant: Instant| instant.duration_since(start).as_secs_f64() * 1000.;
    let mut pacer = configure(Pacer::new(start, Duration::from_secs_f64(period / 1000.)));
    let mut cadence = crate::capture_policy::Freshness::default();
    let mut claims = vec![];
    let mut newest: Option<(f64, f64)> = None;
    let mut deadline: Option<f64> = None;
    let mut interval: Option<Duration> = None;
    let mut published = 0f64;
    let mut evaluate = |now: f64,
                        newest: &mut Option<(f64, f64)>,
                        deadline: &mut Option<f64>,
                        pacer: &mut Pacer,
                        interval: Option<Duration>| {
        if let Some((presented, publish)) = *newest {
            match pacer.decide(at(now), at(presented), interval) {
                Pace::Claim => {
                    pacer.claimed(at(now));
                    claims.push((now, presented, publish));
                    *newest = None;
                    *deadline = None;
                }
                Pace::WaitUntil(t) => *deadline = Some(ms(t).max(now + 0.001)),
            }
        }
    };
    for (index, &presented) in captures.iter().enumerate() {
        published = published.max(((presented + notice(index)) / 0.5).ceil() * 0.5);
        while let Some(t) = deadline.filter(|t| *t < published) {
            evaluate(t, &mut newest, &mut deadline, &mut pacer, interval);
            if deadline == Some(t) {
                break;
            }
        }
        cadence.observe_focus(ns(presented), ns(published - presented), None);
        pacer.observe_extension(cadence.extends_picture());
        interval = cadence.picture_interval().map(Duration::from_nanos);
        observe_rates(&mut pacer, &cadence);
        pacer.observe_picture(
            cadence
                .picture_start()
                .map(|nanos| start + Duration::from_nanos(nanos)),
            cadence.late_picture_interval().map(Duration::from_nanos),
        );
        newest = Some((presented, published));
        pacer.observe_source(at(presented));
        evaluate(published, &mut newest, &mut deadline, &mut pacer, interval);
    }
    claims
}
/// Claims per second after the first tenth, and the mean and 95th
/// percentile age of the game frame each claim showed when claimed.
fn polled_rate_and_age(claims: &[(f64, f64, f64)], frames: &[f64]) -> (f64, f64, f64) {
    let steady = &claims[claims.len() / 10..];
    let rate = (steady.len() - 1) as f64 * 1000. / (steady.last().unwrap().0 - steady[0].0);
    let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
    let mut ages: Vec<f64> = steady
        .iter()
        .map(|c| c.0 - frames[shown(c.1).max(1) - 1])
        .collect();
    ages.sort_by(f64::total_cmp);
    let mean = ages.iter().sum::<f64>() / ages.len() as f64;
    (rate, mean, ages[ages.len() * 95 / 100])
}
#[test]
fn another_window_beside_a_double_rate_game_does_not_take_fixed_rate_claims() {
    // A 120 Hz game at 60 fps has two updates per period, so its phase never
    // reached the support of one: another window's updates (10-30 a second,
    // no focus labels) were claimed at the spacing limit, the game frame 4 ms
    // later waited a whole frame, and claims alternated 12.5 and 20.8 ms
    // apart with up to 39 % of them showing the other window's update.
    let period = 1000. / 60.;
    for game in [1000. / 120.02, 1000. / 119.98] {
        for other in [1000. / 10., 1000. / 30.] {
            for seed in 0..3 {
                let (compositions, frames) = mixed_desktop_at(game, 30., 30., other, seed * 10);
                let captures: Vec<f64> = compositions.iter().map(|c| c.0).collect();
                let claims = simulate_polled(period, &captures);
                let (rate, _, age) = polled_rate_and_age(&claims, &frames);
                let steady = &claims[claims.len() / 10..];
                let extras = steady
                    .iter()
                    .filter(|c| !compositions[compositions.partition_point(|x| x.0 < c.1)].1)
                    .count();
                let uneven = steady
                    .windows(2)
                    .filter(|w| !(14.5..19.).contains(&(w[1].0 - w[0].0)))
                    .count();
                let case = format!("game {game:.3} ms, other {other:.1} ms, seed {seed}");
                assert!(rate < 60.05, "{case}: {rate:.3} claims/s");
                assert!(age < 1., "{case}: p95 age {age:.2} ms");
                assert!(
                    extras * 100 <= steady.len() * 3,
                    "{case}: {extras} of {} extras",
                    steady.len()
                );
                assert!(uneven * 100 <= steady.len(), "{case}: {uneven} uneven gaps");
            }
        }
    }
}
/// A game drawing one frame every `per` refreshes of a `hz` display, each
/// with a second composition, one frame in `late_every` a refresh late
/// (0: none): the captures and the game's frames (ms).
fn missed_refreshes(hz: f64, per: usize, late_every: usize, seed: u64) -> (Vec<f64>, Vec<f64>) {
    let refresh = 1000. / hz;
    let mut compositions = vec![];
    let mut frames = vec![];
    for frame in 0..3600 {
        let missed = late_every > 0 && (frame + seed as usize) % late_every == 3;
        let slot = (frame * per + usize::from(missed)) as f64;
        let composed = slot * refresh + 2.5 + 0.2 * noise(frame, seed);
        frames.push(composed);
        compositions.push(composed);
        // A second composition of the same frame.
        compositions.push(composed + 0.5 + 1.5 * noise(frame, seed + 1));
    }
    compositions.sort_by(f64::total_cmp);
    frames.sort_by(f64::total_cmp);
    (compositions, frames)
}
/// The share of claims after the first tenth made more than 0.5 ms after
/// their capture was published, in percent.
fn polled_held(claims: &[(f64, f64, f64)]) -> f64 {
    let steady = &claims[claims.len() / 10..];
    steady.iter().filter(|c| c.0 - c.2 > 0.5).count() as f64 * 100. / steady.len() as f64
}
#[test]
fn a_game_frame_that_missed_a_refresh_does_not_take_a_fixed_rate_claim_early() {
    // A 120 Hz game on a 240 or 360 Hz display: a frame that misses its
    // refresh is presented on the next one, 4.2 or 2.8 ms late, off the
    // game's phase. Claimed at the spacing limit, it spent credit the game's
    // next frames then waited for: 60.1 claims a second, 25-34 % of frames
    // held 0.5-2 ms after publishing, p95 age 3-10 ms. Waiting at the phase
    // bound until the late frame could be noticed matters too: cut off right
    // at it, a claim took the frame before, 12.5 ms old. And a late frame
    // that had arrived was held to the phase deadline for an update that
    // could not come before it: 11-22 % of frames held, p95 age 1.4-2.8 ms.
    let period = 1000. / 60.;
    for (hz, per) in [(240., 2), (360., 3)] {
        for late_every in [7, 13, 29] {
            for seed in 0..3 {
                let (compositions, frames) = missed_refreshes(hz, per, late_every, seed);
                let claims = simulate_polled(period, &compositions);
                let (rate, mean, p95) = polled_rate_and_age(&claims, &frames);
                let held = polled_held(&claims);
                let case =
                    format!("{hz} Hz, a missed refresh every {late_every} frames, seed {seed}");
                assert!(rate < 60.07, "{case}: {rate:.3} claims/s");
                assert!(mean < 0.5, "{case}: mean age {mean:.2} ms");
                assert!(p95 < 1., "{case}: p95 age {p95:.2} ms");
                assert!(held < 1., "{case}: {held:.1} % held");
            }
        }
    }
}
#[test]
fn a_missed_refresh_on_a_120_hz_display_costs_one_stale_claim() {
    // A 60 or 120 Hz game on a 120 Hz display: a frame that misses its
    // refresh comes half a period late, past the phase bound, so the claim
    // at the bound shows the frame before. Waiting past the bound for a
    // 60 Hz game only made that claim older (p95 age 22.2 ms against 21.2),
    // and spacing the next claim from it held the game's next frame on its
    // cadence too: two held claims a miss instead of one.
    let period = 1000. / 60.;
    for (game, per) in [(60, 2), (120, 1)] {
        for late_every in [7, 13] {
            for seed in 0..3 {
                let (compositions, frames) = missed_refreshes(120., per, late_every, seed);
                // At the stream's rate it goes out as it arrives without the lock.
                let claims = if game == 60 {
                    simulate_noticed(
                        period,
                        &compositions,
                        |_| 0.08,
                        |pacer| pacer.with_source_phase(true).with_fixed_refresh(true),
                    )
                } else {
                    simulate_polled(period, &compositions)
                };
                let (rate, _, p95) = polled_rate_and_age(&claims, &frames);
                let held = polled_held(&claims);
                let case = format!(
                    "{game} Hz game, a missed refresh every {late_every} frames, seed {seed}"
                );
                assert!(rate < 60.02, "{case}: {rate:.3} claims/s");
                assert!(p95 < period * 1.25 + 0.6, "{case}: p95 age {p95:.2} ms");
                let misses = 100. / late_every as f64;
                assert!(held < misses + 1., "{case}: {held:.1} % held");
            }
        }
    }
}
#[test]
fn a_double_rate_game_that_moves_a_refresh_is_followed_within_three_of_its_frames() {
    // A 120 Hz game on a 240 Hz display whose frames move one refresh for
    // good is half its cycle off the learned phase. Kept for three stream
    // periods, the old phase held the claim after the move to the phase
    // bound, showing a frame 5.4 ms old; three of the game's frames drop it.
    let period = 1000. / 60.;
    for (hz, per) in [(240., 2), (360., 3)] {
        let refresh = 1000. / hz;
        for seed in 0..3 {
            let mut compositions = vec![];
            let mut frames = vec![];
            for frame in 0..3600 {
                let slot = (frame * per + usize::from(frame >= 1800)) as f64;
                let composed = slot * refresh + 2.5 + 0.2 * noise(frame, seed);
                frames.push(composed);
                compositions.push(composed);
                compositions.push(composed + 0.5 + 1.5 * noise(frame, seed + 1));
            }
            compositions.sort_by(f64::total_cmp);
            frames.sort_by(f64::total_cmp);
            let moved = frames[1800];
            let claims = simulate_polled(period, &compositions);
            let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
            for claim in claims.iter().filter(|c| c.0 >= moved && c.0 < moved + 300.) {
                let age = claim.0 - frames[shown(claim.1) - 1];
                let case = format!(
                    "{hz} Hz, seed {seed}, claim {:.2} ms after the move",
                    claim.0 - moved
                );
                assert!(age < 1., "{case}: age {age:.2} ms");
                assert!(
                    claim.0 - claim.2 <= 0.5,
                    "{case}: held {:.2} ms",
                    claim.0 - claim.2
                );
            }
        }
    }
}
#[test]
fn another_window_on_the_other_refreshes_does_not_become_a_double_rate_games_phase() {
    // A 120 Hz game on a 240 Hz display with its second compositions, and
    // another window updating 30 to 70 times a second on the refreshes in
    // between. At 50 to 70 a second they filled 80 % of the quarter-period
    // cycles together with the game's frames, the phase was learned at four
    // updates a period, and up to 14 % of claims showed the other window's
    // update between two game frames.
    let period = 1000. / 60.;
    let refresh = 1000. / 240.;
    for other_every in [8usize, 4, 3] {
        for seed in 0..3u64 {
            let mut compositions = vec![];
            let mut frames = vec![];
            for slot in 0..30 * 240usize {
                let at = slot as f64 * refresh + 2.5;
                if slot % 2 == 0 {
                    let frame = slot / 2;
                    let composed = at + 0.8 * noise(frame, seed * 10);
                    frames.push(composed);
                    compositions.push((composed, true));
                    // Its second composition, a tenth of them 2 to 3 ms later.
                    let late = noise(frame, seed * 10 + 1);
                    let second = if late > 0.9 {
                        2. + 10. * (late - 0.9)
                    } else {
                        0.8 + 0.5 * late
                    };
                    compositions.push((composed + second, true));
                } else if (slot / 2 + seed as usize * 10).is_multiple_of(other_every)
                    || noise(slot, seed * 10 + 2) * other_every as f64 > other_every as f64 - 1.
                {
                    compositions.push((at + 0.2 * noise(slot, seed * 10 + 3), false));
                }
            }
            compositions.sort_by(|a, b| a.0.total_cmp(&b.0));
            let captures: Vec<f64> = compositions.iter().map(|c| c.0).collect();
            let claims = simulate_polled(period, &captures);
            let (rate, _, age) = polled_rate_and_age(&claims, &frames);
            let steady = &claims[claims.len() / 10..];
            let extras = steady
                .iter()
                .filter(|c| !compositions[compositions.partition_point(|x| x.0 < c.1)].1)
                .count();
            let uneven = steady
                .windows(2)
                .filter(|w| !(14.5..19.).contains(&(w[1].0 - w[0].0)))
                .count();
            let case = format!("other window on every {other_every}th refresh, seed {seed}");
            assert!(rate < 60.08, "{case}: {rate:.3} claims/s");
            assert!(age < 1., "{case}: p95 age {age:.2} ms");
            assert!(
                extras * 100 <= steady.len(),
                "{case}: {extras} of {} extras",
                steady.len()
            );
            assert!(uneven * 100 <= steady.len(), "{case}: {uneven} uneven gaps");
        }
    }
}
/// A game's frames at `times` (ms), each with a second composition 0.1-1 ms
/// later: the captures and the frames.
fn with_second_compositions(times: &[f64], seed: u64) -> (Vec<f64>, Vec<f64>) {
    let mut captures: Vec<f64> = times
        .iter()
        .enumerate()
        .flat_map(|(frame, &at)| [at, at + 0.1 + 0.9 * noise(frame, seed + 1)])
        .collect();
    captures.sort_by(f64::total_cmp);
    let mut frames = times.to_vec();
    frames.sort_by(f64::total_cmp);
    (captures, frames)
}
/// The oldest game frame a claim after the first tenth showed, in ms, and how
/// many of those claims showed the same frame as the claim before.
fn polled_oldest_and_repeats(claims: &[(f64, f64, f64)], frames: &[f64]) -> (f64, usize) {
    let steady = &claims[claims.len() / 10..];
    let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
    let oldest = steady
        .iter()
        .map(|c| c.0 - frames[shown(c.1).max(1) - 1])
        .fold(0., f64::max);
    let repeats = steady
        .windows(2)
        .filter(|w| shown(w[0].1) == shown(w[1].1))
        .count();
    (oldest, repeats)
}
#[test]
fn an_in_phase_frame_noticed_late_is_claimed_once_allowed() {
    // A game at two or four times the stream rate whose captures reach the
    // claim more than about two phase radii after their present: an in-phase
    // capture waited for the game's next frame, noticed as late, and so on
    // to the phase bound. A 240 Hz game at 120 fps noticed 0.9-1.5 ms late
    // took 88-105 claims a second, p95 age 4.3-5.8 ms.
    for (period, game, notice) in [
        (1000. / 60., 1000. / 120., 2.0..2.5),
        (1000. / 60., 1000. / 240., 2.0..2.5),
        (1000. / 120., 1000. / 240., 1.0..1.5),
    ] {
        for seed in 0..3 {
            let times: Vec<f64> = (0..(20_000. / game) as usize)
                .map(|frame| frame as f64 * game + 2.5 + 0.3 * noise(frame, seed))
                .collect();
            let (captures, frames) = with_second_compositions(&times, seed);
            let claims = simulate_noticed(
                period,
                &captures,
                |index| notice.start + (notice.end - notice.start) * noise(index, seed + 7),
                phase_locked,
            );
            let (rate, _, p95) = polled_rate_and_age(&claims, &frames);
            let case = format!(
                "{:.0} fps, a {:.0} Hz game noticed {notice:?} ms late, seed {seed}",
                1000. / period,
                1000. / game
            );
            assert!(
                (rate - 1000. / period).abs() < 0.2,
                "{case}: {rate:.2} claims/s"
            );
            assert!(p95 < notice.end + 1., "{case}: p95 age {p95:.2} ms");
        }
    }
}
#[test]
fn a_jittery_double_rate_game_noticed_late_is_waited_for_as_long_as_its_notice() {
    // A 120 Hz game at 60 fps whose frames come up to 1 ms off their cadence
    // and are noticed 0.5-2.5 ms late. A wait for its next frame that ended
    // a fixed millisecond after the picture interval's prediction took the
    // frame before, 10 ms old, for one claim in twenty.
    let period = 1000. / 60.;
    let game = 1000. / 120.;
    for seed in 0..3 {
        let times: Vec<f64> = (0..2400)
            .map(|frame| frame as f64 * game + 2.5 + 2. * (noise(frame, seed + 5) - 0.5))
            .collect();
        let (captures, frames) = with_second_compositions(&times, seed);
        let claims = simulate_noticed(
            period,
            &captures,
            |index| 0.5 + 2. * noise(index, seed + 99),
            phase_locked,
        );
        let (rate, _, p95) = polled_rate_and_age(&claims, &frames);
        let case = format!("seed {seed}");
        assert!((rate - 60.).abs() < 0.1, "{case}: {rate:.2} claims/s");
        assert!(p95 < 3.3, "{case}: p95 age {p95:.2} ms");
    }
}
#[test]
fn a_jittery_double_rate_game_frame_just_early_of_its_phase_does_not_wait_for_itself() {
    // A 120 Hz game at 60 fps whose frames come up to 1 ms off their cadence,
    // beside second compositions that pull the learned center late. A frame
    // 1.2-1.8 ms early, just outside the radius, waited for the update it
    // was to the phase bound: 3-4 gaps of 21.8 ms a run, frames 6.6 ms old.
    let period = 1000. / 60.;
    let game = 1000. / 120.;
    for seed in 0..2 {
        let times: Vec<f64> = (0..3600)
            .map(|frame| frame as f64 * game + 2.5 + 2. * (noise(frame, seed + 5) - 0.5))
            .collect();
        let (captures, frames) = with_second_compositions(&times, seed);
        let claims = simulate_polled(period, &captures);
        let steady = &claims[claims.len() / 10..];
        let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
        let age = steady
            .iter()
            .map(|c| c.0 - frames[shown(c.1).max(1) - 1])
            .fold(0., f64::max);
        let gap = steady
            .windows(2)
            .map(|w| w[1].0 - w[0].0)
            .fold(0., f64::max);
        let case = format!("seed {seed}");
        assert!(age < 3., "{case}: max age {age:.2} ms");
        // Jitter alone spaces claims up to 19 ms; the wait made 21-22 ms.
        assert!(gap < 20., "{case}: longest gap {gap:.2} ms");
    }
}
#[test]
fn a_double_rate_game_that_stalls_or_halves_is_not_held_for_frames_that_do_not_come() {
    // A 120 Hz game at 60 fps whose frames stop for a 30 ms hitch or a
    // 200 ms pause, or fall to 60 Hz every other 2 s. Held to the phase
    // bound for the frame the phase predicted, the claim before a hitch or
    // pause showed a frame 14 ms old, against 9.6 ms where the picture
    // interval's wait ends; at 60 Hz the phase still waited for the game's
    // other frame of the period, and claims showed frames up to 16.9 ms old,
    // some twice.
    let period = 1000. / 60.;
    let game = 1000. / 120.;
    for seed in 0..3 {
        let hitches: Vec<f64> = (0..3600)
            .map(|frame| frame as f64 * game + 2.5 + (frame / 60) as f64 * (30. - game))
            .collect();
        let pauses: Vec<f64> = (0..3000)
            .map(|frame| frame as f64 * game + 2.5 + (frame / 240) as f64 * 200.)
            .collect();
        let mut halves = vec![];
        let mut at = 2.5;
        while at < 30_000. {
            halves.push(at);
            at += if ((at / 2000.) as usize).is_multiple_of(2) {
                game
            } else {
                2. * game
            };
        }
        for (name, times, oldest_limit) in [
            ("a 30 ms hitch every 60 frames", hitches, 10.2),
            ("a 200 ms pause every 240 frames", pauses, 10.2),
            ("120 and 60 Hz in turns of 2 s", halves, 1.5),
        ] {
            let times: Vec<f64> = times
                .iter()
                .enumerate()
                .map(|(frame, at)| at + 0.3 * noise(frame, seed))
                .collect();
            let (captures, frames) = with_second_compositions(&times, seed);
            let mut claims = simulate_polled(period, &captures);
            // Once a picture has stood for 50 ms, it is sent again as a still one.
            claims.retain(|(claim, at, _)| claim - at < 48.);
            let (oldest, repeats) = polled_oldest_and_repeats(&claims, &frames);
            let case = format!("{name}, seed {seed}");
            assert!(oldest < oldest_limit, "{case}: a claim {oldest:.2} ms old");
            assert_eq!(repeats, 0, "{case}: claims showing a frame twice");
        }
    }
}

#[test]
fn double_rate_wgc_with_capture_jitter_never_claims_stale_mid_interval_frame() {
    // #144: 60 fps stream on a 120 Hz WGC source (8.333 ms intervals) with
    // 1.0-1.8 ms capture notice jitter. A notice deadline without jitter margin
    // expired ~0.1-0.4 ms before the next 16.67 ms frame published, claiming the
    // stale 8.333 ms frame (~8.5-10.1 ms old) and bouncing present intervals
    // between 8.333 ms and 25.000 ms.
    let period = 1000. / 60.;
    let source_interval = 1000. / 120.;
    for seed in 0..4 {
        let frames: Vec<f64> = (0..1200)
            .map(|frame| frame as f64 * source_interval + 0.15 * (noise(frame, seed) - 0.5))
            .collect();
        let detect = |i: usize| 1.0 + 0.8 * noise(i, seed + 77);
        let claims = simulate_captures(period, &frames, detect, phase_locked);
        let steady = &claims[claims.len() / 10..];
        let stale_claims = steady
            .iter()
            .filter(|(claim, presented)| claim - presented >= 4.0)
            .count();
        assert_eq!(
            stale_claims, 0,
            "seed {seed}: {stale_claims} stale mid-interval claims"
        );
        let bounces = steady
            .windows(2)
            .filter(|w| {
                let dt = w[1].1 - w[0].1;
                !(15.0..=18.5).contains(&dt)
            })
            .count();
        assert_eq!(bounces, 0, "seed {seed}: {bounces} present-cadence bounces");
        let rate = (steady.len() - 1) as f64 * 1000. / (steady.last().unwrap().0 - steady[0].0);
        assert!((rate - 60.).abs() < 0.2, "seed {seed}: {rate:.3} fps");
    }
}

#[test]
fn missed_f16_on_120hz_source_at_60fps_keeps_claim_cadence_within_4ms_budget() {
    // #144 Type B: 120 Hz source (8.333 ms) streamed at 60 fps (16.667 ms).
    // When F_16 misses/is skipped (so F_8 is followed by F_25 or F_33), holding
    // F_8 to bound + 1 ms (21.83 ms) created > 4 ms claim errors (21.0-21.7 ms
    // followed by 11.8-12.5 ms). Capping multiple == 2 holds within period + 3.5 ms
    // keeps every claim-to-claim interval inside the < 4 ms error budget while
    // normal on-time F_16 frames are still claimed without falling back to F_8.
    let period = 1000. / 60.;
    let source_interval = 1000. / 120.;
    let mut frames = Vec::new();
    for slot in 0..720usize {
        // Every 32nd 120 Hz slot that falls on F_16 (and the following F_25) is
        // omitted so F_8 is held until the timeout, then F_33 arrives on grid.
        let cycle_slot = slot % 32;
        if slot >= 96 && (cycle_slot == 16 || cycle_slot == 17) {
            continue;
        }
        frames.push(slot as f64 * source_interval);
    }
    let detect = |i: usize| 0.5 + 0.3 * noise(i, 42);
    let claims = simulate_captures(period, &frames, detect, phase_locked);
    let steady = &claims[claims.len() / 5..];
    for (idx, w) in steady.windows(2).enumerate() {
        let dc = w[1].0 - w[0].0;
        assert!(
            (dc - period).abs() <= 3.7,
            "pair {idx}: claim interval {dc:.3} ms exceeded < 4 ms budget around {period:.3} ms"
        );
    }
    // Outside the intentionally dropped F_16 windows, normal F_16 frames are claimed fresh.
    let normal_stale = steady
        .iter()
        .filter(|(claim, presented)| {
            let slot = (presented / source_interval).round() as usize;
            slot % 2 == 1 && (claim - presented) >= 4.0 && !(slot % 32 == 15)
        })
        .count();
    assert_eq!(
        normal_stale, 0,
        "unexpected stale F_8 claims on normal frames"
    );

    // Even when `source_interval` is `None` (so `picture_due` does not cap),
    // the `multiple == 2` bound keeps `last_claim -> claim` within <= period + 3.5 ms.
    let start = Instant::now();
    let period_dur = Duration::from_secs_f64(1. / 60.);
    let half = period_dur / 2;
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    for slot in 0..64u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at, at, Some(half));
            pacer.claimed(at);
        }
    }
    let last_claim = pacer.last_claim.unwrap();
    let f8 = start + half * 63;
    pacer.observe_source(f8);
    let Pace::WaitUntil(deadline) = pacer.decide(f8, f8, None) else {
        panic!("expected F_8 to wait for F_16");
    };
    assert!(
        deadline.duration_since(last_claim) <= period_dur + Duration::from_micros(3500),
        "multiple == 2 bound exceeded < 4 ms budget: {:?}",
        deadline.duration_since(last_claim) - period_dur
    );
}

#[test]
fn wgc_early_wake_during_phase_lock_step_waits_for_next_picture_instead_of_claiming_stale_in_phase()
{
    // Regression: when Phase Lock requests a discrete picture step on 2x (120 Hz -> 60 fps: +1
    // picture = 25 ms) or 3x (180 Hz -> 60 fps: +1 picture = 22.22 ms or +2 pictures = 27.78 ms),
    // early or repeated encoder wakes on an earlier in-phase picture must wait for the intended
    // stepped source slot instead of inflating self.notices and claiming early, while still
    // falling back cleanly once the bounded wait deadline passes.
    let period_dur = Duration::from_secs_f64(1. / 60.);

    // 1) 2x source (120 Hz -> 60 fps), +1 picture step (25 ms): repeated wakes at +19, +22,
    // +22.1, +24.5 ms all wait for the +25 ms picture; once past deadline, fallback claims.
    for extra_credit_ms in [0u64, 15] {
        let start = Instant::now();
        let half = period_dur / 2;
        let mut pacer = Pacer::new(start, period_dur)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..64u32 {
            let at = start + half * slot;
            pacer.observe_source(at);
            if slot % 2 == 0 {
                let _ = pacer.decide(at, at, Some(half));
                pacer.claimed(at);
            }
        }
        let last_claim = pacer.last_claim.unwrap();
        let stepped = period_dur + half;
        pacer.set_phase_locked(last_claim, true);
        pacer.set_period(last_claim, stepped);
        // Optionally give extra credit beforehand so `allowed` sits at `0.75 * stepped = 18.75 ms`.
        if extra_credit_ms > 0 {
            pacer.set_period(last_claim + Duration::from_millis(extra_credit_ms), stepped);
        }
        let older_pic = last_claim + period_dur;
        pacer.observe_source(older_pic);
        let mut last_deadline = None;
        for wake_us in [19_000u64, 22_000, 22_100, 24_500, 25_100] {
            let wake = last_claim + Duration::from_micros(wake_us);
            let decision = pacer.decide(wake, older_pic, Some(half));
            match decision {
                Pace::WaitUntil(dl) => {
                    assert!(dl > wake, "deadline must stay ahead of wake {wake_us} us");
                    if let Some(prev_dl) = last_deadline {
                        assert_eq!(
                            dl, prev_dl,
                            "stepped wait deadline must stay fixed across repeated wakes"
                        );
                    }
                    last_deadline = Some(dl);
                }
                Pace::Claim => panic!(
                    "2x step (extra_credit={extra_credit_ms}ms) claimed older picture at +{wake_us} us"
                ),
            }
        }
        // Early wakes on the older picture must not inflate the notice allowance.
        assert!(
            pacer.notice() <= Duration::from_millis(2),
            "2x step early wakes inflated notice allowance to {:?}",
            pacer.notice()
        );
        // When the stepped picture arrives at +25 ms, it matches the stepped slot and claims immediately.
        let stepped_pic = last_claim + stepped;
        pacer.observe_source(stepped_pic);
        assert!(
            matches!(
                pacer.decide(stepped_pic, stepped_pic, Some(half)),
                Pace::Claim
            ),
            "2x intended +25 ms stepped picture must claim immediately"
        );
        // If the stepped picture never arrived, polling at or past the bounded deadline falls back.
        let deadline = last_deadline.unwrap();
        assert!(
            matches!(pacer.decide(deadline, older_pic, Some(half)), Pace::Claim),
            "bounded fallback must claim once deadline is reached"
        );
    }

    // 2) 3x source (180 Hz -> 60 fps), +1 step (22.22 ms) and +2 step (27.78 ms).
    for step_pics in [1u32, 2] {
        let start = Instant::now();
        let third = period_dur / 3;
        let mut pacer = Pacer::new(start, period_dur)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..96u32 {
            let at = start + third * slot;
            pacer.observe_source(at);
            if slot % 3 == 0 {
                let _ = pacer.decide(at, at, Some(third));
                pacer.claimed(at);
            }
        }
        let last_claim = pacer.last_claim.unwrap();
        let stepped = period_dur + third * step_pics;
        pacer.set_phase_locked(last_claim, true);
        pacer.set_period(last_claim, stepped);
        // Earlier in-phase picture one cycle before the stepped target.
        let older_pic = last_claim + stepped - third;
        pacer.observe_source(older_pic);
        for delta_us in [100u64, 1_500, 3_000] {
            let wake = older_pic + Duration::from_micros(delta_us);
            assert!(
                matches!(
                    pacer.decide(wake, older_pic, Some(third)),
                    Pace::WaitUntil(_)
                ),
                "3x +{step_pics} step claimed older picture {delta_us} us after older_pic"
            );
        }
        let stepped_pic = last_claim + stepped;
        pacer.observe_source(stepped_pic);
        assert!(
            matches!(
                pacer.decide(stepped_pic, stepped_pic, Some(third)),
                Pace::Claim
            ),
            "3x +{step_pics} intended stepped picture must claim immediately"
        );
    }

    // 3) 2x source with 1.25 ms early source jitter on the previous-cycle picture (15.417 ms)
    // and 300 us normal notice latency: early-radius tightening must not shorten the stepped
    // deadline and claim the stale picture at 19.1 ms or 25.1 ms.
    let start = Instant::now();
    let half = period_dur / 2;
    let notice = Duration::from_micros(300);
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    for slot in 0..64u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at + notice, at, Some(half));
            pacer.claimed(at + notice);
        }
    }
    let last_presented = start + half * 62;
    let stepped = period_dur + half;
    pacer.set_phase_locked(last_presented + notice, true);
    pacer.set_period(last_presented + notice, stepped);
    pacer.set_period(last_presented + Duration::from_millis(15), stepped);
    let jittery_older = last_presented + period_dur - Duration::from_micros(1_250);
    pacer.observe_source(jittery_older);
    let mut fixed_dl = None;
    for wake_us in [19_100u64, 22_000, 25_100] {
        let wake = last_presented + Duration::from_micros(wake_us);
        match pacer.decide(wake, jittery_older, Some(half)) {
            Pace::WaitUntil(dl) => {
                assert!(dl > wake);
                if let Some(prev) = fixed_dl {
                    assert_eq!(dl, prev, "jittery older picture deadline must stay fixed");
                }
                fixed_dl = Some(dl);
            }
            Pace::Claim => panic!(
                "jittery earlier picture (1.25 ms early) claimed prematurely at +{wake_us} us"
            ),
        }
    }
    let stepped_pic = last_presented + stepped;
    pacer.observe_source(stepped_pic);
    assert!(matches!(
        pacer.decide(stepped_pic + notice, stepped_pic, Some(half)),
        Pace::Claim
    ));
    assert!(matches!(
        pacer.decide(fixed_dl.unwrap(), jittery_older, Some(half)),
        Pace::Claim
    ));

    // 4) Source-phase recovery (`reset_source_phase` 100 ms before a 25 ms discrete step, 300 us
    // notice): even before SourcePhase re-learns a center (count < 32), the earlier +16.667 ms
    // picture must still wait for the intended +25 ms stepped slot instead of claiming at +19.1 ms.
    let start = Instant::now();
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    for slot in 0..64u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at + notice, at, Some(half));
            pacer.claimed(at + notice);
        }
    }
    pacer.reset_source_phase();
    // Run 100 ms (12 source pictures < 32 observations) so SourcePhase still has no learned center.
    for slot in 64..76u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at + notice, at, Some(half));
            pacer.claimed(at + notice);
        }
    }
    let last_presented = start + half * 74;
    let stepped = period_dur + half;
    pacer.set_phase_locked(last_presented + notice, true);
    pacer.set_period(last_presented + notice, stepped);
    pacer.set_period(last_presented + Duration::from_millis(15), stepped);
    let older_pic = last_presented + period_dur;
    pacer.observe_source(older_pic);
    let mut recovery_dl = None;
    for wake_us in [19_100u64, 22_000, 24_500, 25_100] {
        let wake = last_presented + Duration::from_micros(wake_us);
        match pacer.decide(wake, older_pic, Some(half)) {
            Pace::WaitUntil(dl) => {
                assert!(dl > wake);
                if let Some(prev) = recovery_dl {
                    assert_eq!(dl, prev, "recovery stepped deadline must stay fixed");
                }
                recovery_dl = Some(dl);
            }
            Pace::Claim => {
                panic!("source-phase recovery claimed older picture prematurely at +{wake_us} us")
            }
        }
    }
    let stepped_pic = last_presented + stepped;
    pacer.observe_source(stepped_pic);
    assert!(matches!(
        pacer.decide(stepped_pic + notice, stepped_pic, Some(half)),
        Pace::Claim
    ));
    assert!(matches!(
        pacer.decide(recovery_dl.unwrap(), older_pic, Some(half)),
        Pace::Claim
    ));

    // 5) Bypassed pacing claim (IDR or encoder rebuild): picture A waits, then newer picture B
    // bypasses `decide_capture` and claims via `claimed_at(now, pic_b)`. The subsequent 25 ms step
    // must anchor to B (not stale A) so `B + 16.667 ms` waits at `B + 19.1 ms`.
    let start = Instant::now();
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    for slot in 0..64u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at + notice, at, Some(half));
            pacer.claimed_at(at + notice, at);
        }
    }
    let pic_a = start + half * 63; // waiting mid-interval picture
    pacer.observe_source(pic_a);
    assert!(matches!(
        pacer.decide(pic_a + notice, pic_a, Some(half)),
        Pace::WaitUntil(_)
    ));
    // Newer picture B arrives and bypasses `decide_capture` (IDR/rebuild).
    let pic_b = start + half * 64;
    pacer.observe_source(pic_b);
    pacer.claimed_at(pic_b + notice, pic_b);
    let stepped = period_dur + half;
    pacer.set_phase_locked(pic_b + notice, true);
    pacer.set_period(pic_b + notice, stepped);
    pacer.set_period(pic_b + Duration::from_millis(15), stepped);
    let next_unstepped = pic_b + period_dur;
    pacer.observe_source(next_unstepped);
    assert!(
        matches!(
            pacer.decide(
                pic_b + Duration::from_micros(19_100),
                next_unstepped,
                Some(half)
            ),
            Pace::WaitUntil(_)
        ),
        "IDR/rebuild bypass must anchor step to picture B, not stale waiting picture A"
    );

    // 6) Active single-rate learned phase (`multiple == 1`, `center.is_some()`, `has_surplus()`)
    // alongside a real 8.333 ms source interval must not defeat the unified stepped-target wait
    // at +19.1 ms or +25.1 ms.
    let start = Instant::now();
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    // Feed 32 frames at 60 Hz each with a +500 us second WGC composition (64 observations in 32
    // periods): SourcePhase learns a single-rate center with `has_surplus() == true` and
    // `multiple == 1`.
    for i in 0..32u32 {
        let at = start + period_dur * i;
        pacer.observe_source(at);
        pacer.observe_source(at + Duration::from_micros(500));
    }
    let anchor = start + period_dur * 32;
    pacer.observe_source(anchor);
    let _ = pacer.decide(anchor + notice, anchor, Some(period_dur));
    pacer.claimed_at(anchor + notice, anchor);
    let phase = pacer.source_phase.as_ref().unwrap();
    assert!(phase.center.is_some());
    assert!(phase.has_surplus());
    assert_eq!(phase.multiple, 1);
    let stepped = period_dur + half;
    pacer.set_phase_locked(anchor + notice, true);
    pacer.set_period(anchor + notice, stepped);
    pacer.set_period(anchor + Duration::from_millis(15), stepped);
    let older_pic = anchor + period_dur;
    for wake_us in [19_100u64, 25_100] {
        assert!(
            matches!(
                pacer.decide(
                    anchor + Duration::from_micros(wake_us),
                    older_pic,
                    Some(half)
                ),
                Pace::WaitUntil(_)
            ),
            "active multiple==1 phase must still wait at +{wake_us} us during 25 ms step"
        );
    }
    // When the intended stepped picture arrives, single-rate prediction must stay bypassed
    // throughout the discrete step so the intended picture claims immediately instead of
    // deferring to the following source update (full-period skip).
    let intended_pic = anchor + stepped;
    pacer.observe_source(intended_pic);
    assert!(
        matches!(
            pacer.decide(intended_pic + notice, intended_pic, Some(half)),
            Pace::Claim
        ),
        "active multiple==1 phase must claim the intended stepped picture immediately"
    );
    // Also verify 180 Hz -> 60 Hz dupes -> 180 Hz +2 step (27.778 ms): 4th picture waits, 5th
    // (intended) claims immediately instead of skipping to the 6th.
    let third = period_dur / 3;
    let stepped_3x = period_dur + third * 2;
    pacer.set_phase_step(Some(third));
    pacer.set_period(anchor + notice, stepped_3x);
    pacer.set_period(anchor + Duration::from_millis(20), stepped_3x);
    let fourth_pic = anchor + period_dur + third;
    pacer.observe_source(fourth_pic);
    assert!(matches!(
        pacer.decide(fourth_pic + notice, fourth_pic, Some(third)),
        Pace::WaitUntil(_)
    ));
    let fifth_pic = anchor + stepped_3x;
    pacer.observe_source(fifth_pic);
    assert!(
        matches!(
            pacer.decide(fifth_pic + notice, fifth_pic, Some(third)),
            Pace::Claim
        ),
        "active multiple==1 phase must claim the intended 5th picture on a 3x +2 step"
    );

    // 7) 3x source (180 Hz -> 60 fps) taking a +2 picture step (27.778 ms) after recovery with
    // `source_interval = None` OR a temporarily inflated stale median (`Some(11.111 ms)` = 90 Hz)
    // and +0.5 ms jitter on the +22.222 ms picture (+22.722 ms, woken at +23.022 ms): both
    // `set_phase_step` and the >0.55-period cap keep single-picture tolerance (~2.78 ms), so it
    // waits for +27.778 ms and claims +27.778 ms immediately.
    for (with_phase_step, stale_interval) in [
        (true, None),
        (false, None),
        (true, Some(Duration::from_micros(11_111))),
        (false, Some(Duration::from_micros(11_111))),
    ] {
        let start = Instant::now();
        let mut pacer = Pacer::new(start, period_dur)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..96u32 {
            let at = start + third * slot;
            pacer.observe_source(at);
            if slot % 3 == 0 {
                let _ = pacer.decide(at + notice, at, Some(third));
                pacer.claimed_at(at + notice, at);
            }
        }
        pacer.reset_source_phase();
        let anchor = start + third * 93;
        let stepped_2 = period_dur + third * 2;
        pacer.set_phase_locked(anchor + notice, true);
        if with_phase_step {
            pacer.set_phase_step(Some(third));
        }
        pacer.set_period(anchor + notice, stepped_2);
        pacer.set_period(anchor + Duration::from_millis(20), stepped_2);
        let jittery_prev = anchor + period_dur + third + Duration::from_micros(500); // +22.722 ms
        let wake = jittery_prev + notice; // +23.022 ms
        assert!(
            matches!(
                pacer.decide(wake, jittery_prev, stale_interval),
                Pace::WaitUntil(_)
            ),
            "3x +2 step recovery (phase_step={with_phase_step}, interval={stale_interval:?}) must wait for +27.778 ms target"
        );
        let fifth_pic = anchor + stepped_2;
        assert!(
            matches!(
                pacer.decide(fifth_pic + notice, fifth_pic, stale_interval),
                Pace::Claim
            ),
            "3x +2 step recovery (phase_step={with_phase_step}, interval={stale_interval:?}) must claim +27.778 ms target"
        );
    }

    // 8) Credit-constrained intended stepped picture (+1 and +2 on 180 Hz -> 60 fps, with
    // source_phase both enabled and disabled): if the intended picture arrives slightly before
    // pacing credit refills (`now < allowed`), wait only until `allowed` instead of letting
    // prediction extend past the following source picture.
    for source_phase in [true, false] {
        for step_pics in [1u32, 2] {
            let start = Instant::now();
            let mut pacer = Pacer::new(start, period_dur)
                .with_source_phase(source_phase)
                .with_spacing(0.75);
            for slot in 0..96u32 {
                let at = start + third * slot;
                pacer.observe_source(at);
                if slot % 3 == 0 {
                    let _ = pacer.decide(at + notice, at, Some(third));
                    pacer.claimed_at(at + notice, at);
                }
            }
            // Simulate a fresh IDR bypass 1 source slot (+5.56 ms) after slot 93, draining credit
            // slightly negative (-0.17) so `allowed` sits ~1 ms past `intended + notice`.
            let anchor = start + third * 94;
            pacer.observe_source(anchor);
            pacer.claimed_at(anchor + notice, anchor);
            let stepped = period_dur + third * step_pics;
            pacer.set_phase_locked(anchor + notice, true);
            pacer.set_phase_step(Some(third));
            pacer.set_period(anchor + notice, stepped);
            let intended = anchor + stepped;
            pacer.observe_source(intended);
            let arrival = intended + notice;
            let allowed = pacer.allowed_at(arrival);
            assert!(
                allowed > arrival,
                "fixture must be credit-constrained (allowed={allowed:?}, arrival={arrival:?})"
            );
            let decision = pacer.decide(arrival, intended, Some(third));
            assert_eq!(
                decision,
                Pace::WaitUntil(allowed),
                "source_phase={source_phase}, +{step_pics} step must wait only until allowed, not skip to next picture"
            );
            assert_eq!(
                pacer.decide(allowed, intended, Some(third)),
                Pace::Claim,
                "source_phase={source_phase}, +{step_pics} step must claim intended picture once credit is ready"
            );
        }
    }

    // 9) Learned 120 Hz -> 60 fps +1 step (25 ms) with 300 us notice, a +1.25 ms late anchor,
    // nominal intervening capture (+16.667 ms -> 15.417 ms after anchor), and +1.25 ms late
    // intended picture (+25.000 ms after anchor, noticed at +25.300 ms): the earlier-cycle
    // notice cap must preserve `step_target + notice` so wake at +24.800 ms still waits and
    // does not prematurely claim the 9.38 ms old predecessor.
    let start = Instant::now();
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    for slot in 0..64u32 {
        let at = start + half * slot;
        pacer.observe_source(at);
        if slot % 2 == 0 {
            let _ = pacer.decide(at + notice, at, Some(half));
            pacer.claimed_at(at + notice, at);
        }
    }
    let jitter = Duration::from_micros(1_250);
    let late_anchor = start + half * 64 + jitter;
    pacer.observe_source(late_anchor);
    assert_eq!(
        pacer.decide(late_anchor + notice, late_anchor, Some(half)),
        Pace::Claim
    );
    pacer.claimed_at(late_anchor + notice, late_anchor);
    let stepped = period_dur + half;
    pacer.set_phase_locked(late_anchor + notice, true);
    pacer.set_phase_step(Some(half));
    pacer.set_period(late_anchor + notice, stepped);
    pacer.set_period(late_anchor + Duration::from_millis(15), stepped);
    // Nominal intervening picture (on learned phase, 15.417 ms after late_anchor).
    let nominal_prev = start + half * 66;
    pacer.observe_source(nominal_prev);
    let late_wake = late_anchor + Duration::from_micros(24_800);
    assert!(
        matches!(
            pacer.decide(late_wake, nominal_prev, Some(half)),
            Pace::WaitUntil(_)
        ),
        "late anchor must keep waiting at +24.800 ms instead of claiming nominal predecessor"
    );
    // Intended stepped picture arrives +1.25 ms late (+25.000 ms after late_anchor), noticed +300 us later.
    let intended_late = late_anchor + stepped;
    pacer.observe_source(intended_late);
    assert_eq!(
        pacer.decide(intended_late + notice, intended_late, Some(half)),
        Pace::Claim,
        "intended +1.25 ms late stepped picture must claim immediately at +25.300 ms"
    );

    // 10) Nominal anchor with a +1.25 ms late intended stepped picture (+26.250 ms, noticed
    // +26.550 ms): waking at +25.400 ms must keep waiting inside the stepped half-cycle window
    // instead of expiring at target + notice (+25.300 ms), both with learned phase and in recovery.
    for reset_phase in [false, true] {
        let start = Instant::now();
        let mut pacer = Pacer::new(start, period_dur)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..64u32 {
            let at = start + half * slot;
            pacer.observe_source(at);
            if slot % 2 == 0 {
                let _ = pacer.decide(at + notice, at, Some(half));
                pacer.claimed_at(at + notice, at);
            }
        }
        if reset_phase {
            pacer.reset_source_phase();
        }
        let anchor = start + half * 62;
        let stepped = period_dur + half;
        pacer.set_phase_locked(anchor + notice, true);
        pacer.set_phase_step(Some(half));
        pacer.set_period(anchor + notice, stepped);
        pacer.set_period(anchor + Duration::from_millis(15), stepped);
        let prev_pic = anchor + period_dur;
        pacer.observe_source(prev_pic);
        let mid_wake = anchor + Duration::from_micros(25_400);
        assert!(
            matches!(
                pacer.decide(mid_wake, prev_pic, Some(half)),
                Pace::WaitUntil(_)
            ),
            "reset_phase={reset_phase} must keep waiting at +25.400 ms for +1.25 ms late intended picture"
        );
        let late_intended = anchor + stepped + jitter;
        pacer.observe_source(late_intended);
        assert_eq!(
            pacer.decide(late_intended + notice, late_intended, Some(half)),
            Pace::Claim,
            "reset_phase={reset_phase} must claim +1.25 ms late intended picture at +26.550 ms"
        );
    }

    // 11) Unrelated window update extending an earlier focus picture (`observe_extension(true)`
    // while `picture_start` remains at +16.667 ms) during a 120 Hz -> 60 fps +1 step (25 ms):
    // extensions at +21.000 ms and +24.800 ms (within radius of +25 ms) must keep waiting in both
    // learned-phase and recovery modes, then the intended +25 ms focus picture claims immediately.
    for reset_phase in [false, true] {
        let start = Instant::now();
        let mut pacer = Pacer::new(start, period_dur)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..64u32 {
            let at = start + half * slot;
            pacer.observe_source(at);
            pacer.observe_picture(Some(at), Some(half));
            pacer.observe_extension(false);
            if slot % 2 == 0 {
                let _ = pacer.decide(at + notice, at, Some(half));
                pacer.claimed_at(at + notice, at);
            }
        }
        let anchor = start + half * 62;
        let stepped = period_dur + half;
        pacer.set_phase_locked(anchor + notice, true);
        pacer.set_phase_step(Some(half));
        pacer.set_period(anchor + notice, stepped);
        pacer.set_period(anchor + Duration::from_millis(15), stepped);
        if reset_phase {
            pacer.reset_source_phase();
        }
        let focus_prev = anchor + period_dur;
        pacer.observe_source(focus_prev);
        pacer.observe_picture(Some(focus_prev), Some(half));
        pacer.observe_extension(false);
        assert!(matches!(
            pacer.decide(focus_prev + notice, focus_prev, Some(half)),
            Pace::WaitUntil(_)
        ));
        for ext_us in [21_000u64, 24_800] {
            let ext_at = anchor + Duration::from_micros(ext_us);
            pacer.observe_picture(Some(focus_prev), Some(half));
            pacer.observe_extension(true);
            match pacer.decide(ext_at + notice, ext_at, Some(half)) {
                Pace::WaitUntil(dl) => {
                    assert!(
                        dl >= anchor + stepped + notice,
                        "reset_phase={reset_phase} ext={ext_us}us deadline {dl:?} expired before intended picture"
                    );
                }
                Pace::Claim => panic!(
                    "reset_phase={reset_phase} unrelated window extension at +{ext_us} us prematurely claimed earlier focus picture"
                ),
            }
        }
        let intended = anchor + stepped;
        pacer.observe_source(intended);
        pacer.observe_picture(Some(intended), Some(half));
        pacer.observe_extension(false);
        assert_eq!(
            pacer.decide(intended + notice, intended, Some(half)),
            Pace::Claim,
            "reset_phase={reset_phase} must claim intended focus picture at +25.300 ms"
        );
    }

    // 12) 240 Hz -> 120 fps +1 step (12.500 ms) with 2.000 ms observed capture delay (learned
    // notice allowance = 2.750 ms) and +1.250 ms intended-picture jitter (arriving at +15.750 ms):
    // waking at +15.600 ms must keep waiting in both learned-phase and recovery modes instead of
    // expiring at the fixed 1 ms `PREDICTED_NOTICE` cutoff (+15.583 ms).
    let period_120 = Duration::from_secs_f64(1. / 120.);
    let half_120 = period_120 / 2;
    let delay_2ms = Duration::from_millis(2);
    for reset_phase in [false, true] {
        let start = Instant::now();
        let mut pacer = Pacer::new(start, period_120)
            .with_source_phase(true)
            .with_spacing(0.75);
        for slot in 0..=240u32 {
            let at = start + half_120 * slot;
            pacer.observe_source(at);
            pacer.observe_picture(Some(at), Some(half_120));
            pacer.observe_extension(false);
            if slot % 2 == 0 {
                let _ = pacer.decide(at + delay_2ms, at, Some(half_120));
                pacer.claimed_at(at + delay_2ms, at);
            }
        }
        let anchor = start + half_120 * 240;
        let stepped_120 = period_120 + half_120;
        pacer.set_phase_locked(anchor + delay_2ms, true);
        pacer.set_phase_step(Some(half_120));
        pacer.set_period(anchor + delay_2ms, stepped_120);
        if reset_phase {
            pacer.reset_source_phase();
        }
        let prev_pic = anchor + period_120;
        pacer.observe_source(prev_pic);
        pacer.observe_picture(Some(prev_pic), Some(half_120));
        pacer.observe_extension(false);
        assert!(matches!(
            pacer.decide(prev_pic + delay_2ms, prev_pic, Some(half_120)),
            Pace::WaitUntil(_)
        ));
        let wake = anchor + Duration::from_micros(15_600);
        let intended = anchor + stepped_120 + jitter;
        match pacer.decide(wake, prev_pic, Some(half_120)) {
            Pace::WaitUntil(dl) => {
                assert!(
                    dl >= intended + delay_2ms,
                    "reset_phase={reset_phase} deadline {:?} expired before intended picture {:?}",
                    dl - anchor,
                    intended + delay_2ms - anchor
                );
            }
            Pace::Claim => panic!(
                "reset_phase={reset_phase} 240->120 fps step expired at +15.600 ms before 2 ms notice window"
            ),
        }
        pacer.observe_source(intended);
        pacer.observe_picture(Some(intended), Some(half_120));
        pacer.observe_extension(false);
        assert_eq!(
            pacer.decide(intended + delay_2ms, intended, Some(half_120)),
            Pace::Claim,
            "reset_phase={reset_phase} must claim +1.25 ms jittered 240->120 intended picture at +15.750 ms"
        );
    }

    // 13) Duplicate WGC composition (`!new_source_picture() && !extends_picture()`) within
    // Freshness::PICTURE_GAP during a 240 Hz -> 120 fps +1 step (12.500 ms) with 300 us delay:
    // predecessor at +9.083 ms followed by duplicate at +10.483 ms must stay anchored to the
    // +9.083 ms picture start and keep waiting for the +12.500 ms intended picture in both
    // learned-phase and recovery modes, with and without focus labels.
    for reset_phase in [false, true] {
        for focus in [Some(true), None] {
            let start = Instant::now();
            let mut pacer = Pacer::new(start, period_120)
                .with_source_phase(true)
                .with_spacing(0.75);
            let mut freshness = crate::capture_policy::Freshness::default();
            let take = |pacer: &mut Pacer,
                        freshness: &mut crate::capture_policy::Freshness,
                        t: Instant| {
                freshness.observe_capture(
                    (t - start).as_nanos() as u64,
                    notice.as_nanos() as u64,
                    focus,
                    true,
                );
                if !freshness.extends_picture() {
                    pacer.observe_source(t);
                }
                observe_rates(pacer, freshness);
                pacer.observe_picture(
                    freshness
                        .picture_start()
                        .map(|ns| start + Duration::from_nanos(ns)),
                    freshness.late_picture_interval().map(Duration::from_nanos),
                );
                pacer.observe_extension(freshness.extends_picture());
                pacer.decide_capture(
                    t + notice,
                    t,
                    freshness.picture_interval().map(Duration::from_nanos),
                    true,
                )
            };
            for slot in 0..=240u32 {
                let at = start + half_120 * slot;
                let decision = take(&mut pacer, &mut freshness, at);
                if matches!(decision, Pace::Claim) {
                    pacer.claimed_at(at + notice, at);
                }
            }
            let anchor = start + half_120 * 240;
            let stepped_120 = period_120 + half_120;
            pacer.set_phase_locked(anchor + notice, true);
            pacer.set_phase_step(Some(half_120));
            pacer.set_period(anchor + notice, stepped_120);
            if reset_phase {
                pacer.reset_source_phase();
            }
            assert!(matches!(
                take(&mut pacer, &mut freshness, anchor + half_120),
                Pace::WaitUntil(_)
            ));
            let prev = anchor + half_120 * 2 + Duration::from_micros(750);
            assert!(matches!(
                take(&mut pacer, &mut freshness, prev),
                Pace::WaitUntil(_)
            ));
            let duplicate = prev + Duration::from_micros(1_400);
            let dup_decision = take(&mut pacer, &mut freshness, duplicate);
            assert!(!freshness.new_source_picture() && !freshness.extends_picture());
            match dup_decision {
                Pace::WaitUntil(dl) => {
                    assert!(
                        dl >= anchor + stepped_120 + notice,
                        "reset={reset_phase} focus={focus:?} duplicate deadline {:?} expired before intended picture",
                        dl - anchor
                    );
                }
                Pace::Claim => panic!(
                    "reset={reset_phase} focus={focus:?} duplicate composition prematurely claimed predecessor"
                ),
            }
            assert_eq!(
                take(&mut pacer, &mut freshness, anchor + stepped_120),
                Pace::Claim,
                "reset={reset_phase} focus={focus:?} intended +12.500 ms picture must claim immediately"
            );
        }
    }

    // 14) Encoder rebuild starting on an unrelated window extension and completing three source
    // pictures later: refreshing `observe_source_rate` / `observe_picture` / `observe_extension`
    // for the replacement image B before `claimed_at(B)` anchors the next discrete step to B
    // (not the pre-rebuild focus picture) so the intended +25 ms stepped picture claims cleanly.
    let start = Instant::now();
    let mut pacer = Pacer::new(start, period_dur)
        .with_source_phase(true)
        .with_spacing(0.75);
    let mut freshness = crate::capture_policy::Freshness::default();
    let apply_snapshot = |pacer: &mut Pacer, freshness: &crate::capture_policy::Freshness| {
        observe_rates(pacer, freshness);
        pacer.observe_picture(
            freshness
                .picture_start()
                .map(|ns| start + Duration::from_nanos(ns)),
            freshness.late_picture_interval().map(Duration::from_nanos),
        );
        pacer.observe_extension(freshness.extends_picture());
    };
    for slot in 0..=240u32 {
        let at = start + half * slot;
        freshness.observe_capture(
            (at - start).as_nanos() as u64,
            notice.as_nanos() as u64,
            Some(true),
            true,
        );
        pacer.observe_source(at);
        apply_snapshot(&mut pacer, &freshness);
        if matches!(
            pacer.decide_capture(
                at + notice,
                at,
                freshness.picture_interval().map(Duration::from_nanos),
                true,
            ),
            Pace::Claim
        ) {
            pacer.claimed_at(at + notice, at);
        }
    }
    let old = start + half * 240;
    let ext = old + Duration::from_millis(4);
    freshness.observe_capture(
        (ext - start).as_nanos() as u64,
        notice.as_nanos() as u64,
        Some(false),
        true,
    );
    assert!(freshness.extends_picture());
    pacer.reset_source_phase();
    apply_snapshot(&mut pacer, &freshness);
    // Three new source pictures arrive during rebuild; B is the replacement image.
    for i in 1..=3u32 {
        let at = old + half * i;
        freshness.observe_capture(
            (at - start).as_nanos() as u64,
            notice.as_nanos() as u64,
            Some(true),
            true,
        );
    }
    let b = old + half * 3;
    assert!(!freshness.extends_picture());
    pacer.observe_source(b);
    apply_snapshot(&mut pacer, &freshness);
    pacer.claimed_at(b + notice, b);
    let stepped = period_dur + half;
    pacer.set_phase_locked(b + notice, true);
    pacer.set_phase_step(Some(half));
    pacer.set_period(b + notice, stepped);
    let mut prev_dl = None;
    for i in 1..=2u32 {
        let t = b + half * i;
        freshness.observe_capture(
            (t - start).as_nanos() as u64,
            notice.as_nanos() as u64,
            Some(true),
            true,
        );
        pacer.observe_source(t);
        apply_snapshot(&mut pacer, &freshness);
        match pacer.decide_capture(
            t + notice,
            t,
            freshness.picture_interval().map(Duration::from_nanos),
            true,
        ) {
            Pace::WaitUntil(dl) => prev_dl = Some(dl),
            Pace::Claim => panic!("post-rebuild step prematurely claimed picture +{i}"),
        }
    }
    assert!(
        prev_dl.unwrap() >= b + stepped + notice,
        "post-rebuild stepped deadline expired before intended +25 ms picture"
    );
    let intended = b + stepped;
    freshness.observe_capture(
        (intended - start).as_nanos() as u64,
        notice.as_nanos() as u64,
        Some(true),
        true,
    );
    pacer.observe_source(intended);
    apply_snapshot(&mut pacer, &freshness);
    assert_eq!(
        pacer.decide_capture(
            intended + notice,
            intended,
            freshness.picture_interval().map(Duration::from_nanos),
            true,
        ),
        Pace::Claim,
        "post-rebuild step must claim intended +25 ms picture immediately"
    );

    // 15) Pointer-only DDX claim (`desktop_updated == false`, 5 ms after desktop picture) on
    // 120 Hz -> 60 fps +1 step (25 ms): both `claimed_capture(now, cursor, false)` and
    // `claimed(now)` after `decide_capture(..., false)` must anchor the next step to the
    // underlying desktop picture so the next claim lands after 3 source cycles (not 4).
    for use_claimed_capture in [true, false] {
        for focus in [None, Some(true)] {
            let start = Instant::now();
            let mut pacer = Pacer::new(start, period_dur)
                .with_source_phase(false)
                .with_spacing(0.75);
            let mut freshness = crate::capture_policy::Freshness::default();
            let mut sync = crate::phase_sync::PhaseSync::default();
            let feed = |pacer: &mut Pacer,
                        freshness: &mut crate::capture_policy::Freshness,
                        t: Instant,
                        desktop_updated: bool| {
                freshness.observe_capture(
                    (t - start).as_nanos() as u64,
                    notice.as_nanos() as u64,
                    focus,
                    desktop_updated,
                );
                if !freshness.extends_picture() {
                    pacer.observe_source(t);
                }
                observe_rates(pacer, freshness);
                pacer.observe_picture(
                    freshness
                        .picture_start()
                        .map(|ns| start + Duration::from_nanos(ns)),
                    freshness.late_picture_interval().map(Duration::from_nanos),
                );
                pacer.observe_extension(freshness.extends_picture());
                pacer.decide_capture(
                    t + notice,
                    t,
                    freshness.picture_interval().map(Duration::from_nanos),
                    desktop_updated,
                )
            };
            for slot in 0..=240u32 {
                let t = start + half * slot;
                if slot == 180 {
                    sync.on_payload(
                        t,
                        &rubylight_protocol::phase_lock::Report {
                            frames: 30,
                            period_ns: period_dur.as_nanos() as u32,
                            lead_ns: 1_500_000,
                            spread_ns: 200_000,
                        }
                        .encode(),
                    )
                    .unwrap();
                }
                if feed(&mut pacer, &mut freshness, t, true) == Pace::Claim {
                    pacer.claimed_capture(t + notice, t, t, true);
                    sync.set_source(
                        freshness.picture_interval().map(Duration::from_nanos),
                        freshness.picture_mean_interval().map(Duration::from_nanos),
                        period_dur,
                    );
                    if let Some(interval) = sync.interval(t + notice, period_dur) {
                        pacer.set_phase_locked(t + notice, true);
                        pacer.set_phase_step(sync.step_interval());
                        pacer.set_period(t + notice, interval);
                    }
                }
            }
            let anchor = start + half * 240;
            let source = anchor + half;
            assert!(matches!(
                feed(&mut pacer, &mut freshness, source, true),
                Pace::WaitUntil(_)
            ));
            let cursor = source + Duration::from_millis(5);
            sync.on_payload(
                cursor,
                &rubylight_protocol::phase_lock::Report {
                    frames: 30,
                    period_ns: period_dur.as_nanos() as u32,
                    lead_ns: 0,
                    spread_ns: 200_000,
                }
                .encode(),
            )
            .unwrap();
            assert_eq!(feed(&mut pacer, &mut freshness, cursor, false), Pace::Claim);
            if use_claimed_capture {
                pacer.claimed_capture(cursor + notice, cursor, cursor, false);
            } else {
                pacer.claimed(cursor + notice);
            }
            sync.set_source(
                freshness.picture_interval().map(Duration::from_nanos),
                freshness.picture_mean_interval().map(Duration::from_nanos),
                period_dur,
            );
            let step = sync.interval(cursor + notice, period_dur).unwrap();
            assert_eq!(step, period_dur + half);
            pacer.set_phase_locked(cursor + notice, true);
            pacer.set_phase_step(sync.step_interval());
            pacer.set_period(cursor + notice, step);
            let mut claimed_after = None;
            for i in 2..=6u32 {
                let t = anchor + half * i;
                if feed(&mut pacer, &mut freshness, t, true) == Pace::Claim {
                    claimed_after = Some(i - 1);
                    break;
                }
            }
            assert_eq!(
                claimed_after,
                Some(3),
                "pointer-only claim (claimed_capture={use_claimed_capture}, focus={focus:?}) must advance 3 source cycles, not 4"
            );
        }
    }
}

#[test]
fn learned_two_picture_phase_must_not_waive_the_three_picture_step() {
    use crate::capture_policy::Freshness;
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::Report;

    let start = Instant::now();
    let ns = Duration::from_nanos;
    let period = 11_111_111u64; // 90 fps
    let cycle = period / 3;
    let delay = ns(300_000);
    let mut pacer = phase_locked(Pacer::new(start, ns(period)));
    let mut sync = PhaseSync::default();
    let mut freshness = Freshness::default();

    // Start at 270 Hz, run at 180 Hz for 22 stream periods, then resume 270 Hz.
    let low = 120 * period;
    let base = low + 22 * period;
    let anchor = base - 400_000;
    let mut times = (0..360).map(|i| i * cycle).collect::<Vec<_>>();
    times.extend((0..44).map(|i| low + i * (period / 2)));
    times.push(anchor);
    times.extend((1..=5).map(|i| base + i * cycle + if i == 4 { 1_100_000 } else { 0 }));

    let mut stepped = false;
    let mut wait = None;
    let mut previous = start;
    for t in times {
        let captured = start + ns(t);
        let now = captured + delay;
        while let Some(due) = wait.filter(|&due| due < now) {
            let pic = freshness.picture_interval().map(ns);
            match pacer.decide_capture(due, previous, pic, true) {
                Pace::WaitUntil(wake) => {
                    assert!(wake > due);
                    wait = Some(wake);
                }
                Pace::Claim => {
                    assert!(!stepped, "claim on timeout before fifth picture");
                    pacer.claimed_capture(due, previous, previous, true);
                    sync.set_source(pic, freshness.picture_mean_interval().map(ns), ns(period));
                    assert_eq!(sync.interval(due, ns(period)), None);
                    wait = None;
                }
            }
        }
        previous = captured;
        freshness.observe_capture(t, delay.as_nanos() as u64, None, true);
        if !freshness.extends_picture() {
            pacer.observe_source(captured);
        }
        observe_rates(&mut pacer, &freshness);
        pacer.observe_picture(
            freshness.picture_start().map(|t| start + ns(t)),
            freshness.late_picture_interval().map(ns),
        );
        pacer.observe_extension(freshness.extends_picture());
        let pic = freshness.picture_interval().map(ns);
        if t == anchor {
            let report = Report {
                frames: 45,
                period_ns: period as u32,
                lead_ns: 0,
                spread_ns: 200_000,
            };
            sync.on_payload(now, &report.encode()).unwrap();
        }
        let decision = pacer.decide_capture(now, captured, pic, true);
        if t > anchor {
            assert!(stepped);
            if t == base + 5 * cycle {
                assert_eq!(decision, Pace::Claim, "the fifth picture is the target");
                return;
            }
            assert!(
                matches!(decision, Pace::WaitUntil(_)),
                "premature claim at {:?} relative to the rate transition",
                now - (start + ns(base))
            );
        }
        wait = match decision {
            Pace::Claim => {
                pacer.claimed_capture(now, captured, captured, true);
                sync.set_source(pic, freshness.picture_mean_interval().map(ns), ns(period));
                if let Some(interval) = sync.interval(now, ns(period)) {
                    assert_eq!(t, anchor);
                    assert_eq!(interval, ns(period + 2 * cycle));
                    assert_eq!(sync.step_interval(), Some(ns(cycle)));
                    pacer.set_phase_locked(now, true);
                    pacer.set_phase_step(sync.step_interval());
                    pacer.set_period(now, interval);
                    stepped = true;
                }
                None
            }
            Pace::WaitUntil(due) => Some(due),
        };
    }
    panic!("missing fifth picture");
}
