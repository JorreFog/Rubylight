//! A game with the host's limiter, the host's pacer and a client's display, in made-up time.
//!
//! Set to what an Odin 2 Portal at 120 Hz showed on Wi-Fi: pictures a little late, now and then by
//! 3 ms, and once one missed its latch, those after it a refresh behind for some 36 frames.
use super::*;
use crate::stream_policy::{Pace, Pacer};
use rubylight_protocol::phase_lock::SlackWindow;
use std::time::Duration;

const DISPLAY: f64 = 119.83;

struct Chance(u64);
impl Chance {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
    /// Mostly small, sometimes several times `mean`.
    fn late(&mut self, mean: f64) -> f64 {
        -mean * (1. - self.next()).ln()
    }
}
#[derive(Clone, Copy)]
struct Game {
    /// Its frames for each refresh of the display.
    share: f64,
    /// Seconds it takes for a frame, which is all that a frame after a late one waits.
    work: f64,
    /// Late frames a second.
    hitches: f64,
    /// The rate it reaches at most.
    most: f64,
}
const GAME: Game = Game {
    share: 1.,
    work: 0.0005,
    hitches: 0.,
    most: 1000.,
};
#[derive(Default)]
struct Shown {
    /// The share of frames shown a refresh later than they could have been, or that nearly were.
    behind: f64,
    /// Milliseconds from ready to shown.
    wait: f64,
}

/// `seconds` of `game`, without its first ten, from the place `seed` gives it.
fn play(game: Game, seed: u64, seconds: f64, steer: bool) -> Shown {
    let epoch = Instant::now();
    let at = |seconds: f64| epoch + Duration::from_secs_f64(seconds);
    let latch = 1. / DISPLAY;
    let nominal = 120. * game.share;
    let base = Rate((DISPLAY * game.share * 1e3).round() as u32);
    let mut chance = Chance(seed * 7919 + 13);
    let mut pacer = Pacer::new(epoch, Duration::from_secs_f64(1. / nominal)).with_leaving_out(true);
    let interval = Some(Duration::from_secs_f64(1. / nominal));
    let (mut phase, mut window) = (LimitPhase::default(), SlackWindow::default());
    let mut limit = f64::from(base.0) / 1e3;
    let (mut ready, mut reported, mut shown, mut queued) = (0_f64, 0., 0., 0);
    let (mut result, mut frames) = (Shown::default(), 0.);
    let mut presented = 0.05 + chance.next() * latch;
    let mut due = presented;
    while presented < seconds {
        // As `rust/linux/limiter/src/grid.rs` has it.
        due = (due + 1. / limit).min(presented + 1. / limit);
        if due < presented {
            due += ((presented - due) * limit).floor() / limit;
        }
        let work = game.work + 0.0005 * chance.next();
        let mut next =
            (due.max(presented) + work).max(presented + 1. / game.most) + 0.0001 * chance.next();
        if chance.next() < game.hitches / nominal {
            next += 0.001 + chance.late(0.003);
        }
        let mut claim = presented + 0.0008 * chance.next();
        while let Pace::WaitUntil(later) = pacer.decide(at(claim), at(presented), interval) {
            claim = (claim + 1e-6).max(later.duration_since(epoch).as_secs_f64());
        }
        presented = next;
        // The next picture takes the place of one that waits.
        if claim >= next {
            continue;
        }
        pacer.claimed(at(claim));
        phase.sent(at(claim));
        let mut late = 0.0003 * chance.next();
        if chance.next() < 0.25 {
            late += chance.late(0.0009).min(0.0035);
        }
        ready = (claim + 0.007 + late).max(ready + 0.0002);
        let first = (ready / latch).ceil();
        window.push(((first * latch - ready) * 1e9) as i64, 8_333_333);
        let mut place = first.max(shown + 1.);
        queued = if place > first { queued + 1 } else { 0 };
        if queued == 36 {
            (place, queued) = (shown, 0);
        }
        shown = place;
        if ready > 10. {
            frames += 1.;
            result.wait += (place * latch - ready) * 1e3;
            result.behind += f64::from(place > first);
        }
        if ready >= reported + 0.5 {
            if let Some(report) = window.report_over(10, ((ready - reported) * 1e9) as i64) {
                phase.report(&report, at(ready + 0.005));
            }
            reported = ready;
        }
        if steer
            && phase.due(at(ready))
            && let Some(rate) = phase.take(base, at(ready))
        {
            assert!(rate.0.abs_diff(base.0) <= base.0 * 7 / 1000 + 1, "{rate:?}");
            limit = f64::from(rate.0) / 1e3;
        }
    }
    result.behind /= frames;
    result.wait /= frames;
    result
}
/// The mean of streams that start at different places in a refresh.
fn mean(game: Game, steer: bool) -> Shown {
    let mut mean = Shown::default();
    for seed in 1..=20 {
        let one = play(game, seed, 60., steer);
        mean.behind += one.behind / 20.;
        mean.wait += one.wait / 20.;
    }
    println!(
        "steered {steer}: behind {:.1} %, wait {:.2} ms",
        mean.behind * 100.,
        mean.wait
    );
    mean
}

#[test]
fn pictures_stay_just_before_the_latch() {
    for work in [0., 0.0005, 0.002, 0.004, 0.006] {
        let steered = mean(Game { work, ..GAME }, true);
        assert!(steered.behind < 0.05, "{work}");
        assert!(steered.wait < 5., "{work}");
    }
}

#[test]
fn late_frames_are_made_up_for() {
    let game = Game {
        hitches: 0.15,
        ..GAME
    };
    let (left, steered) = (mean(game, false), mean(game, true));
    assert!(steered.behind < 0.1 && steered.behind < left.behind / 2.);
    assert!(steered.wait < left.wait - 1.);
}

#[test]
fn half_the_displays_rate_is_steered_too() {
    let game = Game { share: 0.5, ..GAME };
    let (left, steered) = (mean(game, false), mean(game, true));
    assert!(steered.wait < left.wait - 0.1 && steered.wait < 5.);
}

#[test]
fn a_game_below_its_limit_is_not_made_worse() {
    for most in [100., 112., 118.] {
        let game = Game { most, ..GAME };
        let (left, steered) = (mean(game, false), mean(game, true));
        assert!(steered.wait < left.wait + 0.3, "{most}");
        assert!(steered.behind < left.behind + 0.02, "{most}");
    }
}

#[test]
fn a_game_that_its_display_holds_is_soon_left_at_its_rate() {
    let base = Rate(119_830);
    let mut phase = LimitPhase::default();
    let epoch = Instant::now();
    let report = Report {
        frames: 60,
        period_ns: 8_333_333,
        lead_ns: -1_000_000,
        spread_ns: 1_000_000,
    };
    let (mut limit, mut moved) = (base, 0);
    for frame in 0..60 * 120_u32 {
        let now = epoch + Duration::from_secs_f64(f64::from(frame) / DISPLAY);
        phase.sent(now);
        if frame % 60 == 59 {
            phase.report(&report, now);
        }
        if frame % 12 == 0 {
            limit = phase.take(base, now).unwrap_or(limit);
            moved += u32::from(limit.0.abs_diff(base.0) > 60);
        }
    }
    // It is tried for two seconds at a time, and with longer and longer pauses.
    assert!((20..160).contains(&moved), "{moved} of 600");
}

#[test]
fn a_limit_that_was_moved_goes_back_when_the_reports_stop() {
    let base = Rate(119_830);
    let mut phase = LimitPhase::default();
    let epoch = Instant::now();
    let report = Report {
        frames: 60,
        period_ns: 8_333_333,
        lead_ns: -1_000_000,
        spread_ns: 1_000_000,
    };
    let mut limits = Vec::new();
    for frame in 0..1200_u32 {
        let now = epoch + Duration::from_secs_f64(f64::from(frame) / DISPLAY);
        phase.sent(now);
        limits.extend(phase.take(base, now));
        if limits.is_empty() && frame % 60 == 59 {
            phase.report(&report, now);
        }
    }
    // Later is the way that does not cross the latch. Here nothing moves, so only time ends it.
    assert!(limits.len() >= 2, "{limits:?}");
    assert!(limits[0].0 < base.0);
    assert_eq!(limits.last(), Some(&base));
}
