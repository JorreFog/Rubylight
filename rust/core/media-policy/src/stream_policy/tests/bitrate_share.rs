//! Tests for the bitrate a game below the stream's rate gets.

use super::*;
use crate::capture_policy::Freshness;

const KBPS: u32 = 20_000;
const ROOM: u32 = 2_000_000;

/// One picture given to the encoder: when, in ms, and its share of a period's bits.
type Picture = (f64, f64);

fn period(fps: f64) -> f64 {
    1000. / fps
}
/// Pictures `gap(n)` ms apart until `until` ms.
fn source(until: f64, mut gap: impl FnMut(usize) -> f64) -> Vec<f64> {
    let mut at = 0.;
    let mut times = vec![];
    while at < until {
        times.push(at);
        at += gap(times.len());
    }
    times
}
fn steady(fps: f64, until: f64) -> Vec<f64> {
    source(until, |_| period(fps))
}
/// `sections` of (fps, ms) one after another.
fn sections(sections: &[(f64, f64)]) -> Vec<f64> {
    let mut times = vec![];
    let mut start = 0.;
    for (fps, length) in sections {
        times.extend(steady(*fps, *length).iter().map(|at| start + at));
        start += length;
    }
    times
}
/// The session loop over new pictures ready at `ready`: none goes out sooner
/// than a period after the one before, a newer one replaces one that waits,
/// and a picture that stands still is sent again as `StillRefresh` says.
fn run(stream_fps: u32, ready: &[f64], kbps: u32, most: u32) -> Vec<Picture> {
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_nanos((ms * 1e6).round() as u64);
    let period = period(f64::from(stream_fps));
    let mut share = BitrateShare::new(Duration::from_secs_f64(period / 1000.));
    let mut still = StillRefresh::new(
        start,
        &Negotiated {
            fps: stream_fps,
            ..Default::default()
        },
        "",
        false,
    );
    let mut source = Freshness::default();
    let mut sent: Vec<Picture> = vec![];
    for (index, &ready_at) in ready.iter().enumerate() {
        source.observe_focus((ready_at * 1e6).round() as u64, 0, None);
        let begin = ready_at.max(sent.last().map_or(0., |last| last.0 + period));
        while index > 0 && still.due() < at(begin) {
            let due = still.due();
            share.end(due);
            share.sent(due);
            still.resent(due);
            sent.push((due.duration_since(start).as_secs_f64() * 1000., 1.));
        }
        if ready.get(index + 1).is_some_and(|next| *next <= begin) {
            continue;
        }
        let recent = source.recent_interval().or(source.mean_interval());
        let given = share.new_picture(at(begin), recent.map(Duration::from_nanos), kbps, most);
        share.sent(at(begin));
        still.changed(at(begin));
        sent.push((begin, f64::from(given) / f64::from(kbps)));
    }
    sent
}
fn stream(stream_fps: u32, ready: &[f64]) -> Vec<Picture> {
    let sent = run(stream_fps, ready, KBPS, ROOM);
    bounded(stream_fps, &sent);
    sent
}
/// No quarter second gets more than its periods' shares, the one more a stream
/// at its full rate takes too, and two raised pictures' extra.
fn bounded(stream_fps: u32, sent: &[Picture]) {
    let most = 250. / period(f64::from(stream_fps)) + 3. + 1e-3;
    for (index, first) in sent.iter().enumerate() {
        let shares: f64 = sent[index..]
            .iter()
            .take_while(|picture| picture.0 <= first.0 + 250.)
            .map(|picture| picture.1)
            .sum();
        assert!(shares <= most, "{shares} of {most} at {} ms", first.0);
    }
}
/// The part of the stream's bitrate used from `from` ms on.
fn used(stream_fps: u32, sent: &[Picture], from: f64) -> f64 {
    let late: Vec<_> = sent.iter().filter(|picture| picture.0 >= from).collect();
    let span = late[late.len() - 1].0 - late[0].0;
    let shares: f64 = late[1..].iter().map(|picture| picture.1).sum();
    shares * period(f64::from(stream_fps)) / span
}
/// How often the encoder's bitrate changes from `from` ms on.
fn changes(sent: &[Picture], from: f64) -> usize {
    sent.windows(2)
        .filter(|pair| pair[1].0 >= from && pair[0].1 != pair[1].1)
        .count()
}

#[test]
fn a_steady_game_below_the_stream_gets_the_whole_bitrate() {
    for (stream_fps, fps, factor) in [
        (60, 24., 2.),
        (60, 30., 2.),
        (60, 45., 1.25),
        (60, 60., 1.),
        (60, 90., 1.),
        (120, 24., 2.),
        (120, 30., 2.),
        (120, 45., 2.),
        (120, 60., 2.),
        (120, 90., 1.25),
        (120, 119.88, 1.),
    ] {
        let sent = stream(stream_fps, &steady(fps, 20_000.));
        let case = format!("{fps} on {stream_fps}");
        // One rise, about a second in.
        assert!(sent.iter().take_while(|p| p.0 < 900.).all(|p| p.1 == 1.));
        assert_eq!(changes(&sent, 0.), usize::from(factor > 1.), "{case}");
        assert!(
            sent.iter().filter(|p| p.0 > 1100.).all(|p| p.1 == factor),
            "{case}"
        );
    }
    let used_at = |stream_fps, fps| {
        used(
            stream_fps,
            &stream(stream_fps, &steady(fps, 20_000.)),
            2000.,
        )
    };
    assert!(used_at(60, 30.) > 0.99);
    assert!(used_at(120, 60.) > 0.99);
    assert!(used_at(60, 45.) > 0.92);
    assert!(used_at(120, 90.) > 0.92);
}

#[test]
fn a_film_on_whole_refreshes_and_jitter_keep_the_bitrate_steady() {
    // 24 fps on a 60 Hz display: two and three refreshes in turn.
    let film = source(20_000., |n| period(60.) * (2 + n % 2) as f64);
    // A 30 fps game whose pictures come up to 4 ms early or late.
    let late = [0., 3.1, -2.4, 4., -4., 1.2, -3.3, 2.2, 0.4, -1.];
    let jitter: Vec<f64> = steady(30., 20_000.)
        .iter()
        .enumerate()
        .map(|(n, at)| at + 5. + late[n % late.len()])
        .collect();
    for ready in [film, jitter] {
        let sent = stream(60, &ready);
        assert_eq!(changes(&sent, 0.), 1);
        assert_eq!(sent[sent.len() - 1].1, 2.);
    }
}

#[test]
fn a_late_picture_and_the_one_that_catches_up_keep_the_bitrate() {
    // One refresh late every second, and back on the beat with the next.
    let ready = source(20_000., |n| match n % 30 {
        10 => period(20.),
        11 => period(60.),
        _ => period(30.),
    });
    let sent = stream(60, &ready);
    assert_eq!(changes(&sent, 0.), 1);
    assert!(used(60, &sent, 2000.) > 0.99);
}

#[test]
fn hitches_of_a_game_at_the_stream_rate_raise_nothing() {
    // 100 ms twice a second, and one of half a second every four.
    for (every, hitch) in [(30, 100.), (240, 500.)] {
        let ready = source(
            20_000.,
            |n| if n % every == 0 { hitch } else { period(60.) },
        );
        assert!(stream(60, &ready).iter().all(|picture| picture.1 == 1.));
    }
}

#[test]
fn a_jump_to_the_stream_rate_gets_two_raised_pictures_at_most() {
    for (stream_fps, slow) in [(60, 30.), (60, 45.), (60, 24.), (120, 60.), (120, 30.)] {
        let fast = f64::from(stream_fps);
        let sent = stream(
            stream_fps,
            &sections(&[(slow, 5000.), (fast, 5000.), (slow, 9000.)]),
        );
        let jump = sent.iter().filter(|p| p.0 > 5001. && p.0 < 10_000.);
        // Eighths give a small raise a few pictures more, but no more bits.
        let extra: f64 = jump.clone().map(|picture| picture.1 - 1.).sum();
        assert!(extra <= 2., "{slow} on {stream_fps}: {extra}");
        assert!(jump.clone().skip(12).all(|picture| picture.1 == 1.));
        // Back at the lower rate the whole bitrate returns, or as much of it as
        // pictures of twice the size take.
        let most = (2. * slow / fast).min(1.);
        let used = used(stream_fps, &sent, 15_000.);
        assert!(used > most * 0.9, "{slow} on {stream_fps}: {used}");
    }
}

#[test]
fn a_still_picture_goes_back_to_the_stream_bitrate() {
    // A 30 fps game, a pause menu that stands still for two seconds, the game.
    let mut ready = steady(30., 5000.);
    ready.extend(steady(30., 5000.).iter().map(|at| at + 7000.));
    let sent = stream(60, &ready);
    let menu = sent.iter().filter(|p| p.0 > 5000. && p.0 < 7990.);
    assert!(menu.clone().count() > 20);
    assert!(menu.clone().all(|picture| picture.1 == 1.));
    assert_eq!(sent[sent.len() - 1].1, 2.);
    // Ten pictures a second, sent again in between: nothing to give.
    assert!(
        run(60, &steady(10., 10_000.), KBPS, ROOM)
            .iter()
            .all(|picture| picture.1 == 1.)
    );
}

#[test]
fn a_game_that_keeps_changing_its_rate_changes_the_bitrate_ever_less() {
    for length in [500., 1500.] {
        let turns: Vec<_> = (0..40)
            .map(|n| (if n % 2 == 0 { 30. } else { 60. }, length))
            .collect();
        let sent = stream(60, &sections(&turns));
        let seconds = 40. * length / 1000.;
        let changed = changes(&sent, 0.) as f64;
        assert!(changed <= seconds, "{length} ms: {changed} in {seconds} s");
        assert!(sent.iter().all(|p| p.1 <= 2.));
    }
}

#[test]
fn recorded_sessions_of_a_game_at_the_stream_rate_stay_at_its_bitrate() {
    for recorded in super::session_loop::RECORDED {
        let mut at = 0.;
        let mut ready = vec![];
        for interval in recorded.iter().cycle().take(1200) {
            at += f64::from(*interval) / 10.;
            ready.push(at);
        }
        assert!(stream(60, &ready).iter().all(|picture| picture.1 == 1.));
        // The same game on a 120 fps stream has bits to spare.
        let sent = stream(120, &ready);
        assert!(used(120, &sent, 2000.) > 0.88);
    }
}

#[test]
fn a_raise_stays_within_the_encoder_the_link_and_what_shows() {
    let raised = |kbps, most| {
        let sent = run(60, &steady(30., 3000.), kbps, most);
        bounded(60, &sent);
        sent[sent.len() - 1].1
    };
    assert_eq!(raised(20_000, 40_000), 2.);
    assert_eq!(raised(20_000, 31_000), 1.5);
    // At or under the stream's bitrate, or where changes cost a keyframe.
    for most in [20_000, 10_000, 0] {
        assert_eq!(raised(20_000, most), 1.);
    }
    assert_eq!(raised(100_000, ROOM), 1.5);
    assert_eq!(raised(150_000, ROOM), 1.);
    assert_eq!(raised(500_000, ROOM), 1.);
}

#[test]
fn a_link_with_less_room_and_a_repair_end_a_raise_at_once() {
    let start = Instant::now();
    let at = |n: u32| start + Duration::from_secs(1) * n / 30;
    let recent = Some(Duration::from_secs(1) / 30);
    let mut share = BitrateShare::new(Duration::from_secs(1) / 60);
    let mut picture = |n, most| {
        let given = share.new_picture(at(n), recent, KBPS, most);
        share.sent(at(n));
        given
    };
    for n in 0..40 {
        picture(n, ROOM);
    }
    assert_eq!(picture(40, ROOM), 2 * KBPS);
    assert_eq!(picture(41, 25_000), KBPS * 10 / 8);
    share.end(at(42));
    share.sent(at(42));
    assert_eq!(share.new_picture(at(43), recent, KBPS, ROOM), KBPS);
}

/// The wire rate a stream of `kbps` needs with 20% FEC, and the bitrate a
/// picture may take at `pace` (0 for Wi-Fi's own).
fn paced(kbps: u32, fps: u32, pace: u64) -> (u64, u64, u32) {
    use crate::network_pacing::{raised_kbps, rate_bps, video_wire_rate_bps};
    let packetizer = crate::packet::VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs(1) / fps;
    let needed = video_wire_rate_bps(&packetizer, kbps, period, false);
    let pace = if pace == 0 {
        rate_bps(0, kbps, 0, true, needed)
    } else {
        pace
    };
    (needed, pace, raised_kbps(kbps, needed, pace, period))
}

#[test]
fn a_raise_costs_a_paced_link_a_millisecond_and_a_half_at_most() {
    const WIRED: u64 = 800_000_000;
    for (fps, pace, factor) in [
        (60, WIRED, 2.),
        (120, WIRED, 2.),
        (60, 0, 1.125),
        (120, 0, 1.375),
    ] {
        let kbps = 40_000;
        let (needed, pace, most) = paced(kbps, fps, pace);
        // The same game: half the stream's rate.
        let sent = run(fps, &steady(f64::from(fps) / 2., 5000.), kbps, most);
        bounded(fps, &sent);
        let highest = sent.iter().map(|picture| picture.1).fold(1., f64::max);
        assert_eq!(highest, factor, "{fps} fps at {pace}");
        assert_eq!(sent[sent.len() - 1].1, factor);
        let share = needed as f64 / f64::from(fps) / pace as f64 * 1000.;
        assert!((highest - 1.) * share <= 1.5, "{fps} fps at {pace}");
    }
}

#[test]
fn a_pace_that_drops_lowers_a_raise_with_the_next_picture() {
    for fps in [60, 120] {
        let kbps = 40_000;
        let interval = Duration::from_secs(2) / fps;
        let mut share = BitrateShare::new(Duration::from_secs(1) / fps);
        let mut now = Instant::now();
        let mut picture = |pace| {
            now += interval;
            let given = share.new_picture(now, Some(interval), kbps, paced(kbps, fps, pace).2);
            share.sent(now);
            f64::from(given) / f64::from(kbps)
        };
        for _ in 0..fps {
            picture(800_000_000);
        }
        assert_eq!(picture(800_000_000), 2.);
        // The sender goes down to Wi-Fi's pace, then to just above the stream's demand.
        assert_eq!(picture(0), if fps == 60 { 1.125 } else { 1.375 });
        let slowest = paced(kbps, fps, 0).0 * 21 / 20;
        assert_eq!(picture(slowest), if fps == 60 { 1. } else { 1.125 });
        // A pace that comes back raises nothing before a second has passed.
        assert!(picture(800_000_000) < 1.2);
    }
}
