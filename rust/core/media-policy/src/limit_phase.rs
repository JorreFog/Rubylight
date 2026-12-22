//! Steers a frame limiter so that a game's pictures reach the client just before its latch.
//!
//! At the display's exact rate ([`crate::client_refresh`]) pictures keep their place within a
//! refresh, but which place is chance. Each picture then waits anywhere from nothing to a whole
//! refresh for its latch, or misses it. The capture cannot move them without holding them. The
//! limiter can: a limit a little lower brings each picture a little later.
//!
//! Where the latch is, the client's reports say (control message 0x5530), twice a second and with
//! an error of a millisecond. Where the pictures are, the times the host took them say, at once: not
//! the times they were sent, which vary by milliseconds with a picture's size. So the reports only
//! keep the latch's place in the host's clock, and the limit follows the pictures.
//!
//! The limiter takes a new limit from one frame to the next, so the limit is moved all the time, by
//! at most 0.7 %.
use crate::framegen::Rate;
use rubylight_protocol::phase_lock::Report;
use std::{collections::VecDeque, time::Instant};

/// How long before the latch the early edge of the pictures is held, in milliseconds. On an Odin 2
/// Portal at 120 Hz, 3 ms showed 99.8 % of them one refresh after the other; at 2 ms whole groups
/// missed the latch.
const MARGIN: f64 = 3.;
/// How much of the way to their place the pictures are moved in a second.
const GAIN: f64 = 1.;
/// The most the pictures are moved, in milliseconds a second: the limit changes by 0.5 % and a
/// frame time at 120 Hz by 42 µs.
const FASTEST: f64 = 5.;
/// The most a display and a limiter are taken to be off their rates, in the same unit. A display's
/// rate was found 0.1 % from the one measured hours before.
const OFF_RATE: f64 = 2.;
/// Seconds in which pictures that are not in their place must have come closer to it.
const TRIAL: f64 = 2.;
/// Without a report for this long, the latch's place is no longer known.
const TIMEOUT: f64 = 3.;
/// Sent frames that say where the pictures are now.
const NOW: usize = 12;
const EVERY: f64 = 0.1;
/// Sent frames remembered: a report covers up to 256.
const FRAMES: usize = 256;

/// Where the latch is: the lead of a picture sent at a whole number of refreshes.
#[derive(Clone, Copy)]
struct Latch {
    lead: f64,
    /// How the lead grows, in milliseconds a second: the display is off the rate assumed.
    drift: f64,
    at: f64,
    target: f64,
    reports: u32,
    /// Reports in a row that say another place: one of them is a late burst on Wi-Fi.
    strays: u32,
}

/// Places within a refresh are in milliseconds, times in seconds since `epoch`. A limit is given as
/// how much later each second it brings the pictures than `base`, in milliseconds.
#[derive(Default)]
pub struct LimitPhase {
    epoch: Option<Instant>,
    sent: VecDeque<f64>,
    base: Rate,
    /// The display's refresh in milliseconds: one of its refreshes at `base`, or an even part.
    period: f64,
    latch: Option<Latch>,
    /// The limit in force.
    limit: Option<Rate>,
    /// When the pictures were how far from their place, to see that they follow the limit.
    trial: Option<(f64, f64)>,
    /// Until when a game that does not follow is left alone, and for how long the last time.
    rest: f64,
    pause: f64,
    looked: f64,
}

/// `value` as a place within the refresh that starts at `from`.
fn within(value: f64, from: f64, period: f64) -> f64 {
    from + (value - from).rem_euclid(period)
}
fn nearest(value: f64, period: f64) -> f64 {
    within(value, -period / 2., period)
}

impl LimitPhase {
    fn seconds(&self, at: Instant) -> f64 {
        self.epoch.map_or(0., |epoch| {
            at.saturating_duration_since(epoch).as_secs_f64()
        })
    }
    /// A frame has left the host that it took from the capture at `at`.
    pub fn sent(&mut self, at: Instant) {
        self.epoch.get_or_insert(at);
        if self.sent.len() == FRAMES {
            self.sent.pop_front();
        }
        self.sent.push_back(self.seconds(at));
    }
    /// `at_120` milliseconds, less on a faster display.
    fn scaled(&self, at_120: f64) -> f64 {
        at_120.min(at_120 * self.period * 0.12)
    }
    /// The middle place of the last frames, and how far apart most of them are.
    fn place(&self, frames: usize) -> Option<(f64, f64)> {
        let last = *self.sent.back()? * 1e3;
        if frames == 0 || frames > self.sent.len() {
            return None;
        }
        // Around the last one, as a cluster can lie across the start of a refresh.
        let mut around: Vec<f64> = self
            .sent
            .range(self.sent.len() - frames..)
            .map(|at| nearest(at * 1e3 - last, self.period))
            .collect();
        around.sort_by(f64::total_cmp);
        let spread = around[frames * 9 / 10] - around[frames / 10];
        Some(((last + around[frames / 2]) % self.period, spread))
    }

    pub fn report(&mut self, report: &Report, now: Instant) {
        // Pictures ready at any time within a refresh: the game is not at its limit.
        if self.base.0 == 0 || report.period_ns == 0 || report.spread_ns > report.period_ns / 2 {
            return;
        }
        let base = 1e6 / f64::from(self.base.0);
        let refreshes = (base * 1e6 / f64::from(report.period_ns)).round().max(1.);
        if self.period != base / refreshes {
            self.period = base / refreshes;
            self.latch = None;
        }
        let frames = usize::from(report.frames).min(self.sent.len());
        // Moved in between, they say nothing about one place.
        let Some((place, _)) = self
            .place(frames)
            .filter(|(_, spread)| *spread <= self.scaled(2.5))
        else {
            return;
        };
        let (at, period) = (self.seconds(now), self.period);
        let lead = f64::from(report.lead_ns) / 1e6 + place;
        // Short of half a refresh, or early pictures would read as late ones.
        let target = MARGIN
            .max(f64::from(report.spread_ns) / 2e6)
            .min(period * 0.4);
        let stray = self.scaled(1.5);
        let new = Latch {
            lead,
            drift: 0.,
            at,
            target,
            reports: 1,
            strays: 0,
        };
        let Some(latch) = self.latch.as_mut().filter(|latch| at - latch.at < TIMEOUT) else {
            self.latch = Some(new);
            return;
        };
        let elapsed = at - latch.at;
        let expected = latch.lead + latch.drift * elapsed;
        let error = nearest(lead - expected, period);
        if error.abs() > stray {
            latch.strays += 1;
            if latch.strays == 3 {
                *latch = Latch {
                    drift: latch.drift,
                    ..new
                };
            }
            return;
        }
        latch.reports += 1;
        latch.lead = expected + error * (1. / f64::from(latch.reports)).max(0.2);
        if latch.reports > 4 {
            let drift = latch.drift + 0.03 * error / elapsed.max(0.2);
            latch.drift = drift.clamp(-OFF_RATE, OFF_RATE);
        }
        (latch.at, latch.target, latch.strays) = (at, target, 0);
    }

    /// Whether [`Self::take`] is to look again, ten times a second.
    pub fn due(&mut self, now: Instant) -> bool {
        let at = self.seconds(now);
        let due = at >= self.looked + EVERY;
        if due {
            self.looked = at;
        }
        due
    }
    /// The limit to set now, where it is to change. `base` is the one in force without this.
    pub fn take(&mut self, base: Rate, now: Instant) -> Option<Rate> {
        let at = self.seconds(now);
        if self.base != base {
            // The limiter was set to it. The latch keeps its place only at the same rate.
            *self = Self {
                epoch: self.epoch,
                sent: std::mem::take(&mut self.sent),
                base,
                looked: at,
                ..Self::default()
            };
        }
        let later = match self.latch.filter(|latch| at - latch.at < TIMEOUT) {
            Some(latch) if latch.reports >= 2 => latch.drift + self.correction(&latch, at)?,
            Some(_) => return None,
            None => 0.,
        };
        let limit = Rate((f64::from(base.0) * (1. - later / 1e3)).round() as u32);
        (self.limit.replace(limit).unwrap_or(base) != limit).then_some(limit)
    }
    /// How much later each second the pictures are to come, in milliseconds, to reach their place.
    fn correction(&mut self, latch: &Latch, at: f64) -> Option<f64> {
        let last = NOW as f64 * 1e3 / f64::from(self.base.0);
        let (place, spread) = self.place(NOW)?;
        if self.sent[self.sent.len() - NOW] < at - 1.6 * last || spread > self.scaled(3.5) {
            return None;
        }
        let early = latch.lead + latch.drift * (at - latch.at) - place - latch.target;
        // The way that does not cross the latch, unless they are only just too close to it.
        let early = within(early, (1. - latch.target).min(0.), self.period);
        if at < self.rest {
            return Some(0.);
        }
        // A game held by its display's refresh stays where it is: only its rate would suffer.
        if early.abs() < self.scaled(1.) {
            (self.trial, self.pause) = (None, 0.);
        } else {
            let (since, from) = *self.trial.get_or_insert((at, early));
            if at - since > TRIAL {
                self.trial = None;
                if (from - early).abs() < self.scaled(0.8) {
                    self.pause = (self.pause * 2.).clamp(4., 60.);
                    self.rest = at + self.pause;
                    return Some(0.);
                }
            }
        }
        Some((early * GAIN).clamp(-FASTEST, FASTEST))
    }
}

#[cfg(test)]
mod tests;
