//! A keyframe into a socket buffer that has just overflowed.
use super::super::*;

const PERIOD: Duration = Duration::from_nanos(16_666_667);
const DATAGRAM: u64 = 1392 + 16;
const WIRE: u64 = DATAGRAM + 66;

/// Sends `payload` bytes of picture with 20 % parity at `pace_bps` into a socket buffer of
/// `buffer` bytes that is full and empties at `drain_bps`. Returns the packets it refused after
/// waiting a picture period in all, and when the last packet left the PC.
fn send(payload: u64, pace_bps: u64, buffer: u64, drain_bps: u64) -> (u64, Duration) {
    let packets = (payload.div_ceil(1392 - 16) * 6).div_ceil(5);
    let drain = drain_bps as f64 / 8e9;
    let (mut now, mut due, mut held, mut at) = (0f64, 0f64, buffer as f64, 0f64);
    let mut budget = PERIOD.as_nanos() as f64;
    let mut refused = 0;
    let mut left = packets;
    while left > 0 {
        let count = left.min(46);
        left -= count;
        now = now.max(due);
        held = (held - (now - at) * drain).max(0.);
        at = now;
        let bytes = (count * WIRE) as f64;
        if held + bytes > buffer as f64 {
            let wait = (held + bytes - buffer as f64) / drain;
            if wait > budget {
                refused += count + left;
                break;
            }
            budget -= wait;
            now += wait;
            held -= wait * drain;
            at = now;
        }
        held += bytes;
        due = due.max(now) + bytes * 8e9 / pace_bps as f64;
    }
    (refused, Duration::from_nanos((at + held / drain) as u64))
}

#[test]
fn a_keyframe_after_a_refusal_fits_an_adapter_that_is_still_slow() {
    let pace = 800_000_000;
    let mut saved = 0;
    for kbps in [30_000u32, 50_000, 80_000, 150_000] {
        let safe = u64::from(kbps) * 3_000;
        let cap = recovery_frame_cap(pace, kbps, PERIOD, 20, 1392, false);
        let gentle_pace = recovery_pace_after_refusal(pace, safe);
        let gentle = recovery_cap_after_refusal(cap, pace, kbps, PERIOD, 20, 1392, false);
        assert!(gentle <= cap);
        assert!(gentle >= two_frames(kbps, PERIOD));
        // The video socket's 4 MiB, and the least a paced sender has.
        for (buffer, drain) in [4 << 20, 1 << 20].into_iter().flat_map(|buffer| {
            [200_000_000, 300_000_000, 500_000_000, 1_000_000_000].map(|drain| (buffer, drain))
        }) {
            let (before, slow) = send(cap, pace, buffer, drain);
            let (after, quick) = send(gentle, gentle_pace, buffer, drain);
            eprintln!(
                "{kbps} kbps, buffer {buffer}, adapter {} Mbps: {cap} bytes {before} refused {slow:?} -> {gentle} bytes {after} refused {quick:?}",
                drain / 1_000_000
            );
            assert!(after <= before, "{kbps} {drain}: {before} -> {after}");
            saved += u32::from(before > 0 && after == 0);
            if before == 0 {
                assert!(quick <= slow, "{kbps} {drain}: {slow:?} -> {quick:?}");
            }
        }
    }
    assert!(saved >= 10, "{saved}");
}

#[test]
fn a_refusal_is_remembered_for_a_second_and_a_slow_route_keeps_its_pace() {
    let refusal = SendRefusal::default();
    let start = Instant::now();
    assert!(!refusal.recent(start));
    refusal.refused(start);
    assert!(refusal.recent(start));
    assert!(refusal.recent(start + REFUSAL_CARE - Duration::from_millis(1)));
    assert!(!refusal.recent(start + REFUSAL_CARE));
    // An older report does not shorten a newer one.
    refusal.refused(start + Duration::from_secs(5));
    refusal.refused(start + Duration::from_secs(4));
    assert!(refusal.recent(start + Duration::from_millis(5_999)));

    assert_eq!(
        recovery_pace_after_refusal(800_000_000, 150_000_000),
        400_000_000
    );
    assert_eq!(
        recovery_pace_after_refusal(800_000_000, 600_000_000),
        600_000_000
    );
    assert_eq!(
        recovery_pace_after_refusal(100_000_000, 150_000_000),
        100_000_000
    );
}
