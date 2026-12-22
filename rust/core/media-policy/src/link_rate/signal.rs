//! Periodic evaluation tick, RTT floor and standing-queue detection, and loss/delivery estimation.

use std::time::{Duration, Instant};

use super::{Evidence, LinkRate, State, types::*};

/// Require a much flatter path for a speculative floor change than for ordinary probes.
const FLAT_MARGIN: Duration = Duration::from_millis(2);

pub(super) struct FlatRtt {
    since: Instant,
    last: Instant,
    low: Duration,
    high: Duration,
}

impl LinkRate {
    /// Report whether another controller capped the last target. Traffic
    /// can still be busy at the lower rate and reveal a standing queue.
    pub fn set_probe_capped(&mut self, capped: bool) {
        self.probe_capped = capped;
    }

    /// Call every feedback tick (8 ms is fine; it evaluates every 100 ms). Returns
    /// the encoder bitrate to use while limited, `None` while `Full` or off.
    /// `fec` is the FEC percentage now in use, `current_kbps` the bitrate the
    /// encoder runs at, `busy` whether video traffic is busy
    /// (`LinkControl::busy`), and `rtt` the control RTT (zero when unknown).
    pub fn tick(
        &mut self,
        now: Instant,
        rtt: Duration,
        fec: usize,
        period: Duration,
        current_kbps: u32,
        busy: bool,
    ) -> Option<u32> {
        if !self.is_active() {
            return None;
        }
        self.rtt = rtt;
        self.static_picture = !busy;
        // An entire capped interval can fit between two evaluations. The
        // return at the end of this tick includes any withdrawn proposal.
        if self.probe_capped {
            self.cap_probe(now, fec, period);
        }
        if self.next_eval.is_none_or(|at| now >= at) {
            self.probe_from = None;
            self.next_eval = Some(now + EVALUATE_EVERY);
            self.observe_rtt(now, rtt);
            self.observe_flat_rtt(now);
            self.events.roll(now);
            self.events.prune(now);
            self.expire_encoder_floor(now);
            // A verification step also needs to have reached the encoder.
            // Keep the ordinary standing-queue watch live at any busy rate.
            let verification = self.pending[0].and_then(|step| step.verify_floor);
            let probe_load = busy
                && !self.probe_capped
                && (verification.is_none() || current_kbps >= self.encoder_kbps(fec, period));
            if let Some(why) = self.triggered(now) {
                self.clear_queue_watch();
                self.on_evidence(now, why, fec, period, current_kbps);
            } else if self.standing_queue(now, busy) {
                self.queue_cut(now, fec, period, current_kbps);
            } else if verification.is_some() && self.has_loss() {
                self.abort_verification(now, fec, period);
            } else if self.verification_queued(now, verification, probe_load) {
                self.queue_cut(now, fec, period, current_kbps);
            } else if self.state != State::Full {
                self.advance(now, probe_load, fec, period);
            }
        }
        (self.state != State::Full).then(|| self.encoder_kbps(fec, period))
    }

    fn observe_rtt(&mut self, now: Instant, rtt: Duration) {
        if !rtt.is_zero() && self.ping_fresh(now) {
            self.minimum_rtt = Some(self.minimum_rtt.map_or(rtt, |m| m.min(rtt)));
            self.rtt_floor.observe(now, rtt);
            // While healthy at the requested rate with no standing queue, if
            // the rolling 30 s floor has continuously moved past an older
            // minimum (e.g. Wi-Fi power-save activation or a band/route shift),
            // re-baseline `minimum_rtt` to that floor so `rtt_elevated()` does
            // not stay stuck true, disable calm-picture cut holding, or block
            // recovery probes after a later dip.
            if self.state == State::Full
                && self.queue_since.is_none()
                && self.rtt_floor.len() >= FLOOR_REBASELINE_BUCKETS
                && self.rtt_floor.span()
                    >= QUEUE_FLOOR_WINDOW.saturating_sub(Duration::from_secs(2))
                && let Some(floor) = self.rtt_floor.floor()
                && self.minimum_rtt.is_some_and(|min| floor > min)
                && rtt <= floor + QUEUE_MARGIN
            {
                self.minimum_rtt = Some(floor);
                self.excess_credit = 0;
                self.excess_high = 0;
            }
        }
    }

    /// Only reconsider a small, flat shift after a loss cut. Never age away
    /// a queue cut, a known bottleneck or a rise as large as the queue margin.
    /// Require continuous motion, pings and no loss (including repaired blocks).
    fn observe_flat_rtt(&mut self, now: Instant) {
        let rtt = self.rtt;
        if self.state != State::Limited
            || self.loss_cut_at.is_none()
            || self.learned.is_some()
            || self.static_picture
            || self.probe_capped
            || !self.ping_fresh(now)
            || !self.rtt_elevated()
            || self.minimum_rtt.is_none_or(|min| rtt >= min + QUEUE_MARGIN)
            || self.queue_peak >= QUEUE_MARGIN
            || self.pending[0].is_some()
            || !self.clean_for_verification(now)
        {
            self.flat_rtt = None;
            return;
        }
        if let Some(flat) = &mut self.flat_rtt
            && now.saturating_duration_since(flat.last) < LOSS_WINDOW
            && flat.high.max(rtt) - flat.low.min(rtt) <= FLAT_MARGIN
        {
            flat.low = flat.low.min(rtt);
            flat.high = flat.high.max(rtt);
            flat.last = now;
        } else {
            self.flat_rtt = Some(FlatRtt {
                since: now,
                last: now,
                low: rtt,
                high: rtt,
            });
        }
    }

    /// One high sample may belong to a momentarily idle picture: the host
    /// caches its busy verdict. Hold confirmation immediately, but only blame
    /// the step if the rise persists across a fresh traffic sample.
    fn verification_queued(&mut self, now: Instant, floor: Option<Duration>, loaded: bool) -> bool {
        if loaded
            && self.ping_fresh(now)
            && floor.is_some_and(|floor| self.rtt > floor + FLAT_MARGIN)
        {
            let since = *self.verification_rise.get_or_insert(now);
            now.saturating_duration_since(since) >= crate::link_control::BUSY_WINDOW
        } else {
            self.verification_rise = None;
            false
        }
    }

    fn has_loss(&self) -> bool {
        !self.events.unrecoverable.is_empty()
            || !self.events.requests.is_empty()
            || !self.events.uncovered_requests.is_empty()
            || !self.events.send_losses.is_empty()
    }

    pub(super) fn clean_for_verification(&self, now: Instant) -> bool {
        !self.rtt.is_zero()
            && self.verification_rise.is_none()
            && self.events.missing == 0
            && !self.has_loss()
            && self
                .reorder_at
                .is_none_or(|at| now.saturating_duration_since(at) >= EVIDENCE_WINDOW)
    }

    pub(super) fn verify_floor(&self, now: Instant) -> Option<Duration> {
        self.flat_rtt
            .as_ref()
            .filter(|flat| now.saturating_duration_since(flat.since) >= QUEUE_FLOOR_WINDOW)
            .map(|flat| flat.low)
    }

    pub(super) fn rtt_floor(&self) -> Option<Duration> {
        self.rtt_floor.floor()
    }

    pub(super) fn clear_queue_watch(&mut self) {
        self.queue_since = None;
        self.queue_full_excess = None;
        self.queue_recent.clear();
    }

    /// The RTT has been over the floor by [`QUEUE_MARGIN`] in every sample for
    /// [`QUEUE_HOLD`] while video is busy: a lossless queue stands in the path.
    /// A queue that a cut did not change at all is no queue (see
    /// [`QUEUE_FLAT_MS`]): the floor is re-learned and this says no.
    fn standing_queue(&mut self, now: Instant, busy: bool) -> bool {
        let excess = self
            .rtt_floor()
            .filter(|_| !self.rtt.is_zero())
            .map(|floor| self.rtt.saturating_sub(floor));
        if excess.is_some_and(|excess| excess <= QUEUE_MARGIN) {
            // The RTT came back: the queue is over, the next is a new one.
            self.queue_excess = None;
            self.queue_steps = 0;
        }
        if !(busy && self.ping_fresh(now) && excess.is_some_and(|e| e > QUEUE_MARGIN)) {
            self.clear_queue_watch();
            return false;
        }
        if self.queue_quiet_until.is_some_and(|until| now < until) {
            return false;
        }
        let caused = self.queue_excess.is_some()
            || self.pending.iter().any(Option::is_some)
            || self
                .loss_cut_at
                .is_some_and(|at| now.saturating_duration_since(at) <= QUEUE_RAISED)
            || self
                .raised_at
                .is_some_and(|at| now.saturating_duration_since(at) <= QUEUE_RAISED);
        let since = match self.queue_since {
            Some(since) => since,
            None => {
                // Only a queue the stream's own rate can have made: one that
                // starts soon after a probe step or while one is unconfirmed
                // (behind a deep buffer a small step fills it slowly), goes
                // on after a cut, or begins growing into a deep buffer while
                // busy in `State::Full`. A slower route or a flat RTT shift
                // shows no growth and is ignored.
                if !caused && self.state != State::Full {
                    return false;
                }
                self.queue_since = Some(now);
                self.queue_full_excess = None;
                self.queue_recent.clear();
                now
            }
        };
        if let Some(cur) = excess {
            if cur >= QUEUE_FULL_MARGIN {
                self.queue_full_excess.get_or_insert(cur);
            } else {
                self.queue_full_excess = None;
            }
            while self
                .queue_recent
                .get(1)
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= QUEUE_HOLD)
            {
                self.queue_recent.pop_front();
            }
            if self.queue_recent.len() >= 32 {
                self.queue_recent.pop_front();
            }
            self.queue_recent.push_back((now, cur));
        }
        if now.saturating_duration_since(since) < QUEUE_HOLD {
            return false;
        }
        if !caused {
            // From initial `State::Full` (no prior cut or probe), require a
            // deep queue (`>= QUEUE_FULL_MARGIN`), measurable growth *after*
            // crossing `QUEUE_FULL_MARGIN` (`>= full_start + QUEUE_GROWTH_MARGIN`),
            // and sustained (non-decelerating) growth across the second half of
            // `QUEUE_HOLD`: an EWMA of a flat route-change RTT step decays by
            // `e^-1` per second (`second_half < first_half / 2`), whereas a
            // genuinely filling buffer keeps climbing.
            let growing_after_full = self
                .queue_full_excess
                .zip(excess)
                .is_some_and(|(full_start, cur)| cur >= full_start + QUEUE_GROWTH_MARGIN);
            let growing_recently = excess.is_some_and(|cur| {
                let Some(&(_, first_excess)) = self.queue_recent.front() else {
                    return false;
                };
                let Some(&(_, mid_excess)) = self
                    .queue_recent
                    .iter()
                    .rev()
                    .find(|(at, _)| now.saturating_duration_since(*at) >= QUEUE_HOLD / 2)
                else {
                    return false;
                };
                let first_half = mid_excess.saturating_sub(first_excess);
                let second_half = cur.saturating_sub(mid_excess);
                second_half >= QUEUE_GROWTH_MARGIN / 2
                    && second_half.saturating_mul(2) >= first_half
            });
            let growing_full_queue = self.state == State::Full
                && excess.is_some_and(|e| e >= QUEUE_FULL_MARGIN)
                && growing_after_full
                && growing_recently;
            if !growing_full_queue {
                return false;
            }
        }
        if let (Some(before), Some(excess)) = (self.queue_excess, excess) {
            let slack = (before / 4).max(Duration::from_millis(QUEUE_FLAT_MS));
            if excess + slack < before {
                // Draining, only slowly: the cut works, wait for it. The
                // ENet round trip is smoothed and lags a queue by seconds.
                self.queue_excess = Some(excess);
                self.clear_queue_watch();
                return false;
            }
            let flat = excess.abs_diff(before) <= slack;
            if flat || self.queue_steps >= QUEUE_STEPS_MAX {
                // A slower route, or a flow that keeps the queue full whatever
                // the stream sends. Only the queue's own floor is re-learned:
                // `minimum_rtt` stays, so `rtt_elevated` keeps holding probes
                // and the reorder baseline sees the same RTT as before. No
                // new queue is looked for until a probe raises the rate again.
                self.rtt_floor.reset(now, self.rtt);
                self.raised_at = None;
                self.loss_cut_at = None;
                self.clear_queue_watch();
                self.queue_excess = None;
                self.queue_steps = 0;
                return false;
            }
        }
        true
    }

    pub(super) fn ping_fresh(&self, now: Instant) -> bool {
        self.last_ping
            .is_some_and(|at| now.saturating_duration_since(at) < PING_FRESH)
    }

    pub(super) fn rtt_elevated(&self) -> bool {
        !self.rtt.is_zero()
            && self
                .minimum_rtt
                .is_some_and(|min| self.rtt > min + (min / 2).max(Duration::from_millis(8)))
    }

    /// The RTT over its floor right now.
    pub(super) fn queue_excess_now(&self) -> Duration {
        self.rtt_floor()
            .filter(|_| !self.rtt.is_zero())
            .map_or(Duration::ZERO, |floor| self.rtt.saturating_sub(floor))
    }

    fn triggered(&self, now: Instant) -> Option<Trigger> {
        let e = &self.events;
        let evidence = e.evidence();
        let latch_failed = self.watching(now) && e.latch_failed;
        let (reason, share_known) = if evidence.unrecoverable_frames >= UNRECOVERABLE_FRAMES
            || (latch_failed && evidence.unrecoverable_frames > 0)
        {
            ("unrecoverable_frames", true)
        } else if evidence.loss_windows >= LOSS_WINDOWS {
            ("fec_loss_share", true)
        } else if evidence.send_losses >= SEND_LOSS_FRAMES {
            // Refused sends with a queue standing in the path are the path's
            // (a switch pausing the adapter); the PC's own only when flat.
            if self.host_only(&evidence) {
                ("send_losses", true)
            } else {
                ("send_losses_queued", true)
            }
        } else if ((!self.fec_status_seen || self.probe_unconfirmed(now))
            && evidence.keyframe_requests >= KEYFRAME_REQUESTS)
            || e.uncovered_requests.len() >= KEYFRAME_REQUESTS
            || (latch_failed && evidence.keyframe_requests > 0)
        {
            ("keyframe_requests", false)
        } else {
            return None;
        };
        Some(Trigger {
            reason,
            share_known,
            latch_failed,
            evidence,
        })
    }

    /// Just one run of adjacent failures on an established, flat path.
    /// There must already have been time to hear about the next frame.
    /// A loss still arriving at evaluation keeps the full cut, as do
    /// start-up, failed probes, queue growth and host send failures.
    pub(super) fn isolated_burst(&self, now: Instant, period: Duration) -> bool {
        let e = &self.events;
        self.state == State::Full
            && !self.static_picture
            && self.ping_fresh(now)
            && !self.rtt.is_zero()
            && self.rtt_floor.span() >= EVIDENCE_WINDOW
            && self.queue_excess_now() <= FLAT_MARGIN
            && !self.watching(now)
            && !self.host_limited(now)
            && e.unrecoverable.len() == UNRECOVERABLE_FRAMES
            && e.send_losses.is_empty()
            && e.hot == 0
            && e.first_loss.zip(e.last_loss).is_some_and(|(first, last)| {
                last.wrapping_sub(first) == UNRECOVERABLE_FRAMES as u32 - 1
                    && self
                        .sent(first)
                        .and_then(|s| s.at)
                        .zip(self.sent(last).and_then(|s| s.at))
                        .is_some_and(|(start, end)| {
                            end.saturating_duration_since(start) < WATCH_EVENT_GAP
                        })
            })
            && e.unrecoverable
                .iter()
                .all(|(at, _)| now.saturating_duration_since(*at) >= period)
    }

    /// Frames sent since the fence and since the first frame with loss
    /// evidence, within the evidence window: `(wire_bps, loss_share, frames, span_s)`.
    pub(super) fn delivered_with_window(&self, now: Instant) -> Option<(u64, f64, usize, f64)> {
        let mut frames = 0usize;
        let (mut first, mut last): (Option<Instant>, Option<Instant>) = (None, None);
        let (mut bytes, mut first_bytes, mut packets, mut missing) = (0u64, 0u64, 0u64, 0u64);
        for s in self.ring.iter() {
            let Some(at) = s.at else { continue };
            if now.saturating_duration_since(at) >= EVIDENCE_WINDOW
                || !self.fence.is_none_or(|f| f.admits(Some(s.frame), at))
                || self
                    .events
                    .first_loss
                    .is_some_and(|first| s.frame.wrapping_sub(first) >= 1 << 31)
                || self
                    .events
                    .last_loss
                    .is_some_and(|last| last.wrapping_sub(s.frame) >= 1 << 31)
            {
                continue;
            }
            frames += 1;
            bytes += u64::from(s.bytes);
            packets += u64::from(s.packets);
            missing += u64::from(s.missing);
            if first.is_none_or(|f| at < f) {
                first = Some(at);
                first_bytes = u64::from(s.bytes);
            }
            if last.is_none_or(|l| at > l) {
                last = Some(at);
            }
        }
        let span = last?.saturating_duration_since(first?).as_secs_f64();
        if frames < 2 || span <= 0. || packets == 0 {
            return None;
        }
        let e = &self.events;
        let packet_share = (missing as f64 / packets as f64).min(1.);
        let frame_share =
            ((e.unrecoverable.len() + e.send_losses.len()) as f64 / frames as f64).min(1.);
        Some((
            ((bytes - first_bytes) as f64 * 8. / span) as u64,
            packet_share.max(frame_share).min(MAX_LOSS_SHARE),
            frames,
            span,
        ))
    }

    /// The largest frame the loss can have come from, as the wire rate of a
    /// stream of such frames: a keyframe or a scene cut among small frames may
    /// be what the path lost to, and a lower bitrate makes those smaller. That
    /// is a frame between the first and the last with loss evidence, or one of
    /// the [`LARGE_FRAME_LEAD`] before the first. Frames after the last do not
    /// count: the keyframe that repairs a loss is sent because of it, and it
    /// is in the window by the time the cut is weighed. Rebuilt by error
    /// correction it is no loss evidence (`on_status`, while the RTT is flat);
    /// lost too, it is the last such frame and counts. Without a frame to
    /// place the loss at, every frame of the window counts.
    pub(super) fn largest_frame_bps(&self, now: Instant, period: Duration) -> Option<u64> {
        let e = &self.events;
        let bytes = self
            .ring
            .iter()
            .filter(|s| {
                s.at.is_some_and(|at| {
                    now.saturating_duration_since(at) < EVIDENCE_WINDOW
                        && self.fence.is_none_or(|f| f.admits(Some(s.frame), at))
                }) && e.first_loss.is_none_or(|first| {
                    s.frame.wrapping_sub(first.wrapping_sub(LARGE_FRAME_LEAD)) < 1 << 31
                }) && e
                    .last_loss
                    .is_none_or(|last| last.wrapping_sub(s.frame) < 1 << 31)
            })
            .map(|s| u64::from(s.bytes))
            .max()?;
        Some((bytes as f64 * 8. / period.as_secs_f64().max(1e-6)) as u64)
    }

    /// Frames the host's socket refused, with no client loss and no queue
    /// behind them: the PC's limit, which teaches no learned ceiling. Field
    /// log 2026-11-17: refusals came in the same seconds as hundreds of
    /// unrecoverable frames and a 200 ms round trip, where they are the path's.
    pub(super) fn host_only(&self, evidence: &Evidence) -> bool {
        evidence.send_losses >= SEND_LOSS_FRAMES
            && evidence.unrecoverable_frames < UNRECOVERABLE_FRAMES
            && evidence.loss_windows < LOSS_WINDOWS
            && !self.rtt_elevated()
    }
}
