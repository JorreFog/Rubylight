//! The exact refresh rate of a client's display, in the host's clock.
//!
//! A display's nominal rate is not the rate it runs at: an Odin 2 Portal says 120.00 Hz and
//! latches 119.73 times a second. A game limited to the nominal rate then makes a picture too
//! many every few seconds, and until it is dropped each picture waits longer for its latch.
//!
//! Clients already say, about every 500 ms, how long before the latch their frames were ready
//! (control message 0x5530, [`crate::phase_sync`]). That lead alone moves back and forth, but
//! `send time + lead` always falls on the display's own grid. So for each rate near the nominal
//! one, [`ClientRefresh`] adds up where the reports fall within a refresh of that rate: at the
//! true rate they agree, at any other they spread out.
use crate::framegen::Rate;
use rubylight_protocol::phase_lock::Report;
use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Instant,
};

/// How far from the nominal rate a display may be, in parts per million.
const RANGE_PPM: i64 = 5_000;
/// The step between the rates tried: 0.003 Hz at 120 Hz.
const STEP_PPM: i64 = 25;
/// Reports a measurement takes, about 30 s of them.
const REPORTS: u32 = 60;
/// How well the reports have to agree at the best rate, from 0 to 1. Reports without a common
/// rate reach 0.24 at one of the rates tried.
const AGREEMENT: f64 = 0.4;
/// Sent frames remembered: a report covers up to 256.
const FRAMES: usize = 512;

/// Measures one stream's client. Reports of another nominal rate start it over.
#[derive(Default)]
pub struct ClientRefresh {
    sent: Mutex<Sent>,
    /// Held for up to a millisecond by a report, so never by a frame that leaves.
    measuring: Mutex<Measuring>,
}
#[derive(Default)]
struct Sent {
    epoch: Option<Instant>,
    /// When the last frames had left, in seconds since `epoch`.
    at: VecDeque<f64>,
}
#[derive(Default)]
struct Measuring {
    period_ns: u32,
    reports: u32,
    /// For each rate tried, the sum of the reports' unit vectors.
    sums: Vec<(f64, f64)>,
    found: Option<Rate>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ClientRefresh {
    /// A frame has left the host.
    pub fn sent(&self, at: Instant) {
        let mut sent = locked(&self.sent);
        let epoch = *sent.epoch.get_or_insert(at);
        if sent.at.len() == FRAMES {
            sent.at.pop_front();
        }
        sent.at
            .push_back(at.saturating_duration_since(epoch).as_secs_f64());
    }

    /// The display's rate, once for each complete measurement.
    pub fn take(&self) -> Option<Rate> {
        locked(&self.measuring).found.take()
    }

    /// Takes a report. [`Self::take`] has the rate when it completes a measurement; the next
    /// one starts right after it.
    pub fn report(&self, report: &Report) {
        let window: Vec<f64> = {
            let sent = locked(&self.sent);
            let frames = usize::from(report.frames).min(sent.at.len());
            sent.at.range(sent.at.len() - frames..).copied().collect()
        };
        let mut measuring = locked(&self.measuring);
        if let Some(rate) = measuring.measure(report, &window) {
            measuring.found = Some(rate);
        }
    }
}

impl Measuring {
    /// Takes a report on the frames that left at `sent`.
    fn measure(&mut self, report: &Report, sent: &[f64]) -> Option<Rate> {
        if report.period_ns == 0 {
            return None;
        }
        if report.period_ns != self.period_ns {
            self.period_ns = report.period_ns;
            self.restart();
        }
        // Frames ready at any time within a refresh say nothing about the latch.
        if sent.len() < 8 || report.spread_ns > report.period_ns / 4 * 3 {
            return None;
        }
        // The report's lead is its early edge; the middle of the frames is half the spread later.
        let lead = (f64::from(report.lead_ns) + f64::from(report.spread_ns) / 2.) / 1e9;
        let nominal = 1e9 / f64::from(report.period_ns);
        for (index, sum) in self.sums.iter_mut().enumerate() {
            let turn = std::f64::consts::TAU * rate_at(nominal, index);
            let (mut x, mut y) = (0., 0.);
            for at in sent {
                let (sin, cos) = (turn * (at + lead)).sin_cos();
                x += cos;
                y += sin;
            }
            let length = x.hypot(y);
            if length > 0. {
                sum.0 += x / length;
                sum.1 += y / length;
            }
        }
        self.reports += 1;
        if self.reports < REPORTS {
            return None;
        }
        let best = self
            .sums
            .iter()
            .map(|(x, y)| x.hypot(*y) / f64::from(self.reports))
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let last = self.sums.len() - 1;
        self.restart();
        best.filter(|(index, agreement)| *agreement >= AGREEMENT && *index > 0 && *index < last)
            .map(|(index, _)| Rate((rate_at(nominal, index) * 1000.).round() as u32))
    }

    /// Forgets the reports so far.
    fn restart(&mut self) {
        self.reports = 0;
        self.sums.clear();
        self.sums
            .resize((2 * RANGE_PPM / STEP_PPM + 1) as usize, (0., 0.));
    }
}

fn rate_at(nominal: f64, index: usize) -> f64 {
    nominal * (1. + (index as i64 * STEP_PPM - RANGE_PPM) as f64 / 1e6)
}

/// The rate that gives a display refreshing at `refresh` one picture for each of its refreshes,
/// or for every second, third and so on, as `stream` asks: 119.73 for 120 fps on a display of
/// 119.73 Hz, 59.87 for 60 fps. `stream` itself where no such rate is within half a percent.
pub fn exact_rate(stream: Rate, refresh: Rate) -> Rate {
    let every = (refresh.0 + stream.0 / 2) / stream.0.max(1);
    if every == 0 {
        return stream;
    }
    let exact = (refresh.0 + every / 2) / every;
    let near = u64::from(exact.abs_diff(stream.0)) * 1_000_000
        <= u64::from(stream.0) * RANGE_PPM.unsigned_abs();
    if near { Rate(exact) } else { stream }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A stream of `fps` to a display latching `refresh` times a second that says `nominal`,
    /// with up to `jitter_ms` of delay on each frame. Returns the first measurement.
    fn measure(fps: f64, refresh: f64, nominal: f64, jitter_ms: f64) -> Option<Rate> {
        let measured = ClientRefresh::default();
        let start = Instant::now();
        let (latch, period) = (1. / refresh, 1e9 / nominal);
        let mut seed = 7_u32;
        let mut window = Vec::new();
        for frame in 0..(fps * 40.) as u32 {
            let at = f64::from(frame) / fps;
            measured.sent(start + Duration::from_secs_f64(at));
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let ready = at + 0.012 + jitter_ms / 1e3 * f64::from(seed >> 16) / 65_536.;
            window.push(((ready / latch).ceil() * latch - ready) * 1e9);
            if window.len() as f64 >= fps / 2. {
                // As the client does it: around the circular mean, 10th to 90th percentile.
                let turn = std::f64::consts::TAU / period;
                let (y, x) = window.iter().fold((0., 0.), |(y, x), slack| {
                    (y + (slack * turn).sin(), x + (slack * turn).cos())
                });
                let centre = f64::atan2(y, x) / turn;
                let mut around: Vec<f64> = window
                    .iter()
                    .map(|slack| (slack - centre + period * 1.5).rem_euclid(period) - period / 2.)
                    .collect();
                around.sort_by(f64::total_cmp);
                let (low, high) = (around[around.len() / 10], around[around.len() * 9 / 10]);
                let report = Report {
                    frames: window.len() as u16,
                    period_ns: period as u32,
                    lead_ns: (centre + low) as i32,
                    spread_ns: (high - low) as u32,
                };
                window.clear();
                measured.report(&report);
                if let Some(rate) = measured.take() {
                    return Some(rate);
                }
            }
        }
        None
    }

    #[test]
    fn the_rate_a_display_runs_at_is_found_next_to_the_one_it_says() {
        for (fps, refresh, nominal) in [
            (120., 119.73, 120.),
            (119.73, 119.73, 120.),
            (60., 119.73, 120.),
            (60., 59.94, 60.),
            (90., 90.2, 90.),
        ] {
            let Rate(found) = measure(fps, refresh, nominal, 3.).expect("a measurement");
            assert!(
                (f64::from(found) / 1000. - refresh).abs() < 0.02,
                "{fps} fps on {refresh} Hz gave {found} mHz"
            );
        }
    }

    #[test]
    fn frames_that_come_at_any_time_measure_nothing() {
        assert_eq!(measure(120., 119.73, 120., 40.), None);
    }

    #[test]
    fn a_stream_gets_the_displays_rate_or_an_even_part_of_it() {
        let refresh = Rate(119_730);
        assert_eq!(exact_rate(Rate(120_000), refresh), refresh);
        assert_eq!(exact_rate(Rate(60_000), refresh), Rate(59_865));
        assert_eq!(exact_rate(Rate(30_000), refresh), Rate(29_933));
        // No even part of the display's rate is near these.
        assert_eq!(exact_rate(Rate(90_000), refresh), Rate(90_000));
        assert_eq!(exact_rate(Rate(144_000), refresh), Rate(144_000));
        assert_eq!(exact_rate(Rate(0), refresh), Rate(0));
    }
}
