//! How much video fits the second path while it stands in for the main one, from the client's
//! NEEDs: the first picture each names tells what came until then.
//!
//! An overloaded 2.4 GHz link loses next to nothing. It queues for up to seconds, and the
//! pictures come too late. So the encoder must make smaller ones as soon as that queue does
//! not shrink, and make up for what waits when the pause begins. The pace of the datagrams
//! does not follow from here ([`super::pace`]): a stall is best made up for at full speed.
//!
//! Only what arrives while something is under way all the time says what the link carries. A
//! stall makes that too low for a moment, which costs some sharpness but no picture. What was
//! learned holds for the next pause too, and rises again while the queue stays short.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The least that the encoder is held to, on the wire.
pub(super) const LEAST: u64 = 8_000_000;
/// The link's rate is taken over this time: three NEEDs, so that a pause of 100 ms tells too.
const OVER: Duration = Duration::from_millis(90);
/// What is under way for less than this is no queue.
const UNDER_WAY: Duration = Duration::from_millis(30);
/// What waits is to be gone in this time.
const GONE_IN: Duration = Duration::from_millis(250);
/// A client gives a picture up when it is about this late, and names the next: what it names
/// then says nothing about what came.
const GIVEN_UP: Duration = Duration::from_millis(105);
/// The encoder's rate changes in steps of this.
const STEP: u64 = 1_000_000;

struct Sent {
    picture: u32,
    left: Instant,
    /// Bytes of the spell before it.
    before: u64,
}

struct Mark {
    at: Instant,
    arrived: u64,
}

#[derive(Default)]
pub(super) struct Room {
    /// What the link was seen to carry; `None` while nothing said that it is little.
    pub carries: Option<u64>,
    /// The pictures of this spell that began to leave, oldest first, and the bytes of all.
    sent: VecDeque<Sent>,
    bytes: u64,
    /// What had arrived at the client's latest word, or when the spell began.
    known: Option<Mark>,
    /// The words of late, while something was under way at each.
    busy: VecDeque<Mark>,
}

fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn bits(bps: u64, time: Duration) -> f64 {
    bps as f64 * time.as_secs_f64()
}

impl Room {
    pub fn begin(&mut self, now: Instant) {
        let carries = self.carries;
        *self = Self {
            carries,
            known: Some(Mark {
                at: now,
                arrived: 0,
            }),
            ..Self::default()
        };
    }

    /// `bytes` of `picture` leave, on the wire.
    pub fn sent(&mut self, now: Instant, picture: u32, bytes: usize) {
        if (self.sent.back()).is_none_or(|last| before(last.picture, picture)) {
            self.sent.push_back(Sent {
                picture,
                left: now,
                before: self.bytes,
            });
        }
        self.bytes += bytes as u64;
    }

    /// The client still asks, and has everything before `picture`. `most` is the setting.
    pub fn need(&mut self, now: Instant, picture: u32, most: u64) {
        while (self.sent.front()).is_some_and(|sent| before(sent.picture, picture)) {
            self.sent.pop_front();
        }
        let first = self.sent.front();
        let arrived = first.map_or(self.bytes, |sent| sent.before);
        let waits = first.map_or(Duration::ZERO, |sent| {
            now.saturating_duration_since(sent.left)
        });
        self.known = Some(Mark { at: now, arrived });
        let carries = self.carries.unwrap_or(most).min(most);
        if waits < UNDER_WAY {
            self.busy.clear();
            let higher = carries + carries / 8;
            self.carries = (higher < most).then_some(higher);
            return;
        }
        self.busy.push_back(Mark { at: now, arrived });
        while self.busy.len() > 2 && now.saturating_duration_since(self.busy[1].at) >= OVER {
            self.busy.pop_front();
        }
        let from = &self.busy[0];
        let time = now.saturating_duration_since(from.at);
        if time < OVER {
            return;
        }
        let came = ((arrived - from.arrived) as f64 * 8. / time.as_secs_f64()) as u64;
        // Then it is only known that less came.
        let less = carries * 7 / 10;
        let came = if waits >= GIVEN_UP { less } else { came };
        // One look may have seen a stall.
        let came = came.max(less).max(LEAST);
        self.carries = (came < most).then_some(came);
        if waits >= GIVEN_UP {
            self.busy.clear();
        }
    }

    /// What the next pictures may take on the wire, when `waiting` bytes have not left yet.
    pub fn bps(&self, now: Instant, waiting: usize, most: u64) -> u64 {
        let carries = self.carries.unwrap_or(most).min(most);
        let Some(known) = &self.known else {
            return carries;
        };
        let since = now.saturating_duration_since(known.at);
        let owed = (self.bytes - known.arrived) as f64 * 8. - bits(carries, since);
        let owed = owed.max(0.) + waiting as f64 * 8. - bits(carries, UNDER_WAY);
        let less = owed.max(0.) / GONE_IN.as_secs_f64();
        let bps = (carries as f64 - less).max(0.) as u64;
        (bps / STEP * STEP).clamp(LEAST.min(most), most)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const MOST: u64 = 35_000_000;

    /// A pause of `ms` over a link of `bps` that holds all it cannot send yet, with pictures
    /// of what the room allows and a NEED every 50 ms. `late` is added to each datagram's way
    /// for a while. Returns the rates.
    fn pause(room: &mut Room, bps: u64, ms: u32, late: impl Fn(u32) -> u32) -> Vec<u64> {
        let start = Instant::now();
        room.begin(start);
        let mut rates = Vec::new();
        let (mut free, mut arrives) = (start, Vec::new());
        for at in 0..ms {
            let now = start + MS * at;
            if at % 8 == 0 {
                let rate = room.bps(now, 0, MOST);
                rates.push(rate);
                let bytes = (rate / 8 / 125) as usize;
                room.sent(now, at / 8, bytes);
                free = free.max(now) + Duration::from_secs_f64(bytes as f64 * 8. / bps as f64);
                arrives.push(free.max(now + MS * late(at)));
            }
            if at % 50 == 49 {
                let lacks = arrives.iter().position(|arrives| *arrives > now);
                room.need(now, lacks.unwrap_or(arrives.len()) as u32, MOST);
            }
        }
        rates
    }

    #[test]
    fn a_link_that_carries_it_gets_the_full_rate() {
        let mut room = Room::default();
        let rates = pause(&mut room, 60_000_000, 500, |_| 5);
        assert!(rates.iter().all(|rate| *rate == MOST), "{rates:?}");
        assert_eq!(room.carries, None);
    }

    /// The queue of a slow link shows in the first 200 ms, though nothing is lost, and the
    /// next pause begins with what was learned.
    #[test]
    fn a_queue_lowers_the_rate_below_what_the_link_carries() {
        let mut room = Room::default();
        let rates = pause(&mut room, 20_000_000, 1000, |_| 5);
        assert_eq!(rates[0], MOST);
        let mean = |rates: &[u64]| rates.iter().sum::<u64>() / rates.len() as u64;
        assert!(
            (12_000_000..=21_000_000).contains(&mean(&rates[25..])),
            "{rates:?}"
        );
        let rates = pause(&mut room, 20_000_000, 100, |_| 5);
        assert!(rates[0] < 30_000_000, "{rates:?}");
    }

    /// At rest nothing is judged, and the first moments of a pause say nothing yet. A single
    /// stall costs a third of the rate at most, and that comes back.
    #[test]
    fn a_stall_lowers_the_rate_a_little_and_for_a_moment() {
        let mut room = Room::default();
        let stall = |at: u32| {
            if (100..180).contains(&at) {
                180 - at
            } else {
                5
            }
        };
        let rates = pause(&mut room, 100_000_000, 600, stall);
        assert!(rates[..12].iter().all(|rate| *rate == MOST), "{rates:?}");
        assert_eq!(*rates.last().unwrap(), MOST, "{rates:?}");
        assert!(room.carries.is_none());
    }

    #[test]
    fn what_waits_at_the_start_makes_the_first_pictures_smaller() {
        let mut room = Room::default();
        let now = Instant::now();
        room.begin(now);
        // Four pictures of an 80 Mbps stream.
        let first = room.bps(now, 330_000, MOST);
        assert!((20_000_000..30_000_000).contains(&first), "{first}");
        assert_eq!(room.bps(now, 100_000_000, MOST), LEAST);
        assert_eq!(room.bps(now, 0, MOST), MOST);
    }
}
