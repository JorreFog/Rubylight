//! Tests for focus-window labeling and background repaint filtering.

use super::*;

#[test]
fn another_window_animating_on_the_display_does_not_pace_the_focused_game() {
    // Hardware: a 60 Hz game streamed at 60 fps under VRR on a 240 Hz display
    // while another window presented 245/s on it. Every composition counted
    // as a picture, claims ran at 60.1/s against the game's 60.0 and drifted
    // through its frames: repeats and skips, and up to a frame of extra age
    // the host could not see. With dirty regions, only game frames start a
    // picture and a still game picture waits for the next one.
    let mut unlabelled_repeats = 0;
    for other in [1000. / 245., 1000. / 240., 1000. / 144.] {
        for seed in 0..4 {
            let (compositions, frames) = mixed_desktop(25., other, seed * 10);
            for (labelled, duplicate_other) in [(false, false), (true, false), (true, true)] {
                let claims = simulate_focus(
                    1000. / 60.,
                    &focus_labels(&compositions, labelled, duplicate_other),
                    |i| 0.08 + 0.12 * noise(i, seed + 99),
                    vrr_desktop,
                );
                let steady = &claims[300..];
                let (repeats, skipped, behind) = game_frames_shown(steady, &frames);
                if !labelled {
                    unlabelled_repeats += repeats;
                    continue;
                }
                let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
                let mut ages: Vec<f64> = steady
                    .iter()
                    .map(|(claim, presented)| claim - frames[shown(*presented).max(1) - 1])
                    .collect();
                ages.sort_by(f64::total_cmp);
                let rate =
                    (steady.len() - 1) as f64 * 1000. / (steady.last().unwrap().0 - steady[0].0);
                let case =
                    format!("other {other:.2} ms seed {seed} duplicate other {duplicate_other}");
                assert_eq!((repeats, skipped, behind), (0, 0, 0), "{case}");
                assert!(rate < 60.05, "{case}: {rate:.3}/s");
                assert!(
                    ages[ages.len() * 95 / 100] < 1.,
                    "{case}: game age p95 {:.2} ms",
                    ages[ages.len() * 95 / 100]
                );
            }
        }
    }
    // Without dirty regions the pacer behaves as before, which repeats frames.
    assert!(unlabelled_repeats > 0);
}
#[test]
fn another_window_still_streams_at_the_stream_rate_once_the_game_is_still() {
    // A focus window that stops changing (a paused game, a menu) must not
    // hold the rest of the display to the static repeat.
    let (compositions, frames) = mixed_desktop_at(1000. / 60., 2., 6., 1000. / 240., 0);
    let claims = simulate_focus(
        1000. / 60.,
        &focus_labels(&compositions, true, false),
        |i| 0.08 + 0.12 * noise(i, 99),
        vrr_desktop,
    );
    let still = frames.last().unwrap() + 200.;
    let after: Vec<f64> = claims.iter().map(|c| c.0).filter(|c| *c > still).collect();
    let rate = (after.len() - 1) as f64 * 1000. / (after.last().unwrap() - after[0]);
    assert!((59.5..60.5).contains(&rate), "{rate:.2}/s");
    // A 30 Hz game is still a game picture every 33 ms, not 60 claims.
    let (compositions, frames) = mixed_desktop_at(1000. / 30., 25., 25., 1000. / 240., 0);
    let claims = simulate_focus(
        1000. / 60.,
        &focus_labels(&compositions, true, false),
        |i| 0.08 + 0.12 * noise(i, 99),
        vrr_desktop,
    );
    let steady = &claims[150..];
    assert_eq!(game_frames_shown(steady, &frames), (0, 0, 0));
}
#[test]
fn a_pointer_moving_beside_the_focused_game_does_not_cost_it_a_frame() {
    // Hardware: the same desktop with the pointer circling outside the game
    // at 125 Hz. WGC draws the cursor and reports no dirty region for a
    // composition that only moved it, so it came unlabelled, within the
    // picture gap of another window's update, and ended the extension: the
    // claim no longer waited for the predicted game frame and took the
    // previous one just before the next arrived, a game frame late.
    for seed in 0..4 {
        let (compositions, frames) = mixed_desktop(25., 1000. / 240., seed * 10);
        let mut labelled = focus_labels(&compositions, true, false);
        let mut at = 1.7;
        let mut index = 0;
        while at < 25_000. {
            // A move within 0.05 ms of another update is composed with it.
            let next = compositions.partition_point(|c| c.0 < at);
            let near = |i: usize| compositions.get(i).is_some_and(|c| (c.0 - at).abs() < 0.05);
            if !near(next) && !(next > 0 && near(next - 1)) {
                labelled.push((at, None));
            }
            at += 8. + 0.4 * (noise(index, seed + 3) - 0.5);
            index += 1;
        }
        labelled.sort_by(|a, b| a.0.total_cmp(&b.0));
        let claims = simulate_focus(
            1000. / 60.,
            &labelled,
            |i| 0.08 + 0.12 * noise(i, seed + 99),
            vrr_desktop,
        );
        let steady = &claims[300..];
        let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
        let mut ages: Vec<f64> = steady
            .iter()
            .map(|(claim, presented)| claim - frames[shown(*presented).max(1) - 1])
            .collect();
        ages.sort_by(f64::total_cmp);
        let case = format!("seed {seed}");
        assert_eq!(game_frames_shown(steady, &frames), (0, 0, 0), "{case}");
        assert!(
            ages[ages.len() * 95 / 100] < 1.,
            "{case}: game age p95 {:.2} ms",
            ages[ages.len() * 95 / 100]
        );
    }
}
#[test]
fn a_video_beside_a_game_that_drifts_across_the_refresh_does_not_cost_it_a_frame() {
    // Hardware: a 60 fps game on a 120 Hz display with a 60 fps video in
    // another window, on Windows 11 26H2. WGC handed out each composition with a
    // new game frame twice, most of the second ones with the first one's
    // timestamp, and where a frame came too late for its refresh, the video's
    // update was composed with the old one. The equal timestamps cleared the
    // history, so nothing told the two windows apart: 6 % of the game's frames
    // waited up to 17 ms, 3 of 400 were lost and 4 went out twice.
    let refresh = 1000. / 120.;
    let (mut labelled, mut frames) = (vec![], vec![]);
    for i in 0..(20 * 120) {
        let at = f64::from(i) * refresh;
        // The game presents every 16.69 ms. Windows needs 2.6 ms to compose it.
        let by = |time: f64| (time / 16.69).max(0.) as usize;
        let shown = by(at - 2.6 - 0.4 * noise(i as usize, 1));
        if shown > frames.len() {
            frames.push(at);
            let own = if noise(i as usize, 2) < 0.6 { 0. } else { 1.3 };
            labelled.extend([(at, Some(true)), (at + own, Some(false))]);
        } else if by(at) > frames.len() {
            labelled.push((at, Some(false)));
        }
    }
    let detect = |i: usize| {
        let again = i > 0 && labelled[i].0 == labelled[i - 1].0;
        if again { 1.5 } else { 0.2 }
    };
    let claims = simulate_focus(1000. / 60., &labelled, detect, |pacer| {
        pacer.with_source_phase(true).with_fixed_refresh(true)
    });
    let steady: Vec<_> = claims.into_iter().filter(|(at, _)| *at > 2_000.).collect();
    assert_eq!(game_frames_shown(&steady, &frames), (0, 0, 0));
    let longest = steady
        .iter()
        .map(|(claim, at)| claim - at)
        .fold(0., f64::max);
    assert!(longest < 1., "{longest:.2} ms");
}
/// When a composition came, and the rectangles it changed.
type Composition = (f64, Vec<[i32; 4]>);
/// A 60 fps game over a whole 1920x1080 display that refreshes `hz` times a
/// second, whose frames drift across the refresh and end after `still` seconds,
/// and a 480x270 window on top of it that changes `video` times a second. Windows
/// needs 2.6 ms before a refresh to show a change in it. Returns 20 s of
/// compositions with the rectangles that changed, and the times of those with a
/// new game frame. With `twice` every one of these comes a second time with its
/// timestamp and the video's rectangle, as on Windows 11 26H2.
fn full_screen(hz: f64, video: f64, still: f64, twice: bool) -> (Vec<Composition>, Vec<f64>) {
    const GAME: [i32; 4] = [0, 0, 1920, 1080];
    const VIDEO: [i32; 4] = [1400, 60, 1880, 330];
    let (mut compositions, mut frames) = (vec![], vec![]);
    let (mut game, mut film) = (0, 0);
    for i in 0..(20. * hz) as usize {
        let at = i as f64 * 1000. / hz;
        let ready = at - 2.6 - 0.4 * noise(i, 1);
        let presented = (ready.min(still * 1000.) / 16.69).max(0.) as usize;
        let played = ((ready - 3.7) * video / 1000.).max(0.) as usize;
        let mut dirty = vec![];
        if presented > game {
            frames.push(at);
            dirty.push(GAME);
        }
        if played > film {
            dirty.push(VIDEO);
        }
        if !dirty.is_empty() {
            compositions.push((at, dirty));
        }
        if twice && presented > game {
            compositions.push((at, vec![VIDEO]));
        }
        (game, film) = (presented, played);
    }
    (compositions, frames)
}
/// The capture's labels for the compositions of `full_screen`.
fn full_screen_labels(compositions: &[(f64, Vec<[i32; 4]>)]) -> Vec<(f64, Option<bool>)> {
    let start = Instant::now();
    let focus = crate::capture_policy::FocusWindow {
        id: 1,
        bounds: [0, 0, 1920, 1080],
    };
    let mut frames = crate::capture_policy::FocusFrames::default();
    let label = |(at, dirty): &(f64, Vec<[i32; 4]>)| {
        let now = start + Duration::from_secs_f64(at / 1000.);
        (*at, frames.observe(now, dirty, Some(focus)))
    };
    compositions.iter().map(label).collect()
}
/// What the host sends of compositions labelled like this, at 60 fps. The second
/// copy of one is seen 1.3 ms after the first.
fn stream_full_screen(labelled: &[(f64, Option<bool>)]) -> Vec<(f64, f64)> {
    let detect = |i: usize| {
        let again = i > 0 && labelled[i].0 == labelled[i - 1].0;
        if again { 1.5 } else { 0.2 }
    };
    simulate_focus(1000. / 60., labelled, detect, |pacer| {
        pacer.with_source_phase(true).with_fixed_refresh(true)
    })
}
#[test]
fn a_video_on_top_of_a_full_screen_game_does_not_cost_it_a_frame() {
    // The video lies inside the game's window. Asked only whether a change
    // touched that window, the host took each of the video's for a game frame.
    // `least`: how many frames that made late or lost. None at 60 Hz, where a
    // second picture for the stream can't come between two of the game's.
    for (hz, least) in [(60., 0), (120., 40), (144., 2000), (240., 100)] {
        let mut without = 0;
        for (video, twice) in [(24., false), (30., false), (60., false), (60., true)] {
            let case = format!("{video} fps on top at {hz} Hz, twice {twice}");
            let (compositions, frames) = full_screen(hz, video, 20., twice);
            let labelled = full_screen_labels(&compositions);
            // The video's changes are known once the game has run for half a second
            // and three of them came. At 60 Hz most are composed with the game's.
            let mut alone = 0;
            for ((at, label), (_, dirty)) in labelled.iter().zip(&compositions) {
                let game = dirty[0] == [0, 0, 1920, 1080];
                alone += u32::from(!game);
                if game || (*at > 1_000. && alone > 3) {
                    assert_eq!(*label, Some(game), "{case}: at {at:.1} ms");
                }
            }
            let shown = |labelled: &[(f64, Option<bool>)]| {
                let mut claims = stream_full_screen(labelled);
                // Until its changes are known, the video counts toward the game's
                // rate, which takes a few seconds to forget.
                claims.retain(|(at, _)| *at > 5_000.);
                let late = claims.iter().filter(|(claim, at)| claim - at > 3.).count();
                let (_, skipped, behind) = game_frames_shown(&claims, &frames);
                skipped + behind + late
            };
            // A video's change still goes out where the game leaves a gap of two
            // or three refreshes, so a frame may be seen again, but none waits.
            assert_eq!(shown(&labelled), 0, "{case}");
            let touched: Vec<_> = labelled.iter().map(|(at, _)| (*at, Some(true))).collect();
            without += shown(&touched);
        }
        assert!(without >= least, "{hz} Hz: {without} without the shares");
    }
}
#[test]
fn a_video_on_top_of_a_game_that_stops_goes_on_at_its_own_rate() {
    // A paused or loading game, or one that shows a still menu: the video's
    // changes no longer wait for a game frame.
    for hz in [60., 120., 144., 240.] {
        let (compositions, _) = full_screen(hz, 60., 8., false);
        let claims = stream_full_screen(&full_screen_labels(&compositions));
        let after: Vec<f64> = claims.iter().map(|c| c.0).filter(|c| *c > 7_900.).collect();
        let gaps = after.windows(2).map(|pair| pair[1] - pair[0]);
        let longest = gaps.fold(0., f64::max);
        assert!(longest < 80., "{hz} Hz: {longest:.1} ms");
        let settled: Vec<f64> = after.into_iter().filter(|at| *at > 8_600.).collect();
        let span = settled[settled.len() - 1] - settled[0];
        let rate = (settled.len() - 1) as f64 * 1000. / span;
        assert!((58.5..60.5).contains(&rate), "{hz} Hz: {rate:.2}/s");
    }
}
#[test]
fn a_pointer_beside_a_game_moves_at_the_stream_rate_where_the_game_leaves_room() {
    // The pointer changes with every refresh of a 120 Hz display.
    for (fps, stream, shown) in [
        (60., 120., 119.0..=120.1),
        (30., 120., 116.0..=120.1),
        (30., 60., 58.0..=60.1),
        // No room between two frames: it moves with the game's.
        (60., 60., 59.9..=60.1),
        (90., 120., 89.9..=90.1),
    ] {
        let game: Vec<f64> = (0..(20. * fps) as usize)
            .map(|i| i as f64 * 1000. / fps + 0.8 * noise(i, 11))
            .collect();
        let pointer = (0..2_400).map(|i| f64::from(i) * 1000. / 120. + 3.);
        let mut labelled: Vec<_> = game.iter().map(|at| (*at, Some(true))).collect();
        labelled.extend(pointer.map(|at| (at, Some(false))));
        labelled.sort_by(|a, b| a.0.total_cmp(&b.0));
        let claims = simulate_focus(
            1000. / stream,
            &labelled,
            |_| 0.1,
            |pacer| pacer.with_fixed_refresh(true),
        );
        let steady = &claims[claims.len() / 10..];
        let rate = steady_rate(&claims);
        assert!(shown.contains(&rate), "{fps} on {stream}: {rate:.2}/s");
        // Every game frame goes out, and none of them waits.
        let sent: Vec<f64> = steady
            .iter()
            .filter(|(_, presented)| game.contains(presented))
            .map(|(claim, presented)| claim - presented)
            .collect();
        let expected = steady.last().unwrap().0 - steady[0].0;
        let expected = (expected * fps / 1000.) as usize;
        assert!(
            sent.len() + 1 >= expected,
            "{fps} on {stream}: {} of {expected} game frames",
            sent.len()
        );
        assert!(
            sent.iter().all(|wait| *wait < 1.),
            "{fps} on {stream}: {:.2} ms",
            sent.iter().copied().fold(0., f64::max)
        );
    }
}
#[test]
fn a_game_alone_on_the_display_is_claimed_as_without_focus_labels() {
    // Holding a later composition of a claimed frame by its timing measured
    // no better (rust/PERFORMANCE.md, October 26). The labels hold only
    // another window's updates: a game's own compositions, its duplicates
    // included, are claimed exactly as without them.
    for seed in 0..4 {
        let (compositions, _) = mixed_desktop(25., 1e9, seed * 10);
        let detect = |i: usize| 0.08 + 0.12 * noise(i, seed + 99);
        let labelled = simulate_focus(
            1000. / 60.,
            &focus_labels(&compositions, true, false),
            detect,
            vrr_desktop,
        );
        let unlabelled = simulate_focus(
            1000. / 60.,
            &focus_labels(&compositions, false, false),
            detect,
            vrr_desktop,
        );
        assert_eq!(labelled, unlabelled, "seed {seed}");
    }
}
/// A window that is not the foreground window animating at 60 Hz (a video,
/// or the check's motion strip) behind a foreground window that repaints in
/// bursts of `burst` repaints `gap` ms apart about every `every` ms (a
/// terminal printing, a chat app): the compositions, each with whether it
/// changed the foreground window, and the strip's frames. A repaint within
/// half a millisecond of a strip frame is composed with it; each present
/// may come with a second composition up to a millisecond later.
fn strip_behind_focus(
    seconds: f64,
    every: f64,
    burst: usize,
    gap: f64,
    seed: u64,
) -> (Vec<(f64, bool)>, Vec<f64>) {
    let strip = 1000. / 60.;
    let frames: Vec<f64> = (0..(seconds * 1000. / strip) as usize)
        .map(|frame| frame as f64 * strip + 1.3 + 0.5 * noise(frame, seed))
        .collect();
    let mut repaints = vec![];
    let mut start = 100. + every * noise(0, seed + 5);
    let mut index = 0;
    while start < seconds * 1000. {
        for k in 0..burst {
            repaints.push(start + k as f64 * gap + 0.4 * noise(index, seed + 6));
            index += 1;
        }
        start += every * (0.8 + 0.4 * noise(index, seed + 7));
    }
    let near = |list: &[f64], at: f64| {
        let next = list.partition_point(|t| *t < at);
        [next.wrapping_sub(1), next]
            .iter()
            .any(|i| list.get(*i).is_some_and(|t| (t - at).abs() < 0.5))
    };
    let mut compositions = vec![];
    for (i, &frame) in frames.iter().enumerate() {
        let focus = near(&repaints, frame);
        compositions.push((frame, focus));
        if noise(i, seed + 8) < 0.5 {
            compositions.push((frame + 0.1 + 0.9 * noise(i, seed + 9), focus));
        }
    }
    for (i, &repaint) in repaints.iter().enumerate() {
        if !near(&frames, repaint) {
            compositions.push((repaint, true));
            if noise(i, seed + 10) < 0.5 {
                compositions.push((repaint + 0.1 + 0.9 * noise(i, seed + 11), true));
            }
        }
    }
    compositions.sort_by(|a, b| a.0.total_cmp(&b.0));
    (compositions, frames)
}
/// Strip frames shown by `claims` (claim, presented): frames never shown,
/// gaps longer than `long` ms between claims showing a newer strip frame,
/// and the longest such gap.
fn strip_shown(claims: &[(f64, f64)], frames: &[f64], long: f64) -> (usize, usize, f64) {
    let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
    let (mut skipped, mut longs, mut longest) = (0, 0, 0f64);
    let mut last: Option<(usize, f64)> = None;
    for &(claim, presented) in claims {
        let count = shown(presented);
        match last {
            Some((previous, at)) if count > previous => {
                skipped += count - previous - 1;
                let gap = claim - at;
                longs += usize::from(gap > long);
                longest = longest.max(gap);
                last = Some((count, claim));
            }
            None => last = Some((count, claim)),
            _ => {}
        }
    }
    (skipped, longs, longest)
}
/// A desktop's name and how the host configures the pacer for it.
type Desktop = (&'static str, fn(Pacer) -> Pacer);
fn fixed_desktop(pacer: Pacer) -> Pacer {
    pacer
        .with_source_phase(true)
        .with_fixed_refresh(true)
        .with_spacing(0.75)
}
#[test]
fn a_window_repainting_in_bursts_in_front_does_not_hold_the_picture_behind_it() {
    // Hardware (rust/PERFORMANCE.md, November 20): the check's motion strip
    // at 60 Hz behind a foreground window that repainted in bursts (agents
    // printing in a terminal app) streamed 56.5 fps with a 50 ms hold about
    // every half second. The window counted as animating from its second
    // repaint, so each strip frame waited, as another window's update of
    // its picture, for the static repeat (here strip frames up to 66 ms
    // apart, and 290 to 1450 frames left out in 76 s). A window repainting
    // in bursts shorter than 500 ms now paces the strip as it did without
    // focus labels.
    let desktops: [Desktop; 2] = [("fixed", fixed_desktop), ("vrr", vrr_desktop)];
    for (desktop, configure) in desktops {
        for (burst, gap) in [(2, 12.), (3, 16.), (5, 16.), (8, 16.), (12, 30.)] {
            let (mut labelled, mut unlabelled) = ((0, 0), (0, 0));
            for seed in 0..4 {
                let (compositions, frames) = strip_behind_focus(20., 520., burst, gap, seed * 10);
                let shown = |focus_labels: bool| {
                    let labels: Vec<(f64, Option<bool>)> = compositions
                        .iter()
                        .map(|&(t, focus)| (t, focus_labels.then_some(focus)))
                        .collect();
                    let claims = simulate_focus(
                        1000. / 60.,
                        &labels,
                        |i| 0.08 + 0.12 * noise(i, seed + 99),
                        configure,
                    );
                    let steady: Vec<(f64, f64)> =
                        claims.into_iter().filter(|c| c.0 > 1000.).collect();
                    strip_shown(&steady, &frames, 25.)
                };
                let (with, without) = (shown(true), shown(false));
                assert!(
                    with.2 < 40.,
                    "{desktop} burst {burst}x{gap} ms seed {seed}: a strip frame {:.1} ms after the one before",
                    with.2
                );
                labelled = (labelled.0 + with.0, labelled.1 + with.1);
                unlabelled = (unlabelled.0 + without.0, unlabelled.1 + without.1);
            }
            // Frames left out and gaps over 25 ms, over the four seeds: a
            // focus repaint is a picture of its own either way (a labelled
            // one also right after a strip frame), and at the stream rate it
            // takes a strip frame's claim now and then: of one in a hundred at
            // most beyond those without labels.
            let close = |with: usize, without: usize| with <= without + without / 10 + 46;
            assert!(
                close(labelled.0, unlabelled.0) && close(labelled.1, unlabelled.1),
                "{desktop} burst {burst}x{gap} ms: {labelled:?} against {unlabelled:?} without labels"
            );
        }
    }
}
#[test]
fn a_fresh_capture_can_replace_the_frame_before_the_prediction_fallback() {
    for fps in [59.94, 90., 120., 144., 240.] {
        let start = Instant::now();
        let period = Duration::from_secs_f64(1. / fps);
        let interval = period / 2;
        let presented = start + interval;
        let detected = presented + Duration::from_micros(200);
        let mut pacer = Pacer::new(start, period);
        pacer.claimed(start);
        let Pace::WaitUntil(deadline) = pacer.decide(detected, presented, Some(interval)) else {
            panic!("the minimum spacing still applies");
        };
        let fresh = presented + interval;
        let arrived = fresh + Duration::from_micros(200);
        assert!(arrived < deadline);
        assert_eq!(pacer.decide(arrived, fresh, Some(interval)), Pace::Claim);
        pacer.claimed(arrived);
        assert!(pacer.allowed_at(arrived) >= arrived + period.mul_f64(0.75));
    }
}
#[test]
fn explicitly_enabling_prediction_preserves_default_decisions() {
    let start = Instant::now();
    let period = Duration::from_millis(8);
    let mut default = Pacer::new(start, period);
    let mut explicit = Pacer::new(start, period).with_prediction(true);
    for tick in 0..2000 {
        let at = start + Duration::from_micros(tick * 700);
        let presented = at - Duration::from_micros((tick % 7) * 100);
        let interval = Some(Duration::from_micros(3500 + (tick % 3) * 500));
        let decision = default.decide(at, presented, interval);
        assert_eq!(decision, explicit.decide(at, presented, interval));
        if decision == Pace::Claim {
            default.claimed(at);
            explicit.claimed(at);
        }
    }
}
#[test]
fn the_source_phase_learns_only_the_focus_pictures() {
    // Another window's update next to the focus window's picture is no
    // update of the source. Learned as one, a window composed at 240 Hz
    // beside the 60 Hz game could move the learned phase onto its own
    // compositions: for seconds each game frame then waited about 4 ms for
    // the next of them, which a change of the warm-up alone (how soon the
    // focus window counts as animating) brought out in one seed of four.
    for other in [1000. / 245., 1000. / 240., 1000. / 144.] {
        for seed in 0..16 {
            let (compositions, frames) = mixed_desktop(25., other, seed * 10);
            for duplicate_other in [false, true] {
                let claims = simulate_focus(
                    1000. / 60.,
                    &focus_labels(&compositions, true, duplicate_other),
                    |i| 0.08 + 0.12 * noise(i, seed + 99),
                    vrr_desktop,
                );
                let steady = &claims[300..];
                let case =
                    format!("other {other:.2} ms seed {seed} duplicate other {duplicate_other}");
                assert_eq!(game_frames_shown(steady, &frames), (0, 0, 0), "{case}");
                let shown = |at: f64| frames.partition_point(|f| *f <= at + 1e-9);
                let mut ages: Vec<f64> = steady
                    .iter()
                    .map(|(claim, presented)| claim - frames[shown(*presented).max(1) - 1])
                    .collect();
                ages.sort_by(f64::total_cmp);
                let p95 = ages[ages.len() * 95 / 100];
                assert!(p95 < 1., "{case}: game age p95 {p95:.2} ms");
            }
        }
    }
}

/// The pictures of `presented` that are claimed, and when, the newest one each time.
fn claims(mut pacer: Pacer, presented: &[Instant], interval: Duration) -> Vec<(usize, Instant)> {
    let mut claims = Vec::new();
    for (index, &at) in presented.iter().enumerate() {
        let next = presented.get(index + 1);
        let mut now = at;
        loop {
            match pacer.decide(now, at, Some(interval)) {
                Pace::Claim => {
                    pacer.claimed(now);
                    claims.push((index, now));
                    break;
                }
                Pace::WaitUntil(later) if next.is_some_and(|next| later >= *next) => break,
                Pace::WaitUntil(later) => now = later,
            }
        }
    }
    claims
}

#[test]
fn a_picture_beyond_the_stream_rate_costs_one_and_holds_none_back() {
    let start = Instant::now();
    let period = Duration::from_secs(1) / 120;
    // A game at 119.83 fps, two pictures of which were sent twice.
    let mut presented: Vec<Instant> = (0..480)
        .map(|frame| start + Duration::from_secs_f64(f64::from(frame) / 119.83))
        .collect();
    let again = [120, 300].map(|frame: usize| presented[frame] + Duration::from_micros(3500));
    presented.extend(again);
    presented.sort_unstable();
    let held = |leaves_out| {
        let pacer = Pacer::new(start, period).with_leaving_out(leaves_out);
        let claims = claims(pacer, &presented, period);
        let late = claims
            .iter()
            .filter(|(index, at)| *at > presented[*index] + period / 16)
            .count();
        (presented.len() - claims.len(), late)
    };
    let (left_out, late) = held(false);
    assert!(left_out == 0 && late > 40, "{left_out} {late}");
    let (left_out, late) = held(true);
    assert!(left_out == 2 && late <= 4, "{left_out} {late}");
}

#[test]
fn a_picture_gives_way_also_when_its_wait_ends_early() {
    let start = Instant::now();
    let period = Duration::from_secs(1) / 120;
    let mut pacer = Pacer::new(start, period).with_leaving_out(true);
    let mut now = start;
    let mut waits = None;
    // Pictures half a period apart use up the credit.
    for _ in 0..8 {
        match pacer.decide(now, now, Some(period)) {
            Pace::WaitUntil(until) if until > now + period => {
                waits = Some((now, until));
                break;
            }
            Pace::WaitUntil(allowed) => pacer.claimed(allowed),
            Pace::Claim => pacer.claimed(now),
        }
        now += period / 2;
    }
    let (again, until) = waits.expect("no picture gave way");
    for eighths in 1..9 {
        let woken = again + period * eighths / 8;
        assert!(matches!(
            pacer.decide(woken, again, Some(period)),
            Pace::WaitUntil(at) if at == until
        ));
    }
    assert!(matches!(
        pacer.decide(until, again, Some(period)),
        Pace::Claim
    ));
}

#[test]
fn a_picture_without_credit_is_still_claimed_when_none_follows() {
    let start = Instant::now();
    let period = Duration::from_secs(1) / 120;
    let presented: Vec<Instant> = [0., 1., 2., 2.4, 3., 3.4]
        .map(|frames| start + period.mul_f64(frames))
        .to_vec();
    let pacer = Pacer::new(start, period).with_leaving_out(true);
    let claims = claims(pacer, &presented, period);
    let (index, at) = *claims.last().unwrap();
    assert_eq!(index, presented.len() - 1);
    assert!(at <= presented[index] + period.mul_f64(1.3));
}
