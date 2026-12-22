//! WebRTC TWCC bandwidth estimation (BWE) controller and slow-guest IDR shield.
//!
//! Translates `str0m` `transport-cc` feedback (`PeerStats` TWCC egress loss/RTT,
//! `MediaEgressStats` NACK/RR loss, and `Event::EgressBitrateEstimate`) plus pacer backlog drops
//! into smooth, bounded owner-stream bitrate targets, avoiding fixed-bitrate 50 ms pacer backlog
//! drop -> IDR freeze loops while keeping `str0m`'s `NullPacer` zero-latency send path. Also
//! provides bounded-queue sizing and exponential IDR backoff shielding for `/guest` viewers so a
//! lagging guest never disrupts the owner's encoder with 2 s keyframe storms.

use crate::guests::keyframe_backoff::KeyframeBackoff;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use str0m::bwe::BweKind;

/// Hard minimum video bitrate target (kbps) the WebRTC BWE controller will ever ask for.
pub const MIN_BITRATE_KBPS: u32 = 1_000;
/// Default floor relative to requested stream bitrate (`max_kbps / 5`, floored at [`MIN_BITRATE_KBPS`]).
pub const FLOOR_DIVISOR: u32 = 5;
/// Target share of the TWCC estimate held for video so audio, RTX, and burst jitter keep room.
pub const HEADROOM_PERCENT: u64 = 90;
/// Cadence for `str0m` TWCC/RTCP statistics snapshots feeding adaptive bitrate control.
pub const STATS_INTERVAL: Duration = Duration::from_millis(250);
/// Minimum spacing between mild congestion signals so `PeerStats` and `MediaEgressStats` from the
/// same stats pass never double-count a single mild loss interval.
pub const MILD_SIGNAL_MIN_SPACING: Duration = Duration::from_millis(125);
/// Minimum interval between consecutive congestion step-downs.
pub const STEP_DOWN_COOLDOWN: Duration = Duration::from_millis(500);
/// Clean hold time above current target before ramping video bitrate back up.
pub const STEP_UP_HOLD: Duration = Duration::from_secs(2);
/// Relative increase per first recovery step after [`STEP_UP_HOLD`] (%).
pub const STEP_UP_PERCENT: u64 = 12;
/// Relative increase per accelerated sustained-clean recovery step (%).
pub const ACCELERATED_STEP_UP_PERCENT: u64 = 20;
/// Spacing between accelerated recovery steps while feedback remains clean.
pub const ACCELERATED_STEP_UP_INTERVAL: Duration = Duration::from_millis(750);
/// Ignore target changes smaller than this percentage to avoid encoder rate churn.
pub const CHANGE_HYSTERESIS_PERCENT: u32 = 5;
/// TWCC / RTCP loss fraction that triggers a mild congestion signal.
pub const MILD_LOSS_FRACTION: f32 = 0.02;
/// TWCC / RTCP loss fraction that triggers an immediate severe step-down.
pub const SEVERE_LOSS_FRACTION: f32 = 0.05;
/// Loss ceiling below which the link is considered clean for recovery ramp-up.
pub const CLEAN_LOSS_FRACTION: f32 = 0.01;
/// Extra RTT above baseline required (alongside 1.5x ratio) to treat TWCC RTT as queue inflation.
pub const RTT_INFLATION_DELTA: Duration = Duration::from_millis(25);
/// Absolute RTT floor below which LAN jitter is never treated as queuing delay.
pub const RTT_INFLATION_FLOOR: Duration = Duration::from_millis(30);
/// Sliding window over which baseline minimum RTT is tracked so route/roam RTT shifts recover.
pub const RTT_BASELINE_WINDOW: Duration = Duration::from_secs(30);
/// Minimum NACK count in one stats interval before NACKs count as a mild congestion signal.
pub const MIN_MILD_NACKS: u64 = 3;
/// Minimum NACK count in one stats interval before NACKs count as a severe congestion signal.
pub const MIN_SEVERE_NACKS: u64 = 8;
/// Consecutive stats intervals above the severe NACK threshold required before cutting.
pub const SEVERE_NACK_INTERVALS: u32 = 2;
/// Maximum spacing between consecutive elevated-NACK intervals.
pub const SEVERE_NACK_WINDOW: Duration = Duration::from_secs(1);
/// Bounded video queue depth for `/guest` follower transports so slow guests drop early rather
/// than hoarding stale frames.
pub const GUEST_VIDEO_QUEUE: usize = 2;

/// Owner-stream TWCC adaptive bitrate controller for WebRTC sessions.
#[derive(Clone, Debug)]
pub struct WebRtcBwe {
    min_kbps: u32,
    max_kbps: u32,
    target_kbps: u32,
    last_estimate_kbps: Option<u32>,
    can_probe: bool,
    /// When the latest `on_bwe` estimate arrived, so estimate expiry never depends on a
    /// different feedback stream's timestamp (`last_twcc_at`).
    last_estimate_at: Option<Instant>,
    last_step_down: Option<Instant>,
    recovery_since: Option<Instant>,
    /// Last successful recovery step, for the accelerated sustained-clean cadence.
    last_step_up: Option<Instant>,
    mild_signals_window_start: Option<Instant>,
    mild_signals: u32,
    last_mild_signal: Option<Instant>,
    /// Last instant a TWCC `PeerStats` egress loss sample arrived; expires after 10 s so
    /// ICE handover or dropped TWCC never freezes RTCP RR recovery forever.
    last_twcc_at: Option<Instant>,
    /// Monotonic non-decreasing `(timestamp, rtt)` deque tracking minimum RTT over
    /// [`RTT_BASELINE_WINDOW`].
    rtt_window: VecDeque<(Instant, Duration)>,
    last_nacks: u64,
    last_packets: u64,
    severe_nack_streak: u32,
    last_severe_nack: Option<Instant>,
}

impl WebRtcBwe {
    /// Create a controller bounded by the session's requested `max_kbps`, starting at full rate.
    pub fn new(max_kbps: u32) -> Self {
        let max_kbps = max_kbps.max(MIN_BITRATE_KBPS);
        let min_kbps = floor_for(max_kbps);
        Self {
            min_kbps,
            max_kbps,
            target_kbps: max_kbps,
            last_estimate_kbps: None,
            can_probe: false,
            last_estimate_at: None,
            last_step_down: None,
            recovery_since: None,
            last_step_up: None,
            mild_signals_window_start: None,
            mild_signals: 0,
            last_mild_signal: None,
            last_twcc_at: None,
            rtt_window: VecDeque::new(),
            last_nacks: 0,
            last_packets: 0,
            severe_nack_streak: 0,
            last_severe_nack: None,
        }
    }

    /// Reset path-specific RTT baseline and burst history when ICE reconnects onto a new path.
    pub fn on_ice_reconnected(&mut self) {
        self.rtt_window.clear();
        self.mild_signals = 0;
        self.mild_signals_window_start = None;
        self.last_mild_signal = None;
        self.severe_nack_streak = 0;
        self.last_severe_nack = None;
        self.reset_recovery();
        self.last_twcc_at = None;
        self.clear_estimate();
    }

    /// Clear any clean-recovery run so the next recovery starts with the full
    /// [`STEP_UP_HOLD`] instead of the accelerated cadence.
    fn reset_recovery(&mut self) {
        self.recovery_since = None;
        self.last_step_up = None;
    }

    /// Forget a path-scoped estimate and its probe restriction.
    fn clear_estimate(&mut self) {
        self.last_estimate_kbps = None;
        self.last_estimate_at = None;
        self.can_probe = true;
    }

    /// Expire a stale estimate based on when the estimate itself last arrived, independent of
    /// TWCC loss-sample timestamps.
    fn expire_stale_estimate(&mut self, now: Instant) {
        if self
            .last_estimate_at
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(10))
        {
            self.clear_estimate();
        }
    }

    fn desired_for_estimate(&self, estimate_kbps: u32) -> u32 {
        ((u64::from(estimate_kbps) * HEADROOM_PERCENT) / 100)
            .clamp(u64::from(self.min_kbps), u64::from(self.max_kbps)) as u32
    }

    #[cfg(test)]
    pub fn min_rtt(&self) -> Option<Duration> {
        self.rtt_window.front().map(|(_, rtt)| *rtt)
    }

    #[cfg(test)]
    pub fn max_rtt(&self) -> Option<Duration> {
        self.rtt_window.iter().map(|(_, rtt)| *rtt).max()
    }

    pub fn min_kbps(&self) -> u32 {
        self.min_kbps
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn target_kbps(&self) -> u32 {
        self.target_kbps
    }

    pub fn last_estimate_kbps(&self) -> Option<u32> {
        self.last_estimate_kbps
    }

    pub fn can_probe(&self) -> bool {
        self.can_probe
    }

    /// Process a `str0m` egress BWE event. Returns `Some(new_target_kbps)` whenever the smoothed
    /// video bitrate target should change.
    pub fn on_bwe(&mut self, now: Instant, kind: BweKind) -> Option<u32> {
        let (estimate_bps, can_probe) = match kind {
            BweKind::Twcc {
                estimate,
                can_probe,
            } => (estimate.as_f64(), can_probe),
            BweKind::Remb { estimate, .. } => (estimate.as_f64(), true),
            _ => return None,
        };
        if !estimate_bps.is_finite() || estimate_bps <= 0.0 {
            return None;
        }
        let estimate_kbps =
            ((estimate_bps / 1000.0).round() as u64).min(u64::from(u32::MAX)) as u32;
        self.last_estimate_kbps = Some(estimate_kbps);
        self.last_estimate_at = Some(now);
        self.can_probe = can_probe;
        if !can_probe {
            self.reset_recovery();
            return None;
        }
        let desired = self.desired_for_estimate(estimate_kbps);

        if desired < self.target_kbps {
            self.reset_recovery();
            if !significant_change(self.target_kbps, desired) && desired > self.min_kbps {
                return None;
            }
            if self
                .last_step_down
                .is_some_and(|at| now.saturating_duration_since(at) < STEP_DOWN_COOLDOWN)
            {
                return None;
            }
            // Cut smoothly toward `desired`, never dropping more than 50% in one step.
            let next = desired
                .max(self.target_kbps / 2)
                .clamp(self.min_kbps, self.max_kbps);
            if next < self.target_kbps {
                self.target_kbps = next;
                self.last_step_down = Some(now);
                return Some(next);
            }
            return None;
        }

        if desired > self.target_kbps {
            if !significant_change(self.target_kbps, desired) && desired < self.max_kbps {
                return None;
            }
            return self.step_up(now, Some(desired));
        }
        self.reset_recovery();
        None
    }

    /// React to local transport congestion (pacer backlog drop or repeated PLI/NACK loss bursts)
    /// so fixed-bitrate 50 ms backlog drop -> IDR freeze loops dampen smoothly even before TWCC
    /// reports arrive.
    pub fn on_congestion_signal(&mut self, now: Instant, severe: bool) -> Option<u32> {
        self.reset_recovery();
        if !severe {
            if self
                .last_mild_signal
                .is_some_and(|at| now.saturating_duration_since(at) < MILD_SIGNAL_MIN_SPACING)
            {
                return None;
            }
            self.last_mild_signal = Some(now);
            let expired = self
                .mild_signals_window_start
                .is_none_or(|at| now.saturating_duration_since(at) > Duration::from_secs(1));
            if expired {
                self.mild_signals_window_start = Some(now);
                self.mild_signals = 1;
                return None;
            }
            self.mild_signals = self.mild_signals.saturating_add(1);
            if self.mild_signals < 2 {
                return None;
            }
            self.mild_signals = 0;
            self.mild_signals_window_start = None;
        }
        if self
            .last_step_down
            .is_some_and(|at| now.saturating_duration_since(at) < STEP_DOWN_COOLDOWN)
        {
            return None;
        }
        let keep_percent = if severe { 75 } else { 85 };
        let next = ((u64::from(self.target_kbps) * keep_percent) / 100)
            .clamp(u64::from(self.min_kbps), u64::from(self.max_kbps)) as u32;
        if next < self.target_kbps {
            self.target_kbps = next;
            self.last_step_down = Some(now);
            return Some(next);
        }
        None
    }

    /// Step the video target up toward `cap` (or the ceiling) after clean feedback.
    ///
    /// The first increase waits [`STEP_UP_HOLD`]. Once that hold elapses, sustained-clean
    /// feedback steps faster: [`ACCELERATED_STEP_UP_PERCENT`] every
    /// [`ACCELERATED_STEP_UP_INTERVAL`], never above `cap` (the latest TWCC estimate headroom)
    /// or the ceiling. Any cut, loss, or route change resets the run to the full initial hold.
    fn step_up(&mut self, now: Instant, cap: Option<u32>) -> Option<u32> {
        let limit = cap
            .unwrap_or(self.max_kbps)
            .clamp(self.min_kbps, self.max_kbps);
        if limit <= self.target_kbps {
            self.reset_recovery();
            return None;
        }
        let since = *self.recovery_since.get_or_insert(now);
        if now.saturating_duration_since(since) < STEP_UP_HOLD {
            return None;
        }
        if let Some(last) = self.last_step_up
            && now.saturating_duration_since(last) < ACCELERATED_STEP_UP_INTERVAL
        {
            return None;
        }
        let percent = if self.last_step_up.is_some() {
            ACCELERATED_STEP_UP_PERCENT
        } else {
            STEP_UP_PERCENT
        };
        let step = ((u64::from(self.target_kbps) * percent) / 100).max(250) as u32;
        let next = self
            .target_kbps
            .saturating_add(step)
            .min(limit)
            .clamp(self.min_kbps, self.max_kbps);
        if next > self.target_kbps {
            self.target_kbps = next;
            self.last_step_up = Some(now);
            return Some(next);
        }
        None
    }

    /// One clean-recovery step, bounded by the latest TWCC estimate when one has arrived and
    /// held while probing is unavailable.
    fn recover_clean(&mut self, now: Instant) -> Option<u32> {
        self.expire_stale_estimate(now);
        if let Some(estimate_kbps) = self.last_estimate_kbps {
            if !self.can_probe {
                self.reset_recovery();
                return None;
            }
            let desired = self.desired_for_estimate(estimate_kbps);
            if desired > self.target_kbps
                && !significant_change(self.target_kbps, desired)
                && desired < self.max_kbps
            {
                return None;
            }
            return self.step_up(now, Some(desired));
        }
        self.step_up(now, None)
    }

    /// Process periodic `str0m` TWCC `PeerStats` (`egress_loss_fraction`, `rtt`) without needing
    /// `str0m`'s internal leaky-bucket pacer.
    pub fn on_twcc_stats(
        &mut self,
        now: Instant,
        egress_loss_fraction: Option<f32>,
        rtt: Option<Duration>,
    ) -> Option<u32> {
        let loss = egress_loss_fraction.filter(|l| l.is_finite() && *l >= 0.0);
        if let Some(loss) = loss {
            self.last_twcc_at = Some(now);
            if loss >= SEVERE_LOSS_FRACTION {
                return self.on_congestion_signal(now, true);
            }
            if loss >= MILD_LOSS_FRACTION {
                return self.on_congestion_signal(now, false);
            }
            if loss >= CLEAN_LOSS_FRACTION {
                self.reset_recovery();
            }
        }

        let mut rtt_inflated = false;
        if let Some(sample) = rtt {
            while self
                .rtt_window
                .front()
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= RTT_BASELINE_WINDOW)
            {
                self.rtt_window.pop_front();
            }
            if let Some(base) = self.rtt_window.front().map(|(_, r)| *r) {
                rtt_inflated = sample >= RTT_INFLATION_FLOOR
                    && sample >= base + RTT_INFLATION_DELTA
                    && sample.as_micros().saturating_mul(2) >= base.as_micros().saturating_mul(3);
            }
            while self.rtt_window.back().is_some_and(|(_, r)| *r >= sample) {
                self.rtt_window.pop_back();
            }
            self.rtt_window.push_back((now, sample));
        }
        if rtt_inflated {
            return self.on_congestion_signal(now, false);
        }

        // Clean TWCC feedback: hold for STEP_UP_HOLD then ramp back up, never above the latest
        // TWCC estimate's headroom and never while probing is unavailable.
        if loss.is_some_and(|l| l < CLEAN_LOSS_FRACTION) {
            return self.recover_clean(now);
        }
        None
    }

    fn apply_proportional_cut(&mut self, now: Instant, cut_fraction: f64) -> Option<u32> {
        self.reset_recovery();
        if self
            .last_step_down
            .is_some_and(|at| now.saturating_duration_since(at) < STEP_DOWN_COOLDOWN)
        {
            return None;
        }
        let keep = (1.0 - cut_fraction.clamp(0.05, 0.25)).clamp(0.75, 0.95);
        let next = ((f64::from(self.target_kbps) * keep).round() as u32)
            .clamp(self.min_kbps, self.max_kbps);
        if next < self.target_kbps {
            self.target_kbps = next;
            self.last_step_down = Some(now);
            return Some(next);
        }
        None
    }

    /// Process periodic video `MediaEgressStats` (`nacks` and `packets` counters plus RTCP RR
    /// `loss` fraction). Also drives clean recovery when the remote peer does not send TWCC
    /// reports.
    pub fn on_egress_stats(
        &mut self,
        now: Instant,
        nacks_total: u64,
        packets_total: u64,
        rr_loss: Option<f32>,
    ) -> Option<u32> {
        let delta_nacks = nacks_total.saturating_sub(self.last_nacks);
        self.last_nacks = nacks_total;
        let delta_packets = packets_total.saturating_sub(self.last_packets);
        self.last_packets = packets_total;

        // Transport feedback already covers every packet, sound included. The receiver's own
        // report is about the video alone: of a still picture's two packets a second, one lost
        // reads as half.
        let twcc_active = self
            .last_twcc_at
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(10));
        let rr_loss = rr_loss.filter(|l| !twcc_active && l.is_finite() && *l >= 0.0);
        if rr_loss.is_some_and(|l| l >= SEVERE_LOSS_FRACTION) {
            self.severe_nack_streak = 0;
            self.last_severe_nack = None;
            return self.on_congestion_signal(now, true);
        }

        let severe_nack_threshold = ((delta_packets as f64) * f64::from(SEVERE_LOSS_FRACTION))
            .ceil()
            .max(MIN_SEVERE_NACKS as f64) as u64;
        let mild_nack_threshold = ((delta_packets as f64) * f64::from(MILD_LOSS_FRACTION))
            .ceil()
            .max(MIN_MILD_NACKS as f64) as u64;

        if delta_nacks >= severe_nack_threshold {
            let duplicate_tick = self
                .last_severe_nack
                .is_some_and(|at| now.saturating_duration_since(at) < MILD_SIGNAL_MIN_SPACING);
            if duplicate_tick {
                self.reset_recovery();
                return None;
            }
            let consecutive = self
                .last_severe_nack
                .is_some_and(|at| now.saturating_duration_since(at) <= SEVERE_NACK_WINDOW);
            self.last_severe_nack = Some(now);
            self.severe_nack_streak = if consecutive {
                self.severe_nack_streak.saturating_add(1)
            } else {
                1
            };
            if self.severe_nack_streak >= SEVERE_NACK_INTERVALS {
                self.severe_nack_streak = 0;
                self.last_severe_nack = None;
                self.mild_signals = 0;
                self.mild_signals_window_start = None;
                let cut_fraction = if delta_packets > 0 {
                    (delta_nacks as f64 / delta_packets as f64).clamp(0.10, 0.25)
                } else {
                    0.20
                };
                return self.apply_proportional_cut(now, cut_fraction);
            }
            return self.on_congestion_signal(now, false);
        }

        self.severe_nack_streak = 0;
        self.last_severe_nack = None;

        if delta_nacks >= mild_nack_threshold || rr_loss.is_some_and(|l| l >= MILD_LOSS_FRACTION) {
            return self.on_congestion_signal(now, false);
        }

        let nacks_clean = delta_nacks == 0
            || (delta_packets > 0
                && (delta_nacks as f32 / delta_packets as f32) < CLEAN_LOSS_FRACTION);
        let rr_clean = rr_loss.is_none_or(|l| l < CLEAN_LOSS_FRACTION);
        if !nacks_clean || !rr_clean {
            self.reset_recovery();
            return None;
        }
        // Expire any stale estimate and probe restriction by the estimate's own arrival time,
        // independent of TWCC loss feedback timestamps, so loss-only RR recovery is not frozen
        // forever by an old path.
        self.expire_stale_estimate(now);
        if twcc_active {
            return None;
        }
        self.recover_clean(now)
    }
}

/// Aggregate egress when `streams` transports each carry the same encoded stream at
/// `encode_kbps`: the owner plus every guest follower (or, for a PC-owned guest room, the
/// followers alone). Audio and protocol overhead ride in the pacers' own rates; this is the
/// video budget they share.
pub fn aggregate_egress_kbps(encode_kbps: u32, streams: u32) -> u64 {
    u64::from(encode_kbps) * u64::from(streams)
}

/// The per-stream bitrate when an aggregate uplink estimate caps the encode: the uplink split
/// evenly over `streams`, never above the encode and never below the BWE floor (an encode
/// already under the floor keeps its own rate). An unknown uplink (`0`) or no streams leaves
/// the encode untouched, so the LAN owner path keeps its current semantics.
pub fn egress_capped_kbps(encode_kbps: u32, uplink_kbps: u64, streams: u32) -> u32 {
    if uplink_kbps == 0 || streams == 0 {
        return encode_kbps;
    }
    let per_stream = uplink_kbps / u64::from(streams);
    let capped = u64::from(encode_kbps).min(per_stream);
    let floored = capped
        .max(u64::from(MIN_BITRATE_KBPS))
        .min(u64::from(encode_kbps));
    floored.min(u64::from(u32::MAX)) as u32
}

fn floor_for(max_kbps: u32) -> u32 {
    (max_kbps / FLOOR_DIVISOR)
        .max(MIN_BITRATE_KBPS)
        .min(max_kbps)
}

fn significant_change(current: u32, proposed: u32) -> bool {
    let diff = current.abs_diff(proposed);
    u64::from(diff).saturating_mul(100)
        >= u64::from(current).saturating_mul(u64::from(CHANGE_HYSTERESIS_PERCENT))
}

/// Per-seat guest IDR shield combining exponential keyframe backoff (`2 s -> 4 s -> 8 s`) with
/// bounded send-queue sizing so a lagging `/guest` viewer never disrupts the owner stream.
#[derive(Debug, Default)]
pub struct GuestIdrShield {
    backoff: KeyframeBackoff,
    suppressed: u64,
}

impl GuestIdrShield {
    pub fn request(&mut self, now: Instant, fresh: bool, ask: impl FnOnce() -> bool) -> bool {
        let granted = self.backoff.request(now, fresh, ask);
        if !granted && !fresh && !self.backoff.ready(now) {
            self.suppressed = self.suppressed.saturating_add(1);
        }
        granted
    }

    pub fn interval(&self) -> Duration {
        self.backoff.interval()
    }

    pub fn suppressed(&self) -> u64 {
        self.suppressed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::bwe::Bitrate;

    fn twcc(kbps: u64, can_probe: bool) -> BweKind {
        BweKind::Twcc {
            estimate: Bitrate::kbps(kbps),
            can_probe,
        }
    }

    #[test]
    fn twcc_steps_down_smoothly_under_congestion_and_recovers_after_hold() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        assert_eq!(bwe.min_kbps(), 4_000);
        assert_eq!(bwe.max_kbps(), 20_000);
        assert_eq!(bwe.target_kbps(), 20_000);

        // Estimate drops to 12 Mbps -> 90% headroom target = 10.8 Mbps.
        let cut = bwe.on_bwe(start, twcc(12_000, true));
        assert_eq!(cut, Some(10_800));
        assert_eq!(bwe.target_kbps(), 10_800);

        // A further drop inside cooldown is held back to avoid oscillation.
        assert_eq!(
            bwe.on_bwe(start + Duration::from_millis(200), twcc(6_000, true)),
            None
        );

        // After cooldown, cuts smoothly (at most 50% per step -> max(5_400, 5_400)).
        let cut2 = bwe.on_bwe(start + STEP_DOWN_COOLDOWN, twcc(6_000, true));
        assert_eq!(cut2, Some(5_400));

        // Estimate recovers to 25 Mbps: holds for STEP_UP_HOLD, then ramps smoothly (+12%).
        let t1 = start + Duration::from_secs(2);
        assert_eq!(bwe.on_bwe(t1, twcc(25_000, true)), None);
        assert_eq!(
            bwe.on_bwe(t1 + Duration::from_secs(1), twcc(25_000, true)),
            None
        );
        let up1 = bwe.on_bwe(t1 + STEP_UP_HOLD, twcc(25_000, true)).unwrap();
        assert!(up1 > 5_400 && up1 < 20_000, "smooth ramp up: {up1}");
    }

    #[test]
    fn loss_of_probing_holds_target_and_bounds_never_collapse_below_floor() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(15_000);
        assert_eq!(bwe.on_bwe(start, twcc(5_000, false)), None);
        assert_eq!(bwe.target_kbps(), 15_000);

        // Repeated extreme congestion clamps cleanly at the floor (15_000 / 5 = 3_000).
        let mut now = start;
        for _ in 0..8 {
            bwe.on_bwe(now, twcc(500, true));
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 3_000);
    }

    #[test]
    fn pacer_backlog_and_repeated_nacks_dampen_bitrate_before_idr_storms() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Single mild signal does not cut.
        assert_eq!(bwe.on_congestion_signal(start, false), None);
        // Second mild signal within 1 s cuts by 15%.
        assert_eq!(
            bwe.on_congestion_signal(start + Duration::from_millis(200), false),
            Some(17_000)
        );
        // Severe pacer backlog drop after cooldown cuts by 25%.
        assert_eq!(
            bwe.on_congestion_signal(start + Duration::from_millis(800), true),
            Some(12_750)
        );
    }

    #[test]
    fn twcc_stats_adapt_on_loss_and_rtt_inflation_and_recover_cleanly() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);

        // Healthy LAN (0% loss, 2 ms RTT): no churn.
        assert_eq!(
            bwe.on_twcc_stats(start, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        // Minor LAN jitter (2 ms -> 8 ms, below floor): ignored.
        assert_eq!(
            bwe.on_twcc_stats(
                start + STATS_INTERVAL,
                Some(0.0),
                Some(Duration::from_millis(8))
            ),
            None
        );
        // Sustained queue-delay inflation (45 ms >= 30 ms floor and >= 2+25 ms): 2 hits step down.
        let t1 = start + Duration::from_millis(500);
        assert_eq!(
            bwe.on_twcc_stats(t1, Some(0.0), Some(Duration::from_millis(45))),
            None
        );
        let cut = bwe.on_twcc_stats(
            t1 + STATS_INTERVAL,
            Some(0.0),
            Some(Duration::from_millis(50)),
        );
        assert_eq!(cut, Some(17_000));

        // Severe TWCC packet loss (8%) cuts immediately after cooldown.
        let t2 = t1 + STATS_INTERVAL + STEP_DOWN_COOLDOWN;
        let cut2 = bwe.on_twcc_stats(t2, Some(0.08), Some(Duration::from_millis(12)));
        assert_eq!(cut2, Some(12_750));

        // Clean TWCC feedback recovers after STEP_UP_HOLD.
        let t3 = t2 + STATS_INTERVAL;
        assert_eq!(
            bwe.on_twcc_stats(t3, Some(0.0), Some(Duration::from_millis(3))),
            None
        );
        let up = bwe
            .on_twcc_stats(t3 + STEP_UP_HOLD, Some(0.0), Some(Duration::from_millis(3)))
            .unwrap();
        assert!(up > 12_750 && up <= 20_000, "unexpected recovery: {up}");
    }

    #[test]
    fn egress_stats_react_to_nack_storms_and_rr_loss() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Baseline 2 NACKs out of 200 packets -> ignored.
        assert_eq!(bwe.on_egress_stats(start, 2, 200, Some(0.0)), None);
        // First interval of heavy NACKs (+50 / 200 = 25%) does not harsh-cut immediately.
        assert_eq!(
            bwe.on_egress_stats(start + STATS_INTERVAL, 52, 400, Some(0.0)),
            None
        );
        // Second consecutive severe interval cuts proportionally (25% -> 15_000).
        assert_eq!(
            bwe.on_egress_stats(start + STATS_INTERVAL * 2, 102, 600, Some(0.0)),
            Some(15_000)
        );
        // Without TWCC feedback (`egress_loss_fraction = None`), clean MediaEgressStats still
        // recovers smoothly after STEP_UP_HOLD instead of getting stuck at 15 Mbps.
        let t_clean = start + STATS_INTERVAL * 3;
        assert_eq!(bwe.on_twcc_stats(t_clean, None, None), None);
        assert_eq!(bwe.on_egress_stats(t_clean, 102, 800, Some(0.0)), None);
        let recovered = bwe
            .on_egress_stats(t_clean + STEP_UP_HOLD, 102, 1_000, Some(0.0))
            .expect("non-TWCC peer must recover after clean hold");
        assert!(recovered > 15_000 && recovered <= 20_000, "{recovered}");
    }

    #[test]
    fn a_lost_packet_of_a_still_picture_is_no_congestion() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Two video packets a second next to 200 of sound. One in four is
        // lost: half the video in the receiver's report, 0.5 % of everything.
        for tick in 0..240u32 {
            let at = start + STATS_INTERVAL * tick;
            let lost = tick % 8 < 4;
            let all = Some(if lost { 0.005 } else { 0.0 });
            assert_eq!(bwe.on_twcc_stats(at, all, None), None);
            let (nacks, packets) = (u64::from(tick / 8), u64::from(tick / 2));
            let video = Some(if lost { 0.5 } else { 0.0 });
            assert_eq!(bwe.on_egress_stats(at, nacks, packets, video), None);
        }
        // Without feedback on every packet the report is all there is.
        let mut bwe = WebRtcBwe::new(20_000);
        assert_eq!(bwe.on_egress_stats(start, 0, 200, Some(0.08)), Some(15_000));
    }

    #[test]
    fn same_tick_peer_and_egress_mild_loss_do_not_double_count() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Both PeerStats and MediaEgressStats fire at the same timestamp with mild loss (3%):
        // must count as ONE mild interval, not an immediate cut.
        assert_eq!(
            bwe.on_twcc_stats(start, Some(0.03), Some(Duration::from_millis(4))),
            None
        );
        assert_eq!(bwe.on_egress_stats(start, 4, 200, Some(0.03)), None);
        assert_eq!(bwe.target_kbps(), 20_000);

        // A second distinct stats interval (250 ms later) with mild loss triggers the cut.
        let cut = bwe.on_twcc_stats(
            start + STATS_INTERVAL,
            Some(0.03),
            Some(Duration::from_millis(4)),
        );
        assert_eq!(cut, Some(17_000));
    }

    #[test]
    fn rtt_shift_recovers_after_sliding_window_instead_of_floor_lock() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Establish low LAN RTT baseline (2 ms).
        assert_eq!(
            bwe.on_twcc_stats(start, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        assert_eq!(bwe.min_rtt(), Some(Duration::from_millis(2)));

        // Route shifts to a clean 55 ms cellular/VPN path with 0% loss.
        let mut now = start;
        for _ in 0..120 {
            now += STATS_INTERVAL;
            bwe.on_twcc_stats(now, Some(0.0), Some(Duration::from_millis(55)));
        }
        // After RTT_BASELINE_WINDOW (30 s), the old 2 ms sample has expired and 55 ms is the new
        // baseline, so clean ticks stop treating 55 ms as inflation and recover to full bitrate.
        assert_eq!(bwe.min_rtt(), Some(Duration::from_millis(55)));
        for _ in 0..200 {
            now += STATS_INTERVAL;
            bwe.on_twcc_stats(now, Some(0.0), Some(Duration::from_millis(55)));
        }
        assert_eq!(
            bwe.target_kbps(),
            20_000,
            "clean RTT shift must recover back to ceiling instead of sticking at floor"
        );
    }

    #[test]
    fn ice_reconnect_resets_min_rtt_so_roam_recovers_immediately() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        assert_eq!(
            bwe.on_twcc_stats(start, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        // Trigger a cut before reconnect.
        let cut = bwe.on_twcc_stats(
            start + STATS_INTERVAL,
            Some(0.08),
            Some(Duration::from_millis(10)),
        );
        assert_eq!(cut, Some(15_000));

        // ICE reconnects onto a 60 ms cellular path: baseline resets immediately.
        bwe.on_ice_reconnected();
        assert_eq!(bwe.min_rtt(), None);
        let t1 = start + Duration::from_secs(1);
        assert_eq!(
            bwe.on_twcc_stats(t1, Some(0.0), Some(Duration::from_millis(60))),
            None
        );
        assert_eq!(bwe.min_rtt(), Some(Duration::from_millis(60)));
        // No cuts on the new 60 ms baseline; recovery begins after STEP_UP_HOLD.
        assert_eq!(
            bwe.on_twcc_stats(
                t1 + STATS_INTERVAL,
                Some(0.0),
                Some(Duration::from_millis(60))
            ),
            None
        );
        assert_eq!(bwe.target_kbps(), 15_000);
        let recovered = bwe
            .on_twcc_stats(
                t1 + STEP_UP_HOLD,
                Some(0.0),
                Some(Duration::from_millis(60)),
            )
            .expect("must recover on new ICE path without waiting 30 s");
        assert!(recovered > 15_000, "{recovered}");
    }

    #[test]
    fn single_nack_burst_on_high_bitrate_stream_does_not_harsh_cut() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(40_000);
        // 40 Mbps 4K60 sends ~1000 packets per 250 ms stats interval.
        assert_eq!(bwe.on_egress_stats(start, 0, 1_000, Some(0.0)), None);
        // Single 250 ms burst of 8 NACKs (<1% of 1000 packets): completely ignored.
        assert_eq!(
            bwe.on_egress_stats(start + STATS_INTERVAL, 8, 2_000, Some(0.0)),
            None
        );
        assert_eq!(bwe.target_kbps(), 40_000);

        // Even a single 250 ms burst above the packet-scaled 5% threshold (60 NACKs / 1000 pkts)
        // does not harsh-cut 25% on one interval.
        assert_eq!(
            bwe.on_egress_stats(start + STATS_INTERVAL * 2, 68, 3_000, Some(0.0)),
            None
        );
        assert_eq!(bwe.target_kbps(), 40_000);

        // Clean next interval resets the streak without cutting.
        assert_eq!(
            bwe.on_egress_stats(start + STATS_INTERVAL * 3, 68, 4_000, Some(0.0)),
            None
        );
        assert_eq!(bwe.target_kbps(), 40_000);

        // Two consecutive intervals of 6% NACKs (60 / 1000 each) trigger a smooth proportional
        // 10% cut (36_000), not a harsh 25% slam (30_000).
        let t_sustained = start + Duration::from_secs(2);
        assert_eq!(
            bwe.on_egress_stats(t_sustained, 128, 5_000, Some(0.0)),
            None
        );
        let cut = bwe
            .on_egress_stats(t_sustained + STATS_INTERVAL, 188, 6_000, Some(0.0))
            .expect("sustained severe NACKs cut smoothly");
        assert_eq!(cut, 36_000);
    }

    #[test]
    fn aggregate_egress_is_the_encode_times_every_transport_and_caps_share_the_uplink() {
        assert_eq!(aggregate_egress_kbps(20_000, 3), 60_000);
        assert_eq!(aggregate_egress_kbps(20_000, 0), 0);
        // Unknown uplink: the encode stands (the LAN owner path).
        assert_eq!(egress_capped_kbps(20_000, 0, 4), 20_000);
        assert_eq!(egress_capped_kbps(20_000, 80_000, 0), 20_000);
        // 40 Mbps shared by an owner and three guests: 8 Mbps each.
        assert_eq!(egress_capped_kbps(20_000, 40_000, 5), 8_000);
        // A roomy uplink never raises the encode.
        assert_eq!(egress_capped_kbps(20_000, 1_000_000, 2), 20_000);
        // A starved uplink stops at the BWE floor, not at zero.
        assert_eq!(egress_capped_kbps(20_000, 3_000, 5), MIN_BITRATE_KBPS);
        // An encode already below the floor keeps its own rate.
        assert_eq!(egress_capped_kbps(500, 3_000, 5), 500);
    }

    #[test]
    fn guest_idr_shield_backs_off_exponentially_and_counts_suppressed_requests() {
        let start = Instant::now();
        let mut shield = GuestIdrShield::default();
        assert!(shield.request(start, true, || true));
        assert!(!shield.request(start + Duration::from_secs(1), false, || true));
        assert_eq!(shield.suppressed(), 1);
        assert!(shield.request(start + Duration::from_secs(2), false, || true));
        assert_eq!(shield.interval(), Duration::from_secs(4));
        assert!(!shield.request(start + Duration::from_secs(5), false, || true));
        assert_eq!(shield.suppressed(), 2);
        assert!(shield.request(start + Duration::from_secs(6), false, || true));
        assert_eq!(shield.interval(), Duration::from_secs(8));
        const { assert!(GUEST_VIDEO_QUEUE < crate::media::DEFAULT_VIDEO_QUEUE) };
    }

    #[test]
    fn clean_recovery_from_floor_to_ceiling_finishes_within_ten_seconds() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        assert_eq!(bwe.min_kbps(), 4_000);
        let mut now = start;
        for _ in 0..12 {
            bwe.on_congestion_signal(now, true);
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 4_000);

        let clean_start = now;
        let mut reached = None;
        for tick in 0..=40u32 {
            let at = clean_start + STATS_INTERVAL * tick;
            bwe.on_twcc_stats(at, Some(0.0), Some(Duration::from_millis(2)));
            if bwe.target_kbps() >= 20_000 {
                reached = Some(at.saturating_duration_since(clean_start));
                break;
            }
        }
        let took = reached.expect("clean 0% loss must recover from the 4 Mbps floor to 20 Mbps");
        assert!(
            took <= Duration::from_secs(10),
            "clean recovery from floor to ceiling took {took:?}"
        );
    }

    #[test]
    fn clean_recovery_respects_twcc_estimate_and_can_probe() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        let mut now = start;
        for _ in 0..12 {
            bwe.on_congestion_signal(now, true);
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 4_000);

        // Probing unavailable: even clean TWCC stats must not ramp the target.
        let t0 = now;
        assert_eq!(bwe.on_bwe(t0, twcc(25_000, false)), None);
        for tick in 1..=12u32 {
            let at = t0 + STATS_INTERVAL * tick;
            assert_eq!(
                bwe.on_twcc_stats(at, Some(0.0), Some(Duration::from_millis(2))),
                None
            );
        }
        assert_eq!(bwe.target_kbps(), 4_000);

        // Probing allowed but estimate is 12 Mbps: clean recovery stops at 90% headroom (10.8 Mbps).
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(bwe.on_bwe(t1, twcc(12_000, true)), None);
        for tick in 1..=60u32 {
            let at = t1 + STATS_INTERVAL * tick;
            if tick % 4 == 0 {
                bwe.on_bwe(at, twcc(12_000, true));
            }
            bwe.on_twcc_stats(at, Some(0.0), Some(Duration::from_millis(2)));
        }
        assert_eq!(bwe.target_kbps(), 10_800);
    }

    #[test]
    fn stale_twcc_estimate_expires_on_clean_twcc_only_feedback() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        assert_eq!(
            bwe.on_congestion_signal(start, true),
            Some(15_000),
            "start below ceiling"
        );
        // A one-shot non-probing estimate holds recovery while fresh, then expires
        // after 10 s even if only TWCC stats arrive (no on_egress_stats).
        let t0 = start + STEP_DOWN_COOLDOWN;
        assert_eq!(bwe.on_bwe(t0, twcc(15_000, false)), None);
        for tick in 1..=80u32 {
            let at = t0 + STATS_INTERVAL * tick;
            bwe.on_twcc_stats(at, Some(0.0), Some(Duration::from_millis(2)));
        }
        assert!(
            bwe.target_kbps() > 15_000,
            "stale estimate must expire and allow recovery past 15 Mbps, got {}",
            bwe.target_kbps()
        );
    }

    #[test]
    fn loss_and_ice_reconnect_reset_accelerated_recovery_to_initial_hold() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        let mut now = start;
        for _ in 0..12 {
            bwe.on_congestion_signal(now, true);
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 4_000);
        let clean_start = now;
        for tick in 0..=8u32 {
            bwe.on_twcc_stats(
                clean_start + STATS_INTERVAL * tick,
                Some(0.0),
                Some(Duration::from_millis(2)),
            );
        }
        let first_step = bwe.target_kbps();
        assert!(
            first_step > 4_000,
            "expected initial clean step: {first_step}"
        );

        // A single mild loss sample (no cut yet) resets recovery to the full STEP_UP_HOLD.
        let lossy = clean_start + STATS_INTERVAL * 9;
        assert_eq!(
            bwe.on_twcc_stats(
                lossy,
                Some(MILD_LOSS_FRACTION),
                Some(Duration::from_millis(2))
            ),
            None
        );
        let clean = lossy + STATS_INTERVAL;
        assert_eq!(
            bwe.on_twcc_stats(clean, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        assert_eq!(
            bwe.on_twcc_stats(
                (clean + STEP_UP_HOLD) - Duration::from_millis(1),
                Some(0.0),
                Some(Duration::from_millis(2)),
            ),
            None
        );
        let recovered = bwe
            .on_twcc_stats(
                clean + STEP_UP_HOLD,
                Some(0.0),
                Some(Duration::from_millis(2)),
            )
            .expect("first step after loss reset hold");
        assert!(recovered > first_step, "{recovered} <= {first_step}");

        // An ICE path change resets the accelerated cadence back to the full hold as well.
        bwe.on_ice_reconnected();
        let clean2 = clean + STEP_UP_HOLD + STATS_INTERVAL;
        assert_eq!(
            bwe.on_twcc_stats(clean2, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        assert_eq!(
            bwe.on_twcc_stats(
                clean2 + Duration::from_secs(1),
                Some(0.0),
                Some(Duration::from_millis(2)),
            ),
            None
        );
        let recovered2 = bwe
            .on_twcc_stats(
                clean2 + STEP_UP_HOLD,
                Some(0.0),
                Some(Duration::from_millis(2)),
            )
            .expect("first step after ICE reconnect hold");
        assert!(recovered2 > recovered, "{recovered2} <= {recovered}");
    }

    #[test]
    fn mild_twcc_loss_between_clean_and_mild_threshold_still_detects_rtt_inflation() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // Establish a 2 ms RTT baseline.
        assert_eq!(
            bwe.on_twcc_stats(start, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        // 1.5% loss only resets recovery; it must not skip RTT congestion detection or RTT
        // baseline tracking. Two 45 ms samples 250 ms apart trigger a mild step-down.
        let t1 = start + STATS_INTERVAL;
        assert_eq!(
            bwe.on_twcc_stats(t1, Some(0.015), Some(Duration::from_millis(45))),
            None
        );
        let cut = bwe.on_twcc_stats(
            t1 + STATS_INTERVAL,
            Some(0.015),
            Some(Duration::from_millis(45)),
        );
        assert_eq!(cut, Some(17_000));
        assert_eq!(bwe.min_rtt(), Some(Duration::from_millis(2)));
        assert_eq!(bwe.max_rtt(), Some(Duration::from_millis(45)));
    }

    #[test]
    fn ice_reconnect_clears_stale_estimate_for_clean_rr_only_recovery() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        let mut now = start;
        for _ in 0..12 {
            bwe.on_congestion_signal(now, true);
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 4_000);

        // Old path had a non-probing low estimate and TWCC loss feedback.
        assert_eq!(
            bwe.on_twcc_stats(now, Some(0.0), Some(Duration::from_millis(2))),
            None
        );
        assert_eq!(bwe.on_bwe(now, twcc(1_000, false)), None);
        assert_eq!(bwe.last_estimate_kbps(), Some(1_000));
        assert!(!bwe.can_probe());

        bwe.on_ice_reconnected();
        assert_eq!(bwe.last_estimate_kbps(), None);
        assert!(bwe.can_probe());

        // Clean RR-only feedback (no TWCC) recovers after reconnect instead of staying blocked.
        let t0 = now + STATS_INTERVAL;
        assert_eq!(bwe.on_egress_stats(t0, 0, 1_000, Some(0.0)), None);
        let recovered = bwe
            .on_egress_stats(t0 + STEP_UP_HOLD, 0, 2_000, Some(0.0))
            .expect("ICE reconnect must clear old path restrictions");
        assert!(recovered > 4_000, "{recovered}");
    }

    #[test]
    fn stale_estimate_expires_for_rr_only_recovery_without_twcc_loss_feedback() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        let mut now = start;
        for _ in 0..12 {
            bwe.on_congestion_signal(now, true);
            now += STEP_DOWN_COOLDOWN;
        }
        assert_eq!(bwe.target_kbps(), 4_000);

        // The estimate arrived without any TWCC loss sample ever timestamping `last_twcc_at`.
        assert_eq!(bwe.on_bwe(now, twcc(1_000, false)), None);
        assert_eq!(bwe.last_estimate_kbps(), Some(1_000));

        let t0 = now + Duration::from_secs(10);
        assert_eq!(bwe.on_egress_stats(t0, 0, 1_000, Some(0.0)), None);
        assert_eq!(bwe.last_estimate_kbps(), None);
        let recovered = bwe
            .on_egress_stats(t0 + STEP_UP_HOLD, 0, 2_000, Some(0.0))
            .expect("stale non-probe estimate must expire independently of TWCC loss clocks");
        assert!(recovered > 4_000, "{recovered}");
    }

    #[test]
    fn clean_feedback_at_estimate_cap_does_not_pre_satisfy_recovery_hold() {
        let start = Instant::now();
        let mut bwe = WebRtcBwe::new(20_000);
        // This estimate caps the target at 10.8 Mbps (already reached).
        assert_eq!(bwe.on_bwe(start, twcc(12_000, true)), Some(10_800));

        // Clean feedback for longer than STEP_UP_HOLD at the cap has no upward headroom and
        // must not accumulate recovery time.
        for tick in 0..=12u32 {
            let at = start + STATS_INTERVAL * tick;
            assert_eq!(
                bwe.on_twcc_stats(at, Some(0.0), Some(Duration::from_millis(2))),
                None
            );
            assert_eq!(bwe.target_kbps(), 10_800);
        }

        // A higher estimate starts the full hold instead of stepping up immediately.
        let raised = start + STATS_INTERVAL * 12 + Duration::from_millis(1);
        assert_eq!(bwe.on_bwe(raised, twcc(20_000, true)), None);
        assert_eq!(bwe.target_kbps(), 10_800);
        assert_eq!(
            bwe.on_bwe(
                raised + STEP_UP_HOLD - Duration::from_millis(1),
                twcc(20_000, true)
            ),
            None
        );
        let up = bwe
            .on_bwe(raised + STEP_UP_HOLD, twcc(20_000, true))
            .expect("first step after fresh hold");
        assert!(up > 10_800 && up <= 20_000, "{up}");
    }
}
