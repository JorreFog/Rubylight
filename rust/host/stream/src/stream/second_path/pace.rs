//! How fast video leaves on the second path while the client asks for it at standby.
//!
//! The main path is silent then, so what waits must shrink while new pictures keep coming:
//! the pace is [`HEADROOM`] times what the stream takes now, whatever the path's limit is
//! ([`CopyLimit`](butterpollo_session::multilink::CopyLimit)), which nothing can raise while
//! the path rests. What the link itself can carry shows in how long ago the newest datagram
//! the client has left here. When that grows, a ceiling comes down, and rises again later.
use butterpollo_session::multilink::CopyLimit;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HEADROOM: f64 = 1.25;
/// The most, whatever the stream takes: a 2.4 GHz link was measured to take 0.1 s of it.
const MOST: u64 = 200_000_000;
/// The stream's rate is taken over this time.
const RATE_OVER: Duration = Duration::from_millis(100);
/// Datagrams this long under way wait in the link's buffer. A noisy link needs most of it
/// for a round trip.
const LATE: Duration = Duration::from_millis(60);
const ON_TIME: Duration = Duration::from_millis(30);
/// After this long without video, what has not arrived is lost.
const QUIET: Duration = Duration::from_millis(200);
/// Without a sign of trouble the ceiling rises this often.
const RISE_EVERY: Duration = Duration::from_secs(5);
/// How long and how closely departures are remembered.
const REMEMBERED: Duration = Duration::from_secs(1);
const APART: Duration = Duration::from_millis(1);
/// Datagrams it takes to judge the loss among them. A path at rest carries audio only, and a
/// few of those under way are a large part of it.
const ENOUGH: u64 = 300;

/// Why the pace is below what the stream asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lowered {
    /// What arrived last had been under way this long.
    Late(Duration),
    /// This many percent were lost.
    Lost(u64),
}

impl std::fmt::Display for Lowered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Late(by) => write!(f, "late by {} ms", by.as_millis()),
            Self::Lost(percent) => write!(f, "lost {percent} %"),
        }
    }
}

#[derive(Default)]
pub(super) struct Pace {
    /// What the main path sent lately, in bytes on the wire.
    stream: VecDeque<(Instant, usize)>,
    stream_bytes: usize,
    /// When video left, and how many datagrams had left by then, audio among them.
    left: VecDeque<(Instant, u64)>,
    /// The pace of the last of it.
    used: u64,
    /// Datagrams sent and lost when the path was last quiet.
    quiet: Option<(u64, u64)>,
    /// What the link was seen to carry; `None` when it carries all that was tried.
    ceiling: Option<u64>,
    /// What last lowered it, while it is there.
    pub lowered: Option<Lowered>,
    /// When the ceiling last changed.
    changed: Option<Instant>,
    /// Datagrams sent by the last fall. Until they arrived, the link says nothing new.
    fell_at: u64,
}

impl Pace {
    /// The main path sent `bytes`.
    pub fn stream(&mut self, now: Instant, bytes: usize) {
        self.stream.push_back((now, bytes));
        self.stream_bytes += bytes;
        while let Some((at, bytes)) = self.stream.front().copied()
            && now.saturating_duration_since(at) >= RATE_OVER
        {
            self.stream.pop_front();
            self.stream_bytes -= bytes;
        }
    }

    /// The pace while the client asks; `least` is what is known to fit otherwise.
    pub fn bps(&self, least: u64) -> u64 {
        let stream = self.stream_bytes as f64 * 8. / RATE_OVER.as_secs_f64();
        ((stream * HEADROOM) as u64)
            .max(least)
            .min(self.ceiling.unwrap_or(MOST))
            .min(MOST)
    }

    /// Video leaves at `bps`; with it `sent` datagrams have left.
    pub fn leaves(&mut self, now: Instant, sent: u64, bps: u64) {
        self.used = bps;
        match self.left.back_mut() {
            // The first of a group keeps its time, so a wait is never made too long by it.
            Some((at, count)) if now.saturating_duration_since(*at) < APART => *count = sent,
            _ => self.left.push_back((now, sent)),
        }
        while (self.left.front())
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= REMEMBERED)
        {
            self.left.pop_front();
        }
    }

    /// The path carries everything; there is no quiet time to compare with.
    pub fn forget(&mut self) {
        self.quiet = None;
    }

    /// At each KEEPALIVE: `received` of the `sent` datagrams arrived.
    pub fn report(&mut self, now: Instant, sent: u64, received: u32) {
        let missing = u64::from((sent as u32).wrapping_sub(received));
        // The counters can cross on the way.
        let missing = if missing > u64::from(u32::MAX / 2).min(sent) {
            0
        } else {
            missing
        };
        let Some((before, lost)) = self.quiet else {
            self.quiet = Some((sent, missing));
            return;
        };
        let since = |at: Instant| now.saturating_duration_since(at);
        if self.left.back().is_none_or(|(at, _)| since(*at) >= QUIET) {
            self.quiet = Some((sent, missing));
            let since_quiet = sent.saturating_sub(before);
            let lost = missing.saturating_sub(lost);
            if since_quiet >= ENOUGH && lost * 10 > since_quiet {
                self.fall(now, sent, Lowered::Lost(lost * 100 / since_quiet));
            } else if self.changed.is_some_and(|at| since(at) >= RISE_EVERY) {
                self.rise(now);
            }
            return;
        }
        let arrived = sent - missing + lost;
        let waited = (self.left.iter())
            .find(|(_, count)| *count > arrived)
            .map_or(Duration::ZERO, |(at, _)| since(*at));
        // A few lost ones look like late ones.
        let recent = (self.left.iter())
            .find(|(at, _)| since(*at) < QUIET)
            .map_or(0, |(_, count)| sent.saturating_sub(*count));
        if waited >= LATE && (sent.saturating_sub(arrived)) * 20 > recent {
            if arrived >= self.fell_at {
                self.fall(now, sent, Lowered::Late(waited));
            }
        } else if waited < ON_TIME {
            self.rise(now);
        }
    }

    fn fall(&mut self, now: Instant, sent: u64, why: Lowered) {
        self.lowered = Some(why);
        let from = self.used.min(self.ceiling.unwrap_or(MOST));
        self.ceiling = Some((from / 5 * 4).max(CopyLimit::MIN));
        self.changed = Some(now);
        self.fell_at = sent;
    }

    fn rise(&mut self, now: Instant) {
        if let Some(ceiling) = self.ceiling {
            let higher = ceiling + ceiling / 4;
            self.ceiling = (higher < MOST).then_some(higher);
            if self.ceiling.is_none() {
                self.lowered = None;
            }
            self.changed = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: u64 = 100_000_000;

    /// A second of KEEPALIVEs, over which `video` datagrams and 200 of audio leave and
    /// `lost` percent of them do not arrive; `under_way` of the last are still coming.
    fn second(
        pace: &mut Pace,
        now: &mut Instant,
        totals: &mut (u64, u64),
        video: u64,
        lost: u64,
        under_way: u64,
    ) {
        for quarter in 0..4 {
            *now += Duration::from_millis(250);
            let mut sent = 50;
            if quarter == 0 {
                sent += video;
            }
            totals.0 += sent;
            totals.1 += sent * (100 - lost) / 100;
            if quarter == 0 && video > 0 {
                // Over 100 ms, the last of it 50 ms ago.
                for part in 1..=10 {
                    let at = *now - Duration::from_millis(150 - part * 10);
                    pace.leaves(at, totals.0 - video + video * part / 10, STREAM);
                }
            }
            pace.report(*now, totals.0, (totals.1 - under_way) as u32);
        }
    }

    #[test]
    fn loss_lowers_the_pace_and_it_comes_back() {
        let mut pace = Pace::default();
        let mut now = Instant::now();
        let mut totals = (0, 0);
        for _ in 0..3 {
            second(&mut pace, &mut now, &mut totals, 1000, 3, 0);
        }
        assert_eq!((pace.bps(STREAM), pace.lowered), (STREAM, None));
        for _ in 0..3 {
            second(&mut pace, &mut now, &mut totals, 1000, 40, 0);
        }
        assert!(pace.bps(STREAM) < STREAM * 2 / 3);
        assert!(
            matches!(pace.lowered, Some(Lowered::Lost(30..=40))),
            "{:?}",
            pace.lowered
        );
        for _ in 0..30 {
            second(&mut pace, &mut now, &mut totals, 1000, 0, 0);
        }
        assert_eq!((pace.bps(STREAM), pace.lowered), (STREAM, None));
    }

    /// At rest the path carries 50 audio datagrams between two KEEPALIVEs. Ten of them under
    /// way are no loss.
    #[test]
    fn a_path_at_rest_says_nothing_about_loss() {
        let mut pace = Pace::default();
        let mut now = Instant::now();
        let mut totals = (0, 0);
        second(&mut pace, &mut now, &mut totals, 1000, 0, 0);
        for turn in 0..20 {
            second(&mut pace, &mut now, &mut totals, 0, 0, turn % 2 * 10);
        }
        assert_eq!((pace.bps(STREAM), pace.lowered), (STREAM, None));
    }
}
