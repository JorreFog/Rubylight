//! Tests for the fixed grid: where its slots settle, late pictures, pauses and Phase Lock.

use super::*;
use crate::capture_policy::Freshness;
use crate::phase_sync::PhaseSync;
use rubylight_protocol::phase_lock::SlackWindow;

const SECOND: u64 = 1_000_000_000;

/// The display of a client that reports for Phase Lock: it refreshes every
/// `period` ns, and a frame encoded `arrival` ns before a refresh just makes it.
struct Client {
    sync: PhaseSync,
    window: SlackWindow,
    period: i64,
    arrival: i64,
    last_frame: u64,
    last_report: u64,
    /// Each new picture's encode and its slack before the refresh, in ns.
    slacks: Vec<(u64, i64)>,
    /// When the lock stood aside or steered again.
    aside: Vec<(u64, bool)>,
}
impl Client {
    fn new(period: i64, arrival: i64) -> Self {
        Self {
            sync: PhaseSync::default(),
            window: SlackWindow::default(),
            period,
            arrival,
            last_frame: 0,
            last_report: 0,
            slacks: vec![],
            aside: vec![],
        }
    }
    /// A frame encoded at `at`: the client reports about every half second and
    /// starts over after a gap (`Phase::sample`).
    fn shown(&mut self, start: Instant, at: u64, resend: bool) {
        let now = start + Duration::from_nanos(at);
        let slack = self.period - (at as i64 + self.arrival).rem_euclid(self.period);
        if resend {
            self.sync.resent(now);
        } else {
            self.slacks.push((at, slack));
        }
        if at - self.last_frame > SECOND / 4 {
            self.window = SlackWindow::default();
            self.last_report = at;
        }
        self.last_frame = at;
        self.window.push(slack, self.period);
        let elapsed = at - self.last_report;
        if elapsed >= SECOND / 2 && self.window.len() >= 10 {
            let report = self.window.report_over(10, elapsed as i64).unwrap();
            self.sync.on_payload(now, &report.encode());
            self.last_report = at;
        }
    }
    /// The lock's interval after the new picture encoded at `now`.
    fn interval(
        &mut self,
        now: Instant,
        at: u64,
        source: &Freshness,
        period: Duration,
    ) -> Option<Duration> {
        let nanos = |value: Option<u64>| value.map(Duration::from_nanos);
        let (picture, mean) = PhaseSync::grid_source_cadence(
            nanos(source.picture_interval()),
            nanos(source.picture_mean_interval()),
            nanos(source.median_interval()),
            nanos(source.mean_interval()),
        );
        self.sync.set_grid_source(picture, mean, period);
        let interval = self.sync.interval(now, period);
        self.aside
            .extend(self.sync.aside_changed().map(|aside| (at, aside)));
        interval
    }
}

/// A picture the grid sent: its slot, when its encode began and which it was.
struct Sent {
    slot: u64,
    at: u64,
    picture: usize,
}
/// The host's fixed grid over captures `(presented, ready)` in ns, its first
/// slot at `first`: a new picture goes out at its slot, or as it arrives when
/// that is later, and an unchanged one when `StillRefresh` says.
fn grid_session(
    fps: u32,
    captures: &[(u64, u64)],
    first: u64,
    mut client: Option<&mut Client>,
) -> Vec<Sent> {
    const WAKE: u64 = 150_000;
    let start = Instant::now();
    let at = |ns: u64| start + Duration::from_nanos(ns);
    let ns = |at: Instant| at.saturating_duration_since(start).as_nanos() as u64;
    let stream = Negotiated {
        fps,
        ..Default::default()
    };
    let period = crate::framegen::Rate(stream.fps_millihz()).period();
    let mut grid = Cadence::new(at(first), period, true);
    let mut still = StillRefresh::new(start, &stream, "", false);
    let mut source = Freshness::default();
    let (mut now, mut next, mut sent) = (0, 0, Vec::<Sent>::new());
    loop {
        let slot = ns(grid.deadline());
        now = now.max(slot) + WAKE;
        while let Some((presented, ready)) = captures.get(next).filter(|c| c.1 <= now) {
            source.observe_capture(*presented, ready - presented, None, true);
            next += 1;
        }
        if next > sent.last().map_or(0, |last| last.picture + 1) {
            let picture = next - 1;
            let interval = client
                .as_mut()
                .and_then(|client| client.interval(at(now), now, &source, period));
            match interval {
                Some(interval) => grid.submitted_after(at(now), interval),
                None => grid.submitted_captured(at(now), at(captures[picture].1)),
            }
            still.changed(at(now));
            sent.push(Sent {
                slot,
                at: now,
                picture,
            });
        } else {
            let Some((_, ready)) = captures.get(next) else {
                return sent;
            };
            let due = ns(still.due()).max(now);
            if sent.is_empty() || *ready <= due {
                now = *ready;
                continue;
            }
            now = due;
            still.resent(at(now));
        }
        let resend = sent.last().unwrap().at != now;
        if let Some(client) = &mut client {
            client.shown(start, now, resend);
        }
    }
}
/// What `grid_session` sent after its first quarter.
struct Steady {
    fps: f64,
    /// Ages at the encode since the present, in ms.
    age_p50: f64,
    age_p95: f64,
    age_p99: f64,
    /// Pictures a newer one replaced before they went out.
    lost: usize,
    /// The least and the most time between two slots, from the start on.
    slots: (Duration, Duration),
    /// How far encodes were from a stream period apart, in ms.
    uneven_p95: f64,
}
fn steady(fps: u32, captures: &[(u64, u64)], sent: &[Sent]) -> Steady {
    let settled = &sent[sent.len() / 4..];
    let sorted = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values
    };
    let share = |sorted: &[f64], percent: usize| sorted[sorted.len() * percent / 100];
    let ages = sorted(
        settled
            .iter()
            .map(|sent| (sent.at - captures[sent.picture].0) as f64 / 1e6)
            .collect(),
    );
    let period = 1000. / f64::from(fps);
    let uneven = sorted(
        settled
            .windows(2)
            .map(|pair| ((pair[1].at - pair[0].at) as f64 / 1e6 - period).abs())
            .collect(),
    );
    let gaps = sent.windows(2).map(|pair| pair[1].slot - pair[0].slot);
    let (first, last) = (&settled[0], &settled[settled.len() - 1]);
    Steady {
        fps: (settled.len() - 1) as f64 * 1e9 / (last.at - first.at) as f64,
        age_p50: share(&ages, 50),
        age_p95: share(&ages, 95),
        age_p99: share(&ages, 99),
        lost: last.picture + 1 - first.picture - settled.len(),
        slots: (
            Duration::from_nanos(gaps.clone().min().unwrap()),
            Duration::from_nanos(gaps.max().unwrap()),
        ),
        uneven_p95: share(&uneven, 95),
    }
}
/// Captures `(presented, ready)` in ns of a source at `fps`, each ready
/// `detect_ms` after its present.
fn regular(fps: f64, seconds: f64, detect_ms: f64, jitter_ms: f64, seed: u64) -> Vec<(u64, u64)> {
    let detect = (detect_ms * 1e6).round() as u64;
    (0..(seconds * fps).ceil() as usize)
        .map(|i| {
            let jitter = (noise(i, seed) * 2.0 - 1.0) * jitter_ms * 1e6;
            let presented = (i as f64 * 1e9 / fps + jitter).max(0.0).round() as u64;
            (presented, presented + detect)
        })
        .collect()
}
/// A 59.997 fps game under a frame limiter on the pushed virtual display:
/// frame times up to 1.1 ms off, each frame 0.2 to 1.4 ms on its way (#144).
fn limited_game(frames: usize, seed: u64) -> Vec<(u64, u64)> {
    let mut before = 0;
    (0..frames)
        .map(|i| {
            let wobble = ((noise(i, seed) - 0.5) * 2_200_000.0).round() as i64;
            let presented = (i as i64 * 16_667_500 + wobble).max(0) as u64;
            let push = (200_000.0 + noise(i, seed + 1) * 1_200_000.0).round() as u64;
            before = (presented + push).max(before + 1_000);
            (presented, before)
        })
        .collect()
}
fn period(fps: u32) -> Duration {
    crate::framegen::Rate(fps * 1000).period()
}
/// Slots at most a sixteenth of a period off the stream's: the grid moves
/// without a burst or a gap.
fn even_slots(fps: u32, run: &Steady, case: &str) {
    let (period, step) = (period(fps), period(fps) / 16);
    assert!(
        run.slots.0 >= period - step && run.slots.1 <= period + step,
        "{case}: slots {:?} apart",
        run.slots
    );
}

#[test]
fn the_grid_settles_just_behind_the_source_from_any_start() {
    for (source, fps, first_ms, detect, jitter, p50, p99) in [
        // Mid-period, just before the end and across the edge.
        (60., 60, 9., 0.3, 0.3, 2.6, 3.),
        (60., 60, 16.4, 0.3, 0.3, 2.6, 3.),
        (60., 60, 0.2, 0.3, 0.3, 2.6, 3.),
        (60., 60, 0.3, 0.3, 0.3, 2.6, 3.),
        // Pictures that take longer to arrive.
        (60., 60, 9., 2., 0.3, 4.5, 5.),
        (60., 60, 0.8, 2., 0.3, 4.5, 5.),
        (60., 60, 1.8, 2., 0.3, 4.5, 5.),
        // A little off the stream rate.
        (59.94, 60, 9., 0.3, 0.3, 2., 3.),
        // Sources at twice and four times the stream rate.
        (120., 60, 5., 0.3, 0.3, 2., 3.),
        (120., 60, 0.3, 0.3, 0.3, 2.8, 3.5),
        (120., 60, 5., 1.3, 0.2, 4., 5.),
        (120., 60, 5., 2., 0.3, 4.5, 5.),
        (240., 60, 3., 0.3, 0.2, 2., 3.),
        (240., 60, 3., 1.3, 0.1, 3.8, 4.5),
        (240., 60, 3., 2., 0.2, 4., 5.),
        (240., 120, 3., 1.1, 0.05, 3., 3.5),
        // High stream rates.
        (120., 120, 4.5, 0.3, 0.2, 1.6, 2.),
        (144., 144, 3.5, 0.2, 0.2, 1.4, 2.),
        (240., 240, 2.2, 0.2, 0.15, 1., 1.5),
        (360., 360, 1.4, 0.15, 0.1, 0.8, 1.2),
    ] {
        let captures = regular(source, 10., detect, jitter, 11);
        let sent = grid_session(fps, &captures, (first_ms * 1e6) as u64, None);
        let run = steady(fps, &captures, &sent);
        let case = format!("{source} on {fps} from {first_ms} ms, ready after {detect} ms");
        assert!(
            (run.fps - f64::from(fps)).abs() < 0.08,
            "{case}: {} fps",
            run.fps
        );
        assert!(run.age_p50 < p50, "{case}: p50 {:.2} ms", run.age_p50);
        assert!(run.age_p99 < p99, "{case}: p99 {:.2} ms", run.age_p99);
        if source < f64::from(fps) * 1.5 {
            assert_eq!(run.lost, 0, "{case}");
        }
        even_slots(fps, &run, &case);
    }
}

#[test]
fn a_source_with_a_rate_of_its_own_keeps_the_grid_or_goes_out_whole() {
    for source in [47., 55., 58., 59., 61., 62., 65., 73., 90., 144.] {
        let captures = regular(source, 10., 0.3, 0.3, 17);
        let run = steady(60, &captures, &grid_session(60, &captures, 9_000_000, None));
        if source > 60. {
            assert!((run.fps - 60.).abs() < 0.05, "{source}: {} fps", run.fps);
            assert_eq!(run.slots, (period(60), period(60)), "{source}");
        } else {
            // Slower, each picture goes out as it arrives and none is lost.
            assert_eq!(run.lost, 0, "{source}");
            assert!((run.fps - source).abs() < 0.1, "{source}: {} fps", run.fps);
        }
    }
}

#[test]
fn a_frame_limited_game_loses_no_frame_and_goes_out_evenly() {
    // 7.9.7 filled the slot of a frame that came 0.1 to 2 ms late with the one
    // before, and the late one was held 16 ms or replaced (#144).
    let captures = limited_game(1_500, 144);
    for first in [500_000, 700_000, 900_000, 8_000_000, 15_000_000] {
        let run = steady(60, &captures, &grid_session(60, &captures, first, None));
        assert_eq!(run.lost, 0, "from {first} ns");
        assert!(run.age_p50 < 3.5, "from {first} ns: {:.2} ms", run.age_p50);
        assert!(
            run.uneven_p95 < 1.5,
            "from {first} ns: {:.2} ms",
            run.uneven_p95
        );
        even_slots(60, &run, "limited game");
    }
}

#[test]
fn a_picture_after_a_pause_goes_out_at_once_and_the_grid_settles_behind_the_next() {
    // Two seconds of motion, three of a still picture, then motion 8 ms off
    // the phase it had.
    let mut captures = regular(60., 2., 0.3, 0., 1);
    let resumed = 5 * SECOND + 8_000_000;
    captures.extend(
        regular(60., 2., 0.3, 0., 1)
            .iter()
            .map(|c| (c.0 + resumed, c.1 + resumed)),
    );
    let sent = grid_session(60, &captures, 9_000_000, None);
    let after: Vec<_> = sent.iter().filter(|sent| sent.at >= resumed).collect();
    assert_eq!(after.len(), 120);
    let age = |sent: &Sent| sent.at - captures[sent.picture].0;
    assert!(age(after[0]) < 500_000, "{} ns", age(after[0]));
    assert!(after[40..].iter().all(|sent| age(sent) < 2_000_000));
    // At half the stream rate every picture comes after its slot.
    let captures = regular(30., 10., 0.3, 0.3, 29);
    let run = steady(60, &captures, &grid_session(60, &captures, 9_000_000, None));
    assert_eq!(run.lost, 0);
    assert!(run.age_p99 < 0.5, "{:.2} ms", run.age_p99);
}

#[test]
fn out_of_window_captures_do_not_corrupt_the_grid() {
    let start = Instant::now();
    let period = Duration::from_millis(16);

    // Unsmoothed cadence always anchors to `now + period`.
    let mut unsmooth = Cadence::new(start, period, false);
    let now = start + Duration::from_micros(300);
    unsmooth.submitted_captured(now, start);
    assert_eq!(unsmooth.deadline(), now + period);

    // Normal late misses (`0 < ready - due < period / 2`) slew `due` later
    // immediately (bounded by `period / 16`) instead of getting trapped in
    // unpaced dispatch; genuine multi-frame stalls (`ready - due >= period / 2`)
    // and stale captures (`due - ready >= 1.5 * period`) keep exact `period`.
    let mut cadence = Cadence::new(start + Duration::from_millis(40), period, true);
    let due0 = cadence.deadline();
    let late_now = due0 + Duration::from_millis(5);
    let late_ready = due0 + Duration::from_millis(4);
    cadence.submitted_captured(late_now, late_ready);
    assert_eq!(cadence.deadline(), due0 + period + period / 16);

    let due_stall = cadence.deadline();
    let stall_now = due_stall + Duration::from_millis(10);
    let stall_ready = due_stall + Duration::from_millis(9);
    cadence.submitted_captured(stall_now, stall_ready);
    assert_eq!(cadence.deadline(), due_stall + period);

    let due1 = cadence.deadline();
    let stale_now = due1 + Duration::from_micros(200);
    let stale_cap = due1 - Duration::from_millis(30);
    cadence.submitted_captured(stale_now, stale_cap);
    assert_eq!(cadence.deadline(), due1 + period);
}

#[test]
fn phase_lock_sets_the_interval_and_the_grid_settles_again_when_it_lets_go() {
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_667);
    let client_period = Duration::from_nanos(16_661_000);
    let wake_delay = Duration::from_micros(200);
    let mut cadence = Cadence::new(start + Duration::from_millis(9), period, true);
    let mut source = start;

    // Converge Fixed Grid phase first.
    for _ in 0..40 {
        let due = cadence.deadline();
        while source + period <= due {
            source += period;
        }
        cadence.submitted_captured(due + wake_delay, source);
    }

    // Phase Lock takes over: every single interval must match `client_period` exactly.
    for _ in 0..200 {
        let due = cadence.deadline();
        cadence.submitted_after(due + wake_delay, client_period);
        assert_eq!(cadence.deadline().duration_since(due), client_period);
    }

    // The client's display goes on while the picture stands still: the slots
    // after the pause are whole refreshes from the one before it, and at least
    // half of one from the picture that ended it.
    for pause in [1_000, 2_500, 30_000, 123_456, 1_999_999] {
        let before = cadence.deadline();
        let resumed = before + Duration::from_micros(pause);
        cadence.submitted_after(resumed, client_period);
        let next = cadence.deadline();
        assert_eq!((next - before).as_nanos() % client_period.as_nanos(), 0);
        assert!(next >= resumed + client_period / 2, "after {pause} us");
        assert!(
            next <= resumed + client_period.mul_f64(1.5),
            "after {pause} us"
        );
    }

    // Release Phase Lock with a shifted source (+7 ms): Fixed Grid must re-settle cleanly.
    let mut released_source = cadence.deadline() - Duration::from_millis(7);
    for _ in 0..40 {
        let due = cadence.deadline();
        while released_source + period <= due {
            released_source += period;
        }
        cadence.submitted_captured(due + wake_delay, released_source);
    }
    let due = cadence.deadline();
    let settled_age = due.saturating_duration_since(released_source + period);
    assert!(
        settled_age < Duration::from_millis(2),
        "expected re-alignment after Phase Lock release, got {settled_age:?}"
    );
}

/// 60.02 Hz: against a 60 Hz stream it gains 0.33 ms a second.
const CLIENT: i64 = 16_661_111;

#[test]
fn phase_lock_stands_aside_for_a_frame_limited_game() {
    let captures = limited_game(1_500, 314);
    for first in [500_000, 900_000, 8_000_000, 15_000_000] {
        let mut client = Client::new(CLIENT, 1_000_000);
        let sent = grid_session(60, &captures, first, Some(&mut client));
        let run = steady(60, &captures, &sent);
        assert_eq!(client.aside.len(), 1, "from {first} ns");
        assert!(client.sync.standing_aside());
        assert_eq!(run.lost, 0, "from {first} ns");
        assert!(run.age_p50 < 3.5, "from {first} ns: {:.2} ms", run.age_p50);
        assert!(run.age_p95 < 5., "from {first} ns: {:.2} ms", run.age_p95);
        even_slots(60, &run, "limited game with Phase Lock");
    }
}

#[test]
fn phase_lock_steers_a_faster_source_to_the_refresh() {
    for source in [120., 144., 180.] {
        let captures = regular(source, 15., 0.3, 0.15, 77);
        let mut client = Client::new(CLIENT, -5_500_000);
        let sent = grid_session(60, &captures, 5_000_000, Some(&mut client));
        assert!(client.aside.is_empty(), "{source}");
        // From the far side of the refresh the lock takes seven seconds.
        let steady: Vec<_> = sent.iter().filter(|sent| sent.at > 7 * SECOND).collect();
        let span = (steady[steady.len() - 1].slot - steady[0].slot) as f64;
        let fps = (steady.len() - 1) as f64 * 1e9 / span;
        assert!((fps - 60.02).abs() < 0.015, "{source}: {fps}");
        for pair in steady.windows(2) {
            let gap = (pair[1].slot - pair[0].slot) as i64;
            assert!((gap - CLIENT).abs() < 260_000, "{source}: {gap} ns");
        }
        let settled = client.slacks.iter().filter(|(at, _)| *at > 7 * SECOND);
        for (at, slack) in settled {
            assert!(
                (500_000..3_500_000).contains(slack),
                "{source}: {slack} ns before the refresh at {at}"
            );
        }
    }
}

/// Captures `every` ns apart from `from` until `to`, both in ms.
fn segment(captures: &mut Vec<(u64, u64)>, from: u64, to: u64, every: u64) {
    let (from, to) = (from * 1_000_000, to * 1_000_000);
    captures.extend(
        (from..to)
            .step_by(every as usize)
            .map(|at| (at, at + 300_000)),
    );
}

#[test]
fn phase_lock_does_not_flap_between_games_menus_and_the_desktop() {
    let mut captures = vec![];
    // A game at 180 fps, limited to 59.997, its pause menu with a caret that
    // blinks once a second, 180 fps again, and a still desktop.
    segment(&mut captures, 0, 4_000, 5_555_556);
    segment(&mut captures, 4_000, 10_000, 16_667_500);
    segment(&mut captures, 10_800, 14_000, SECOND);
    segment(&mut captures, 14_000, 20_000, 5_555_556);
    segment(&mut captures, 20_800, 24_500, SECOND);
    let mut client = Client::new(CLIENT, 0);
    let sent = grid_session(60, &captures, 2_000_000, Some(&mut client));
    let aside: Vec<_> = client
        .aside
        .iter()
        .map(|(at, on)| (at / 1_000_000, *on))
        .collect();
    assert_eq!(aside.len(), 2, "{aside:?}");
    assert!(
        aside[0].1 && (4_300..5_500).contains(&aside[0].0),
        "{aside:?}"
    );
    assert!(
        !aside[1].1 && (15_800..17_500).contains(&aside[1].0),
        "{aside:?}"
    );
    // No burst anywhere: at least 15 of 16.7 ms between two slots.
    let least = sent
        .windows(2)
        .map(|pair| pair[1].slot - pair[0].slot)
        .min();
    assert!(least.unwrap() >= 15_600_000, "{least:?}");
}

#[test]
fn a_blinking_caret_teaches_phase_lock_nothing() {
    // Ten seconds of motion, a caret for half a minute, and motion again.
    let mut captures = vec![];
    segment(&mut captures, 0, 10_000, 4_166_667);
    segment(&mut captures, 10_000, 40_000, 530_000_000);
    segment(&mut captures, 40_000, 45_000, 4_166_667);
    let mut client = Client::new(CLIENT, -5_500_000);
    grid_session(60, &captures, 5_000_000, Some(&mut client));
    let slacks = |from: u64, to: u64| {
        let within = client
            .slacks
            .iter()
            .filter(|(at, _)| (from * SECOND / 10..to * SECOND / 10).contains(at));
        let mut slacks: Vec<i64> = within.map(|(_, slack)| *slack).collect();
        slacks.sort_unstable();
        (slacks[0], slacks[slacks.len() - 1])
    };
    for (from, to) in [(50, 100), (402, 450)] {
        let (least, most) = slacks(from, to);
        assert!(
            least > 500_000 && most < 3_500_000,
            "{} s in: {least} to {most} ns before the refresh",
            from / 10
        );
    }
}
