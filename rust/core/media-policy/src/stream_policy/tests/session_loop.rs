//! The session loop over whole sessions: captures as recorded on real hosts,
//! sources faster than the stream, and pictures that stop changing.

use super::*;
use crate::capture_policy::Freshness;

/// Times between a 60 fps game's pictures on three hosts, in 0.1 ms: four
/// seconds each, in which 7.9.7 to 8.0 held 24 to 34 % of the frames back by
/// 3 to 16 ms on a 60 fps stream.
const EVEN: [u16; 240] = [
    165, 161, 175, 163, 223, 132, 156, 172, 170, 165, 180, 159, 165, 155, 169, 163, 165, 182, 153,
    167, 191, 147, 158, 172, 164, 170, 167, 167, 164, 169, 165, 163, 168, 162, 169, 164, 165, 163,
    185, 154, 164, 174, 166, 166, 165, 163, 174, 164, 162, 188, 155, 159, 168, 172, 166, 157, 168,
    175, 164, 179, 158, 157, 174, 165, 161, 221, 120, 181, 151, 189, 138, 184, 148, 168, 179, 167,
    177, 159, 164, 172, 176, 154, 163, 173, 161, 170, 165, 179, 156, 170, 190, 153, 164, 155, 160,
    175, 168, 179, 164, 156, 183, 169, 154, 162, 174, 161, 164, 167, 181, 160, 173, 170, 159, 158,
    191, 142, 170, 160, 167, 180, 161, 163, 185, 153, 161, 205, 131, 161, 170, 166, 171, 164, 157,
    170, 168, 165, 162, 174, 170, 159, 174, 164, 160, 187, 163, 169, 163, 174, 229, 147, 127, 166,
    169, 164, 164, 207, 150, 153, 168, 167, 160, 169, 165, 163, 175, 157, 166, 173, 164, 169, 171,
    164, 163, 185, 198, 135, 156, 162, 160, 171, 155, 165, 169, 167, 162, 175, 193, 134, 176, 163,
    170, 171, 158, 174, 173, 148, 177, 185, 153, 183, 175, 138, 165, 173, 155, 164, 175, 169, 172,
    183, 147, 157, 172, 160, 165, 173, 161, 179, 161, 161, 196, 163, 144, 163, 168, 169, 161, 171,
    171, 156, 168, 163, 168, 172, 164, 165, 163, 177, 154, 176,
];
const CATCHING_UP: [u16; 240] = [
    173, 188, 146, 160, 184, 149, 173, 168, 158, 169, 171, 161, 173, 167, 160, 172, 173, 161, 167,
    160, 176, 164, 176, 151, 173, 169, 157, 174, 168, 165, 188, 139, 174, 166, 167, 168, 164, 167,
    168, 168, 182, 149, 169, 176, 155, 169, 198, 150, 151, 227, 113, 160, 166, 166, 168, 213, 131,
    156, 167, 188, 144, 178, 156, 168, 164, 181, 153, 168, 195, 143, 173, 181, 141, 178, 161, 161,
    173, 160, 167, 214, 131, 155, 167, 177, 161, 162, 164, 170, 171, 160, 176, 158, 169, 169, 173,
    156, 166, 170, 162, 169, 166, 166, 167, 186, 148, 167, 170, 176, 171, 169, 161, 153, 167, 174,
    173, 101, 159, 111, 114, 179, 154, 169, 165, 175, 161, 168, 164, 164, 167, 189, 146, 167, 170,
    162, 170, 165, 165, 167, 167, 167, 167, 170, 163, 167, 167, 166, 167, 165, 169, 171, 160, 175,
    160, 167, 166, 165, 168, 167, 166, 170, 165, 166, 166, 166, 168, 167, 167, 167, 165, 166, 168,
    167, 166, 168, 165, 171, 166, 169, 175, 152, 170, 176, 155, 164, 174, 162, 167, 165, 168, 167,
    166, 166, 184, 164, 152, 172, 163, 169, 163, 166, 199, 135, 168, 165, 192, 141, 168, 166, 168,
    173, 159, 175, 159, 179, 154, 167, 166, 167, 166, 170, 164, 166, 176, 159, 170, 162, 167, 172,
    162, 166, 168, 166, 167, 180, 151, 171, 186, 146, 167, 166,
];
const HITCHING: [u16; 240] = [
    159, 166, 182, 160, 158, 167, 167, 166, 175, 159, 176, 162, 162, 182, 159, 169, 156, 183, 151,
    166, 176, 158, 187, 146, 193, 140, 197, 144, 173, 160, 160, 169, 193, 139, 165, 174, 160, 178,
    155, 173, 160, 182, 177, 155, 171, 169, 156, 165, 168, 176, 174, 159, 148, 189, 151, 160, 188,
    146, 166, 167, 183, 150, 182, 152, 174, 159, 182, 152, 178, 156, 174, 158, 174, 159, 182, 152,
    172, 161, 173, 160, 180, 154, 176, 157, 176, 157, 179, 156, 165, 194, 145, 161, 173, 169, 158,
    172, 162, 166, 182, 152, 166, 168, 174, 175, 150, 167, 174, 159, 180, 153, 194, 140, 166, 167,
    180, 153, 182, 152, 182, 152, 178, 156, 182, 157, 169, 157, 167, 166, 175, 159, 192, 142, 185,
    147, 179, 157, 177, 154, 168, 166, 166, 173, 167, 160, 167, 166, 174, 160, 168, 182, 150, 166,
    169, 170, 161, 167, 167, 166, 167, 174, 159, 174, 160, 166, 167, 168, 167, 165, 167, 166, 167,
    168, 167, 165, 168, 165, 167, 168, 165, 167, 167, 179, 351, 157, 126, 130, 119, 120, 177, 145,
    168, 161, 176, 167, 187, 141, 183, 146, 167, 168, 165, 175, 160, 165, 167, 166, 172, 169, 161,
    169, 173, 163, 173, 154, 166, 167, 167, 176, 162, 172, 159, 177, 156, 164, 171, 176, 159, 169,
    164, 161, 169, 169, 167, 169, 160, 166, 171, 164, 169, 165,
];
/// Those of all three hosts.
pub(super) const RECORDED: [&[u16]; 3] = [&EVEN, &CATCHING_UP, &HITCHING];

fn stream(fps: u32) -> Negotiated {
    Negotiated {
        fps,
        ..Default::default()
    }
}
fn vrr(fps: u32) -> Negotiated {
    Negotiated {
        vrr_low_latency: true,
        ..stream(fps)
    }
}
/// When pictures `intervals` (0.1 ms) apart are ready, in milliseconds.
fn recorded(intervals: &[u16]) -> Vec<f64> {
    let mut at = 0.;
    std::iter::once(0.)
        .chain(intervals.iter().map(|interval| {
            at += f64::from(*interval) / 10.;
            at
        }))
        .collect()
}
/// The host's session loop over pictures ready at `ready` until `until` ms: a
/// new picture goes out as `Pacer` or, on the fixed grid, `Cadence` says, an
/// unchanged one as `StillRefresh` does. Returns when each encode began and
/// the picture it took, `None` for a resend.
fn session(
    stream: &Negotiated,
    pacing: Pacing,
    minimum_fps_target: &str,
    ready: &[f64],
    until: f64,
) -> Vec<(f64, Option<usize>)> {
    session_of(false, stream, pacing, minimum_fps_target, ready, until)
}
/// `session` of the desktop, or of a game.
fn session_of(
    desktop: bool,
    stream: &Negotiated,
    pacing: Pacing,
    minimum_fps_target: &str,
    ready: &[f64],
    until: f64,
) -> Vec<(f64, Option<usize>)> {
    const WAKE: f64 = 0.1;
    const ENCODE: f64 = 0.3;
    let start = Instant::now();
    let ns = |ms: f64| (ms * 1e6).round() as u64;
    let at = |ms: f64| start + Duration::from_nanos(ns(ms));
    let nanos = |value: Option<u64>| value.map(Duration::from_nanos);
    let period = crate::framegen::Rate(stream.fps_millihz()).period();
    let vrr = stream.vrr_low_latency;
    let arrival = vrr || pacing == Pacing::Arrival;
    let mut still = StillRefresh::new(start, stream, minimum_fps_target, desktop);
    let mut pacer = Pacer::new(start, period)
        .with_hold(StillRefresh::late(period))
        .with_prediction_floor(Duration::from_millis(if vrr { 2 } else { 0 }))
        .with_fixed_refresh(!vrr)
        .with_spacing(if vrr { 0.5 } else { 0.75 });
    let mut grid = Cadence::new(start, period, true);
    let mut source = Freshness::default();
    let (mut now, mut next, mut last, mut encodes) = (0., 0, None, vec![]);
    while now < until {
        while next < ready.len() && ready[next] <= now {
            source.observe_capture(ns(ready[next]), 0, None, true);
            next += 1;
        }
        let fresh = next.checked_sub(1).filter(|newest| last != Some(*newest));
        let pace = if let Some(newest) = fresh {
            if arrival {
                observe_rates(&mut pacer, &source);
                pacer.observe_picture(
                    nanos(source.picture_start()).map(|since| start + since),
                    nanos(source.late_picture_interval()),
                );
                pacer.decide(at(now), at(ready[newest]), nanos(source.picture_interval()))
            } else if at(now) >= grid.deadline() {
                Pace::Claim
            } else {
                Pace::WaitUntil(grid.deadline())
            }
        } else if last.is_some() && at(now) >= still.due() {
            Pace::Claim
        } else {
            Pace::WaitUntil(still.due())
        };
        match pace {
            Pace::Claim => {
                if let Some(newest) = fresh {
                    last = fresh;
                    still.changed(at(now));
                    if arrival {
                        pacer.claimed(at(now));
                    } else {
                        grid.submitted_captured(at(now), at(ready[newest]));
                    }
                } else {
                    still.resent(at(now));
                }
                encodes.push((now, fresh));
                now += ENCODE;
            }
            Pace::WaitUntil(deadline) => {
                let deadline = deadline.saturating_duration_since(start).as_secs_f64() * 1000.;
                let wake = ready.get(next).map_or(deadline, |next| next.min(deadline));
                now = wake.max(now) + WAKE;
            }
        }
    }
    encodes
}
/// How long each picture taken waited, in milliseconds, how many never went
/// out up to the last one taken, and how many encodes were resends. The first
/// picture of a stream may be the only one: its resends do not count.
fn waits(encodes: &[(f64, Option<usize>)], ready: &[f64]) -> (Vec<f64>, usize, usize) {
    let taken: Vec<(f64, usize)> = encodes
        .iter()
        .filter_map(|(at, picture)| picture.map(|picture| (*at, picture)))
        .collect();
    let mut waits: Vec<f64> = taken.iter().map(|(at, i)| at - ready[*i]).collect();
    waits.sort_by(f64::total_cmp);
    let lost = taken.last().unwrap().1 + 1 - taken.len();
    let resends = encodes
        .iter()
        .filter(|(at, picture)| picture.is_none() && *at > taken[1].0);
    (waits, lost, resends.count())
}
fn percentile(sorted: &[f64], share: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * share).round() as usize]
}

#[test]
fn recorded_game_frames_go_out_as_they_arrive() {
    // Resends spent the game's credit, the bank ran out while it caught up
    // after a hitch, and the catch-up looked like a source faster than the
    // stream, whose frames waited for slots.
    for (name, intervals) in [
        ("even", &EVEN),
        ("catching up", &CATCHING_UP),
        ("hitching", &HITCHING),
    ] {
        let ready = recorded(intervals);
        let end = *ready.last().unwrap();
        for minimum in ["", "20", "60"] {
            let encodes = session(&stream(60), Pacing::Arrival, minimum, &ready, end);
            let (waits, lost, resends) = waits(&encodes, &ready);
            assert_eq!((lost, resends), (0, 0), "{name}, minimum {minimum:?}");
            assert!(
                percentile(&waits, 0.98) < 0.5 && percentile(&waits, 1.) < 3.5,
                "{name}, minimum {minimum:?}: p98 {:.2} ms, longest {:.2} ms",
                percentile(&waits, 0.98),
                percentile(&waits, 1.)
            );
            // The fixed grid holds a frame for its slot, but one that comes
            // late goes out when it arrives and is never replaced by the next.
            let encodes = session(&stream(60), Pacing::Grid, minimum, &ready, end);
            let (waits, lost, resends) = self::waits(&encodes, &ready);
            assert!(
                lost <= 2,
                "{name}, minimum {minimum:?}: {lost} lost on the grid"
            );
            assert_eq!(resends, 0, "{name}, minimum {minimum:?}");
            assert!(
                percentile(&waits, 0.5) < 5.,
                "{name}, minimum {minimum:?}: {:.2} ms on the grid",
                percentile(&waits, 0.5)
            );
        }
    }
}

#[test]
fn no_refresh_rate_puts_a_resend_between_a_games_frames() {
    // A game at about 90 fps whose frames come 9 to 13 ms apart on a 100 fps
    // stream, and one at 24 fps: with a resend after each stream period, the
    // first lost frames and the others waited up to a period for room.
    let uneven: Vec<f64> = [9., 13., 10.5, 12.]
        .iter()
        .cycle()
        .take(400)
        .scan(0., |at, gap| {
            *at += gap;
            Some(*at)
        })
        .collect();
    let film: Vec<f64> = (0..100).map(|i| f64::from(i) * 1000. / 24.).collect();
    // The film on a 60 Hz display: 33 and 50 ms apart in turn, or a little more.
    let refreshes: Vec<f64> = (0..200)
        .map(|i| (i as f64 * 2.5).ceil() * 1000. / 60. + 1.5 * noise(i, 7))
        .collect();
    for ready in [&uneven, &film, &refreshes] {
        let end = *ready.last().unwrap();
        for stream in [stream(100), vrr(100)] {
            for minimum in ["", "20", "100"] {
                let encodes = session(&stream, Pacing::Arrival, minimum, ready, end);
                let (waits, lost, resends) = waits(&encodes, ready);
                assert_eq!((lost, resends), (0, 0), "{stream:?}, minimum {minimum:?}");
                assert!(
                    percentile(&waits, 1.) < 0.5,
                    "{stream:?}, minimum {minimum:?}: {:.2} ms",
                    percentile(&waits, 1.)
                );
            }
        }
    }
}

#[test]
fn a_game_that_misses_refreshes_of_a_faster_display_is_not_held_back() {
    // On a 120 Hz display every fifth frame of a 60 fps game comes a refresh
    // late, 25 ms after the one before it, and the next one 8 ms after that.
    let ready: Vec<f64> = (0..1_200)
        .map(|i| (i * 2 + usize::from(i % 5 == 4)) as f64 * 1000. / 120. + 0.4 * noise(i, 5))
        .collect();
    let end = *ready.last().unwrap();
    for stream in [stream(60), vrr(60)] {
        let encodes = session(&stream, Pacing::Arrival, "", &ready, end);
        let (_, lost, resends) = waits(&encodes, &ready);
        assert_eq!((lost, resends), (0, 0), "{stream:?}");
        // Its rate is known after the first second.
        let steady: Vec<_> = encodes.into_iter().filter(|(at, _)| *at > 1_000.).collect();
        let longest = percentile(&waits(&steady, &ready).0, 1.);
        assert!(longest < 0.5, "{stream:?}: {longest:.2} ms");
    }
}

#[test]
fn a_source_faster_than_the_stream_goes_out_on_an_even_clock() {
    for (source, fps) in [
        (62., 60),
        (100., 60),
        (120., 60),
        (144., 60),
        (240., 60),
        (144., 120),
        (240., 120),
    ] {
        let interval = 1000. / source;
        let period = 1000. / f64::from(fps);
        let ready: Vec<f64> = (0..(12. * source) as usize)
            .map(|i| i as f64 * interval + 0.4 * noise(i, 5))
            .collect();
        let encodes = session(&stream(fps), Pacing::Arrival, "", &ready, 12_000.);
        // From two seconds on: the clock starts once the source has kept its
        // rate for a moment, and then settles behind it.
        let steady: Vec<_> = encodes.into_iter().filter(|(at, _)| *at > 2_000.).collect();
        let gaps: Vec<f64> = steady
            .windows(2)
            .map(|pair| pair[1].0 - pair[0].0)
            .collect();
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        assert!((mean - period).abs() < 0.01, "{source} on {fps}: {mean} ms");
        for gap in gaps {
            assert!(
                (gap - period).abs() < period / 16. + 0.2,
                "{source} on {fps}: {gap} ms"
            );
        }
        let (ages, _, resends) = waits(&steady, &ready);
        assert_eq!(resends, 0);
        let oldest = percentile(&ages, 0.99);
        assert!(oldest < interval + 1.5, "{source} on {fps}: {oldest} ms");
        if (source / f64::from(fps)).fract() == 0. {
            let age = percentile(&ages, 0.5);
            assert!(age < 2.6, "{source} on {fps}: {age} ms");
        }
    }
}

/// The pictures sent from `from` ms on, and when.
fn sent_from(encodes: &[(f64, Option<usize>)], from: f64) -> Vec<(f64, usize)> {
    encodes
        .iter()
        .filter_map(|(at, picture)| picture.map(|picture| (*at, picture)))
        .filter(|(at, _)| *at > from)
        .collect()
}

#[test]
fn a_vrr_display_gets_the_pictures_of_a_faster_source_as_they_arrive() {
    // Sent whenever credit allowed, they were up to a source interval old, each
    // by a different amount, which such a display shows as uneven motion.
    for (source, fps) in [
        (62., 60),
        (66., 60),
        (75., 60),
        (90., 60),
        (100., 60),
        (144., 60),
        (240., 60),
        (130., 120),
        (165., 120),
        (240., 120),
    ] {
        let ready: Vec<f64> = (0..(12. * source) as usize)
            .map(|i| i as f64 * 1000. / source + 0.4 * noise(i, 5))
            .collect();
        let encodes = session(&vrr(fps), Pacing::Arrival, "", &ready, 11_900.);
        let steady = sent_from(&encodes, 2_000.);
        let oldest = steady
            .iter()
            .map(|(at, i)| at - ready[*i])
            .fold(0., f64::max);
        assert!(oldest < 0.5, "{source} on {fps}: {oldest:.2} ms old");
        // As many pictures as the stream has frames, as evenly as they go.
        let span = steady.last().unwrap().0 - steady[0].0;
        let rate = (steady.len() - 1) as f64 * 1000. / span;
        assert!(
            (rate / f64::from(fps) - 1.).abs() < 0.01,
            "{source} on {fps}: {rate:.2}/s"
        );
        let steps = steady.windows(2).map(|pair| pair[1].1 - pair[0].1);
        let (least, most) = (steps.clone().min().unwrap(), steps.max().unwrap());
        assert!(most - least <= 1, "{source} on {fps}: {least} to {most}");
    }
}

#[test]
fn a_game_at_twice_the_stream_rate_settles_on_every_second_picture() {
    // A menu at another rate leaves the slots anywhere between the pictures of
    // the game that follows, also right in the middle or at one of them.
    for stream in [stream(60), vrr(60)] {
        for offset in 0..16 {
            let menu = (0..200).map(|i| f64::from(i) * 9.7);
            let game = (0..1_000).map(|i| {
                1_950.
                    + f64::from(offset) / 16. * 1000. / 120.
                    + i as f64 * 1000. / 120.
                    + 0.5 * noise(i, 5)
            });
            let ready: Vec<f64> = menu.chain(game).collect();
            let end = *ready.last().unwrap();
            let encodes = session(&stream, Pacing::Arrival, "", &ready, end);
            let settled = sent_from(&encodes, 5_000.);
            let uneven = settled.windows(2).filter(|pair| pair[1].1 - pair[0].1 != 2);
            assert_eq!(uneven.count(), 0, "{stream:?}, offset {offset}");
        }
    }
}

#[test]
fn the_slots_start_over_from_the_picture_that_ends_a_hitch() {
    // A 120 fps game at 60 fps. Every 60th frame takes 30 ms, after which the
    // game goes on at another beat. Left where they were, the slots found
    // pictures up to 7 ms old for the next half second.
    let ready: Vec<f64> = (0..3_600)
        .map(|i| i as f64 * 1000. / 120. + (i / 60) as f64 * 21.7 + 0.3 * noise(i, 5))
        .collect();
    let end = *ready.last().unwrap();
    let encodes = session(&stream(60), Pacing::Arrival, "", &ready, end);
    let steady = sent_from(&encodes, 2_000.);
    let hitches = (3_600 - steady[0].1) / 60;
    let old = steady.iter().filter(|(at, i)| at - ready[*i] > 2.);
    let old = old.count();
    // The one before a hitch, as nobody knows it is coming.
    assert!(
        old <= hitches,
        "{old} of {}, {hitches} hitches",
        steady.len()
    );
}

#[test]
fn a_faster_game_in_step_with_its_display_goes_out_as_fresh_as_it_comes() {
    // At 60 fps, with a 40 ms hitch every four seconds. Slots right at the
    // pictures' edge, or that kept changing between two places as good, sent
    // pictures up to 8 ms old. So did each frame that missed a refresh.
    for (game, display, late) in [(120., 240., 25), (120., 120., 0), (90., 120., 0)] {
        for offset in 0..8 {
            let refresh = 1000. / display;
            let frames = (game * 20.) as usize;
            let mut shown = 0;
            let ready: Vec<f64> = (0..frames)
                .map(|i| {
                    let hitches = (i / (game as usize * 4)) as f64;
                    let drawn = (i as f64 + f64::from(offset) / 8.) * 1000. / game + 40. * hitches;
                    let missed = usize::from(late > 0 && i % late == 0);
                    shown = ((drawn / refresh + 0.01) as usize + 1 + missed).max(shown + 1);
                    shown as f64 * refresh + 0.6 * noise(i, 5)
                })
                .collect();
            let end = *ready.last().unwrap();
            let encodes = session(&stream(60), Pacing::Arrival, "", &ready, end);
            let steady = sent_from(&encodes, 2_000.);
            let old = steady.iter().filter(|(at, i)| at - ready[*i] > 2.).count();
            assert!(
                old <= 20,
                "{game} fps on {display} Hz, offset {offset}: {old} of {}",
                steady.len()
            );
        }
    }
}

#[test]
fn an_uneven_game_does_not_pull_the_slots_forward() {
    // At 300 fps some frames come two intervals after the one before without a
    // hitch. Slots that started over at each of them sent 61.4 frames a second.
    let ready: Vec<f64> = (0..6_000)
        .map(|i| f64::from(i) * 1000. / 300. + 4. * noise(i as usize, 5))
        .collect();
    for fps in [60, 120] {
        let encodes = session(&stream(fps), Pacing::Arrival, "", &ready, 19_900.);
        let sent = sent_from(&encodes, 9_900.).len() as f64 / 10.;
        assert!(sent <= f64::from(fps) * 1.005, "{sent} at {fps}");
    }
}

#[test]
fn the_last_picture_of_a_faster_game_goes_out_when_no_other_follows() {
    for stream in [stream(60), vrr(60)] {
        for count in 300..320 {
            let interval = 1000. / 90.;
            let ready: Vec<f64> = (0..count).map(|i| f64::from(i) * interval).collect();
            let last = *ready.last().unwrap();
            let encodes = session(&stream, Pacing::Arrival, "", &ready, last + 100.);
            let (at, picture) = *sent_from(&encodes, 0.).last().unwrap();
            assert_eq!(picture, ready.len() - 1, "{stream:?}, {count}");
            let wait = at - last;
            assert!(
                wait < 2. * interval + 0.5,
                "{stream:?}, {count}: {wait:.2} ms"
            );
        }
    }
}

#[test]
fn the_slots_of_a_faster_game_settle_right_after_a_refresh_of_its_display() {
    // Between two refreshes nothing new comes: slots that stayed where the
    // stream or a menu had left them took pictures up to a refresh older.
    for (game, display, fps) in [
        (90., 240., 60),
        (100., 240., 60),
        (75., 120., 60),
        (165., 240., 120),
    ] {
        let refresh = 1000. / display;
        for offset in 0..8 {
            let mut ready: Vec<f64> = (0..180)
                .map(|i| 1_500. - f64::from(offset) / 8. * refresh - f64::from(180 - i) * 8.1)
                .collect();
            let mut shown = 0;
            for tick in (1_500. / refresh) as usize..(8_000. / refresh) as usize {
                let at = tick as f64 * refresh;
                let newest = (at * game / 1000.) as usize;
                if newest > shown {
                    shown = newest;
                    ready.push(at + 0.3 * noise(tick, 5));
                }
            }
            let end = *ready.last().unwrap();
            let encodes = session(&stream(fps), Pacing::Arrival, "", &ready, end);
            let mut after: Vec<f64> = sent_from(&encodes, 5_000.)
                .iter()
                .map(|(at, _)| at % refresh)
                .collect();
            after.sort_by(f64::total_cmp);
            // A move to a better refresh, once in the three seconds, takes 0.4 s.
            let late = percentile(&after, 0.8);
            assert!(
                late < 1.5,
                "{game} fps on {display} Hz at {fps}, offset {offset}: {late:.2} ms"
            );
        }
    }
}

#[test]
fn a_game_at_the_stream_rate_stays_off_the_clock() {
    // Two seconds in and every four after that a 40 ms hitch, after which the
    // next seven frames come 13 ms apart, and in between times 2 ms uneven.
    for fps in [60, 120] {
        let period = 1000. / f64::from(fps);
        let mut due = 0.;
        let ready: Vec<f64> = (0..fps * 30)
            .map(|i| {
                due += match (i + fps * 2) % (fps * 4) {
                    0 => 2.4 * period,
                    1..=7 => 0.8 * period,
                    _ => period,
                };
                due + 0.12 * period * noise(i as usize, 9)
            })
            .collect();
        let end = *ready.last().unwrap();
        let encodes = session(&stream(fps), Pacing::Arrival, "", &ready, end);
        let (waits, lost, _) = waits(&encodes, &ready);
        assert_eq!(lost, 0, "{fps} fps");
        assert!(
            percentile(&waits, 0.99) < 0.5,
            "{fps} fps: {:.2} ms",
            percentile(&waits, 0.99)
        );
    }
}

#[test]
fn a_slow_screen_that_turns_fast_does_not_run_away_from_the_stream_rate() {
    // The rate over a second takes up to two to follow. Until then nothing but
    // the distance between two pictures held the source back, and typing that
    // turned into scrolling went out at twice the stream rate.
    for (stream, slow, fast) in [
        (stream(60), 200., 120.),
        (stream(60), 450., 120.),
        (stream(60), 100., 144.),
        (stream(120), 100., 240.),
        (vrr(120), 200., 240.),
    ] {
        let mut at = 0.;
        let ready: Vec<f64> = std::iter::repeat_n(slow, 40)
            .chain(std::iter::repeat_n(1000. / fast, (4. * fast) as usize))
            .map(|gap| {
                at += gap;
                at
            })
            .collect();
        let encodes = session(&stream, Pacing::Arrival, "", &ready, at);
        let taken: Vec<f64> = encodes
            .iter()
            .filter(|(at, picture)| picture.is_some() && *at >= 40. * slow)
            .map(|(at, _)| *at)
            .collect();
        let busiest = |span: f64| {
            let from_each = taken.iter().map(|from| {
                let within = |at: &&f64| (*from..from + span).contains(*at);
                taken.iter().filter(within).count()
            });
            from_each.max().unwrap() as f64
        };
        let rate = f64::from(stream.fps_millihz()) / 1000.;
        let name = format!("{slow} ms, then {fast} fps on {rate}");
        assert!(busiest(1_000.) <= rate + 10., "{name}: {}", busiest(1_000.));
        assert!(
            busiest(3_000.) <= rate * 3. + 12.,
            "{name}: {}",
            busiest(3_000.)
        );
    }
}

#[test]
fn a_source_just_over_the_stream_rate_stays_within_it() {
    // A 60 fps game and a 20 fps overlay that Windows can't tell apart: recent
    // short steps read as split pictures, the rate over a second does not.
    let mut ready: Vec<f64> = (0..1_200)
        .map(|i| f64::from(i) * 1000. / 60.)
        .chain((0..400).map(|i| f64::from(i) * 50. + 7.))
        .collect();
    ready.sort_by(f64::total_cmp);
    let end = *ready.last().unwrap();
    for stream in [stream(60), vrr(60)] {
        let encodes = session(&stream, Pacing::Arrival, "", &ready, end);
        let rate = encodes.len() as f64 * 1000. / end;
        assert!(rate < 61.5, "{stream:?}: {rate:.1}/s");
    }
}

#[test]
fn a_game_leaves_the_clock_soon_after_a_faster_menu_or_a_stall() {
    let frames = |from: f64, interval: f64, count: usize| {
        (0..count).map(move |i| from + i as f64 * interval + 0.5 * noise(i, 5))
    };
    // Four seconds of a menu at 300 fps, or a loading screen's last picture 0.7 s
    // before ten frames that catch up, then the game at the stream rate.
    let menu: Vec<f64> = frames(0., 1000. / 300., 1200)
        .chain(frames(4_010., 1000. / 60., 600))
        .collect();
    let stall: Vec<f64> = frames(0., 1000. / 60., 240)
        .chain(frames(4_700., 8., 10))
        .chain(frames(4_790., 1000. / 60., 600))
        .collect();
    for (name, ready) in [("menu", menu), ("stall", stall)] {
        let end = *ready.last().unwrap();
        let encodes = session(&stream(60), Pacing::Arrival, "", &ready, end);
        let late: Vec<_> = encodes
            .iter()
            .filter_map(|(at, picture)| picture.map(|picture| (*at, at - ready[picture])))
            .filter(|(at, wait)| *at > 5_100. && *wait > 0.5)
            .collect();
        assert!(late.is_empty(), "{name}: {} {late:.2?}", late.len());
    }
}

#[test]
fn a_still_screen_is_resent_ever_more_rarely_and_the_next_picture_goes_out_at_once() {
    // A window opens at 0 and at 5 s.
    let ready = [0., 5_000.];
    for (stream, minimum, first_half_second, after, rate) in [
        (stream(60), "", 15..=22, 16.7, 2.),
        (stream(120), "", 20..=28, 8.3, 2.),
        (vrr(120), "", 12..=20, 20.8, 2.),
        (stream(60), "20", 9..=10, 50., 20.),
        (stream(60), "60", 29..=30, 16.7, 60.),
        (vrr(120), "120", 58..=60, 8.3, 120.),
    ] {
        let encodes = session(&stream, Pacing::Arrival, minimum, &ready, 5_010.);
        let resends: Vec<f64> = encodes
            .iter()
            .filter(|(_, picture)| picture.is_none())
            .map(|(at, _)| *at)
            .collect();
        let name = format!("{stream:?}, minimum {minimum:?}");
        assert!((resends[0] - after).abs() < 0.5, "{name}: {}", resends[0]);
        let early = resends.iter().filter(|at| **at < 500.).count();
        assert!(
            first_half_second.contains(&early),
            "{name}: {early} resends"
        );
        let late = resends.iter().filter(|at| **at > 4_000.).count() as f64;
        assert!((late - rate).abs() <= rate / 60. + 1., "{name}: {late}/s");
        let (at, _) = encodes
            .iter()
            .find(|(_, picture)| *picture == Some(1))
            .unwrap();
        assert!(at - 5_000. < 0.5, "{name}: {at}");
    }
}

#[test]
fn a_vrr_desktop_stays_at_48_and_holds_up_nothing_that_moves() {
    let resends = |encodes: &[(f64, Option<usize>)], from: f64, to: f64| {
        let within = encodes.iter().filter(|(at, _)| (from..to).contains(at));
        within.filter(|(_, picture)| picture.is_none()).count()
    };
    // Still from 0 to 5 s: 48 a second, or the rate the user set.
    for (minimum, rate) in [("", 48), ("20", 20)] {
        let encodes = session_of(true, &vrr(120), Pacing::Arrival, minimum, &[0.], 5_000.);
        let second = resends(&encodes, 4_000., 5_000.);
        assert!(second.abs_diff(rate) <= 1, "{minimum:?}: {second}");
    }
    // Video and games from 24 to 120 fps in a desktop window get no resend.
    for fps in [24., 30., 48., 60., 90., 120.] {
        let ready: Vec<f64> = (0..(5. * fps) as usize)
            .map(|i| i as f64 * 1000. / fps + 0.6 * noise(i, 3))
            .collect();
        let end = *ready.last().unwrap();
        let encodes = session_of(true, &vrr(120), Pacing::Arrival, "", &ready, end);
        let (waits, lost, resends) = waits(&encodes, &ready);
        assert_eq!((lost, resends), (0, 0), "{fps} fps");
        assert!(percentile(&waits, 1.) < 0.5, "{fps} fps");
    }
    // A window that moves again goes out at once, whenever that is.
    for offset in 0..42 {
        let resumed = 3_000. + f64::from(offset) * 0.5;
        let ready: Vec<f64> = std::iter::once(0.)
            .chain((0..60).map(|i| resumed + f64::from(i) * 1000. / 120.))
            .collect();
        let end = *ready.last().unwrap();
        let encodes = session_of(true, &vrr(120), Pacing::Arrival, "", &ready, end);
        let (waits, lost, _) = waits(&encodes, &ready);
        assert_eq!(lost, 0, "resumed at {resumed} ms");
        assert!(
            percentile(&waits, 1.) < 0.5,
            "resumed at {resumed} ms: {:.2} ms",
            percentile(&waits, 1.)
        );
    }
}
