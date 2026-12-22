//! Tests for arrival pacing, VRR cadence, repeats, recovery, and frame prediction.

use super::*;

#[test]
fn a_stream_above_250_fps_is_noticed_within_its_quarter_period() {
    // A quarter period is under `PREDICTED_NOTICE` there: the shorter bound wins.
    let start = Instant::now();
    for (fps, notice) in [(60, 1000), (250, 1000), (300, 833), (4000, 62)] {
        let mut pacer = Pacer::new(start, Duration::from_secs(1) / fps);
        assert_eq!(pacer.notice().as_micros(), notice, "{fps} fps");
        pacer.notices[0] = Duration::from_millis(50);
        assert_eq!(pacer.notice(), Duration::from_secs(1) / fps / 4);
    }
}
#[test]
fn a_double_rate_source_is_claimed_on_arrival_at_the_stream_rate() {
    // Any detection delay: a fresh frame presented just before the claim
    // is allowed must not lose to the older frame it replaces.
    for detect in [0.1, 0.3, 0.5, 0.8, 1.0] {
        let claims = simulate(PERIOD, &source(1000. / 240., 2., |_| 0.), |_| detect);
        let steady = &claims[10..];
        for (claim, presented) in steady {
            assert!(
                claim - presented <= detect + 1e-6,
                "detected after {detect} ms, aged {}",
                claim - presented
            );
        }
        for pair in steady.windows(2) {
            assert!((pair[1].0 - pair[0].0 - PERIOD).abs() < 0.01);
        }
        assert!((claims.len() as f64 - 240.).abs() <= 2.);
    }
}
#[test]
fn a_vrr_stream_claims_on_arrival_but_never_faster_than_the_stream_rate() {
    // VRR: no predictive waits, as the host configures it.
    let vrr = |pacer: Pacer| {
        pacer
            .with_prediction(false)
            .with_source_phase(false)
            .with_spacing(0.5)
    };
    // A game uncapped on the 1000 Hz virtual display: the encoder still
    // gets the stream rate, each frame claimed within a source interval.
    let claims = simulate_with(PERIOD, &source(1., 2., |_| 0.), |_| 0.2, vrr);
    assert!(
        (claims.len() as f64 - 240.).abs() <= 3.,
        "{} claims",
        claims.len()
    );
    assert!(
        claims
            .iter()
            .all(|(claim, presented)| claim - presented <= 1.2 + 1e-6)
    );
    // A game below the stream rate is claimed the moment each frame arrives.
    let frames = source(1000. / 48., 2., |_| 0.);
    let claims = simulate_with(PERIOD, &frames, |_| 0.2, vrr);
    assert_eq!(claims.len(), frames.len());
    assert!(
        claims
            .iter()
            .all(|(claim, presented)| (claim - presented - 0.2).abs() < 1e-6)
    );
}
/// The host's VRR loop with the configured static refresh rate. Every
/// encode counts toward the stream rate. Returns the encodes, the game frames
/// claimed and the longest wait of a claimed game frame, in milliseconds.
fn vrr_with_repeats(fps: u32, frames: &[f64], minimum: &str) -> (usize, usize, f64) {
    let stream = Negotiated {
        fps,
        vrr_low_latency: true,
        ..Default::default()
    };
    let rates = crate::reconfigure::Rates::new(&stream, minimum);
    let period = 1000. / f64::from(fps);
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.);
    let mut pacer = Pacer::new(start, rates.period)
        .with_prediction(false)
        .with_source_phase(false)
        .with_spacing(0.5);
    let (mut encodes, mut claimed, mut longest) = (0, 0, 0f64);
    let (mut next, mut newest, mut encoded_at, mut picture) = (0, None, start, start);
    for step in 0..=((frames.last().unwrap() + period) * 20.) as usize {
        let now = step as f64 / 20.;
        while next < frames.len() && frames[next] <= now {
            newest = Some(frames[next]);
            next += 1;
        }
        let still = crate::reconfigure::StillDesktop::new(picture);
        let repeat = rates.resend(Some(still), at(now)).period;
        let encode = match newest {
            Some(presented) => pacer.decide(at(now), at(presented), None) == Pace::Claim,
            None => at(now) >= pacer.resend_at(encoded_at + repeat, at(now)),
        };
        if encode {
            encoded_at = resend_anchor(encoded_at, at(now), repeat, newest.is_some(), false);
            if let Some(presented) = newest.take() {
                picture = at(presented);
                claimed += 1;
                longest = longest.max(now - presented);
            }
            pacer.claimed(at(now));
            encodes += 1;
        }
    }
    (encodes, claimed, longest)
}
#[test]
fn vrr_idle_refresh_leaves_room_for_real_frames() {
    for fps in [24., 30., 60., 120.] {
        let frames: Vec<_> = (0..120).map(|i| f64::from(i) * 1000. / fps).collect();
        let (encodes, claimed, longest) = vrr_with_repeats(120, &frames, "");
        assert_eq!((encodes, claimed), (frames.len(), frames.len()));
        assert!(longest < 0.1, "{fps} fps: {longest} ms");
    }
    // Five repeats through 250 ms, then 48 over the next second. A moving
    // window resumes 10 ms after the last repeat, before the next one is due.
    let frames = [0., 1260., 1293., 1326.];
    let (encodes, claimed, longest) = vrr_with_repeats(120, &frames, "");
    assert_eq!((encodes - claimed, claimed), (53, frames.len()));
    assert!(longest < 0.1, "{longest} ms");
    let (encodes, claimed, _) = vrr_with_repeats(120, &frames, "20");
    assert_eq!(encodes - claimed, 25);

    // Resume at different offsets across a 48 Hz repeat. A just-sent repeat
    // can consume the usual half-frame spacing, never a full repeat interval.
    for fps in [60, 120] {
        let frame = 1000. / f64::from(fps);
        for offset in 0..=21 {
            let resume = 271. + f64::from(offset);
            let frames = [0., resume, resume + frame, resume + 2. * frame];
            let (_, claimed, wait) = vrr_with_repeats(fps, &frames, "");
            assert_eq!(claimed, frames.len());
            assert!(
                wait <= frame / 2. + 0.1,
                "{fps} fps at {resume} ms: {wait} ms"
            );
        }
    }
}
#[test]
fn repeats_count_toward_the_stream_rate() {
    // A 100 fps VRR stream and a game at about 90 fps whose frames come
    // unevenly, 9 to 13 ms apart.
    let gaps = [9., 13., 10.5, 12.];
    let frames: Vec<f64> = (0..180)
        .scan(0., |t, i| {
            *t += gaps[i % 4];
            Some(*t)
        })
        .collect();
    let seconds = frames.last().unwrap() / 1000.;
    // Automatic refresh: no repeat while the game runs, every
    // frame claimed the moment it arrives.
    let (encodes, claimed, longest) = vrr_with_repeats(100, &frames, "");
    assert_eq!((encodes, claimed), (frames.len(), frames.len()));
    assert!(longest < 0.1, "{longest} ms");
    // A minimum at the stream rate, PyroWave's old default, resends after
    // every gap over 10 ms. Uncounted, those repeats took this stream to
    // 158 fps. Counted, it stays at the stream rate; the game frames that
    // follow a repeat wait for room instead, up to a period, and a few are
    // replaced by the next before they go out.
    let (encodes, claimed, longest) = vrr_with_repeats(100, &frames, "100");
    let fps = encodes as f64 / seconds;
    assert!(fps <= 102., "{fps} fps");
    assert!(claimed * 100 >= frames.len() * 95, "{claimed} claimed");
    assert!(longest <= 10., "{longest} ms");
}
/// The host's arrival-paced loop with recovery requests (a keyframe or a
/// reference invalidation) from a client losing packets, at `requests` ms.
/// A request served with a new picture skips the pacer, as the host does.
/// `held`: an unchanged picture waits for the next new one per
/// [`reencode_at`] and spends credit per [`counts_toward_rate`]; otherwise it
/// is encoded at once and counted, as in rc.28. Returns the encodes, each
/// game frame's wait from arrival to claim in milliseconds, and the last
/// encode's time.
fn arrival_with_recovery(
    period: f64,
    frames: &[f64],
    requests: &[f64],
    configure: impl Fn(Pacer) -> Pacer,
    held: bool,
) -> (usize, Vec<f64>, f64) {
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.);
    let mut pacer = configure(Pacer::new(start, Duration::from_secs_f64(period / 1000.)));
    let span = Duration::from_secs_f64(period / 1000.);
    let (mut encodes, mut waits) = (0, vec![]);
    let (mut next, mut request, mut newest, mut shown) = (0, 0, None, 0.);
    let (mut recovery, mut encoded_at) = (false, 0.);
    let end = frames.last().unwrap().max(*requests.last().unwrap_or(&0.)) + period;
    for step in 0..=(end * 20.) as usize {
        let now = step as f64 / 20.;
        while next < frames.len() && frames[next] <= now {
            newest = Some(frames[next]);
            next += 1;
        }
        while request < requests.len() && requests[request] <= now {
            recovery = true;
            request += 1;
        }
        // The capture worker's median of recent intervals.
        let mut intervals: Vec<f64> = frames[next.saturating_sub(16)..next]
            .windows(2)
            .map(|w| w[1] - w[0])
            .collect();
        intervals.sort_by(f64::total_cmp);
        let interval = (intervals.len() >= 4)
            .then(|| Duration::from_secs_f64(intervals[intervals.len() / 2] / 1000.));
        if let Some(presented) = newest {
            if recovery || pacer.decide(at(now), at(presented), interval) == Pace::Claim {
                pacer.claimed(at(now));
                (encodes, encoded_at) = (encodes + 1, now);
                waits.push(now - presented);
                (newest, shown, recovery) = (None, presented, false);
            }
        } else if recovery
            && (!held || at(now) >= reencode_at(true, at(shown), span, interval, at(end + 1e3)))
        {
            if !held || counts_toward_rate(false, true) {
                pacer.claimed(at(now));
            }
            (encodes, encoded_at) = (encodes + 1, now);
            recovery = false;
        }
    }
    (encodes, waits, encoded_at)
}
#[test]
fn recovery_requests_do_not_hold_back_a_moving_picture() {
    // A client on a lossy link asks for recovery four times a second, at
    // every phase of the frame period. Sources: a game held at the stream
    // rate by an RTSS limit, frame times a little uneven; and the release
    // check's motion probe, 60 fps on a 144 Hz display (14 and 21 ms gaps)
    // streamed at 60 fps.
    let at_rate = source(PERIOD, 10., |i| [0.3, -0.2, 0.1, -0.3][i % 4]);
    let on_144: Vec<f64> = (0..600)
        .map(|i| (i * 144 / 60) as f64 * 1000. / 144.)
        .collect();
    let requests: Vec<f64> = (0..40).map(|i| 100. + i as f64 * 251.3).collect();
    let vrr = |pacer: Pacer| pacer.with_prediction(false).with_spacing(0.5);
    let standard = |pacer: Pacer| pacer.with_prediction(true);
    let percentile = |waits: &[f64], p: f64| {
        let mut sorted = waits.to_vec();
        sorted.sort_by(f64::total_cmp);
        sorted[((sorted.len() - 1) as f64 * p) as usize]
    };
    let mean = |waits: &[f64]| waits.iter().sum::<f64>() / waits.len() as f64;
    let cases = [
        (
            "120 fps game, vrr",
            PERIOD,
            &at_rate,
            &vrr as &dyn Fn(Pacer) -> Pacer,
        ),
        ("120 fps game", PERIOD, &at_rate, &standard),
        ("60 fps probe on 144 Hz", 1000. / 60., &on_144, &standard),
    ];
    for (name, period, frames, configure) in cases {
        let (before, before_waits, _) =
            arrival_with_recovery(period, frames, &requests, configure, false);
        let (after, after_waits, _) =
            arrival_with_recovery(period, frames, &requests, configure, true);
        eprintln!(
            "{name}: encodes {before} -> {after}, game frames sent {} -> {} of {}; game frame wait mean {:.2} -> {:.2} ms, p95 {:.2} -> {:.2} ms, p99 {:.2} -> {:.2} ms, max {:.2} -> {:.2} ms",
            before_waits.len(),
            after_waits.len(),
            frames.len(),
            mean(&before_waits),
            mean(&after_waits),
            percentile(&before_waits, 0.95),
            percentile(&after_waits, 0.95),
            percentile(&before_waits, 0.99),
            percentile(&after_waits, 0.99),
            percentile(&before_waits, 1.),
            percentile(&after_waits, 1.),
        );
        // A request between frames re-encoded the unchanged picture, and its
        // credit held the following game frames back: at four requests a
        // second the deficit is never repaid, so frames wait milliseconds
        // and some are replaced by the next before they go out.
        assert!(before >= before_waits.len() + 8, "{name}: {before} encodes");
        assert!(before_waits.len() < frames.len() - 5, "{name}");
        assert!(mean(&before_waits) > 1., "{name}");
        // Held: every request rides the next game frame, nothing extra is
        // sent, and no game frame waits.
        assert_eq!(after, frames.len(), "{name}");
        assert_eq!(after_waits.len(), frames.len(), "{name}");
        assert!(percentile(&after_waits, 1.) < 0.1, "{name}");
    }
    // A still screen still gets its keyframe at once.
    let still = [0.];
    let requests = [500.];
    let (encodes, _, encoded_at) = arrival_with_recovery(PERIOD, &still, &requests, vrr, true);
    assert_eq!((encodes, encoded_at), (2, 500.));
}
#[test]
fn a_source_at_the_stream_rate_is_never_skipped_despite_jitter() {
    let frames = source(PERIOD, 2., |i| if i % 3 == 0 { 0.3 } else { -0.2 });
    let claims = simulate(PERIOD, &frames, |_| 0.4);
    assert_eq!(claims.len(), frames.len());
    assert!(
        claims
            .iter()
            .all(|(claim, presented)| claim - presented <= 0.4 + 1e-6)
    );
}
#[test]
fn slower_sources_are_claimed_on_arrival() {
    for interval in [1000. / 60., 1000. / 90., 11.] {
        let frames = source(interval, 2., |_| 0.);
        let claims = simulate(PERIOD, &frames, |_| 0.5);
        assert_eq!(claims.len(), frames.len());
        assert!(
            claims
                .iter()
                .all(|(claim, presented)| claim - presented <= 0.5 + 1e-6)
        );
    }
}
#[test]
fn hybrid_pacing_puts_a_surplus_source_on_fixed_stream_slots() {
    // A 240 Hz driver/desktop source on a 120 fps stream with capture and
    // presentation jitter: fresh frames keep a fixed stream slot instead of
    // inheriting the source's arrival jitter, while each claim still uses the
    // newest capture available at its slot.
    let frames = source(1000. / 240., 2., |i| if i % 7 == 0 { 0.6 } else { 0. });
    let claims = simulate_with(
        PERIOD,
        &frames,
        |i| if i % 5 == 0 { 0.8 } else { 0.2 },
        |pacer| pacer.with_hybrid(true),
    );
    let steady = &claims[10..];
    assert!(steady.len() >= 220, "only {} claims", steady.len());
    for pair in steady.windows(2) {
        let interval = pair[1].0 - pair[0].0;
        assert!(
            (interval - PERIOD).abs() < 0.02,
            "slot interval {interval} ms"
        );
    }
    for (claim, presented) in steady {
        // The newest detected capture at the slot: at most one source interval
        // plus the injected source jitter and detection delay old.
        assert!(
            *claim - *presented <= 1000. / 240. + 0.6 + 0.8 + 0.1,
            "claimed for {} ms",
            claim - presented
        );
    }
    // Slower and stream-rate sources keep arrival pacing with hybrid on.
    let slower = source(1000. / 60., 1., |_| 0.);
    let claims = simulate_with(PERIOD, &slower, |_| 0.2, |pacer| pacer.with_hybrid(true));
    assert_eq!(claims.len(), slower.len());
}
#[test]
fn hybrid_pacing_restarts_its_slot_after_a_missed_slot() {
    let start = Instant::now();
    let period = Duration::from_secs_f64(PERIOD / 1000.);
    let source_interval = Duration::from_millis(4);
    let mut pacer = Pacer::new(start, period).with_hybrid(true);
    assert_eq!(
        pacer.decide(start, start, Some(source_interval)),
        Pace::Claim
    );
    pacer.claimed(start);
    // A capture five milliseconds past the next slot claims late and must
    // give the following picture a full period rather than a 3.3 ms gap.
    let late = start + period + Duration::from_millis(5);
    assert_eq!(pacer.decide(late, late, Some(source_interval)), Pace::Claim);
    pacer.claimed(late);
    let near = late + period - Duration::from_millis(1);
    assert_eq!(
        pacer.decide(near, near, Some(source_interval)),
        Pace::WaitUntil(late + period)
    );
    assert_eq!(
        pacer.decide(late + period, late + period, Some(source_interval)),
        Pace::Claim
    );
}
#[test]
fn hybrid_slot_advances_only_on_claim_and_resets_on_rate_or_phase_lock_change() {
    let start = Instant::now();
    let period_120 = Duration::from_nanos(8_333_333);
    let period_60 = Duration::from_nanos(16_666_666);
    let source_240 = Some(Duration::from_nanos(4_166_667));
    let mut pacer = Pacer::new(start, period_120).with_hybrid(true);

    // First claim initializes the slot only once confirmed.
    assert_eq!(pacer.decide(start, start, source_240), Pace::Claim);
    // Simulated backpressure/shed: retry 500 us later must still claim immediately,
    // not skip an entire period.
    let retry = start + Duration::from_micros(500);
    assert_eq!(pacer.decide(retry, retry, source_240), Pace::Claim);
    pacer.claimed_at(retry, retry);

    // Next slot stays anchored to `start + period_120` within timer noise (`< period / 8`).
    assert_eq!(
        pacer.decide(retry + Duration::from_millis(1), retry, source_240),
        Pace::WaitUntil(start + period_120)
    );

    // Period switch clears the old slot instead of waiting for the stale 120 Hz deadline.
    let at_switch = start + Duration::from_millis(2);
    pacer.set_period(at_switch, period_60);
    assert_eq!(
        pacer.decide(at_switch, at_switch, source_240),
        Pace::WaitUntil(retry + period_60)
    );
    let at_60_slot = retry + period_60;
    assert_eq!(
        pacer.decide(at_60_slot, at_60_slot, source_240),
        Pace::Claim
    );
    pacer.claimed_at(at_60_slot, at_60_slot);
    assert_eq!(
        pacer.decide(
            at_60_slot + Duration::from_millis(1),
            at_60_slot,
            source_240
        ),
        Pace::WaitUntil(at_60_slot + period_60)
    );

    // Phase-lock toggle clears the hybrid slot so it re-derives from last_claim + period.
    let at_lock = at_60_slot + period_60;
    pacer.set_phase_locked(at_lock, true);
    pacer.set_phase_locked(at_lock, false);
    assert_eq!(pacer.decide(at_lock, at_lock, source_240), Pace::Claim);
    // Bypass claim (IDR/rebuild without decide_capture) clears hybrid_slot instead
    // of keeping a stale slot phase.
    let at_reset = at_lock + Duration::from_millis(1);
    pacer.reset_source_phase();
    pacer.claimed_at(at_reset, at_reset);
    assert_eq!(
        pacer.decide(at_reset + Duration::from_millis(1), at_reset, source_240),
        Pace::WaitUntil(at_reset + period_60)
    );
}
#[test]
fn hybrid_does_not_drain_grace_budget() {
    let start = Instant::now();
    let period = Duration::from_nanos(8_333_333);
    let source_240 = Some(Duration::from_nanos(4_166_667));
    let mut pacer = Pacer::new(start, period).with_hybrid(true);
    // Drain credit below CLAIM_CREDIT so credit-based arrival would call lend_grace.
    // Hybrid repays the unpaced burst via allowed_at without draining grace.
    pacer.claimed_at(start, start);
    pacer.claimed_at(start, start);
    let grace_before = pacer.grace();
    let at_slot = start + period;
    let Pace::WaitUntil(repaid_at) = pacer.decide(at_slot, at_slot, source_240) else {
        panic!("expected hybrid to repay negative credit from unpaced burst");
    };
    assert!(repaid_at > at_slot);
    assert!(
        (pacer.grace() - grace_before).abs() < 1e-12,
        "hybrid pacing drained grace from {grace_before} to {}",
        pacer.grace()
    );
    assert_eq!(pacer.decide(repaid_at, repaid_at, source_240), Pace::Claim);
    pacer.claimed_at(repaid_at, repaid_at);
    // After repayment, hybrid returns cleanly to fixed 1-period slots.
    assert_eq!(
        pacer.decide(repaid_at + Duration::from_millis(1), repaid_at, source_240),
        Pace::WaitUntil(repaid_at + period)
    );
    assert_eq!(
        pacer.decide(repaid_at + period, repaid_at + period, source_240),
        Pace::Claim
    );
}
#[test]
fn hybrid_cancel_clears_stale_slot_on_bypass_claim() {
    let start = Instant::now();
    let period = Duration::from_nanos(8_333_333);
    let source_240 = Some(Duration::from_nanos(4_166_667));
    let mut pacer = Pacer::new(start, period).with_hybrid(true);
    assert_eq!(pacer.decide(start, start, source_240), Pace::Claim);
    // An earlier decide handed out `start`, then backpressure deferred the claim
    // and an IDR bypassed `decide_capture` at `start + 500 us`.
    pacer.cancel_hybrid_claim();
    let bypass = start + Duration::from_micros(500);
    pacer.claimed_at(bypass, bypass);
    // The next slot must anchor to `bypass + period`, not stale `start + period`.
    assert_eq!(
        pacer.decide(bypass + Duration::from_millis(1), bypass, source_240),
        Pace::WaitUntil(bypass + period)
    );
}
#[test]
fn an_unaligned_faster_source_stays_fresh_and_within_the_stream_rate() {
    for interval in [6., 1000. / 144., 1000. / 165., 1.] {
        let claims = simulate(PERIOD, &source(interval, 4., |_| 0.), |_| 0.3);
        let rate = claims.len() as f64 / 4.;
        assert!(rate <= 121.5, "{interval} ms source claimed at {rate} fps");
        assert!(
            rate >= 100.,
            "{interval} ms source claimed at only {rate} fps"
        );
        for pair in claims.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= PERIOD * 0.75 - 1e-6);
        }
        let mean_age = claims.iter().map(|(c, p)| c - p).sum::<f64>() / claims.len() as f64;
        assert!(
            mean_age <= PERIOD / 4.,
            "{interval} ms source aged {mean_age} ms"
        );
    }
}
#[test]
fn a_late_detection_still_claims_the_fresh_double_rate_frame() {
    // A polled capture sometimes notices a frame well after it was presented.
    let detect = |i: usize| if i.is_multiple_of(7) { 1.8 } else { 0.3 };
    let claims = simulate(PERIOD, &source(1000. / 240., 2., |_| 0.), detect);
    for (claim, presented) in &claims[10..] {
        assert!(
            claim - presented <= 1.8 + 1e-6,
            "aged {}",
            claim - presented
        );
    }
    assert!((claims.len() as f64 - 240.).abs() <= 2.);
}
#[test]
fn a_frame_slightly_before_a_drained_credit_slot_is_claimed_at_once() {
    // Extra desktop updates can spend the credit; a later claim then sits
    // exactly on the credit slot. Timers here wake half a millisecond late,
    // so waiting for that slot would make every following frame late too.
    let start = Instant::now();
    let period = Duration::from_secs_f64(PERIOD / 1000.);
    let mut pacer = Pacer::new(start, period);
    for claim in 0..3 {
        pacer.claimed(start + period.mul_f64(0.75) * claim);
    }
    let last = start + period.mul_f64(1.5);
    let arrived = last + period - Duration::from_micros(500);
    assert_eq!(pacer.decide(arrived, arrived, Some(period)), Pace::Claim);
    // The burst guard still holds.
    let early = last + period / 2;
    assert_ne!(pacer.decide(early, early, Some(period)), Pace::Claim);
}
#[test]
fn a_startup_credit_deficit_does_not_delay_a_steady_source_for_long() {
    // A burst at startup leaves the credit short. A source at exactly the
    // stream rate must soon be claimed on arrival again, not one timer
    // wake later for the rest of the session.
    let start = Instant::now();
    let period = Duration::from_secs_f64(PERIOD / 1000.);
    let mut pacer = Pacer::new(start, period);
    for claim in 0..6 {
        pacer.claimed(start + Duration::from_micros(10) * claim);
    }
    let mut delayed_late = 0;
    for frame in 1..=240u32 {
        let arrived = start + period * frame;
        if pacer.decide(arrived, arrived, Some(period)) == Pace::Claim {
            pacer.claimed(arrived);
        } else {
            let at = pacer.allowed_at(arrived);
            pacer.claimed(at);
            delayed_late += u32::from(frame > 120);
        }
    }
    assert_eq!(delayed_late, 0);
}
#[test]
fn a_prediction_floor_leaves_a_1000_hz_source_unchanged_and_waits_for_a_slower_one() {
    // VRR: 16 ms stream period, claims half a period apart. After a claim at
    // 0, a frame arrives at 3 ms; the next claim is allowed at 8 ms.
    let start = Instant::now();
    let period = Duration::from_millis(16);
    let floor = Duration::from_millis(2);
    let vrr = || {
        let mut pacer = Pacer::new(start, period)
            .with_spacing(0.5)
            .with_prediction_floor(floor);
        pacer.claimed(start);
        pacer
    };
    let arrived = start + Duration::from_millis(3);
    let wait =
        |pacer: &mut Pacer, interval: Duration| pacer.decide(arrived, arrived, Some(interval));
    // A 240 Hz game (4.17 ms) and a source of exactly the floor are expected
    // before the slot is over: wait for them, with the detection window.
    assert_eq!(
        wait(&mut vrr(), Duration::from_millis(4)),
        Pace::WaitUntil(start + Duration::from_millis(11))
    );
    assert_eq!(
        wait(&mut vrr(), floor),
        Pace::WaitUntil(start + Duration::from_millis(9))
    );
    // A 1000 Hz source is below the floor: the claim waits only for its slot,
    // exactly as with prediction off, however the floor is set.
    let one_khz = Duration::from_micros(1500);
    assert_eq!(
        wait(&mut vrr(), one_khz),
        Pace::WaitUntil(start + Duration::from_millis(8))
    );
    let mut off = Pacer::new(start, period)
        .with_spacing(0.5)
        .with_prediction(false);
    off.claimed(start);
    assert_eq!(wait(&mut off, one_khz), wait(&mut vrr(), one_khz));
    // Without the floor the same source would have held the claim.
    let mut unfloored = Pacer::new(start, period).with_spacing(0.5);
    unfloored.claimed(start);
    assert_eq!(
        wait(&mut unfloored, one_khz),
        Pace::WaitUntil(start + Duration::from_micros(8500))
    );
}
#[test]
fn prediction_override_keeps_the_earliest_slot_and_does_not_bypass_rate_limits() {
    let start = Instant::now();
    let period = Duration::from_millis(8);
    let mut predicted = Pacer::new(start, period);
    let mut immediate = Pacer::new(start, period).with_prediction(false);
    predicted.claimed(start);
    immediate.claimed(start);
    let arrived = start + Duration::from_millis(3);
    let source = Some(Duration::from_millis(4));
    // The newer source frame is expected at 7 ms. Normal pacing allows
    // its detection window within the 2.5 ms prediction budget; the diagnostic
    // mode only waits for the 6 ms minimum spacing.
    assert_eq!(
        predicted.decide(arrived, arrived, source),
        Pace::WaitUntil(start + Duration::from_micros(8500))
    );
    assert_eq!(
        immediate.decide(arrived, arrived, source),
        Pace::WaitUntil(start + Duration::from_millis(6))
    );
    assert_eq!(predicted.allowed_at(arrived), immediate.allowed_at(arrived));
    // Disabling anticipation must not turn a fast capture into an uncapped
    // stream. Exercise both spacing and the longer-term credit budget.
    let mut claims = Vec::new();
    for tick in 1..=20_000 {
        let at = start + Duration::from_micros(tick * 100);
        if immediate.decide(at, at, source) == Pace::Claim {
            immediate.claimed(at);
            claims.push(at);
        }
    }
    assert!(claims.len() >= 250);
    assert!(claims.len() <= 254);
    assert!(
        claims
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= period.mul_f64(0.75))
    );
}
#[test]
fn a_missed_prediction_does_not_stack_detection_after_the_wait_budget() {
    for fps in [59.94, 90., 120., 144., 240.] {
        let start = Instant::now();
        let period = Duration::from_secs_f64(1. / fps);
        let interval = period / 2;
        let presented = start + interval;
        let detected = presented + Duration::from_micros(200);
        let mut pacer = Pacer::new(start, period);
        pacer.claimed(start);
        let allowed = pacer.allowed_at(detected);
        let Pace::WaitUntil(deadline) = pacer.decide(detected, presented, Some(interval)) else {
            panic!("the minimum spacing still applies");
        };
        assert!(deadline > allowed);
        // The next frame is due half a millisecond before the budget ends; it
        // gets the notice window, not another quarter period.
        assert!(
            deadline <= allowed + period / 4 + Duration::from_micros(500) + Pacer::PREDICTED_NOTICE
        );
        assert_eq!(
            pacer.decide(deadline, presented, Some(interval)),
            Pace::Claim
        );
    }
}
#[test]
fn a_frame_due_at_the_end_of_the_wait_budget_is_still_noticed() {
    // A game at twice the stream rate on a VRR stream: claims half a period
    // apart. The next game frame is due 0.2 ms before the prediction budget
    // ends and the capture notices it 0.3 ms after its present. Cut off at the
    // budget, the claim took the frame before it, half a period old.
    for fps in [59.94, 90., 120., 144.] {
        let start = Instant::now();
        let period = Duration::from_secs_f64(1. / fps);
        let interval = period / 2;
        let mut pacer = Pacer::new(start, period)
            .with_spacing(0.5)
            .with_prediction_floor(Duration::from_millis(2));
        pacer.claimed(start);
        let allowed = start + period.mul_f64(0.5);
        let budget = allowed + period / 4 + Duration::from_micros(500);
        let next = budget - Duration::from_micros(200);
        let presented = next - interval;
        let noticed = |at: Instant| at + Duration::from_micros(300);
        assert_eq!(pacer.allowed_at(noticed(presented)), allowed);
        let Pace::WaitUntil(deadline) = pacer.decide(noticed(presented), presented, Some(interval))
        else {
            panic!("the claim is not allowed yet");
        };
        assert!(
            deadline > noticed(next),
            "{fps} fps: gave up before the frame was noticed"
        );
        assert!(deadline <= budget + Pacer::PREDICTED_NOTICE);
        assert_eq!(
            pacer.decide(noticed(next), next, Some(interval)),
            Pace::Claim
        );
    }
}
#[test]
fn a_picture_later_than_the_median_is_waited_for_within_the_late_interval() {
    // The median predicts the next picture 0.2 ms before the budget ends; it
    // comes an eighth of a period later, as a game's uneven frames do.
    for fps in [59.94, 90., 120., 144.] {
        let start = Instant::now();
        let period = Duration::from_secs_f64(1. / fps);
        let interval = period / 2;
        let mut pacer = Pacer::new(start, period)
            .with_spacing(0.5)
            .with_prediction_floor(Duration::from_millis(2));
        pacer.claimed(start);
        let allowed = start + period.mul_f64(0.5);
        let budget = allowed + period / 4 + Duration::from_micros(500);
        let next = budget - Duration::from_micros(200);
        let presented = next - interval;
        let noticed = |at: Instant| at + Duration::from_micros(300);
        let arrived = noticed(next + period / 8);
        let mut deadline = |late: Option<Duration>| {
            pacer.observe_picture(Some(presented), late);
            match pacer.decide(noticed(presented), presented, Some(interval)) {
                Pace::WaitUntil(deadline) => deadline,
                Pace::Claim => panic!("the claim is not allowed yet"),
            }
        };
        assert!(deadline(None) < arrived, "{fps} fps");
        let waited = deadline(Some(interval + period / 8));
        assert!(
            arrived < waited,
            "{fps} fps: gave up before the late picture"
        );
        assert!(waited <= next + period / 8 + Pacer::PREDICTED_NOTICE);
        // A late interval far past the median extends the wait by at most a
        // quarter period.
        assert!(deadline(Some(interval * 3)) <= next + period / 4 + Pacer::PREDICTED_NOTICE);
    }
}
#[test]
fn a_game_at_twice_a_vrr_stream_rate_is_never_claimed_a_game_frame_old() {
    // 3.0.0-rc.2: a 120 Hz game on a 60 fps VRR stream, its frames a little
    // uneven and noticed 0.15 to 0.45 ms after their present. Claims that gave
    // up just before the next frame took one 7-9 ms old, and each set the next
    // budget a period later, so the miss repeated (3.5 % of claims here, 6-9 %
    // on the RX 7900 XT): the age p95 doubled.
    let vrr = |pacer: Pacer| {
        pacer
            .with_prediction_floor(Duration::from_millis(2))
            .with_source_phase(true)
            .with_spacing(0.5)
    };
    let period = 1000. / 60.;
    for seed in 0..6 {
        let frames = source(1000. / 120., 25., |i| 1. + noise(i, seed) * 0.5);
        let claims = simulate_with(period, &frames, |i| 0.15 + 0.3 * noise(i, seed + 99), vrr);
        let steady = &claims[300..];
        let oldest = steady.iter().map(|(c, p)| c - p).fold(0., f64::max);
        assert!(
            oldest < 4.,
            "seed {seed}: a claim took a frame {oldest} ms old"
        );
        let seconds = (steady.last().unwrap().0 - steady[0].0) / 1000.;
        assert!((steady.len() - 1) as f64 / seconds <= 60.2);
        assert!(
            steady
                .windows(2)
                .all(|pair| pair[1].0 - pair[0].0 >= period / 2. - 1e-6)
        );
    }
}
#[test]
fn a_second_composition_of_each_game_frame_does_not_age_vrr_claims() {
    // 3.0.0-rc.2 on the RX 7900 XT: WGC on the 240 Hz VRR display delivers
    // each frame of a 120 Hz game with a second composition 0.1 or 1 ms later,
    // in some sessions a third 3-4 ms later, all noticed about 0.1 ms after
    // their present. The capture intervals' median read 7 or 3 ms, so a claim
    // waited for a frame that was not coming, then took a second composition
    // 7-8 ms old just before the next frame: 6-9 % of claims, and the age p95
    // went from 3.7 to 7.7 ms. With the capture median, this simulation takes
    // 10 % of claims late (52-57 % with the third composition).
    let vrr = |pacer: Pacer| {
        pacer
            .with_prediction_floor(Duration::from_millis(2))
            .with_source_phase(true)
            .with_spacing(0.5)
    };
    let period = 1000. / 60.;
    for third in [false, true] {
        for seed in 0..6 {
            let mut captures = vec![];
            for frame in 0..3000 {
                let start = frame as f64 * 1000. / 120. + noise(frame, seed) * 1.2;
                captures.push(start);
                captures.push(
                    start
                        + if noise(frame, seed + 7) < 0.35 {
                            0.1
                        } else {
                            1.
                        },
                );
                if third && noise(frame, seed + 13) < 0.25 {
                    captures.push(start + 3. + noise(frame, seed + 17));
                }
            }
            let claims = simulate_captures(
                period,
                &captures,
                |i| 0.08 + 0.12 * noise(i, seed + 99),
                vrr,
            );
            let steady = &claims[300..];
            let mut ages: Vec<f64> = steady.iter().map(|(c, p)| c - p).collect();
            ages.sort_by(f64::total_cmp);
            let late = ages.iter().filter(|age| **age > 4.).count();
            let p99 = ages[ages.len() * 99 / 100];
            assert!(
                late * 200 < ages.len() && p99 < 4.,
                "third={third} seed {seed}: {late} of {} claims late, p99 {p99} ms",
                ages.len()
            );
            let seconds = (steady.last().unwrap().0 - steady[0].0) / 1000.;
            assert!((steady.len() - 1) as f64 / seconds <= 60.2);
            assert!(
                steady
                    .windows(2)
                    .all(|pair| pair[1].0 - pair[0].0 >= period / 2. - 1e-6)
            );
        }
    }
}

#[test]
fn dropped_240hz_refreshes_bound_prediction_before_late_send_gap() {
    // Reproduces Run C (#176): a 120 fps stream reading a 240 Hz display that drops ~6% of
    // refreshes (inflating late_picture to 8.33 ms = 2x the 4.17 ms refresh). Treating that
    // skipped refresh as jitter stretched `noticed` to `presented + 6.25 + 1 = 11.42 ms`
    // (past 1.25 * period = 10.42 ms into `late` send gaps). Ignoring >=1.5x skipped-refresh
    // outliers keeps the deadline at `next + PREDICTED_NOTICE` (`9.33 ms`).
    let start = Instant::now();
    let period = Duration::from_secs_f64(PERIOD / 1000.);
    let interval = Duration::from_secs_f64(1. / 240.);
    let mut pacer = Pacer::new(start, period);
    pacer.claimed(start);
    let presented = start + interval;
    let detected = presented + Duration::from_micros(50);
    // Two skipped 240 Hz refreshes push late_picture to 2 * interval.
    pacer.observe_picture(Some(presented), Some(interval * 2));
    let Pace::WaitUntil(deadline) = pacer.decide(detected, presented, Some(interval)) else {
        panic!("expected prediction wait before next slot");
    };
    assert!(
        deadline <= start + period + Pacer::PREDICTED_NOTICE + Duration::from_micros(1),
        "skipped refresh inflated prediction wait: {:?} > {:?}",
        deadline - start,
        period + Pacer::PREDICTED_NOTICE
    );

    // Zero added latency for a capped 120 Hz game on 120 fps stream.
    let game = source(PERIOD, 2., |_| 0.);
    let game_claims = simulate(PERIOD, &game, |_| 0.05);
    assert_eq!(game_claims.len(), game.len());
    assert!(
        game_claims
            .iter()
            .all(|(claim, p)| (claim - p - 0.05).abs() < 1e-6)
    );
}

#[test]
fn leading_push_composition_does_not_drop_the_real_game_frame() {
    // Without WGC phase learning (idd-push), Freshness cannot distinguish a
    // stray desktop update 0.7 ms before a real game frame from a trailing
    // duplicate. Never defer the second capture past the next game frame.
    for fps in [60., 120., 144., 240.] {
        let period = 1000. / fps;
        let mut frames = source(period, 1.5, |_| 0.);
        frames[40] += 0.4;
        frames[44] += 0.4;
        let mut captures = Vec::with_capacity(frames.len() + 1);
        for (i, &at) in frames.iter().enumerate() {
            if i == 45 {
                captures.push(at - 0.7);
            }
            captures.push(at);
        }
        let claims = simulate_captures(period, &captures, |_| 0.1, |p| p);
        assert!(
            claims.iter().any(|&(_, at)| (at - frames[45]).abs() < 1e-6),
            "{fps} fps dropped real game frame 45"
        );
    }
}

fn cursor_cadence(start: Instant) -> impl FnMut(&mut Pacer, Instant, bool) -> Option<Duration> {
    let mut cadence = crate::capture_policy::Freshness::default();
    move |pacer, at, updated| {
        cadence.observe_capture((at - start).as_nanos() as u64, 100_000, None, updated);
        pacer.observe_source_rate(cadence.mean_interval().map(Duration::from_nanos));
        pacer.observe_picture(
            cadence
                .picture_start()
                .map(|ns| start + Duration::from_nanos(ns)),
            cadence.late_picture_interval().map(Duration::from_nanos),
        );
        cadence.picture_interval().map(Duration::from_nanos)
    }
}

#[test]
fn in_video_cursor_cannot_take_a_capped_games_slot_or_defer_forever() {
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_666);
    let mut pacer = Pacer::new(start, period);
    let delay = Duration::from_micros(100);
    let mut observe = cursor_cadence(start);
    for i in 0..=120 {
        let at = start + period * i;
        let interval = observe(&mut pacer, at, true);
        assert_eq!(pacer.decide(at + delay, at, interval), Pace::Claim);
        pacer.claimed(at + delay);
        if i < 16 {
            continue;
        }
        // The pushed desktop's cached texture is published again for each
        // pointer move, including one after credit has already refilled.
        let mut deadline = None;
        for offset in [1, 8, 15, 16] {
            let cursor = at + Duration::from_millis(offset);
            let interval = observe(&mut pacer, cursor, false);
            let Pace::WaitUntil(due) =
                pacer.decide_composited_cursor(cursor + delay, cursor, interval, None)
            else {
                panic!("cursor claimed before game frame {}", i + 1);
            };
            assert!(due > at + period + delay && due <= at + period + period / 4);
            assert_eq!(due, *deadline.get_or_insert(due));
            if i == 120 && offset == 16 {
                // The game stops. The last cursor still goes out.
                assert_eq!(
                    pacer.decide_composited_cursor(due, cursor, interval, None),
                    Pace::Claim
                );
            }
        }
    }
}

#[test]
fn a_cursor_during_a_late_refresh_does_not_leave_a_capped_game_short_of_credit() {
    // #291: a 60 fps game on a 120 Hz desktop misses one refresh, then
    // catches up. The next desktop carries the latest pointer with it.
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_666);
    let delay = Duration::from_micros(100);
    let mut pacer = Pacer::new(start, period);
    let mut observe = cursor_cadence(start);
    for i in 0..300 {
        let mut at = start + period * i;
        // First an isolated miss, then eight in one timing window.
        if i == 32 || (100..260).contains(&i) && i % 20 == 0 {
            for cursor in [at - period / 2, at + Duration::from_millis(2)] {
                let interval = observe(&mut pacer, cursor, false);
                assert!(matches!(
                    pacer.decide_composited_cursor(cursor, cursor, interval, Some(120)),
                    Pace::WaitUntil(due) if due > at + period / 2 + delay
                ));
            }
            at += period / 2;
        }
        let interval = observe(&mut pacer, at, true);
        let ready = at + delay;
        let claim = match pacer.decide(ready, at, interval) {
            Pace::Claim => ready,
            Pace::WaitUntil(due) => due,
        };
        // Only the short catch-up interval can hit the spacing floor.
        // There must be no credit wait on subsequent game frames.
        let spaced = pacer
            .last_claim
            .map_or(ready, |last| last + period.mul_f64(0.75));
        assert_eq!(claim, ready.max(spaced), "frame {i}");
        pacer.claimed_at(claim, at);
    }
}

#[test]
fn cursor_wait_covers_at_most_one_extra_refresh_and_does_not_slide() {
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_666);
    let interval = Some(period);
    for (hz, extra) in [
        (None, Duration::ZERO),
        (Some(0), Duration::ZERO),
        (Some(60), Duration::ZERO),
        (Some(120), period / 2),
        (Some(240), period / 4),
    ] {
        let mut pacer = Pacer::new(start, period);
        pacer.observe_picture(Some(start), interval);
        pacer.observe_source_rate(interval);
        pacer.claimed_at(start, start);
        let due = start + period + extra + Duration::from_millis(1);
        for cursor in [start + period / 2, due - Duration::from_micros(1)] {
            assert_eq!(
                pacer.decide_composited_cursor(cursor, cursor, interval, hz),
                Pace::WaitUntil(due)
            );
        }
        assert_eq!(
            pacer.decide_composited_cursor(due, due, interval, hz),
            Pace::Claim
        );
    }
}

#[test]
fn cursor_prediction_leaves_unpaced_or_slow_motion_alone() {
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_666);
    for (enabled, interval) in [
        (false, Some(period)),
        (true, None),
        (true, Some(period * 2)),
    ] {
        let mut pacer = Pacer::new(start, period).with_prediction(enabled);
        pacer.observe_picture(Some(start), interval);
        pacer.observe_source_rate(interval);
        pacer.claimed_at(start, start);
        let cursor = start + Duration::from_millis(15);
        assert_eq!(
            pacer.decide_composited_cursor(cursor, cursor, interval, Some(120)),
            Pace::Claim
        );
    }
}

#[test]
fn cursor_updates_below_stream_rate_do_not_delay_incoming_game_frames() {
    // 60 fps and 90 fps games on a 120 fps stream / 240 Hz virtual display
    // with continuous 240 Hz pointer motion: cursor-only claims must never
    // steal spacing from an incoming game frame, while early-interval cursor
    // moves at 60 fps still render and a stopped game still flushes promptly.
    let start = Instant::now();
    let stream_period = Duration::from_nanos(8_333_333);
    let delay = Duration::from_micros(100);
    for (game_interval, expect_early_cursor) in [
        (Duration::from_nanos(16_666_666), true), // 60 fps on 120 fps
        (Duration::from_nanos(11_111_111), false), // 90 fps on 120 fps
    ] {
        let mut pacer = Pacer::new(start, stream_period);
        let mut observe = cursor_cadence(start);
        let mut early_cursor_claims = 0usize;
        for i in 0..180u32 {
            let at = start + game_interval * i;
            let interval = observe(&mut pacer, at, true);
            let ready = at + delay;
            let claim = match pacer.decide(ready, at, interval) {
                Pace::Claim => ready,
                Pace::WaitUntil(due) => due,
            };
            assert_eq!(
                claim, ready,
                "game frame {i} ({game_interval:?}) delayed by cursor-only claim"
            );
            pacer.claimed_at(claim, at);

            // Simulate pointer updates every ~4.17 ms (240 Hz) between game frames.
            if i >= 12 {
                let mut cursor = at + Duration::from_micros(4_167);
                let next_game = at + game_interval;
                while cursor < next_game {
                    let c_interval = observe(&mut pacer, cursor, false);
                    if pacer.decide_composited_cursor(cursor, cursor, c_interval, Some(240))
                        == Pace::Claim
                    {
                        pacer.claimed_at(cursor, cursor);
                        early_cursor_claims += 1;
                    }
                    cursor += Duration::from_micros(4_167);
                }
            }
        }
        if expect_early_cursor {
            assert!(
                early_cursor_claims > 0,
                "60 fps game should still allow early-interval cursor updates"
            );
        } else {
            assert_eq!(
                early_cursor_claims, 0,
                "90 fps game must defer colliding cursor updates"
            );
        }

        // Once the game stops producing pictures, the cursor flushes cleanly at due.
        let last_game = start + game_interval * 179;
        let stopped_cursor = last_game + game_interval + Duration::from_millis(2);
        assert_eq!(
            pacer.decide_composited_cursor(
                stopped_cursor,
                stopped_cursor,
                Some(game_interval),
                Some(240),
            ),
            Pace::Claim
        );
    }
}

#[test]
fn occasional_second_wgc_compositions_do_not_take_a_120_hz_games_next_slot() {
    // At 120 fps an occasional second composition is too sparse to make the
    // source look faster. It still belongs to the picture just encoded.
    for every in [20, 30, 60] {
        let frames: Vec<_> = (0..2400)
            .map(|i| i as f64 * PERIOD + 0.65 * noise(i, 101))
            .collect();
        let mut captures = Vec::new();
        for (i, &at) in frames.iter().enumerate() {
            captures.push(at);
            if i >= 120 && i % every == 0 {
                captures.push(at + 0.95);
            }
        }
        let claims = simulate_captures(PERIOD, &captures, |_| 0.48, |p| p.with_source_phase(true));
        assert_eq!(
            game_frames_shown(&claims, &frames),
            (0, 0, 0),
            "every {every}"
        );
        assert_eq!(claims.len(), frames.len(), "every {every}");
        assert!(claims.iter().all(|(claim, at)| claim - at < 0.481));
    }
}

#[test]
fn only_a_second_composition_of_a_claimed_picture_gets_the_extra_wait() {
    let start = Instant::now();
    let period = Duration::from_nanos(8_333_333);
    let delay = Duration::from_micros(480);
    let second = Duration::from_micros(950);
    for (offset, desktop_updated, expect_wait) in [
        (second, true, true),
        // A cursor-only acquisition also shares the previous picture's start.
        (second, false, false),
        // The game switches to 240 Hz. Its first new picture arrives while
        // the recent median still says 120 Hz.
        (period / 2, true, false),
    ] {
        let mut cadence = crate::capture_policy::Freshness::default();
        let mut pacer = Pacer::new(start, period).with_source_phase(true);
        let at = |ns| start + Duration::from_nanos(ns);
        let mut observe = |pacer: &mut Pacer, time: Duration, updated| {
            cadence.observe_capture(
                time.as_nanos() as u64,
                delay.as_nanos() as u64,
                None,
                updated,
            );
            pacer.observe_source(start + time);
            pacer.observe_source_rate(cadence.mean_interval().map(Duration::from_nanos));
            pacer.observe_picture(
                cadence.picture_start().map(at),
                cadence.late_picture_interval().map(Duration::from_nanos),
            );
            cadence.picture_interval().map(Duration::from_nanos)
        };
        for i in 0..=16 {
            observe(&mut pacer, period * i, true);
        }
        let last = start + period * 16;
        pacer.claimed(last + delay);
        let interval = observe(&mut pacer, period * 16 + offset, desktop_updated);
        assert_eq!(interval, Some(period));
        let presented = last + offset;
        let now = presented + delay;
        let allowed = pacer.allowed_at(now);
        let Pace::WaitUntil(due) = pacer.decide_capture(now, presented, interval, desktop_updated)
        else {
            panic!("must respect the stream rate");
        };
        if expect_wait {
            assert!(due > last + period && due <= last + period + period / 4);
        } else {
            assert_eq!(due, allowed);
        }
        // If the game stops here, the final update still goes out.
        assert_eq!(
            pacer.decide_capture(due, presented, interval, desktop_updated),
            Pace::Claim
        );
    }
}

#[test]
fn one_to_one_120hz_jittery_wgc_avoids_false_faster_latch_and_prediction_holds() {
    // G0-P0-780M-CADENCE: noisy 120 Hz WGC timestamps on a 120 fps stream must
    // not latch `faster = true` or hold an available frame past `allowed` when
    // `allowed - now` is tiny.
    let start = Instant::now();
    let period = Duration::from_secs_f64(PERIOD / 1000.);
    let mut pacer = Pacer::new(start, period)
        .with_source_phase(true)
        .with_spacing(0.75);
    pacer.observe_source_rate(Some(period));
    pacer.claimed(start);
    let presented = start + period - Duration::from_millis(2);
    let now = start + period.mul_f64(0.75) - Duration::from_micros(300);
    let allowed = pacer.allowed_at(now);
    assert_eq!(
        pacer.decide(now, presented, Some(period)),
        Pace::WaitUntil(allowed),
        "tiny allowed-now gap on 1:1 source must not wait for next period"
    );

    // Full 120 Hz jittery WGC capture simulation (timestamp jitter + occasional
    // duplicate compositions within PICTURE_GAP) must stay 1:1 with hold_claim
    // p95 < 2 ms and zero 16.67 ms double-period bounces.
    for seed in 0..4 {
        let mut captures = Vec::new();
        let mut published = Vec::new();
        let mut prev_pub = 0.0f64;
        for frame in 0..1200usize {
            let base = frame as f64 * PERIOD;
            let ts = base + 2.4 * (noise(frame, seed) - 0.5);
            let detect = 0.2 + 0.8 * noise(frame, seed + 17);
            prev_pub = prev_pub.max(ts + detect);
            captures.push(ts);
            published.push(prev_pub);
            if frame % 11 == 5 {
                let second = ts + 0.8 + 0.7 * noise(frame, seed + 31);
                prev_pub = prev_pub.max(second + 0.2);
                captures.push(second);
                published.push(prev_pub);
            }
        }
        let claims = simulate_captures(
            PERIOD,
            &captures,
            |i| (published[i] - captures[i]).max(0.0),
            |p| p.with_source_phase(true).with_spacing(0.75),
        );
        let steady = &claims[claims.len() / 10..];
        let mut holds: Vec<f64> = steady
            .iter()
            .map(|&(claim, presented)| {
                let idx = captures.partition_point(|&c| c < presented - 1e-9);
                let pub_at = published.get(idx).copied().unwrap_or(presented);
                (claim - pub_at).max(0.0)
            })
            .collect();
        holds.sort_by(f64::total_cmp);
        let p95 = holds[holds.len() * 95 / 100];
        assert!(
            p95 < 2.0,
            "seed {seed}: hold_claim p95 = {p95:.3} ms >= 2.0 ms"
        );
        let double_bounces = steady
            .windows(2)
            .filter(|w| w[1].0 - w[0].0 >= 15.0)
            .count();
        assert_eq!(
            double_bounces, 0,
            "seed {seed}: {double_bounces} double-period bounces"
        );
    }
}

#[test]
fn one_to_one_60fps_on_120hz_vblank_grid_never_holds_past_allowed_during_credit_deficit() {
    // Wave 3B vdd-hevc-1080p60-wgc regression: a 60.035 fps source on a 120 Hz
    // vblank grid (8.33 / 25.00 ms beats) paying off a credit deficit has
    // `allowed - now > period / 4`. That must never enter predictive holds on a
    // 1:1 source (previously held 8.33 ms beats 21-25 ms, creating 4.32% >+-4ms).
    let start = Instant::now();
    let period_ms = 1000.0 / 60.0;
    let period = Duration::from_secs_f64(period_ms / 1000.0);
    let source_rate = Duration::from_secs_f64(1.0 / 60.035);
    let vblank_ms = 1000.0 / 120.0;

    // 1. Direct Pacer::decide check with credit deficit (allowed - now > period / 4).
    let mut direct = Pacer::new(start, period)
        .with_source_phase(true)
        .with_spacing(0.75);
    direct.observe_source_rate(Some(source_rate));
    direct.claimed(start);
    direct.claimed(start + Duration::from_millis(8));
    direct.claimed(start + Duration::from_millis(16));
    let presented = start + Duration::from_millis(25);
    let now = presented + Duration::from_micros(100);
    let allowed = direct.allowed_at(now);
    assert!(
        allowed.saturating_duration_since(now) > period / 4,
        "precondition: expected credit deficit > period / 4"
    );
    for interval in [period, period.mul_f64(0.90)] {
        assert_eq!(
            direct.decide(now, presented, Some(interval)),
            Pace::WaitUntil(allowed),
            "1:1 source under credit deficit must not hold past allowed (interval={interval:?})"
        );
    }

    // 2. Full 60.035 fps simulation on a 120 Hz vblank grid with 8.33 / 25.00 ms
    // beats during credit repayment (`allowed - now > period / 4`).
    // Drain credit to `-0.95` at startup (`~14 ms` repayment deficit, decaying
    // at `0.167 ms/frame` over ~80 frames), then run 60.035 fps on the 120 Hz
    // vblank grid with an 8.33 / 25.00 ms beat during repayment (i = 38, well
    // past Freshness/SourcePhase warmup).
    let mut captures = Vec::with_capacity(600);
    let mut t = 0.0f64;
    let steady_base = 75.0 + period_ms;
    for i in 0..600usize {
        let raw = steady_base + i as f64 * (1000.0 / 60.035);
        let beat = if i == 38 || i == 46 { -8.333 } else { 0.0 };
        let vblank_idx = ((raw + beat + 0.1) / vblank_ms).ceil();
        t = (vblank_idx * vblank_ms).max(t + 1.0);
        captures.push(t);
    }

    let ns = |ms: f64| (ms * 1e6).round() as u64;
    let at = |ms: f64| start + Duration::from_nanos(ns(ms));
    let ms = |instant: Instant| instant.duration_since(start).as_secs_f64() * 1000.0;

    let mut pacer = Pacer::new(start, period)
        .with_source_phase(true)
        .with_spacing(0.75);
    for k in 0..7usize {
        pacer.claimed(at(k as f64 * 12.5));
    }

    let mut cadence = crate::capture_policy::Freshness::default();
    let mut newest: Option<f64> = None;
    let mut deadline: Option<f64> = None;
    let mut interval: Option<Duration> = None;
    let mut held_past_allowed = 0usize;
    let mut deficit_beats_seen = 0usize;
    let mut claims = Vec::new();
    let mut published = 0.0f64;

    let evaluate = |now: f64,
                    newest: &mut Option<f64>,
                    deadline: &mut Option<f64>,
                    pacer: &mut Pacer,
                    claims: &mut Vec<f64>,
                    held_past_allowed: &mut usize,
                    count_holds: bool,
                    interval: Option<Duration>| {
        if let Some(pres) = *newest {
            let now_i = at(now);
            let allowed = pacer.allowed_at(now_i);
            match pacer.decide(now_i, at(pres), interval) {
                Pace::Claim => {
                    pacer.claimed(now_i);
                    claims.push(now);
                    *newest = None;
                    *deadline = None;
                }
                Pace::WaitUntil(wait_until) => {
                    if count_holds && wait_until > allowed {
                        *held_past_allowed += 1;
                    }
                    *deadline = Some(ms(wait_until).max(now + 0.001));
                }
            }
        }
    };

    for (idx, &pres) in captures.iter().enumerate() {
        let count_holds = idx >= 20;
        published = published.max(pres + 0.15);
        while let Some(d) = deadline.filter(|d| *d < published) {
            evaluate(
                d,
                &mut newest,
                &mut deadline,
                &mut pacer,
                &mut claims,
                &mut held_past_allowed,
                count_holds,
                interval,
            );
            if deadline == Some(d) {
                break;
            }
        }
        cadence.observe_focus(ns(pres), ns(published - pres), None);
        pacer.observe_extension(cadence.extends_picture());
        interval = cadence.picture_interval().map(Duration::from_nanos);
        pacer.observe_source_rate(cadence.mean_interval().map(Duration::from_nanos));
        pacer.observe_picture(
            cadence
                .picture_start()
                .map(|nanos| start + Duration::from_nanos(nanos)),
            cadence.late_picture_interval().map(Duration::from_nanos),
        );
        if !cadence.extends_picture() {
            pacer.observe_source(at(pres));
        }
        if count_holds
            && pacer
                .allowed_at(at(published))
                .saturating_duration_since(at(published))
                > period / 4
        {
            deficit_beats_seen += 1;
        }
        newest = Some(pres);
        evaluate(
            published,
            &mut newest,
            &mut deadline,
            &mut pacer,
            &mut claims,
            &mut held_past_allowed,
            count_holds,
            interval,
        );
    }

    assert!(
        deficit_beats_seen > 0,
        "test must exercise allowed - now > period / 4 during 60.035 fps captures"
    );
    assert_eq!(
        held_past_allowed, 0,
        "{held_past_allowed} frames held past allowed"
    );
    let steady_claims = &claims[20..];
    let bad_intervals = steady_claims
        .windows(2)
        .filter(|w| (w[1] - w[0] - period_ms).abs() > 4.0)
        .count();
    assert_eq!(
        bad_intervals, 0,
        "{bad_intervals} claim intervals deviated by >4 ms from {period_ms:.3} ms"
    );
}
