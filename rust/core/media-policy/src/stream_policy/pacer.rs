//! Arrival pacing and frame cadence.

use super::source_phase::SourcePhase;
use butterpollo_config::config::Config;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Signed slack `due_before - ready` in nanoseconds (`>= 0` when the frame was
/// ready on or before `due_before`, `< 0` on a late miss after `due_before`).
fn signed_slack_ns(due_before: Instant, ready: Instant) -> i64 {
    if due_before >= ready {
        due_before
            .duration_since(ready)
            .as_nanos()
            .min(i64::MAX as u128) as i64
    } else {
        let late = ready
            .duration_since(due_before)
            .as_nanos()
            .min(i64::MAX as u128) as i64;
        -late
    }
}

/// Smoothly aligns a fixed-grid [`Cadence`] to a regular source's host-ready
/// phase (including 480 Hz quantized WGC captures with acquisition jitter and
/// fractional refresh drift) so fresh frames do not wait up to a full stream
/// period or collapse into unpaced immediate dispatch on late misses, while
/// keeping irregular or unlocked-rate sources at the exact stream period.
struct GridPhase {
    /// Sliding ring buffer of signed slacks (`due_before - ready`, in ns),
    /// shifted alongside every `due` slew so entries stay in the active grid's
    /// frame of reference.
    samples: [i64; Self::WINDOW],
    /// Sorted mirror of the active `0..len` samples for O(1) percentile/IQR reads.
    sorted: [i64; Self::WINDOW],
    head: usize,
    len: usize,
    last_fresh: Option<Instant>,
    /// Fresh frames remaining before gentle early slewing may resume after a
    /// raw late miss (`ready > due_before`).
    miss_cooldown: usize,
    /// Hysteresis latch for gentle early slewing: engages above
    /// `target_headroom + early_deadband` and releases once `p05_slack` reaches
    /// `target_headroom`.
    pulling_early: bool,
}
impl GridPhase {
    const WINDOW: usize = 32;
    const FAST_WINDOW: usize = 8;

    fn new() -> Self {
        Self {
            samples: [0; Self::WINDOW],
            sorted: [0; Self::WINDOW],
            head: 0,
            len: 0,
            last_fresh: None,
            miss_cooldown: 0,
            pulling_early: false,
        }
    }

    /// Target 5th-percentile slack (`p05_slack`) between frame readiness and
    /// the grid tick: `min(0.75 ms, period / 16)`.
    fn target_headroom_ns(period_ns: i64) -> i64 {
        750_000.min(period_ns / 16)
    }

    /// Maximum per-frame phase shift (6.25% of one period), keeping inter-slot
    /// intervals close to `period` without bursts or judder.
    fn max_step_ns(period_ns: i64) -> i64 {
        period_ns / 16
    }

    /// Gentle steady-state early slew cap (`<= 0.15 ms`/frame, clamped by
    /// `max_step` at very high refresh rates).
    fn early_gentle_step_ns(period_ns: i64) -> i64 {
        150_000.min(Self::max_step_ns(period_ns))
    }

    /// Tolerance below `target_headroom` before pushing the grid later.
    fn late_deadband_ns(period_ns: i64) -> i64 {
        250_000.min(Self::target_headroom_ns(period_ns) / 3)
    }

    /// Tolerance above `target_headroom` before engaging gentle early slewing.
    fn early_deadband_ns(period_ns: i64) -> i64 {
        500_000.min(Self::target_headroom_ns(period_ns) * 2 / 3)
    }

    /// Interquartile range ceiling for steady-state stability, wide enough to
    /// accept 480 Hz `±2.08 ms` quantization steps plus WGC acquisition jitter
    /// while rejecting unlocked/beating rates such as 90 Hz or 144 Hz on 60 fps.
    fn max_iqr_ns(period_ns: i64) -> i64 {
        2_400_000.min(period_ns / 6)
    }

    /// Maximum mean shift between the first and second halves of the window,
    /// rejecting unlocked sources near the stream rate while tracking small
    /// refresh tolerances (such as 59.94 or 59.997 vs 60.00 Hz).
    fn max_half_drift_ns(period_ns: i64) -> i64 {
        750_000.min(period_ns / 16)
    }

    fn reset_window(&mut self) {
        self.head = 0;
        self.len = 0;
        self.last_fresh = None;
        self.miss_cooldown = 0;
        self.pulling_early = false;
    }

    fn push(&mut self, slack_ns: i64) {
        if self.len == Self::WINDOW {
            let old = self.samples[self.head];
            let old_pos = self.sorted.partition_point(|&v| v < old);
            if slack_ns >= old {
                let rel = self.sorted[old_pos + 1..].partition_point(|&v| v < slack_ns);
                let target = old_pos + rel;
                if target > old_pos {
                    self.sorted.copy_within(old_pos + 1..target + 1, old_pos);
                }
                self.sorted[target] = slack_ns;
            } else {
                let target = self.sorted[..old_pos].partition_point(|&v| v < slack_ns);
                if target < old_pos {
                    self.sorted.copy_within(target..old_pos, target + 1);
                }
                self.sorted[target] = slack_ns;
            }
        } else {
            let target = self.sorted[..self.len].partition_point(|&v| v < slack_ns);
            if target < self.len {
                self.sorted.copy_within(target..self.len, target + 1);
            }
            self.sorted[target] = slack_ns;
            self.len += 1;
        }
        self.samples[self.head] = slack_ns;
        self.head = (self.head + 1) & (Self::WINDOW - 1);
    }

    fn shift_samples(&mut self, delta_ns: i64) {
        if delta_ns == 0 {
            return;
        }
        let start = (self.head + Self::WINDOW - self.len) & (Self::WINDOW - 1);
        for i in 0..self.len {
            let idx = (start + i) & (Self::WINDOW - 1);
            self.samples[idx] = self.samples[idx].saturating_add(delta_ns);
        }
        for v in &mut self.sorted[..self.len] {
            *v = v.saturating_add(delta_ns);
        }
    }

    fn last_sample(&self) -> Option<i64> {
        (self.len > 0).then(|| self.samples[(self.head + Self::WINDOW - 1) & (Self::WINDOW - 1)])
    }

    fn ordered(&self) -> ([i64; Self::WINDOW], usize) {
        let mut out = [0i64; Self::WINDOW];
        let start = (self.head + Self::WINDOW - self.len) & (Self::WINDOW - 1);
        let first_len = self.len.min(Self::WINDOW - start);
        out[..first_len].copy_from_slice(&self.samples[start..start + first_len]);
        let rest = self.len - first_len;
        if rest > 0 {
            out[first_len..self.len].copy_from_slice(&self.samples[..rest]);
        }
        (out, self.len)
    }

    fn half_drift_ring_ns(&self) -> i64 {
        let n = self.len;
        let half = n / 2;
        if half == 0 {
            return 0;
        }
        let start = (self.head + Self::WINDOW - n) & (Self::WINDOW - 1);
        let second_start = (start + n - half) & (Self::WINDOW - 1);
        let mut first_sum = 0i128;
        let mut second_sum = 0i128;
        for i in 0..half {
            first_sum += i128::from(self.samples[(start + i) & (Self::WINDOW - 1)]);
            second_sum += i128::from(self.samples[(second_start + i) & (Self::WINDOW - 1)]);
        }
        let diff = first_sum.abs_diff(second_sum) / half as u128;
        diff.min(i64::MAX as u128) as i64
    }

    fn half_drift_ns(chron: &[i64]) -> i64 {
        let half = chron.len() / 2;
        if half == 0 {
            return 0;
        }
        let first_sum: i128 = chron[..half].iter().map(|&s| i128::from(s)).sum();
        let second_sum: i128 = chron[chron.len() - half..]
            .iter()
            .map(|&s| i128::from(s))
            .sum();
        let diff = first_sum.abs_diff(second_sum) / half as u128;
        diff.min(i64::MAX as u128) as i64
    }

    /// Whether the collected samples clearly belong to an unlocked or beating
    /// source rate rather than a locked/harmonic source (even one straddling
    /// its availability edge).
    fn is_unlocked_sweep(&self, period_ns: i64) -> bool {
        let n = self.len;
        if n < 4 {
            return false;
        }
        let half_drift_ns = self.half_drift_ring_ns();
        if half_drift_ns > Self::max_half_drift_ns(period_ns) {
            return true;
        }
        let iqr_ns = self.sorted[(n * 3) / 4].saturating_sub(self.sorted[n / 4]);
        self.is_unlocked_sweep_with_ring(iqr_ns, half_drift_ns, period_ns)
    }

    fn is_unlocked_sweep_with_ring(&self, iqr_ns: i64, half_drift_ns: i64, period_ns: i64) -> bool {
        let n = self.len;
        if n < 4 {
            return false;
        }
        let max_drift = Self::max_half_drift_ns(period_ns);
        let max_iqr = Self::max_iqr_ns(period_ns);
        if iqr_ns <= max_iqr && half_drift_ns <= max_drift {
            return false;
        }
        if half_drift_ns > max_drift {
            return true;
        }
        let (chron, _) = self.ordered();
        Self::is_unlocked_sweep_with(&chron, n, iqr_ns, half_drift_ns, period_ns)
    }

    fn is_unlocked_sweep_with(
        chron: &[i64; Self::WINDOW],
        n: usize,
        iqr_ns: i64,
        half_drift_ns: i64,
        period_ns: i64,
    ) -> bool {
        if n < 4 {
            return false;
        }
        let max_drift = Self::max_half_drift_ns(period_ns);
        let max_iqr = Self::max_iqr_ns(period_ns);
        if iqr_ns <= max_iqr && half_drift_ns <= max_drift {
            return false;
        }
        if half_drift_ns > max_drift {
            return true;
        }
        // Check whether wide spread is merely a regular 1x or 2x source
        // straddling the availability edge (alternating near 0 and period or
        // period/2).
        let half_p = period_ns / 2;
        let q1 = n / 4;
        let q3 = (n * 3) / 4;
        let mut folded1 = *chron;
        for sample in &mut folded1[..n] {
            if *sample >= half_p {
                *sample -= period_ns;
            }
        }
        if Self::half_drift_ns(&folded1[..n]) <= max_drift {
            let (_, hi, _) = folded1[..n].select_nth_unstable(q3);
            let q3_val = *hi;
            let (_, lo, _) = folded1[..q3].select_nth_unstable(q1);
            if q3_val.saturating_sub(*lo) <= max_iqr {
                return false;
            }
        }
        if half_p > 0 {
            let quarter_p = half_p / 2;
            let mut folded2 = *chron;
            for sample in &mut folded2[..n] {
                if *sample >= quarter_p {
                    *sample -= half_p;
                }
            }
            if Self::half_drift_ns(&folded2[..n]) <= max_drift {
                let (_, hi, _) = folded2[..n].select_nth_unstable(q3);
                let q3_val = *hi;
                let (_, lo, _) = folded2[..q3].select_nth_unstable(q1);
                if q3_val.saturating_sub(*lo) <= max_iqr.min(period_ns / 8) {
                    return false;
                }
            }
        }
        true
    }
}

/// A frame slot is consumed by a submission, not by checking an unchanged image.
pub struct Cadence {
    due: Instant,
    period: Duration,
    smooth: bool,
    phase: GridPhase,
}
impl Cadence {
    pub fn new(now: Instant, period: Duration, smooth: bool) -> Self {
        Self {
            due: now,
            period,
            smooth,
            phase: GridPhase::new(),
        }
    }
    pub fn deadline(&self) -> Instant {
        self.due
    }
    /// Clears learned phase-alignment state so cadence re-settles cleanly after
    /// capture recovery or when leaving client Phase Lock.
    pub fn reset_phase(&mut self) {
        self.phase.reset_window();
    }
    pub fn submitted(&mut self, now: Instant) {
        let anchored = self.due + self.period;
        // After a static interval, start a new cadence without a catch-up burst.
        if self.smooth && anchored > now {
            self.due = anchored;
        } else {
            self.due = now + self.period;
            self.phase.reset_window();
        }
    }
    /// Like [`Self::submitted`], with the next slot `interval` away instead of
    /// one stream period: phase lock follows the client's display this way.
    /// The display went on while the picture stood still, so the slots after a
    /// pause keep their phase, the first at least half an interval away.
    pub fn submitted_after(&mut self, now: Instant, interval: Duration) {
        self.reset_phase();
        let mut next = self.due + interval;
        if !self.smooth || interval.is_zero() {
            next = now + interval;
        } else if next <= now {
            let into = (now - next).as_nanos() % interval.as_nanos();
            next = now + interval - Duration::from_nanos(into as u64);
            if next < now + interval / 2 {
                next += interval;
            }
        }
        self.due = next;
    }
    /// Like [`Self::submitted`], for a fresh desktop capture that became ready
    /// to claim at `ready` (host acquisition instant) when client Phase Lock is
    /// not driving the grid. Tracks signed slack (`due_before - ready`) over a
    /// 32-frame sliding window, immediately slewing later on late misses within
    /// half a period so Fixed Grid never collapses into unpaced immediate
    /// dispatch, while keeping irregular or unlocked-rate sources at the exact
    /// stream period.
    pub fn submitted_captured(&mut self, now: Instant, ready: Instant) {
        let due_before = self.due;
        let anchored = due_before + self.period;
        let period_ns = self.period.as_nanos().min(i64::MAX as u128) as i64;
        if !self.smooth || anchored <= now || period_ns <= 0 {
            self.due = if self.smooth && anchored > now {
                anchored
            } else {
                now + self.period
            };
            self.phase.reset_window();
            return;
        }
        let slack_ns = signed_slack_ns(due_before, ready);
        // Only reset/discard on genuine multi-frame stalls (`ready - due_before >= period / 2`)
        // or stale captures older than 1.5 periods.
        if slack_ns <= -(period_ns / 2) || slack_ns >= period_ns + period_ns / 2 {
            self.due = anchored;
            self.phase.reset_window();
            return;
        }
        // A long static stretch invalidates earlier phase observations.
        if let Some(prev) = self.phase.last_fresh
            && now.saturating_duration_since(prev) > self.period * 4
        {
            self.phase.reset_window();
        }
        self.phase.last_fresh = Some(now);

        let prev_sample = self.phase.last_sample();
        self.phase.push(slack_ns);

        let target_ns = GridPhase::target_headroom_ns(period_ns);
        let max_step_ns = GridPhase::max_step_ns(period_ns);

        // Normal late miss (`0 < ready - due_before < period / 2`): record the
        // negative slack and slew `due` later immediately (bounded by `max_step`),
        // bypassing the full-window stability gate unless the prior samples already
        // prove an unlocked/drifting rate wrapping past zero.
        if slack_ns < 0 {
            self.phase.miss_cooldown = GridPhase::WINDOW;
            self.phase.pulling_early = false;
            let wrapped_from_high = prev_sample.is_some_and(|prev| prev > period_ns / 2);
            if !wrapped_from_high && !self.phase.is_unlocked_sweep(period_ns) {
                let need_ns = target_ns.saturating_sub(slack_ns);
                self.apply_late_step(anchored, need_ns.min(max_step_ns));
                return;
            }
            self.due = anchored;
            return;
        }

        self.phase.miss_cooldown = self.phase.miss_cooldown.saturating_sub(1);

        if self.phase.len < GridPhase::FAST_WINDOW {
            self.due = anchored;
            return;
        }

        let n = self.phase.len;
        let half_drift_ns = self.phase.half_drift_ring_ns();
        let min_slack_ns = self.phase.sorted[0];
        let max_slack_ns = self.phase.sorted[n - 1];
        let p05_slack_ns = self.phase.sorted[n / 20];
        let iqr_ns = self.phase.sorted[(n * 3) / 4].saturating_sub(self.phase.sorted[n / 4]);

        if p05_slack_ns < target_ns - GridPhase::late_deadband_ns(period_ns)
            && !self
                .phase
                .is_unlocked_sweep_with_ring(iqr_ns, half_drift_ns, period_ns)
        {
            self.phase.pulling_early = false;
            let need_ns = target_ns.saturating_sub(p05_slack_ns);
            self.apply_late_step(anchored, need_ns.min(max_step_ns));
            return;
        }

        // Fast startup / post-pause acquisition when a tightly locked source
        // sits far behind the grid with zero misses; stops with a safe cushion
        // so initial acquisition never overshoots into late misses.
        if self.phase.miss_cooldown == 0
            && half_drift_ns <= 500_000.min(period_ns / 20)
            && max_slack_ns.saturating_sub(min_slack_ns) <= 1_500_000.min(period_ns / 10)
        {
            let cushion_ns = target_ns + 1_000_000.min(period_ns / 10);
            if min_slack_ns > cushion_ns {
                let step_ns = (min_slack_ns - cushion_ns).min(max_step_ns);
                self.apply_early_step(anchored, now, step_ns);
                return;
            }
        }

        // Gentle steady-state early slew: requires a full 32-frame window,
        // zero misses, and steady IQR/drift spread.
        let steady = self.phase.len >= GridPhase::WINDOW
            && self.phase.miss_cooldown == 0
            && min_slack_ns >= 0
            && iqr_ns <= GridPhase::max_iqr_ns(period_ns)
            && half_drift_ns <= GridPhase::max_half_drift_ns(period_ns);
        if !steady {
            self.phase.pulling_early = false;
            self.due = anchored;
            return;
        }

        if p05_slack_ns > target_ns + GridPhase::early_deadband_ns(period_ns) {
            self.phase.pulling_early = true;
        } else if p05_slack_ns <= target_ns {
            self.phase.pulling_early = false;
        }

        if self.phase.pulling_early {
            let step_ns = p05_slack_ns
                .saturating_sub(target_ns)
                .min(GridPhase::early_gentle_step_ns(period_ns));
            self.apply_early_step(anchored, now, step_ns);
            return;
        }

        self.due = anchored;
    }
    fn apply_early_step(&mut self, anchored: Instant, now: Instant, step_ns: i64) {
        if step_ns <= 0 {
            self.due = anchored;
            return;
        }
        let step = Duration::from_nanos(step_ns as u64);
        let target = anchored.checked_sub(step).unwrap_or(anchored);
        let min_due = (now + self.period / 2).min(anchored);
        self.due = target.max(min_due);
        let applied_ns = anchored
            .saturating_duration_since(self.due)
            .as_nanos()
            .min(i64::MAX as u128) as i64;
        self.phase.shift_samples(-applied_ns);
    }
    fn apply_late_step(&mut self, anchored: Instant, step_ns: i64) {
        if step_ns <= 0 {
            self.due = anchored;
            return;
        }
        let step = Duration::from_nanos(step_ns as u64);
        self.due = anchored + step;
        self.phase.shift_samples(step_ns);
    }
}
/// What the slots of a [`SourceClock`] go by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slots {
    /// The one picture the clock started on, or that ended a pause.
    Started,
    /// The pictures before the clock started.
    Placed,
    /// Enough pictures since.
    Settled,
}
/// The even slots, one stream period apart, that a source faster than the
/// stream is claimed on. Taken whenever credit allowed, its pictures carried the
/// beat between the two rates to the viewer and were up to a source interval old.
struct SourceClock {
    due: Instant,
    period: Duration,
    slots: Slots,
    /// Whether the latest slots could count on a picture (`meets`).
    met: bool,
}
impl SourceClock {
    /// The most a claim moves settled slots, in periods: too little to see. The
    /// claim rate stays within 1 % of the stream's.
    const PULL: f64 = 0.01;
    /// How long after a picture came a slot counts on finding it.
    const MARGIN: Duration = Duration::from_micros(200);
    /// The same until the slots have settled: the capture alone hands pictures
    /// over up to 0.6 ms unevenly.
    const UNSETTLED_MARGIN: Duration = Duration::from_micros(700);
    /// The latest pictures whose times are tried as slots, once there are more.
    const TRIED: usize = 24;
    /// How long after its slot, in periods, a picture that is overdue may come:
    /// a refresh of a 240 Hz display at 60 fps. Without the wait, each frame of
    /// a 120 fps game that missed a refresh cost one twice as old, and a 60 fps
    /// game beside which something else changed now and then lost a frame a
    /// second (`awaits`).
    const LATE: f64 = 0.3;
    /// Right before a slot, in periods.
    const FRESH: f64 = 0.1;

    /// A picture took a slot at `now`. The next comes a period later, moved
    /// towards `shift` ns: at once until the slots have settled, then in steps.
    /// Settling in steps took a 90 fps game a second after each hitch.
    fn taken(&mut self, now: Instant, shift: i64) {
        let mut step = Duration::from_nanos(shift.unsigned_abs());
        if self.slots == Slots::Settled {
            step = step.min(self.period.mul_f64(Self::PULL));
        }
        self.due += self.period;
        if shift > 0 {
            self.due += step;
        } else {
            self.due -= step;
        }
        if self.due <= now {
            self.due = now + self.period;
        }
    }
    /// How far slots that go by one picture are from keeping clear of the one
    /// that came at `arrived`. One that is a refresh late says nothing.
    fn clear_of(&self, arrived: Instant) -> i64 {
        let late = -signed_slack_ns(self.due, arrived);
        let margin = Self::UNSETTLED_MARGIN.as_nanos() as i64;
        if late < margin {
            (late + margin).max(0)
        } else {
            0
        }
    }
    /// Puts the slots where the pictures of `arrivals` were youngest, the next at
    /// or after `due`.
    fn place(&mut self, arrivals: &VecDeque<Instant>) {
        let period = self.period.as_nanos() as i64;
        let shift = self.youngest(arrivals).rem_euclid(period);
        self.due += Duration::from_nanos(shift as u64);
        self.met = self.meets(arrivals);
        self.slots = Slots::Placed;
    }
    /// Whether the slots can count on a picture of `arrivals` (oldest first): at
    /// 15 of 16 of the latest one had just come, and at the others it was no
    /// later than a slot waits. On a display that refreshes a whole number of
    /// times per stream period, a 75 or 200 fps game has one at three of four
    /// slots as well. Waited for, its pictures went out at uneven times, and a
    /// client showed 600 of them a minute twice instead of 220.
    fn meets(&self, arrivals: &VecDeque<Instant>) -> bool {
        let fresh = self.period.mul_f64(Self::FRESH);
        let late = self.period.mul_f64(Self::LATE);
        let mut slot = self.due - self.period;
        let mut newer = arrivals.iter().rev().peekable();
        let mut next = None;
        let (mut slots, mut missed) = (0, 0);
        while slots < 32 {
            while let Some(at) = newer.next_if(|at| **at > slot) {
                next = Some(*at);
            }
            let Some(last) = newer.peek() else { break };
            if **last + fresh < slot {
                if next.is_some_and(|next| next > slot + late) {
                    return false;
                }
                missed += 1;
            }
            slots += 1;
            slot -= self.period;
        }
        slots >= 6 && missed * 16 <= slots
    }
    /// Whether the next slot waits for a picture that should have come before
    /// it: the latest, of a source with a picture each `interval`, came at `last`.
    /// A source at a whole multiple of the stream's rate has one for every slot,
    /// also where so many miss a refresh that the slots do not count on them.
    fn awaits(&self, last: Instant, interval: Duration) -> bool {
        let multiple = self.period.as_secs_f64() / interval.as_secs_f64();
        let in_step = (multiple - multiple.round()).abs() < 0.03;
        in_step && last + interval <= self.due
            || self.met && last + self.period.mul_f64(Self::FRESH) < self.due
    }
    /// How far the slots are, in ns, from where the pictures that came at
    /// `arrivals` (oldest first) would have been youngest. On a display that
    /// refreshes a whole number of times per stream period that is right after a
    /// refresh; a source that beats against the stream is as old anywhere.
    /// Judged by the root of the mean square: by the mean, slots that missed one
    /// picture in fifteen looked fine, and each miss is a jolt. The picture
    /// before the newest counts a quarter as much: of a game's and a video's
    /// that come in turn, both are young after the later of the two. A move has
    /// to gain a quarter of its length: a 120 fps game at 60 fps has pictures as
    /// good 8 ms away, and the slots went there and back.
    fn youngest(&self, arrivals: &VecDeque<Instant>) -> i64 {
        let period = self.period.as_nanos() as i64;
        let mut found = [0i64; Pacer::ARRIVALS];
        for (at, arrival) in found.iter_mut().zip(arrivals.iter().rev()) {
            *at = Self::MARGIN.as_nanos() as i64 - signed_slack_ns(self.due, *arrival);
        }
        // Newest first: from when on a slot finds each picture, after `due`.
        let found = &found[..arrivals.len().min(Pacer::ARRIVALS)];
        let oldest = found[found.len() - 1];
        // The age at the slots so far, had they been `shift` later.
        let age = |shift: i64| {
            let mut slot = if shift > 0 { shift - period } else { shift };
            let (mut newest, mut squares, mut before, mut slots) = (0, 0f64, 0f64, 0f64);
            while slot >= oldest {
                while found[newest] > slot {
                    newest += 1;
                }
                squares += ((slot - found[newest]) as f64).powi(2);
                before += (slot - found[(newest + 1).min(found.len() - 1)]) as f64;
                slots += 1.;
                slot -= period;
            }
            (squares / slots).sqrt() + before / slots / 4.
        };
        let (mut best, mut least) = (0, age(0));
        for at in &found[..Self::TRIED] {
            let later = at.rem_euclid(period);
            // Not half: to a place half a period away, both ways are as long,
            // and the slots turned round on the way.
            let shift = if later > period * 11 / 20 {
                later - period
            } else {
                later
            };
            let cost = age(shift) + shift.unsigned_abs() as f64 / 4.;
            if cost < least {
                (best, least) = (shift, cost);
            }
        }
        best
    }
}
/// How the encoder chooses when to claim a captured frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pacing {
    /// Claim each new frame as it arrives, at most at the stream rate. A frame
    /// never waits for a slot that is unrelated to when Windows presented it.
    Arrival,
    /// Claim the newest frame on a fixed grid at the stream rate.
    Grid,
}
impl Pacing {
    pub fn from_config(config: &Config) -> Self {
        match config
            .get("frame_pacing", "arrival")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "grid" | "fixed" => Self::Grid,
            "arrival" | "" => Self::Arrival,
            other => {
                butterpollo_config::config::fallback("frame_pacing", other, "arrival");
                Self::Arrival
            }
        }
    }
}
/// What the encoder should do with the newest unclaimed frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Claim,
    /// Wait for a fresher frame or this deadline, whichever comes first.
    WaitUntil(Instant),
}

/// Claims frames when they arrive, without exceeding the stream rate on average.
///
/// A source faster than the stream (the 2x virtual display, a 240 Hz monitor)
/// delivers frames the stream cannot use. Claiming the first one that may be
/// claimed would let it age until the claim; instead the pacer waits for the
/// next source frame when it is expected shortly after the claim becomes
/// allowed. A source at or below the stream rate is claimed on arrival.
pub struct Pacer {
    period: Duration,
    /// Base stream period from `Pacer::new`, preserved across temporary Phase Lock steps.
    nominal_period: Duration,
    pub(super) credit: f64,
    pub(super) credit_at: Instant,
    pub(super) last_claim: Option<Instant>,
    prediction: bool,
    /// The shortest source interval a prediction waits for.
    prediction_floor: Duration,
    pub(super) source_phase: Option<SourcePhase>,
    /// The least time between two claims, in periods.
    spacing: f64,
    /// Configured base spacing (restored when client Phase Lock stops steering).
    base_spacing: f64,
    /// Client Phase Lock is actively steering the claim interval: use unity refill and at least
    /// 0.75-period spacing so the pacer obeys the controller's requested interval and step model.
    phase_locked: bool,
    /// Established discrete source-picture step interval from `PhaseSync::step_interval`, when
    /// Phase Lock is steering in discrete-step mode (`2x` or `3x` pictures per stream frame).
    phase_step: Option<Duration>,
    /// The source presents faster than the stream rate.
    faster: bool,
    /// The client's display does not follow the stream (`with_fixed_refresh`).
    fixed_refresh: bool,
    /// Whether the source keeps presenting faster than the stream, once known
    /// (`follow_source_rate`), and the clock it is claimed on where it does.
    surplus: Option<bool>,
    /// The source used up its credit while it counted as no faster.
    overrun: bool,
    clock: Option<SourceClock>,
    /// When the source's latest pictures came, oldest first.
    arrivals: VecDeque<Instant>,
    /// The source's mean frame interval over about a second (`Freshness::sustained_interval`).
    sustained: Option<Duration>,
    /// The source's mean frame interval, when the capture knows it.
    source_rate: Option<Duration>,
    /// When the source's latest picture was first captured.
    picture: Option<Instant>,
    /// The picture interval nearly all recent pictures arrived within.
    late_picture: Option<Duration>,
    /// The newest capture only extends the focus window's latest picture.
    extends: bool,
    /// The first capture of the picture the latest claim took.
    claimed_picture: Option<Instant>,
    /// How long another window's update waits for the focus window's next picture.
    hold: Duration,
    /// Leave a picture out rather than hold back all that follow it
    /// (`with_leaving_out`).
    leaves_out: bool,
    /// The picture that gives way, and until when. The wait can end early, by
    /// when it may have its credit: claimed late, it would leave the debt.
    gave_way: Option<(Instant, Instant)>,
    /// The source phase's 1.25-period bound when a wait since the latest
    /// claim ran past it into `PREDICTED_NOTICE` (`claimed_capture`).
    notice_bound: Option<Instant>,
    /// The newest capture `decide` has seen, and how long after their
    /// presents the latest ones first reached it (`notice`).
    noticed: Option<Instant>,
    pub(super) notices: [Duration; 32],
    notice_next: usize,
    /// The capture `decide_capture` saw last, for the tests' `claimed`.
    #[cfg(test)]
    last_presented: Option<(Instant, bool)>,
    /// The effective picture timestamp most recently claimed (`claimed_capture`), used to verify
    /// whether an in-phase capture belongs to the intended stepped source slot or an earlier cycle.
    claimed_presented: Option<Instant>,
    /// Most recent observed faster-than-stream source picture interval, preserved across
    /// `reset_source_phase()` so discrete multi-picture steps (e.g. 3x +2 pictures) keep their
    /// single-picture tolerance during capture/encoder recovery even when `source_interval` is
    /// temporarily `None`.
    last_source_cycle: Option<Duration>,
}
impl Pacer {
    /// Credit above one frame absorbs arrival jitter of a source at the stream rate.
    const CREDIT_CAP: f64 = 1.5;
    /// The same where frames are claimed on arrival for a fixed-refresh
    /// display. After a 40 ms hitch a limited 60 fps game presents its next
    /// six to eight frames 11 to 14 ms apart: a smaller bank ran out halfway,
    /// and each of the others waited for credit behind a frame it could have
    /// followed.
    const CATCH_UP_CAP: f64 = 2.5;
    /// The same for a source no faster than the stream, which never waits for
    /// credit but where it runs out: after half a second's hitch, or once the
    /// source does turn faster (typing, then scrolling), which its rate over a
    /// second takes up to two to show.
    const ARRIVAL_CAP: f64 = 8.;
    /// A source whose pictures come closer than this, in periods, is faster
    /// than the stream.
    const SURPLUS: f64 = 0.98;
    pub fn new(now: Instant, period: Duration) -> Self {
        Self {
            period,
            nominal_period: period,
            credit: Self::CREDIT_CAP,
            credit_at: now,
            last_claim: None,
            prediction: true,
            prediction_floor: Duration::ZERO,
            source_phase: None,
            spacing: 0.75,
            base_spacing: 0.75,
            phase_locked: false,
            phase_step: None,
            notice_bound: None,
            noticed: None,
            notices: [Duration::ZERO; 32],
            notice_next: 0,
            #[cfg(test)]
            last_presented: None,
            claimed_presented: None,
            last_source_cycle: None,
            faster: false,
            fixed_refresh: false,
            surplus: None,
            overrun: false,
            clock: None,
            arrivals: VecDeque::with_capacity(Self::ARRIVALS),
            sustained: None,
            source_rate: None,
            picture: None,
            late_picture: None,
            extends: false,
            claimed_picture: None,
            hold: Duration::from_millis(50),
            leaves_out: false,
            gave_way: None,
        }
    }
    /// How long a running source's picture stays before it counts as still
    /// (`StillRefresh::late`): another window's update next to a focus picture
    /// already claimed waits as long, unless the focus window changes first.
    pub fn with_hold(mut self, hold: Duration) -> Self {
        self.hold = hold;
        self
    }
    /// A source at the stream rate that sent one picture more than it, such as a
    /// window's that was sent twice or a game's that its limiter let through at
    /// once, leaves the stream in debt. Each picture then waited for its credit,
    /// up to 5 ms, for the next 40 to 80 of them, and the client had one more
    /// to show than its display had refreshes, so that all of them waited one
    /// refresh longer. Now the first picture without credit gives way to the
    /// next one, which pays the debt.
    pub fn with_leaving_out(mut self, leaves_out: bool) -> Self {
        self.leaves_out = leaves_out;
        self
    }
    /// How long a picture without credit waits for the next one of a source at
    /// the stream rate to take its place.
    fn gives_way(&self, now: Instant, presented: Instant, interval: Duration) -> Option<Instant> {
        let at_rate =
            !self.faster && !self.phase_locked && interval.abs_diff(self.period) <= self.period / 8;
        let short = Self::CLAIM_CREDIT - self.credit(now);
        // A shorter wait is over before the next picture, and does not show.
        (self.leaves_out && at_rate && short > 1. / 16.)
            .then(|| presented + interval + self.period / 4)
    }
    /// Whether the newest capture only extends the focus window's latest
    /// picture (`Freshness::extends_picture`).
    pub fn observe_extension(&mut self, extends: bool) {
        self.extends = extends;
    }
    /// Phase lock: claims follow the client's refresh period instead of the
    /// stream's own. The source phase keeps its period; the two differ by a
    /// few parts in ten thousand.
    pub fn set_period(&mut self, now: Instant, period: Duration) {
        self.credit = self.credit(now);
        self.credit_at = now;
        if self.period != period {
            self.clock = None;
        }
        self.period = period;
    }
    /// The least time between two claims, in periods. VRR: the display follows
    /// each frame, so a game's uneven frame times should reach it as they are.
    /// The average stays capped at the stream rate; 3/4 of a period between
    /// claims distorted that cadence by up to 3 ms, half a period by about 1 ms.
    pub fn with_spacing(mut self, periods: f64) -> Self {
        self.spacing = periods;
        self.base_spacing = periods;
        self
    }
    /// The client's display refreshes at a rate of its own (no VRR). A source
    /// that keeps presenting faster than the stream is claimed on even slots at
    /// the stream rate ([`SourceClock`]): there, the newest picture goes out at
    /// each slot, with VRR the one closest to it, as it arrives. Taken whenever
    /// credit allowed, a 100 fps game on a 60 fps stream went out 10 and 20 ms
    /// apart in turn. A source at or below the stream rate is still claimed on
    /// arrival, and client Phase Lock has a beat of its own.
    pub fn with_fixed_refresh(mut self, fixed: bool) -> Self {
        self.fixed_refresh = fixed;
        self
    }
    /// Engages or releases Phase Lock pacing authority: while locked, credit refills at unity
    /// (without the 1% startup bonus) and claim spacing is at least 0.75
    /// periods (even on streams launched with VRR 0.5 spacing whose client fell back to a fixed
    /// display latch), matching `PhaseSync`'s discrete-step model.
    pub fn set_phase_locked(&mut self, now: Instant, locked: bool) {
        if self.phase_locked == locked {
            return;
        }
        self.credit = self.credit(now);
        self.credit_at = now;
        self.phase_locked = locked;
        if !locked {
            self.phase_step = None;
        }
        self.spacing = if locked {
            self.base_spacing.max(0.75)
        } else {
            self.base_spacing
        };
    }
    /// Sets the controller's established discrete source-picture interval (`PhaseSync::step_interval`)
    /// so stepped-slot tolerance follows the controller's active 2x/3x cadence even if the capture
    /// median is temporarily stale or absent during recovery.
    pub fn set_phase_step(&mut self, step: Option<Duration>) {
        self.phase_step = step.filter(|&d| d > Duration::ZERO);
    }
    /// Diagnostic comparison: keep the same rate and burst limits, but claim
    /// at the earliest allowed slot instead of waiting for a predicted frame.
    /// Prediction remains enabled unless explicitly disabled.
    pub fn with_prediction(mut self, prediction: bool) -> Self {
        self.prediction = prediction;
        self
    }
    /// Predictive waits only for a source whose frames are at least this far
    /// apart. VRR runs the virtual display at 1000 Hz, whose frame interval is
    /// the display's own refresh, not content: a wait for the next one would
    /// hold every claim up to a quarter period for nothing. A game or desktop
    /// on that display (120 or 240 Hz) shows its own, longer interval.
    pub fn with_prediction_floor(mut self, floor: Duration) -> Self {
        self.prediction_floor = floor;
        self
    }
    /// Learn the dominant phase from observed capture timestamps. Claims follow
    /// it while client Phase Lock steers and until the source's rate is known,
    /// and only when at least 32 recent observations show capture updates
    /// arriving at least 10% faster than the requested rate. The host enables
    /// this for WGC. Otherwise a faster source is claimed on its clock.
    pub fn with_source_phase(mut self, enabled: bool) -> Self {
        self.source_phase = enabled.then(|| SourcePhase::new(self.period));
        self
    }
    /// Observe each newest image seen by the stream, including images replaced
    /// before a claim. Re-reading the same captured timestamp is deduplicated.
    pub fn observe_source(&mut self, presented: Instant) {
        if let Some(phase) = &mut self.source_phase {
            phase.observe(presented);
        }
    }
    /// Turn source-phase learning on or off for the capture that is open now;
    /// a change starts it from scratch, the same state keeps what was learned.
    pub fn set_source_phase(&mut self, enabled: bool) {
        if enabled != self.source_phase.is_some() {
            self.source_phase = enabled.then(|| SourcePhase::new(self.nominal_period));
        }
    }
    /// The source's mean frame interval over its recent frames. Whether it is
    /// faster than the stream follows its rate, not its median interval: a
    /// 240 Hz virtual display alternating between one and two refreshes per
    /// picture has an 8 ms median at about 160 frames a second. Judged by the
    /// median, it refilled credit 1% fast, so claims ran at 121 a second off
    /// the source's arrivals and each took a picture up to 4 ms old.
    pub fn observe_source_rate(&mut self, mean_interval: Option<Duration>) {
        self.source_rate = mean_interval;
    }
    /// The source's mean frame interval over about a second. A limited game
    /// that hitched presents its next frames early to catch up: going by its
    /// recent rate alone, those frames waited up to 13 ms for slots. Going by
    /// this alone, a 60 fps game waited for them for five seconds after a menu
    /// at 300 fps (`follow_source_rate`).
    pub fn observe_sustained_rate(&mut self, mean_interval: Option<Duration>) {
        self.sustained = mean_interval;
    }
    /// When the source's latest picture was first captured, and the picture
    /// interval nearly all recent pictures arrived within
    /// (`Freshness::picture_start`, `Freshness::late_picture_interval`). A
    /// prediction counts from the picture's first capture: from a second
    /// composition of the same picture, 1 ms later, it expected the next frame
    /// 1 ms late. A claim waiting for the next picture keeps waiting until the
    /// late interval, at most a quarter period past the median: a 120 Hz
    /// game's frames under VRR came 7.3 to 9.3 ms apart, so a wait that gave up
    /// 1 ms after the median prediction still took 0.5-2 % of frames 8 ms old.
    pub fn observe_picture(&mut self, start: Option<Instant>, late: Option<Duration>) {
        self.picture = start;
        self.late_picture = late;
    }
    /// Capture recovery or replacement invalidates the learned source phase.
    pub fn reset_source_phase(&mut self) {
        self.clock = None;
        self.arrivals.clear();
        if self.source_phase.is_some() {
            self.source_phase = Some(SourcePhase::new(self.nominal_period));
        }
    }
    /// Credit refills slightly faster than the stream rate. A source at exactly
    /// the stream rate refills what each claim spends, so a deficit left by a
    /// startup burst would otherwise delay every following claim for the rest
    /// of the session; with the margin it is repaid within about a second.
    /// A faster source always has a frame for the next slot, so it refills at
    /// exactly the stream rate: with the margin, a 240 Hz display streamed at
    /// 120 fps was claimed 121.2 times a second.
    const REFILL: f64 = 1.01;
    fn credit(&self, now: Instant) -> f64 {
        let refill = if self.arriving() {
            // What the fastest source that still counts as no faster spends.
            1. / Self::SURPLUS
        } else if self.faster || self.phase_locked {
            1.
        } else {
            Self::REFILL
        };
        let earned = now.saturating_duration_since(self.credit_at).as_secs_f64() * refill
            / self.period.as_secs_f64();
        (self.credit + earned).min(self.bank())
    }
    fn bank(&self) -> f64 {
        if self.arriving() {
            Self::ARRIVAL_CAP
        } else if self.fixed_refresh && !self.phase_locked {
            Self::CATCH_UP_CAP
        } else {
            Self::CREDIT_CAP
        }
    }
    /// The most pictures `arrivals` keeps.
    const ARRIVALS: usize = 128;
    /// Whether the source's pictures go out as they arrive.
    fn arriving(&self) -> bool {
        self.surplus == Some(false) && !self.phase_locked
    }
    /// Whether the source keeps presenting faster than the stream: its recent
    /// pictures do, and either those of the last second as well, or it has used
    /// up its credit since. It is then claimed on the clock.
    fn follow_source_rate(&mut self, now: Instant, new_picture: bool) {
        let credit = self.credit(now);
        // It has to wait for credit, and not only to keep its distance.
        let out = self.allowed_at(now) > self.spaced_at(now, Self::ARRIVAL_SPACING).max(now);
        self.overrun |= new_picture && self.arriving() && out;
        let faster = self.surplus == Some(true);
        let limit = self
            .period
            .mul_f64(if faster { 0.99 } else { Self::SURPLUS });
        let recent = self.source_rate.is_none_or(|recent| recent < limit);
        self.overrun &= recent;
        let surplus = self
            .sustained
            .map(|sustained| recent && (sustained < limit || self.overrun));
        if surplus != self.surplus {
            // Refill and bank follow the state. The clock spends a frame's
            // credit each period, so what it leaves is no debt of a source that
            // is no faster: a game after a menu at 144 fps paid it off with 12 ms
            // a frame, for half a second.
            self.credit = if faster {
                credit.max(1. + Self::CLAIM_CREDIT)
            } else {
                credit
            };
            self.credit_at = now;
            self.surplus = surplus;
        }
        if self.surplus != Some(true) || self.phase_locked {
            self.clock = None;
        } else if self.clock.is_none() {
            let mut clock = SourceClock {
                due: now,
                period: self.period,
                slots: if self.fixed_refresh {
                    Slots::Started
                } else {
                    Slots::Settled
                },
                met: false,
            };
            if self.fixed_refresh && self.arrivals.len() > SourceClock::TRIED && !self.paused(now) {
                // Where the pictures so far came: started on the beat of the one
                // that is there, which may be another window's, a 60 fps game
                // beside a chat waited 8 ms and lost a frame each time. They
                // settle on the pictures that follow: a game that starts at
                // another rate has a beat of its own, and held to the one before
                // it, its pictures were late for half a second.
                clock.place(&self.arrivals);
                self.arrivals.clear();
            } else if self
                .last_claim
                .is_some_and(|last| now < last + self.period / 2)
            {
                // On the beat of the picture that is there: the latest claim may
                // have waited for credit.
                clock.due = now + self.period;
            }
            self.clock = Some(clock);
        }
    }
    /// Whether the source paused before the picture that comes at `now`: even a
    /// display that shows some pictures a refresh longer has none for two of the
    /// source's intervals.
    fn paused(&self, now: Instant) -> bool {
        let pause = self.half_interval() * 4;
        (self.arrivals.back()).is_some_and(|last| now - *last > pause)
    }
    /// Half the time between two pictures of a faster source: one that comes
    /// this long before a slot is as close to it as the next one will be.
    fn half_interval(&self) -> Duration {
        self.sustained.unwrap_or(self.period).min(self.period) / 2
    }
    /// A claim needs this much credit. A frame at the stream rate that arrives
    /// a little before the previous claim's slot (because that claim was itself
    /// late) is claimed at once; waiting would carry the lateness into every
    /// following frame. Each claim still costs a whole frame of credit.
    const CLAIM_CREDIT: f64 = 7. / 8.;
    /// How long after its latest predicted present a frame the claim waits
    /// for gets to be noticed, even when that runs past the prediction budget.
    /// Cut off at the budget, a frame due just before it was noticed just
    /// after: the claim waited the whole budget, then took the frame one
    /// source interval old, and each such claim set the next budget one period
    /// later, so the miss repeated. A missed prediction holds a frame at most
    /// this long past the budget, plus the late picture interval's lead over
    /// the median (`observe_picture`), at most a quarter period.
    pub(super) const PREDICTED_NOTICE: Duration = Duration::from_millis(1);
    /// Another window's change this soon after a picture's first capture came
    /// with it, in the same composition or the one right after.
    const RECAPTURE: Duration = Duration::from_millis(2);
    /// The least time between two claims of a source no faster than the stream,
    /// in periods. Under half of one: a 60 fps game on a 120 Hz display that
    /// misses a refresh has its next frame come at the one after it.
    const ARRIVAL_SPACING: f64 = 0.45;
    /// The earliest instant the source's next picture may be claimed.
    pub fn allowed_at(&self, now: Instant) -> Instant {
        self.funded_at(now, Self::CLAIM_CREDIT)
    }
    fn spaced_at(&self, now: Instant, periods: f64) -> Instant {
        self.last_claim
            .map_or(now, |claim| claim + self.period.mul_f64(periods))
    }
    /// When a claim that needs `credit` may be made, at the latest claim's
    /// distance or later. Credit is what keeps the stream to its rate. Held
    /// tight for every source, it had a game that caught up after a hitch wait
    /// up to 15 ms with each frame, for seconds.
    fn funded_at(&self, now: Instant, credit: f64) -> Instant {
        let spacing = if self.arriving() || self.clock.is_some() {
            self.spacing.min(Self::ARRIVAL_SPACING)
        } else {
            self.spacing
        };
        let spaced = self.spaced_at(now, spacing);
        if let Some(clock) = &self.clock {
            let slot = if self.fixed_refresh {
                clock.due
            } else {
                clock.due - self.half_interval()
            };
            return spaced.max(slot).max(now);
        }
        let short = (credit - self.credit(now)).max(0.);
        spaced.max(now + self.period.mul_f64(short))
    }
    /// The first capture of the picture `presented` belongs to, and when the
    /// next picture is due at the latest, by the late interval at most a
    /// quarter period past the median (`observe_picture`).
    fn picture_due(&self, presented: Instant, interval: Duration) -> (Instant, Instant) {
        // Count from the first capture of the picture `presented` belongs
        // to. A start after it is a newer capture this claim has not seen.
        let since = self
            .picture
            .filter(|start| {
                *start <= presented
                    && (self.extends || presented.duration_since(*start) < interval / 2)
            })
            .unwrap_or(presented);
        // A late picture interval that is both at least 1.5x the median and
        // nearly a whole stream period (e.g. an 8.33 ms skipped refresh on a
        // 240 Hz display at 120 fps, or 16.67 ms on 120 Hz at 60 fps) is a
        // skipped display refresh rather than a split median or render jitter:
        // waiting partway into an empty refresh cannot catch the skipped frame
        // and only stretches the held frame into a `late` gap.
        let late = since
            + self
                .late_picture
                .filter(|late| {
                    !(*late >= interval + interval / 2 && *late >= self.period.mul_f64(0.875))
                })
                .map_or(interval, |late| {
                    late.clamp(interval, interval + self.period / 4)
                });
        (since, late)
    }
    /// How long after its present a capture reaches the claim: the longest
    /// of the latest 32 captures' first decisions plus a small jitter margin, at
    /// least `PREDICTED_NOTICE` and at most a quarter period. The quarter period
    /// wins where it is the shorter, above 250 fps: `clamp` would panic there.
    pub(super) fn notice(&self) -> Duration {
        let longest = self.notices.iter().copied().max().unwrap_or_default();
        (longest + Duration::from_micros(750))
            .max(Self::PREDICTED_NOTICE)
            .min(self.period / 4)
    }
    /// Effective picture timestamp for stepped-slot classification: when `Freshness` marks the
    /// capture as extending an earlier focus picture (`self.extends`), carrying no new desktop
    /// pixels (`!desktop_updated`), or duplicating the same composition within the picture merge
    /// window (`half_cycle.max(2 ms)`), use the validated picture start instead of the secondary
    /// composition timestamp.
    fn effective_presented(
        &self,
        presented: Instant,
        half_cycle: Option<Duration>,
        desktop_updated: bool,
    ) -> Instant {
        let duplicate_window = half_cycle
            .unwrap_or(Duration::ZERO)
            .max(Duration::from_millis(2));
        self.picture
            .filter(|start| {
                *start <= presented
                    && (self.extends
                        || !desktop_updated
                        || presented.duration_since(*start) < duplicate_window)
            })
            .unwrap_or(presented)
    }
    /// When Phase Lock requests a discrete picture step (so `self.period` exceeds the nominal
    /// stream period by more than half a source cycle), returns the intended target source slot
    /// (`claimed_presented + self.period`) and half a source cycle, independently of whether
    /// `SourcePhase` currently has a learned center or multiple > 1.
    fn stepped_target(&self, source_interval: Option<Duration>) -> Option<(Instant, Duration)> {
        let prev = self.claimed_presented?;
        let extra = self.period.saturating_sub(self.nominal_period);
        let cycle = self
            .phase_step
            .or_else(|| {
                self.source_phase
                    .as_ref()
                    .filter(|phase| phase.multiple > 1)
                    .map(|phase| Duration::from_nanos(phase.cycle_ns()))
            })
            .or_else(|| {
                let inferred = source_interval
                    .filter(|&i| i > Duration::ZERO && i < self.nominal_period.mul_f64(0.90))
                    .or(self.last_source_cycle)?;
                // A discrete step exceeding 0.55 nominal periods cannot be a single 2x picture
                // (max 0.50); it is a 2-picture step on a 3x source, so cap inferred cycle to
                // `extra / 2` in case a stale median (e.g. 90 Hz during 180 Hz recovery) inflated it.
                Some(if extra > self.nominal_period.mul_f64(0.55) {
                    inferred.min(extra / 2)
                } else {
                    inferred
                })
            });
        let (half_cycle, stepped) = match cycle {
            Some(c) => {
                let half = c / 2;
                (half, self.period > self.nominal_period + half)
            }
            None => {
                // Without any observed source cadence yet, keep tolerance at most half of a 3x
                // picture so a +2 picture step cannot misclassify the preceding picture.
                let half = (extra / 4).min(self.nominal_period / 6);
                (half, self.phase_locked && extra > self.nominal_period / 8)
            }
        };
        stepped.then_some((prev + self.period, half_cycle))
    }
    /// Decide for the newest unclaimed frame, presented at `presented`, given
    /// the source's recent frame interval as seen by the capture worker.
    pub fn decide(
        &mut self,
        now: Instant,
        presented: Instant,
        source_interval: Option<Duration>,
    ) -> Pace {
        self.decide_capture(now, presented, source_interval, true)
    }

    /// A pointer update on an already encoded desktop can take the next
    /// frame's slot just before a capped game presents. Give that
    /// picture a chance to replace it, even when another cursor publication
    /// wakes the stream after credit is available. Anchor the deadline to
    /// the desktop, so more mouse motion cannot extend it on a still screen.
    pub fn decide_composited_cursor(
        &mut self,
        now: Instant,
        presented: Instant,
        source_interval: Option<Duration>,
        display_hz: Option<u32>,
    ) -> Pace {
        let pace = self.decide_capture(now, presented, source_interval, false);
        if self.prediction
            && !self.phase_locked
            && let Some(start) = self.picture
            && self.claimed_picture == Some(start)
            && start < presented
            && let Some(interval) = source_interval
        {
            if interval.abs_diff(self.period) <= self.period / 8 {
                // A capped game can miss one refresh and catch up on the next
                // (25 ms then 8.33 ms at 60 fps on 120 Hz). Sending the old
                // desktop with just the pointer at median + 1 ms spends a whole
                // claim, which a 1:1 source repays at only 1% per picture. When
                // at least two refreshes fit, cover one extra refresh. A new
                // desktop interrupts this wait and carries the current pointer.
                let next = display_hz
                    .filter(|&hz| hz > 0)
                    .map(|hz| Duration::from_secs(1) / hz)
                    .filter(|&refresh| refresh <= self.period / 2)
                    .map_or(interval, |refresh| interval.max(self.period + refresh));
                let due = start + next + Self::PREDICTED_NOTICE.min(self.period / 4);
                if now < due {
                    return match pace {
                        Pace::WaitUntil(later) if later > due => pace,
                        _ => Pace::WaitUntil(due),
                    };
                }
            } else if interval > self.period + self.period / 8 && interval <= self.period * 4 {
                // Below the stream rate (e.g. a 60–105 fps game on a 120 fps
                // stream), an early cursor-only claim can still finish its
                // spacing lock before the next desktop picture arrives. Inside
                // the final stream period before the predicted picture, claiming
                // a cursor-only duplicate arms the 0.75 * period spacing lock
                // and delays the real game frame. Hold only inside that
                // collision window; a real picture interrupts the wait
                // immediately, and a stopped game still flushes cleanly at due.
                let predicted = start + interval;
                let notice = Self::PREDICTED_NOTICE.min(self.period / 4);
                let due = predicted + notice;
                let spacing = self.period.mul_f64(self.spacing);
                let earliest = match pace {
                    Pace::WaitUntil(later) if later > now => later,
                    _ => now,
                };
                if earliest + spacing + notice > predicted && now < due {
                    return match pace {
                        Pace::WaitUntil(later) if later > due => pace,
                        _ => Pace::WaitUntil(due),
                    };
                }
            }
        }
        pace
    }

    /// Like [`Self::decide`], with the capture's desktop update flag. A pointer-only
    /// acquisition can share the previous picture's start and still carry new motion.
    pub fn decide_capture(
        &mut self,
        now: Instant,
        presented: Instant,
        source_interval: Option<Duration>,
        desktop_updated: bool,
    ) -> Pace {
        let threshold = if self.source_phase.is_some() {
            0.90
        } else {
            0.95
        };
        self.faster = self
            .source_rate
            .or(source_interval)
            .is_some_and(|i| i < self.period.mul_f64(threshold))
            && self
                .source_phase
                .as_ref()
                .filter(|phase| phase.count >= 32)
                .is_none_or(|phase| phase.has_surplus());
        // The picture already claimed, captured again: the same composition a
        // second time, another window's update beside the focus window, or a
        // move of the pointer. It counts toward no rate of the source's.
        let claimed = self
            .picture
            .filter(|start| *start <= presented && self.claimed_picture == Some(*start));
        self.follow_source_rate(now, claimed.is_none());
        #[cfg(test)]
        {
            self.last_presented = Some((presented, desktop_updated));
        }
        if let Some(cycle) = self
            .source_phase
            .as_ref()
            .filter(|phase| phase.multiple > 1)
            .map(|phase| Duration::from_nanos(phase.cycle_ns()))
            .or_else(|| {
                source_interval
                    .filter(|&i| i > Duration::ZERO && i < self.nominal_period.mul_f64(0.90))
            })
        {
            self.last_source_cycle = Some(cycle);
        }
        let stepped_target = self.stepped_target(source_interval);
        let picture_presented = self.effective_presented(
            presented,
            stepped_target.map(|(_, half)| half),
            desktop_updated,
        );
        let stepped_earlier =
            stepped_target.is_some_and(|(target, half)| picture_presented + half <= target);
        if self.noticed.is_none_or(|seen| presented > seen) {
            self.noticed = Some(presented);
            // The first capture of a picture, not another composition of it.
            if !self.extends && self.picture.is_none_or(|start| start >= presented) {
                // After a pause it goes on at another beat, and missed slots
                // start over from this picture. Left in place, those of a 120 fps
                // game with a hitch every half second were behind its pictures
                // half the time.
                if self.paused(now) {
                    self.arrivals.clear();
                    if let Some(clock) = self.clock.as_mut().filter(|_| self.fixed_refresh) {
                        clock.due = clock.due.max(now);
                        clock.slots = Slots::Started;
                    }
                }
                if self.arrivals.len() == Self::ARRIVALS {
                    self.arrivals.pop_front();
                }
                self.arrivals.push_back(now);
            }
            // Ignore sleep-induced ages from an earlier-cycle picture during a discrete Phase
            // Lock step so they do not inflate the WGC notice allowance on subsequent polls.
            if !stepped_earlier {
                self.notices[self.notice_next] = now.saturating_duration_since(presented);
                self.notice_next = (self.notice_next + 1) % self.notices.len();
            }
        }
        // What comes on top of the source's own pictures leaves the next one
        // its credit. A move of the pointer keeps a period's distance and
        // leaves most of the bank: during a hitch, the moves used up the
        // credit of the frames that followed it. One that brings a picture not
        // claimed yet goes out as that.
        let allowed = if claimed.is_none() {
            self.allowed_at(now)
        } else if !desktop_updated && !self.phase_locked {
            let reserve = if self.arriving() {
                Self::ARRIVAL_CAP - 2.
            } else {
                0.
            };
            self.funded_at(now, reserve + Self::CLAIM_CREDIT)
                .max(self.spaced_at(now, 1.))
        } else if self.arriving() {
            self.funded_at(now, 1. + Self::CLAIM_CREDIT)
        } else {
            self.allowed_at(now)
        };
        // Claimed as a new picture, the first two showed the game's frame twice
        // and the next claim skipped one. While the source runs, another
        // window's own update goes out a period after the latest claim on a
        // fixed refresh where the next picture finds the slot after it open:
        // beside a 60 fps game, a video moves at the 120 fps of its stream. The
        // others wait like an unchanged picture, unless the next one comes
        // first. Without labels only WGC's second captures are known to be
        // repeats: a driver's can be the frame the first one came too early
        // for, and above 240 fps the next frame comes as soon as they do.
        // `decide_composited_cursor` has the pointer's own rule.
        let second = self.source_phase.is_some() && self.period > Self::RECAPTURE * 2;
        let repeat = desktop_updated && (self.extends || second);
        if let Some(start) = claimed.filter(|_| repeat) {
            let own = presented.duration_since(start) >= Self::RECAPTURE;
            let slot = self.spaced_at(now, 1.).max(allowed);
            let next = source_interval
                .filter(|interval| *interval <= self.hold)
                .map(|interval| start + interval);
            let fits = next.is_none_or(|next| {
                let open = slot + self.period.mul_f64(self.spacing) + Self::PREDICTED_NOTICE;
                self.fixed_refresh && own && open <= next
            });
            let due = if fits {
                slot
            } else {
                self.last_claim
                    .map_or(allowed, |last| allowed.max(last + self.hold))
            };
            return if now >= due {
                Pace::Claim
            } else {
                Pace::WaitUntil(due)
            };
        }
        // A display that follows the stream shows each picture when it comes, so
        // an even motion needs pictures sent as fresh as the game drew them, not
        // even slots: the picture closest to a slot goes out as it arrives. One
        // that is closer to none waits for the next, and goes out if that is
        // overdue. On credit, a 90 fps game at 60 fps went out 3 ms old
        // on average and up to 8 ms.
        if let Some(clock) = self.clock.as_ref().filter(|_| !self.fixed_refresh) {
            let half = self.half_interval();
            let arrived = self.arrivals.back().copied().unwrap_or(now);
            let due = if claimed.is_none() && arrived + half >= clock.due {
                allowed
            } else {
                let since = claimed.unwrap_or(presented);
                allowed.max(clock.due).max(since + half * 4)
            };
            return if now >= due {
                Pace::Claim
            } else {
                Pace::WaitUntil(due)
            };
        }
        // On a fixed refresh the slot decides, or a picture that should have come
        // before it. A source no faster than the stream has no fresher picture to
        // wait for, however close its last few came.
        if self.clock.is_some() || (self.arriving() && claimed.is_none()) {
            let interval = self.half_interval() * 2;
            let due = match (&self.clock, self.arrivals.back()) {
                (Some(clock), Some(last)) if clock.awaits(*last, interval) => {
                    allowed.max(clock.due + self.period.mul_f64(SourceClock::LATE))
                }
                _ => allowed,
            };
            return if now >= due {
                Pace::Claim
            } else {
                Pace::WaitUntil(due)
            };
        }
        if let Some(phase) = &mut self.source_phase {
            let limit = source_interval.map_or(1, |interval| {
                let interval = interval.as_nanos().max(1);
                ((u128::from(phase.period_ns) + interval / 2) / interval).clamp(1, 4) as u64
            });
            phase.limit_to(limit, now);
        }
        // Once the intended stepped source picture arrives (`stepped_target` satisfied), never let
        // either source-phase or ordinary arrival prediction extend the wait past `allowed` to the
        // following picture: claim now if funded, or wait only until `allowed`.
        if let Some((target, half)) = stepped_target
            && picture_presented + half > target
        {
            return if now >= allowed {
                Pace::Claim
            } else {
                Pace::WaitUntil(allowed)
            };
        }
        if let Some(phase) = &self.source_phase
            && phase.learned()
            && let Some(center) = phase.center
            && (phase.multiple > 1 || stepped_target.is_none())
        {
            let cycle = u128::from(phase.cycle_ns());
            let phase_presented = if stepped_target.is_some() {
                picture_presented
            } else {
                presented
            };
            let offset = phase.offset(phase_presented);
            let mut advance = (u128::from(center) + cycle - u128::from(offset)) % cycle;
            // A capture near the learned phase belongs to that update, even
            // when jitter puts it just before the center. Its next update is
            // one cycle later; an old extra composition must not skip this wait.
            if advance <= u128::from(phase.radius_ns()) {
                advance += cycle;
            }
            let mut next = phase_presented + Duration::from_nanos(advance as u64);
            // A compositor update can arrive half a stream period late.
            // Keep the fallback anchored to this capture, not the polling time.
            // With several updates a period, half a cycle late (a missed
            // refresh of a display at twice the source's rate) is the most:
            // later than that, it is the next update.
            let recent_miss = phase.missed.is_some_and(|missed| {
                now.saturating_duration_since(missed) <= SourcePhase::MISS_HOLD
            });
            let detection = if phase.multiple > 1 {
                Duration::from_nanos(phase.cycle_ns() / 2) + Self::PREDICTED_NOTICE
            } else {
                self.period / 2 + Duration::from_micros(500)
            };
            // Only let this block apply stepped-slot waiting when `phase.multiple > 1`; if the
            // learned-phase gate falls through (e.g. during a source-rate transition where the
            // learned multiple lags `PhaseSync`), the unified stepped-target guard below still
            // protects the intended stepped slot.
            let (step_target, step_half) = if phase.multiple > 1 {
                (
                    stepped_target.map(|(target, _)| target),
                    stepped_target.map_or(Duration::from_nanos(phase.cycle_ns() / 2), |(_, h)| h),
                )
            } else {
                (None, Duration::from_nanos(phase.cycle_ns() / 2))
            };
            let matches_slot =
                step_target.is_none_or(|target| picture_presented + step_half > target);
            // The update this capture waits for is the first one due once the
            // claim is allowed; an earlier one, if it comes, is decided on its
            // own. Waiting for one due before then (a 120 Hz game's frame
            // 1.3 ms early, just outside the radius, or a game falling to
            // 60 Hz) took the capture 10-14 ms old at that update's fallback,
            // just before the game's next frame was noticed. One whose late
            // window has passed was missed: the capture is claimed.
            // During a discrete Phase Lock step, an earlier-cycle capture
            // (`!matches_slot`) waits for the intended stepped slot (`target`),
            // never advancing past `target` just because `now` (and thus
            // `allowed`) crosses `target` while the stepped frame is still
            // inside its notice window.
            if let Some(target) = step_target.filter(|_| !matches_slot) {
                if let Some(floor) = target.checked_sub(step_half)
                    && next <= floor
                {
                    let deficit = floor.duration_since(next).as_nanos();
                    let steps = deficit / cycle + 1;
                    next += Duration::from_nanos(
                        steps.saturating_mul(cycle).min(u64::MAX as u128) as u64
                    );
                }
            } else if phase.multiple > 1 {
                while next < allowed && now < next + detection {
                    next += Duration::from_nanos(phase.cycle_ns());
                }
            }
            // A source updating several times a period: an in-phase capture's
            // next update is at least a cycle less a radius away, and the
            // slack stays a radius short of that. Past it (a 240 Hz source at
            // 60 fps), a fresh in-phase capture waited for the next one, and
            // every claim ran a cycle late. Up to it, an update half a 120 Hz
            // game's cycle off its phase (another window's on the 240 Hz
            // display's other refresh) waits for the game's next frame, which
            // came 4.1 to 5.3 ms later: a quarter period was too short.
            let slack = if phase.multiple > 1 {
                Duration::from_nanos(phase.cycle_ns().saturating_sub(2 * phase.radius_ns()))
            } else {
                self.period / 4 + Duration::from_micros(500)
            };
            // An in-phase capture of a source updating several times a period
            // is that update, claimed once allowed: noticed later than about
            // two radii after it, it waited for the next update, noticed as
            // late, and so on to the bound (a 240 Hz game at 120 fps noticed
            // 0.9-1.5 ms late: 88-105 claims a second, p95 age 4.3-5.8 ms).
            let slot_anchor = step_target.map_or(allowed, |target| target.max(allowed));
            let in_phase = phase.multiple > 1
                && phase.distance(offset, center) <= phase.radius_ns()
                && matches_slot;
            let step_notice = self.notice().max(Self::PREDICTED_NOTICE);
            let step_deadline = step_target
                .filter(|_| !matches_slot)
                .map(|target| target + step_half + step_notice);
            let wait_until =
                step_deadline.map_or(next + detection, |step_dl| (next + detection).max(step_dl));
            if wait_until > allowed && next <= slot_anchor + slack {
                // A new picture can precede the learned phase. Waiting for
                // another composition must not stretch delivery to 1.5 periods.
                // With several updates a period, an update due right at that
                // bound still gets `PREDICTED_NOTICE` to be noticed in: a
                // 120 Hz game frame that missed one 240 Hz refresh came at
                // exactly 1.25 periods, and a cut there took the frame before
                // it, 12.5 ms old. At one update a period the notice only
                // delayed stale claims: a 60 Hz game frame that misses a
                // 120 Hz refresh comes half a period late.
                let (notice, max_hold) = if step_deadline.is_some() {
                    (Duration::ZERO, self.period / 4)
                } else if phase.multiple == 2 && !recent_miss {
                    let notice = Self::PREDICTED_NOTICE.min(self.period / 5);
                    (notice, self.period / 5 - notice)
                } else if phase.multiple > 1 {
                    (Self::PREDICTED_NOTICE, self.period / 4)
                } else {
                    (Duration::ZERO, self.period / 4)
                };
                let bound = self.last_claim.map(|last| last + self.period + max_hold);
                let mut deadline = bound
                    .filter(|bound| *bound + notice < wait_until)
                    .map_or(wait_until, |bound| bound + notice);
                // With several updates a period, the wait ends where the
                // picture interval's would (below), given as long as recent
                // captures took to be noticed: to the bound, a game's frame
                // before a 30 ms hitch or a pause was held for an update that
                // did not come and claimed 14 ms old, against 9.6 ms. A game
                // whose frame missed a refresh within `MISS_HOLD` waits to the
                // bound, where its late frames come: cut where the picture
                // interval's would, one claim in 13 took the frame before,
                // 9.5 ms old, when the game missed every 13th refresh.
                if phase.multiple > 1
                    && let Some(interval) = source_interval
                    && phase.missed.is_none_or(|missed| {
                        now.saturating_duration_since(missed) > SourcePhase::MISS_HOLD
                    })
                {
                    let (_, late) = self.picture_due(presented, interval);
                    let notice_cap = if let Some(target) = step_target.filter(|_| !matches_slot) {
                        // Anchor a stepped earlier-cycle wait to the intended stepped target's
                        // bounded half-cycle + measured notice window (as well as `next`/`late`)
                        // so neither a late anchor nor jitter on the intended picture cuts the
                        // wait short.
                        (target + step_half + step_notice)
                            .max(next + self.notice())
                            .max(late + self.notice())
                    } else {
                        (allowed + self.period / 4 + Duration::from_micros(500))
                            .max(late + self.notice())
                    };
                    deadline = deadline.min(notice_cap);
                }
                // A capture just early of the radius (up to half a radius
                // more) is most likely that update come early: it waits only
                // to the phase center and a notice. Second compositions pull
                // the learned center late, and a jittery 120 Hz game's frame
                // 1.2-1.8 ms early waited for itself to the bound, claimed
                // 6.6 ms old with 21.8 ms gaps. Widening `in_phase` instead
                // took other windows' updates just before game frames.
                if phase.multiple > 1 && now >= allowed && matches_slot {
                    let early = (u128::from(center) + cycle - u128::from(offset)) % cycle;
                    let radius = u128::from(phase.radius_ns());
                    if early > radius && early <= radius + radius / 2 {
                        deadline = deadline
                            .min(presented + Duration::from_nanos(early as u64) + self.notice());
                    }
                }
                // Kept until `claimed_capture`: the decision that claims
                // can come from a later capture, or skip this wait.
                if let Some(bound) =
                    bound.filter(|bound| notice > Duration::ZERO && deadline > *bound)
                {
                    self.notice_bound = Some(bound);
                }
                // Only an update predicted before the deadline is worth the
                // wait: a fresh frame a missed refresh made late (2 to 5 ms on
                // a 240 or 360 Hz display) was held to the deadline, then
                // claimed anyway.
                if !(in_phase && now >= allowed)
                    && now < deadline
                    && deadline > allowed
                    && next < deadline
                {
                    return Pace::WaitUntil(deadline);
                }
            }
        }
        // Carry discrete Phase Lock stepped-slot protection whenever the learned phase block
        // did not already return a wait (SourcePhase disabled, recovering after
        // reset_source_phase, partially learned at multiple == 1, or falling through during a
        // source-rate transition): hold an earlier-cycle picture until the intended stepped
        // target's bounded notice deadline.
        if let Some((target, half)) = stepped_target
            && picture_presented + half <= target
        {
            let mut deadline = target + half + self.notice().max(Self::PREDICTED_NOTICE);
            if let Some(last) = self.last_claim {
                deadline = deadline.min(last + self.period + self.period / 4);
            }
            if now < deadline && deadline > allowed {
                return Pace::WaitUntil(deadline);
            }
        }
        if let Some((_, until)) = self
            .gave_way
            .filter(|(picture, until)| *picture == presented && now < *until)
        {
            return Pace::WaitUntil(until);
        }
        if now >= allowed {
            return Pace::Claim;
        }
        if let Some(next) = source_interval
            .and_then(|interval| self.gives_way(now, presented, interval))
            .filter(|next| *next > allowed)
        {
            self.gave_way = Some((presented, next));
            return Pace::WaitUntil(next);
        }
        // A 1:1 source has no surplus pictures to wait for.
        if self.prediction
            && let Some(interval) = source_interval.filter(|interval| {
                *interval >= self.prediction_floor && *interval <= self.period * 4
            })
            && (interval < self.period.mul_f64(0.875)
                || self
                    .source_rate
                    .is_none_or(|rate| rate < self.period.mul_f64(0.90)))
        {
            let (since, late) = self.picture_due(presented, interval);
            let next = since + interval;
            let slack = self.period / 4 + Duration::from_micros(500);
            // `next` is when Windows will present the fresher frame; the
            // capture worker notices it up to a detection delay later, which
            // can reach a millisecond with a polled capture. A frame presented
            // just before the claim is allowed may still arrive after it.
            let detection = self.period / 4;
            if late + detection > allowed && next <= allowed + slack {
                // Detection shares the prediction budget: adding it after
                // the latest expected arrival held an available frame for
                // another quarter-period when that prediction was missed.
                // A frame due at the end of the budget still gets
                // `PREDICTED_NOTICE` to be noticed in.
                let noticed = late + Self::PREDICTED_NOTICE;
                return Pace::WaitUntil((late + detection).min((allowed + slack).max(noticed)));
            }
        }
        Pace::WaitUntil(allowed)
    }
    /// Records a claim at `now` for the capture last decided on.
    #[cfg(test)]
    pub(crate) fn claimed(&mut self, now: Instant) {
        let (presented, desktop_updated) = self.last_presented.take().unwrap_or((now, true));
        self.claimed_capture(now, presented, now, desktop_updated);
    }

    /// Records a claim at `now` for a desktop-updated capture presented at `presented`.
    #[cfg(test)]
    pub(crate) fn claimed_at(&mut self, now: Instant, presented: Instant) {
        self.claimed_capture(now, presented, now, true);
    }

    /// Records a claim at `now` for the actual capture presented at `presented` with its
    /// `desktop_updated` flag, so both pacing bypasses (IDR/rebuild) and pointer-only DDX
    /// updates anchor the next Phase Lock discrete step to the underlying desktop picture.
    /// `ready` is when the host had it, which the clock aligns to.
    pub fn claimed_capture(
        &mut self,
        now: Instant,
        presented: Instant,
        ready: Instant,
        desktop_updated: bool,
    ) {
        // A keyframe the client asked for goes out at once. Well before the
        // clock's slot it leaves it in place: moved on, the slot left the next
        // frame nearly two periods behind the keyframe.
        if let Some(clock) = &mut self.clock
            && clock.due.saturating_duration_since(now) <= self.period / 2
        {
            // The loop may have been busy when the picture came.
            let mut arrived = ready;
            if let Some(noticed) = self.arrivals.back_mut() {
                *noticed = ready.min(*noticed);
                arrived = *noticed;
            }
            if !self.fixed_refresh {
                // Towards the pictures that go out: with the slots midway between
                // two pictures of a game at twice the stream's rate, the choice
                // between the two would flicker.
                clock.taken(now, -signed_slack_ns(clock.due, now));
            } else if self.arrivals.len() > SourceClock::TRIED {
                clock.taken(now, clock.youngest(&self.arrivals));
                clock.met = clock.meets(&self.arrivals);
                clock.slots = Slots::Settled;
            } else if clock.slots == Slots::Started {
                clock.taken(now, clock.clear_of(arrived));
            } else {
                clock.taken(now, 0);
            }
        }
        // The picture of the newest capture, which every claim encodes.
        let half_cycle = self.phase_step.or(self.last_source_cycle).map(|c| c / 2);
        self.claimed_picture = self.picture;
        #[cfg(test)]
        {
            self.last_presented = None;
        }
        self.claimed_presented =
            Some(self.effective_presented(presented, half_cycle, desktop_updated));
        self.credit = (self.credit(now) - 1.).max(-1.);
        self.credit_at = now;
        // A claim that waited past the phase bound into the notice spaces the
        // next one from the bound: spaced from the claim, a missed update (a
        // 120 Hz game frame that missed a 120 Hz refresh comes a whole update
        // late) also held the game's next frame on its cadence, and each miss
        // cost two claims.
        self.last_claim = Some(
            self.notice_bound
                .take()
                .filter(|bound| now > *bound)
                .map_or(now, |bound| {
                    now.checked_sub(Self::PREDICTED_NOTICE)
                        .map_or(bound, |early| bound.max(early))
                }),
        );
    }
}
/// When arrival pacing encodes an unchanged picture again for a keyframe or
/// reference invalidation the client asked for, no later than the picture's
/// next resend at `resend`. A moving source's next new picture carries it: the
/// picture is held for two stream periods or one and a half of the source's
/// own frame intervals after it was presented, whichever is longer, which
/// leaves room for uneven frame times and capture detection. A picture already
/// unchanged that long (a still or slow screen) is encoded again at once.
/// Encoding a moving picture again at once sent an extra keyframe and delayed
/// the game's next frame behind it.
pub fn reencode_at(
    presented: Instant,
    period: Duration,
    source_interval: Option<Duration>,
    resend: Instant,
) -> Instant {
    let hold = (period * 2).max(source_interval.unwrap_or(period).mul_f64(1.5));
    (presented + hold).min(resend)
}

/// Whether claims wait for the capture's learned phase, for the backend that
/// opened. Only WGC's frames arrive on a composition beat the wait can align
/// with: Rubylight's display driver pushes every composed frame, and a wait for
/// the next one under GPU load held claims up to 1.25 periods. Capture `auto`
/// is planned as WGC before it opens, so the plan cannot decide this.
/// `frame_pacing_source_phase` set either way wins.
pub fn source_phase(config: &Config, backend: &str) -> bool {
    config.boolean("frame_pacing_source_phase", backend == "wgc")
}

#[cfg(test)]
mod grid_phase_tests {
    use super::*;

    fn percentile_ns(sorted: &[u64], num: usize, den: usize) -> u64 {
        let idx = ((sorted.len() - 1) * num) / den;
        sorted[idx]
    }

    #[test]
    fn fixed_grid_sustains_tight_pacing_on_59_997_fps_480hz_wgc_without_immediate_collapse() {
        // Reproduces VirtualGIT20's 59.997 FPS game on a 480 Hz WGC virtual display:
        // 480 Hz composition ticks (2.083 ms) produce 14.58 / 16.67 / 18.75 ms
        // quantized present intervals, plus 0.35-1.80 ms WGC acquire delay and
        // +833 ns/frame drift against a 60.000 Hz stream grid with limit_static_rate=true.
        const PERIOD_NS: u64 = 16_666_667;
        const REFRESH_480_NS: u64 = 2_083_333;
        const FRAME_COUNT: usize = 1_500;
        const WARMUP: usize = 120;
        const HICCUP_AT: usize = 800;

        let period = Duration::from_nanos(PERIOD_NS);
        for initial_offset_us in [0_u64, 4_000, 8_000, 12_000, 15_500] {
            let origin = Instant::now();
            let mut cadence = Cadence::new(origin + period, period, true);
            let mut rng: u64 = 0x5EED_1440_0000_0001 ^ initial_offset_us.wrapping_mul(0x9E37_79B9);
            let mut next_rand = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            };

            let mut last_begin: Option<Instant> = None;
            let mut sub_jitter_ns = Vec::with_capacity(FRAME_COUNT);
            let mut waits_ns = Vec::with_capacity(FRAME_COUNT);
            let mut late_count = 0usize;
            let mut steady_count = 0usize;

            let mut hiccup_ns = 0u64;
            for frame in 0..FRAME_COUNT {
                if frame == HICCUP_AT {
                    // Mid-stream genuine frame stall (> period / 2).
                    hiccup_ns += 24_000_000;
                }
                let ideal_present_ns =
                    (initial_offset_us * 1_000) + (frame as u64) * 16_667_500 + hiccup_ns;
                // Deterministic RTSS wobble (-0.95 ms..+0.95 ms) quantized to 480 Hz.
                let wobble_ns = ((next_rand() % 1_900_001) as i64) - 950_000;
                let wobbled_ns = (ideal_present_ns as i64 + wobble_ns).max(0) as u64;
                let quantized_present_ns =
                    ((wobbled_ns + REFRESH_480_NS / 2) / REFRESH_480_NS) * REFRESH_480_NS;
                // WGC present -> acquired delay in [0.35 ms, 1.80 ms].
                let acquire_delay_ns = 350_000 + (next_rand() % 1_450_001);
                let ready = origin + Duration::from_nanos(quantized_present_ns + acquire_delay_ns);

                let due_before = cadence.deadline();
                let begin = due_before.max(ready);
                cadence.submitted_captured(begin, ready);

                let in_steady = frame >= WARMUP && !(HICCUP_AT..HICCUP_AT + 40).contains(&frame);
                if in_steady {
                    steady_count += 1;
                    if ready > due_before {
                        late_count += 1;
                    }
                    waits_ns.push(begin.saturating_duration_since(ready).as_nanos() as u64);
                    if let Some(prev) = last_begin {
                        let dt_ns = begin.saturating_duration_since(prev).as_nanos() as u64;
                        sub_jitter_ns.push(dt_ns.abs_diff(PERIOD_NS));
                    }
                }
                last_begin = Some(begin);
            }

            sub_jitter_ns.sort_unstable();
            waits_ns.sort_unstable();
            let sub_p95_ns = percentile_ns(&sub_jitter_ns, 95, 100);
            let wait_p50_ns = percentile_ns(&waits_ns, 50, 100);
            assert!(
                sub_p95_ns < 600_000,
                "offset={initial_offset_us}us: submission jitter p95 was {} us (expected < 600 us)",
                sub_p95_ns / 1_000
            );
            assert!(
                (800_000..=3_200_000).contains(&wait_p50_ns),
                "offset={initial_offset_us}us: median acq->sub wait was {} us (expected 800..=3200 us)",
                wait_p50_ns / 1_000
            );
            assert!(
                late_count * 20 < steady_count,
                "offset={initial_offset_us}us: too many late immediate dispatches ({late_count}/{steady_count})"
            );
        }
    }

    #[test]
    fn fixed_grid_recovers_from_late_miss_step_instead_of_trapping_in_black_hole() {
        let period = Duration::from_nanos(16_666_667);
        let origin = Instant::now();
        let mut cadence = Cadence::new(origin + period, period, true);

        // Lock cleanly for 40 frames at 1.0 ms ahead of due.
        let mut ready_ns = 0u64;
        for frame in 0..40_u64 {
            ready_ns = frame * 16_666_667 + 15_666_667;
            let ready = origin + Duration::from_nanos(ready_ns);
            let begin = cadence.deadline().max(ready);
            cadence.submitted_captured(begin, ready);
        }

        // Inject a permanent +2.5 ms arrival step (previously trapped forever in the
        // `captured > due + base_margin` reset black hole).
        let mut recovered_in = None;
        for step in 1..=20_u64 {
            ready_ns += 16_666_667 + if step == 1 { 2_500_000 } else { 0 };
            let ready = origin + Duration::from_nanos(ready_ns);
            let due_before = cadence.deadline();
            let begin = due_before.max(ready);
            cadence.submitted_captured(begin, ready);
            if ready <= due_before && recovered_in.is_none() {
                recovered_in = Some(step);
            }
        }

        let steps = recovered_in.expect("grid phase must slew later and recover from late misses");
        assert!(
            steps <= 8,
            "recovery after +2.5 ms step took {steps} frames (expected <= 8)"
        );
    }

    #[test]
    fn fixed_grid_preserves_phase_lock_precedence() {
        let period = Duration::from_millis(16);
        let origin = Instant::now();
        let mut cadence = Cadence::new(origin, period, true);
        let interval = Duration::from_millis(18);
        cadence.submitted_after(origin, interval);
        assert_eq!(cadence.deadline(), origin + interval);
    }

    #[test]
    fn is_unlocked_sweep_with_fast_returns_and_matches_full_check() {
        let period_ns = 16_666_667_i64;
        let max_iqr = GridPhase::max_iqr_ns(period_ns);
        let max_drift = GridPhase::max_half_drift_ns(period_ns);
        let eval = |samples: &[i64]| -> (bool, bool) {
            let mut phase = GridPhase::new();
            for &s in samples {
                phase.push(s);
            }
            let (chron, n) = phase.ordered();
            let half_drift_ns = GridPhase::half_drift_ns(&chron[..n]);
            let mut sorted = chron;
            sorted[..n].sort_unstable();
            let iqr_ns = sorted[(n * 3) / 4].saturating_sub(sorted[n / 4]);
            (
                phase.is_unlocked_sweep(period_ns),
                GridPhase::is_unlocked_sweep_with(&chron, n, iqr_ns, half_drift_ns, period_ns),
            )
        };

        // Fast-return path: tight IQR and drift.
        let tight = [1_000_000_i64; 16];
        let (a, b) = eval(&tight);
        assert_eq!((a, b), (false, false));

        // Drift ceiling exceeded even with tight IQR.
        let mut dummy = [0_i64; GridPhase::WINDOW];
        dummy[..8].fill(1_000_000);
        assert!(GridPhase::is_unlocked_sweep_with(
            &dummy,
            8,
            max_iqr,
            max_drift + 1,
            period_ns
        ));
        assert!(!GridPhase::is_unlocked_sweep_with(
            &dummy, 8, max_iqr, max_drift, period_ns
        ));

        // 1x source straddling the availability edge (alternating near 0 and period).
        let edge_1x: [i64; 16] = std::array::from_fn(|i| {
            if i % 2 == 0 {
                200_000
            } else {
                period_ns - 200_000
            }
        });
        assert_eq!(eval(&edge_1x), (false, false));

        // 2x source straddling period / 2.
        let half_p = period_ns / 2;
        let edge_2x: [i64; 16] = std::array::from_fn(|i| {
            if i % 2 == 0 {
                150_000
            } else {
                half_p - 150_000
            }
        });
        assert_eq!(eval(&edge_2x), (false, false));

        // Wide non-drifting unlocked spread that fails both 1x and 2x folding.
        let wide_unlocked: [i64; 16] = std::array::from_fn(|i| ((i % 4) as i64) * (period_ns / 4));
        assert_eq!(eval(&wide_unlocked), (true, true));

        // Genuine drifting sweep across the full period.
        let sweep: [i64; 16] = std::array::from_fn(|i| (i as i64) * (period_ns / 16));
        assert_eq!(eval(&sweep), (true, true));
    }
}
