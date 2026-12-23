//! How fast video leaves on the second path while the client asks for it at standby.
//!
//! The main path is silent then, so what waits must shrink while new pictures keep coming:
//! the pace is [`HEADROOM`] times what the stream takes now, whatever the path's limit is
//! ([`CopyLimit`](butterpollo_session::multilink::CopyLimit)), which nothing can raise while
//! the path rests.
//!
//! Copies that come late are no reason to slow down: a radio often stalls for some tens of
//! milliseconds and then delivers all it holds, and sending less only makes them later. Only
//! loss is, and it shows after most of a second, so a short pause always gets the full pace.
//! Each spell of asking starts afresh.
use butterpollo_session::multilink::CopyLimit;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HEADROOM: f64 = 1.25;
/// The most, whatever the stream takes: a 2.4 GHz link was measured to take 0.1 s of it.
const MOST: u64 = 200_000_000;
/// The stream's rate is taken over this time.
const RATE_OVER: Duration = Duration::from_millis(100);
/// What is missing at each of this many KEEPALIVEs in a row is lost, not under way.
const REPORTS: usize = 3;
/// Datagrams it takes to judge the loss among them. A path at rest carries audio only, and a
/// few of those under way are a large part of it.
const ENOUGH: u64 = 300;

#[derive(Default)]
pub(super) struct Pace {
    /// What the main path sent lately, in bytes on the wire.
    stream: VecDeque<(Instant, usize)>,
    stream_bytes: usize,
    /// The pace of the last video that left.
    pub used: u64,
    /// Datagrams sent, audio among them, and missing, at the last KEEPALIVEs.
    reports: VecDeque<(u64, u64)>,
    /// Datagrams sent and lost before those to judge next.
    judged: Option<(u64, u64)>,
    /// What the link was seen to carry in this spell; `None` while it carries all.
    ceiling: Option<u64>,
    /// The loss in percent that last lowered the pace in this spell.
    pub loss: Option<u64>,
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

    /// The client begins to ask.
    pub fn begin(&mut self) {
        self.judged = self.lost();
        self.ceiling = None;
        self.loss = None;
    }

    /// What the main path sent lately.
    pub fn stream_bps(&self) -> u64 {
        (self.stream_bytes as f64 * 8. / RATE_OVER.as_secs_f64()) as u64
    }

    /// The pace while the client asks; `least` is what is known to fit otherwise.
    pub fn bps(&self, least: u64) -> u64 {
        ((self.stream_bps() as f64 * HEADROOM) as u64)
            .max(least)
            .min(self.ceiling.unwrap_or(MOST))
            .min(MOST)
    }

    /// The path carries everything, which [`CopyLimit`] judges.
    pub fn forget(&mut self) {
        self.reports.clear();
        self.judged = None;
    }

    /// Datagrams sent some KEEPALIVEs ago and lost since the path opened.
    fn lost(&self) -> Option<(u64, u64)> {
        let (sent, _) = *self.reports.front()?;
        let missing = self.reports.iter().map(|(_, missing)| *missing).min()?;
        (self.reports.len() == REPORTS).then_some((sent, missing))
    }

    /// At each KEEPALIVE: `received` of the `sent` datagrams arrived.
    pub fn report(&mut self, sent: u64, received: u32) {
        let missing = u64::from((sent as u32).wrapping_sub(received));
        // The counters can cross on the way.
        let missing = if missing > sent.min(u64::from(u32::MAX / 2)) {
            0
        } else {
            missing
        };
        if self.reports.len() == REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back((sent, missing));
        let Some((sent, lost)) = self.lost() else {
            return;
        };
        let Some((sent_before, lost_before)) = self.judged else {
            self.judged = Some((sent, lost));
            return;
        };
        let sent_since = sent.saturating_sub(sent_before);
        if sent_since < ENOUGH {
            return;
        }
        self.judged = Some((sent, lost));
        let share = (lost.saturating_sub(lost_before) as f64 / sent_since as f64).min(1.);
        if share > 0.1 {
            let arrived = (self.used as f64 * (1. - share)) as u64;
            self.ceiling = Some(arrived.max(CopyLimit::MIN));
            self.loss = Some((share * 100.) as u64);
        } else if let Some(ceiling) = self.ceiling
            && share < 0.03
        {
            let higher = ceiling + ceiling / 4;
            self.ceiling = (higher < MOST).then_some(higher);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: u64 = 100_000_000;

    /// A stretch of KEEPALIVEs between which `count` datagrams leave each time, of which
    /// `lost` percent never arrive and `under_way` do so later.
    #[derive(Default)]
    struct Path {
        pace: Pace,
        sent: u64,
        arrived: u64,
    }

    impl Path {
        fn run(&mut self, reports: u32, count: u64, lost: u64, under_way: impl Fn(u32) -> u64) {
            self.pace.used = self.pace.bps(STREAM);
            for report in 0..reports {
                self.sent += count;
                self.arrived += count * (100 - lost) / 100;
                let received = self.arrived - under_way(report);
                self.pace.report(self.sent, received as u32);
                self.pace.used = self.pace.bps(STREAM);
            }
        }
    }

    /// 10 datagrams under way at rest are a fifth of what left since the last KEEPALIVE, and
    /// a stall of the radio holds hundreds back.
    #[test]
    fn late_copies_do_not_lower_the_pace() {
        let mut path = Path::default();
        path.run(20, 50, 0, |report| u64::from(report % 2) * 10);
        path.pace.begin();
        path.run(20, 1900, 0, |report| u64::from(report % 3) * 600);
        assert_eq!((path.pace.bps(STREAM), path.pace.loss), (STREAM, None));
    }

    #[test]
    fn loss_lowers_the_pace_until_it_ends_or_the_next_spell() {
        let mut path = Path::default();
        path.run(4, 50, 0, |_| 0);
        path.pace.begin();
        path.run(8, 1900, 5, |_| 0);
        assert_eq!(path.pace.bps(STREAM), STREAM, "a few lost");
        path.run(6, 1900, 40, |_| 0);
        assert!(path.pace.bps(STREAM) < STREAM * 2 / 3);
        assert!(path.pace.loss.is_some());
        path.run(20, 1900, 0, |_| 0);
        assert_eq!(path.pace.bps(STREAM), STREAM);
        path.run(6, 1900, 40, |_| 0);
        assert!(path.pace.bps(STREAM) < STREAM);
        path.pace.begin();
        assert_eq!((path.pace.bps(STREAM), path.pace.loss), (STREAM, None));
    }
}
