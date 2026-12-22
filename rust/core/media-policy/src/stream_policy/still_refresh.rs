//! When a picture that has stopped changing is sent again.

use crate::capture_policy::grid_next;
use crate::rtsp::Negotiated;
use std::time::{Duration, Instant};

/// When the stream sends an unchanged picture again.
///
/// Every client keeps showing the last picture it got, so a running game needs
/// no resends: one between two of its frames only occupies the encoder and the
/// link when the next frame arrives. A picture that stopped changing is sent
/// again because the encoder sharpens it a little each time, and because a
/// client that lost the end of a picture notices only when more packets
/// arrive. Both matter right after the picture stopped, so resends start at
/// the stream rate and come further apart the longer it stays still.
///
/// They count toward no rate and never move the pacing of new pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StillRefresh {
    /// The shortest and the longest time between two resends.
    first: Duration,
    last: Duration,
    hold: Duration,
    /// Resends come this fraction of the time the picture has been still apart.
    fraction: u32,
    /// When the picture last changed, or was encoded again as a keyframe.
    since: Option<Instant>,
    due: Instant,
    /// The stream's period, when the latest picture went to the encoder, and
    /// how many in a row have come a period apart since the rate changed, until
    /// the client can know it (`show_rate`).
    period: Duration,
    sent: Option<Instant>,
    showing: Option<(u32, Instant)>,
}
impl StillRefresh {
    /// Pictures at most this far apart are a running game, a video or an
    /// animation: nothing is sent again before one is this late. A 24 fps film
    /// reaches a 60 Hz display 33 and 50 ms apart in turn, plus some jitter.
    const LIVE: Duration = Duration::from_millis(60);
    /// The longest time between two resends unless the user set a rate.
    const SLOWEST: Duration = Duration::from_millis(500);
    /// Resends a second a display that follows the stream (VRR) gets at most:
    /// the low end of such a display's range, so a still picture does not
    /// speed up its refresh.
    const VRR_FPS: u32 = 48;

    /// `minimum_fps_target` as configured: a positive number is the rate of a
    /// still picture throughout, anything else is automatic. A VRR stream of
    /// the desktop (`desktop`) stays at 48 fps.
    pub fn new(now: Instant, stream: &Negotiated, minimum_fps_target: &str, desktop: bool) -> Self {
        let period = crate::framegen::Rate(stream.fps_millihz()).period();
        let fps = f64::from(stream.fps_millihz()) / 1000.;
        let explicit = butterpollo_config::config::number_text(minimum_fps_target)
            .parse::<f64>()
            .ok()
            .filter(|rate| rate.is_finite() && *rate > 0.)
            .map(|rate| rate.max(1.));
        let (first, last) = match explicit {
            Some(rate) if rate < fps => {
                let every = Duration::from_secs_f64(1. / rate);
                (every, every)
            }
            Some(_) => {
                let every = period.min(Duration::from_secs(1));
                (every, every)
            }
            None => {
                let slowest = Self::SLOWEST;
                if stream.vrr_low_latency {
                    let first = period
                        .max(Duration::from_secs(1) / Self::VRR_FPS)
                        .min(slowest);
                    (first, if desktop { first } else { slowest })
                } else {
                    (period.min(slowest), slowest)
                }
            }
        };
        Self {
            first,
            last,
            hold: first.max(Self::late(period)),
            // PyroWave codes every picture on its own: sending one again costs
            // a whole frame and sharpens nothing.
            fraction: if stream.codec == 3 { 1 } else { 8 },
            since: None,
            due: now + first,
            period,
            sent: None,
            showing: None,
        }
    }
    /// How late the next picture of a running source may come before the latest
    /// one counts as still, in a stream with this period.
    pub fn late(period: Duration) -> Duration {
        period * Self::LIVE.as_nanos().div_ceil(period.as_nanos().max(1)) as u32
    }
    /// The client has just changed the stream's rate. Nightjar on a computer up
    /// to 8.0.1 takes a rate back unless seven pictures in a row come at it
    /// within five seconds (`FPS_EVIDENCE_FRAMES`), and a game below it brings
    /// none: until they have gone out, for a second at most, the stream keeps a
    /// beat (`beat`).
    pub fn show_rate(mut self, now: Instant) -> Self {
        self.showing = Some((0, now + Duration::from_secs(1)));
        self.due = now + self.period;
        self
    }
    /// While the stream shows a new rate, when the next picture goes out, new
    /// or not. It is stamped then: when the pictures of a game below the rate
    /// were presented is on no beat.
    pub fn beat(&self) -> Option<Instant> {
        self.showing.is_some().then_some(self.due)
    }
    fn sent(&mut self, begin: Instant) {
        let gap = self
            .sent
            .replace(begin)
            .map(|sent| begin.saturating_duration_since(sent));
        if let Some((row, until)) = &mut self.showing {
            let at_rate = gap.is_some_and(|gap| gap.abs_diff(self.period) <= self.period / 8);
            *row = if at_rate { *row + 1 } else { 0 };
            if *row >= 6 || begin >= *until {
                self.showing = None;
            }
        }
    }
    /// When the picture is sent again unless it changes first.
    pub fn due(&self) -> Instant {
        self.due
    }
    /// How long after a picture of a running source the first resend comes:
    /// whole stream periods, so that a client which times its display by the
    /// frames it gets (Phase Lock) sees the resend on their beat.
    #[cfg(test)]
    pub(super) fn hold(&self) -> Duration {
        self.hold
    }
    /// The encoder took a changed picture at `begin`, or the same one again as
    /// a keyframe, which starts over at a keyframe's quality. The first one of a
    /// stream is no running source yet.
    pub fn changed(&mut self, begin: Instant) {
        self.sent(begin);
        let live = self
            .since
            .is_some_and(|since| begin.saturating_duration_since(since) <= Self::LIVE);
        self.since = Some(begin);
        self.due = if self.showing.is_some() {
            grid_next(self.due, begin, self.period) + self.period
        } else if live {
            begin + self.hold
        } else {
            begin + self.first
        };
    }
    /// The encoder took the unchanged picture again at `begin`. The next resend
    /// counts from the slot this one filled: counted from `begin`, the loop's
    /// wake-up time added up to about 170 of 180 resends a second (#110).
    pub fn resent(&mut self, begin: Instant) {
        self.sent(begin);
        let still = self.since.map_or(Duration::ZERO, |since| {
            begin.saturating_duration_since(since)
        });
        let step = if self.showing.is_some() {
            self.period
        } else {
            (still / self.fraction).clamp(self.first, self.last)
        };
        self.due = grid_next(self.due, begin, step) + step;
    }
}
