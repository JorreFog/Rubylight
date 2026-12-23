//! Which of a session's sent video datagrams the second path still has to send.
//!
//! With [`MultiLinkCopies::All`] every picture is sent at once, or left out whole when the
//! path cannot take it in time. With [`MultiLinkCopies::Standby`] the queue only keeps the
//! last [`KEEP`] while the main path is well, and the client's NEED lets it go: oldest
//! picture first, then each new one, fast enough that what waits shrinks ([`Pace`]). Each
//! one's FEC follows its data, but is left out while more pictures wait. A datagram leaves once,
//! and at most [`MOST_REPEATS`] times again when a NEED names it as lost, so the path never
//! carries more than three times what the main one did.
use super::OVERHEAD;
use super::pace::Pace;
use butterpollo_config::config::MultiLinkCopies;
use butterpollo_session::multilink::{MOST_REPEATS, NEED_AGAIN, NEED_VIDEO, Need, Picture};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long a datagram is kept for a client that may ask for it.
pub(super) const KEEP: Duration = Duration::from_millis(250);
/// Video goes on this long after the last NEED for it.
pub(super) const NEEDED_FOR: Duration = Duration::from_millis(500);
/// The least pace when a client starts asking, and for how many bytes; then see [`Pace`].
/// `BUTTERPOLLO_TEST_MULTILINK_BURST=mbps:ms` sets another, for measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Burst {
    bps: u64,
    bytes: usize,
}

impl Default for Burst {
    /// 100 Mbps for 100 ms. What the link cannot take waits in the access point.
    fn default() -> Self {
        Self::parse("100:100").unwrap()
    }
}

impl Burst {
    fn parse(value: &str) -> Option<Self> {
        let (mbps, ms) = value.trim().split_once(':')?;
        let (mbps, ms): (u64, u64) = (mbps.parse().ok()?, ms.parse().ok()?);
        ((1..=1000).contains(&mbps) && ms <= 1000).then(|| Self {
            bps: mbps * 1_000_000,
            bytes: (mbps * ms * 125) as usize,
        })
    }

    pub fn from_env() -> Self {
        std::env::var("BUTTERPOLLO_TEST_MULTILINK_BURST")
            .ok()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }
}

/// The most bytes waiting: [`KEEP`] of 250 Mbps.
const MAX_BYTES: usize = 8 << 20;
/// Buffers kept for the next copies, so that the media threads do not allocate.
const SPARE: usize = 256;

/// A copy older than this is of no use to a client that does not wait for it: two picture
/// times, or 40 ms, since a late picture still carries the ones after it.
pub(super) fn useful(period: Duration) -> Duration {
    (period * 2).max(Duration::from_millis(40))
}

/// Whether picture `a` comes before `b`; the numbers wrap.
fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Datagrams of one picture, all data or all FEC.
struct Copies {
    picture: u32,
    at: Instant,
    /// The place of the first datagram in its picture, as sent.
    first: usize,
    bytes: Vec<u8>,
    stride: usize,
    /// Bytes of them that need not be sent any more.
    offset: usize,
    /// How often each was sent again; empty until one was.
    repeats: Vec<u8>,
}

impl Copies {
    fn left(&self) -> usize {
        self.bytes.len() - self.offset
    }
}

/// What the queue let go of, in datagrams and pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Lost {
    pub dropped: u64,
    /// Those of `dropped` that are FEC.
    pub fec: u64,
    pub skipped_pictures: u64,
    pub late_pictures: u64,
    pub idle_pictures: u64,
}

/// One spell of a client asking at standby, for the log.
#[derive(Clone, Copy, Debug)]
pub(super) struct Takeover {
    pub since: Instant,
    /// Pictures of which anything left, and the newest.
    pub pictures: u32,
    newest: Option<u32>,
    /// When the first and the last datagram left.
    pub first: Option<Instant>,
    pub last: Option<Instant>,
    /// The longest any picture was behind the main path when its last part left.
    pub longest_wait: Duration,
    /// The lowest and highest pace.
    pub bps: (u64, u64),
    pub fec_left_out: u64,
}

impl Takeover {
    fn new(since: Instant) -> Self {
        Self {
            since,
            pictures: 0,
            newest: None,
            first: None,
            last: None,
            longest_wait: Duration::ZERO,
            bps: (u64::MAX, 0),
            fec_left_out: 0,
        }
    }
}

/// The picture whose datagrams come in now.
#[derive(Clone, Copy)]
struct Current {
    number: u32,
    at: Instant,
    /// Datagrams of it so far.
    count: usize,
    /// The rest of it is not wanted.
    left_out: bool,
}

#[derive(Default)]
pub(super) struct Queue {
    data: VecDeque<Copies>,
    fec: VecDeque<Copies>,
    /// Sent, and kept for [`KEEP`] in case they are lost.
    sent: VecDeque<Copies>,
    /// Lost ones to send again, before anything else.
    again: VecDeque<Copies>,
    /// What waits in `data` and `fec`.
    bytes: usize,
    sent_bytes: usize,
    current: Option<Current>,
    pub mode: MultiLinkCopies,
    /// With [`MultiLinkCopies::Auto`]: standby is what the path is good for now.
    pub auto_standby: bool,
    /// The client sent a NEED, so it can ask; others get everything.
    asks: bool,
    needed_until: Option<Instant>,
    /// The newest picture of which anything left.
    begun: Option<u32>,
    pub plan: Burst,
    /// Bytes left of it.
    burst: usize,
    pub pace: Pace,
    /// The spell that goes on, and one that ended and is not logged yet.
    pub takeover: Option<Takeover>,
    pub ended: Option<Takeover>,
    /// Times a client started asking.
    pub starts: u64,
    /// Datagrams sent again.
    pub repeated: u64,
    /// The time between the latest pictures.
    pub period: Duration,
    /// The newest picture let go at rest.
    let_go: Option<u32>,
    spare: Vec<Vec<u8>>,
    pub stopped: bool,
}

impl Queue {
    pub fn standby(&self) -> bool {
        let wanted = match self.mode {
            MultiLinkCopies::Auto => self.auto_standby,
            MultiLinkCopies::All => false,
            MultiLinkCopies::Standby => true,
        };
        wanted && self.asks
    }

    /// Whether nothing is to be sent now, only kept.
    pub fn resting(&self, now: Instant) -> bool {
        self.again.is_empty() && self.at_rest(now)
    }

    fn at_rest(&self, now: Instant) -> bool {
        self.standby() && self.needed_until.is_none_or(|until| until <= now)
    }

    /// The pace now, when the path's limit is `limit`.
    pub fn bps(&self, now: Instant, limit: u64) -> u64 {
        if !self.standby() || self.at_rest(now) {
            return limit;
        }
        self.pace.bps(if self.burst > 0 {
            limit.max(self.plan.bps)
        } else {
            limit
        })
    }

    /// Takes the datagrams the main path just sent.
    pub fn push(
        &mut self,
        now: Instant,
        limit: u64,
        picture: Picture,
        datagrams: &[u8],
        stride: usize,
    ) -> Lost {
        let mut lost = self.expire(now);
        let count = datagrams.len() / stride;
        self.pace.stream(now, datagrams.len() + count * OVERHEAD);
        let data = picture.data.min(count);
        let current = match self.current {
            Some(current) if current.number == picture.number => current,
            _ => {
                self.period = picture.period;
                let waiting: usize = self.data.iter().map(Copies::left).sum();
                let bits = (waiting + picture.planned.max(data * stride)) as f64 * 8.;
                let fits = bits <= limit as f64 * useful(picture.period).as_secs_f64();
                let left_out = !self.standby() && !fits;
                lost.skipped_pictures += u64::from(left_out);
                Current {
                    number: picture.number,
                    at: now,
                    count: 0,
                    left_out,
                }
            }
        };
        self.current = Some(Current {
            count: current.count + count,
            ..current
        });
        while self.bytes + self.sent_bytes + datagrams.len() > MAX_BYTES && self.forget_oldest() {}
        if self.bytes + datagrams.len() > MAX_BYTES && !current.left_out {
            if self.at_rest(now) {
                while self.bytes + datagrams.len() > MAX_BYTES && self.let_go_oldest(&mut lost) {}
            } else {
                self.jump(&mut lost);
            }
        }
        if self.current.is_some_and(|current| current.left_out) {
            lost.dropped += count as u64;
            lost.fec += (count - data) as u64;
            return lost;
        }
        let (data_bytes, fec_bytes) = datagrams.split_at(data * stride);
        for (fec, first, bytes) in [
            (false, current.count, data_bytes),
            (true, current.count + data, fec_bytes),
        ] {
            if bytes.is_empty() {
                continue;
            }
            let mut buffer = self.spare.pop().unwrap_or_default();
            buffer.clear();
            buffer.extend_from_slice(bytes);
            self.bytes += bytes.len();
            let copies = Copies {
                picture: picture.number,
                at: current.at,
                first,
                bytes: buffer,
                stride,
                offset: 0,
                repeats: Vec::new(),
            };
            if fec { &mut self.fec } else { &mut self.data }.push_back(copies);
        }
        lost
    }

    fn pop(&mut self, fec: bool) -> Option<(u32, u64)> {
        let copies = if fec { &mut self.fec } else { &mut self.data }.pop_front()?;
        self.bytes -= copies.left();
        let left = (copies.left() / copies.stride) as u64;
        if self.spare.len() < SPARE {
            self.spare.push(copies.bytes);
        }
        Some((copies.picture, left))
    }

    /// Lets the oldest sent ones go.
    fn forget_oldest(&mut self) -> bool {
        let Some(copies) = self.sent.pop_front() else {
            return false;
        };
        self.sent_bytes -= copies.bytes.len();
        if self.spare.len() < SPARE {
            self.spare.push(copies.bytes);
        }
        true
    }

    /// Queues the datagrams `need` names again, of those that left here.
    fn send_again(&mut self, need: Need) {
        let named = |place: usize| {
            place
                .checked_sub(usize::from(need.skip))
                .is_some_and(|bit| need.missing == 0 || bit < 64 && need.missing >> bit & 1 == 1)
        };
        let all = (self.sent.iter_mut()).chain(self.data.iter_mut().chain(&mut self.fec));
        for copies in all.filter(|copies| copies.picture == need.picture) {
            let mut bytes = Vec::new();
            for (at, datagram) in copies.bytes[..copies.offset]
                .chunks(copies.stride)
                .enumerate()
            {
                if !named(copies.first + at) {
                    continue;
                }
                copies.repeats.resize(copies.bytes.len() / copies.stride, 0);
                if copies.repeats[at] < MOST_REPEATS {
                    copies.repeats[at] += 1;
                    bytes.extend_from_slice(datagram);
                }
            }
            if !bytes.is_empty() {
                self.repeated += (bytes.len() / copies.stride) as u64;
                self.again.push_back(Copies {
                    bytes,
                    offset: 0,
                    repeats: Vec::new(),
                    ..*copies
                });
            }
        }
    }

    /// At rest: the oldest picture's next part. False when there is none.
    fn let_go_oldest(&mut self, lost: &mut Lost) -> bool {
        let number = |copies: Option<&Copies>| copies.map(|copies| copies.picture);
        let (data, fec) = (number(self.data.front()), number(self.fec.front()));
        let first_is_fec = match (data, fec) {
            (None, None) => return false,
            (Some(data), Some(fec)) => before(fec, data),
            (data, _) => data.is_none(),
        };
        if let Some((picture, _)) = self.pop(first_is_fec)
            && self.let_go.replace(picture) != Some(picture)
        {
            lost.idle_pictures += 1;
        }
        true
    }

    /// Gives everything that waits up, since what follows a missing picture cannot be shown.
    /// The next new picture starts again; the client asks for recovery as always.
    fn jump(&mut self, lost: &mut Lost) {
        let mut last = None;
        while let Some((picture, left)) = self.pop(false) {
            lost.dropped += left;
            lost.late_pictures += u64::from(last.replace(picture) != Some(picture));
        }
        while let Some((_, left)) = self.pop(true) {
            lost.dropped += left;
            lost.fec += left;
        }
        if let Some(current) = &mut self.current {
            current.left_out = true;
        }
    }

    /// Lets go of what is too old at `now`.
    pub fn expire(&mut self, now: Instant) -> Lost {
        let mut lost = Lost::default();
        while (self.sent.front())
            .is_some_and(|copies| now.saturating_duration_since(copies.at) >= KEEP)
        {
            self.forget_oldest();
        }
        if self.takeover.is_some() && (!self.standby() || self.at_rest(now)) {
            self.ended = self.takeover.take();
        }
        let old = |copies: Option<&Copies>, age: Duration| {
            copies.is_some_and(|copies| now.saturating_duration_since(copies.at) >= age)
        };
        if self.at_rest(now) {
            while old(self.data.front(), KEEP) || old(self.fec.front(), KEEP) {
                self.let_go_oldest(&mut lost);
            }
            return lost;
        }
        let useful = useful(self.period);
        if self.standby() {
            if old(self.data.front(), KEEP) {
                self.jump(&mut lost);
            }
            while old(self.fec.front(), KEEP) {
                let (_, left) = self.pop(true).unwrap();
                lost.dropped += left;
                lost.fec += left;
            }
            // While more than one picture waits, FEC of those before would only hold them up;
            // the client names what is lost.
            while let (Some(first), Some(last), Some(fec)) =
                (self.data.front(), self.data.back(), self.fec.front())
                && first.picture != last.picture
                && before(fec.picture, first.picture)
            {
                let (_, left) = self.pop(true).unwrap();
                lost.dropped += left;
                lost.fec += left;
            }
            if let Some(takeover) = &mut self.takeover {
                takeover.fec_left_out += lost.fec;
            }
        } else {
            let mut last = None;
            while old(self.data.front(), useful) {
                let (picture, left) = self.pop(false).unwrap();
                lost.dropped += left;
                lost.late_pictures += u64::from(last.replace(picture) != Some(picture));
                if let Some(current) = &mut self.current
                    && current.number == picture
                {
                    current.left_out = true;
                }
            }
            // FEC repairs this path's own loss, which is of no use for an old picture.
            while old(self.fec.front(), useful) {
                let (_, left) = self.pop(true).unwrap();
                lost.dropped += left;
                lost.fec += left;
            }
        }
        lost
    }

    /// The client says what it lacks, and whether to send it here.
    pub fn need(&mut self, now: Instant, need: Need) -> Lost {
        let mut lost = self.expire(now);
        let was_resting = !self.asks || self.at_rest(now);
        self.asks = true;
        if need.flags & NEED_AGAIN != 0 {
            self.send_again(need);
        }
        for fec in [false, true] {
            let copies = |queue: &Self| {
                let front = if fec {
                    queue.fec.front()
                } else {
                    queue.data.front()
                };
                front.is_some_and(|copies| before(copies.picture, need.picture))
            };
            while copies(self) {
                self.pop(fec);
            }
        }
        if let Some(current) = &mut self.current
            && before(current.number, need.picture)
        {
            current.left_out = true;
        }
        for copies in self.data.iter_mut().chain(&mut self.fec) {
            if copies.picture == need.picture {
                let had = usize::from(need.skip).saturating_sub(copies.first) * copies.stride;
                let offset = had.min(copies.bytes.len()).max(copies.offset);
                self.bytes -= offset - copies.offset;
                copies.offset = offset;
            }
        }
        self.data.retain(|copies| copies.left() > 0);
        self.fec.retain(|copies| copies.left() > 0);
        if need.flags & NEED_VIDEO == 0 || !self.standby() {
            self.needed_until = None;
            self.burst = 0;
            return lost;
        }
        self.needed_until = Some(now + NEEDED_FOR);
        if was_resting {
            self.starts += 1;
            self.burst = self.plan.bytes;
            self.takeover = Some(Takeover::new(now));
            // What left here before is on its way; what neither path has is a hole.
            let next = match self.begun {
                Some(begun) if !before(begun, need.picture) => begun.wrapping_add(1),
                _ => need.picture,
            };
            if (self.data.front()).is_some_and(|copies| before(next, copies.picture)) {
                self.jump(&mut lost);
            }
        }
        lost
    }

    pub fn is_empty(&self) -> bool {
        self.again.is_empty() && self.data.is_empty() && self.fec.is_empty()
    }

    /// Moves the next datagrams to send, at most `most` of one size, into `chunk`: lost ones
    /// first, then data before FEC; at standby each picture's FEC right behind its data,
    /// since a picture that stays incomplete holds up those after it. Returns their size.
    /// `limit` is the path's.
    pub fn take(
        &mut self,
        now: Instant,
        limit: u64,
        most: usize,
        chunk: &mut Vec<u8>,
    ) -> Option<usize> {
        let bps = self.bps(now, limit);
        let fec = match (self.data.front(), self.fec.front()) {
            (Some(data), Some(fec)) => self.standby() && before(fec.picture, data.picture),
            (data, _) => data.is_none(),
        };
        let again = !self.again.is_empty();
        let from = if again {
            &mut self.again
        } else if self.at_rest(now) {
            return None;
        } else if fec {
            &mut self.fec
        } else {
            &mut self.data
        };
        let copies = from.front_mut()?;
        let stride = copies.stride;
        let size = copies.left().min(most * stride);
        chunk.clear();
        chunk.extend_from_slice(&copies.bytes[copies.offset..copies.offset + size]);
        copies.offset += size;
        let done = copies.left() == 0;
        self.burst = self.burst.saturating_sub(size);
        if again {
            if done {
                self.again.pop_front();
            }
            return Some(stride);
        }
        let (picture, at) = (copies.picture, copies.at);
        if let Some(takeover) = &mut self.takeover {
            takeover.pictures += u32::from(takeover.newest.replace(picture) != Some(picture));
            takeover.first.get_or_insert(now);
            takeover.last = Some(now);
            if done && !fec {
                let wait = now.saturating_duration_since(at);
                takeover.longest_wait = takeover.longest_wait.max(wait);
            }
            takeover.bps = (takeover.bps.0.min(bps), takeover.bps.1.max(bps));
        }
        let copies = if done { from.pop_front() } else { None };
        self.bytes -= size;
        if self.begun.is_none_or(|begun| before(begun, picture)) {
            self.begun = Some(picture);
        }
        if let Some(copies) = copies {
            self.sent_bytes += copies.bytes.len();
            self.sent.push_back(copies);
        }
        Some(stride)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    struct Rig {
        queue: Queue,
        now: Instant,
    }

    impl Rig {
        fn new(mode: MultiLinkCopies) -> Self {
            let queue = Queue {
                mode,
                ..Default::default()
            };
            Self {
                queue,
                now: Instant::now(),
            }
        }

        /// Three data datagrams and one of FEC, in two batches, 10 ms after the last.
        fn picture(&mut self, number: u32) -> Lost {
            self.now += 10 * MS;
            let datagram = |at: u8| [number as u8, at];
            let picture = |data| Picture {
                number,
                period: 10 * MS,
                data,
                planned: 6,
            };
            let first = [datagram(0), datagram(1)].concat();
            let rest = [datagram(2), datagram(3)].concat();
            let lost = self.queue.push(self.now, 1_000_000, picture(2), &first, 2);
            self.queue.push(self.now, 1_000_000, picture(1), &rest, 2);
            lost
        }

        fn need(&mut self, picture: u32, skip: u16, flags: u16) -> Lost {
            let need = Need {
                picture,
                skip,
                flags,
                missing: 0,
            };
            self.queue.need(self.now, need)
        }

        /// What the worker would send now: (picture, place).
        fn sent(&mut self) -> Vec<(u8, u8)> {
            self.queue.expire(self.now);
            let mut all = Vec::new();
            let mut chunk = Vec::new();
            while self
                .queue
                .take(self.now, 1_000_000, 8, &mut chunk)
                .is_some()
            {
                all.extend(chunk.chunks(2).map(|datagram| (datagram[0], datagram[1])));
            }
            all
        }
    }

    fn data(pictures: impl IntoIterator<Item = u8>) -> Vec<(u8, u8)> {
        (pictures.into_iter())
            .flat_map(|picture| (0..3).map(move |at| (picture, at)))
            .collect()
    }

    #[test]
    fn need_fetches_what_is_missing_once_then_each_new_picture() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        rig.need(1, 0, 0);
        for number in 1..=10 {
            rig.picture(number);
        }
        assert_eq!(rig.sent(), [], "at rest");
        // The client has 1 to 5 and two datagrams of 6.
        rig.need(6, 2, NEED_VIDEO);
        // Each picture's FEC is right behind its data.
        let mut expected = vec![(6, 2), (6, 3)];
        for picture in 7..=10 {
            expected.extend(data([picture]));
            expected.push((picture, 3));
        }
        assert_eq!(rig.sent(), expected);
        // The answer was lost, or is on its way: nothing goes twice.
        rig.need(6, 2, NEED_VIDEO);
        assert_eq!(rig.sent(), []);
        rig.picture(11);
        assert_eq!(rig.sent().len(), 4);
        assert_eq!(rig.queue.starts, 1);
        // The main path is well again.
        rig.need(12, 0, 0);
        rig.picture(12);
        assert_eq!(rig.sent(), []);
        // The next spell picks up from there.
        rig.need(12, 0, NEED_VIDEO);
        assert_eq!(rig.sent().len(), 4);
        assert_eq!(rig.queue.starts, 2);
        assert_eq!(rig.queue.bytes, 0);
    }

    /// Lost datagrams go again when they are named, twice at most, ahead of what waits, and
    /// only while they are kept.
    #[test]
    fn named_datagrams_go_again_twice_at_most() {
        for mode in [MultiLinkCopies::Standby, MultiLinkCopies::All] {
            let mut rig = Rig::new(mode);
            rig.need(1, 0, NEED_VIDEO);
            rig.picture(1);
            rig.picture(2);
            assert_eq!(rig.sent().len(), 8);
            rig.picture(3);
            let again = |rig: &mut Rig, picture, skip, missing| {
                let need = Need {
                    picture,
                    skip,
                    flags: NEED_AGAIN | NEED_VIDEO,
                    missing,
                };
                rig.queue.need(rig.now, need);
                rig.sent()
            };
            let sent = again(&mut rig, 2, 1, 0b101);
            assert_eq!(sent[..2], [(2, 1), (2, 3)]);
            assert_eq!(sent.len(), 2 + 4, "picture 3 behind them");
            assert_eq!(
                again(&mut rig, 2, 0, 0),
                data([2]).into_iter().chain([(2, 3)]).collect::<Vec<_>>()
            );
            assert_eq!(again(&mut rig, 2, 0, 0), [(2, 0), (2, 2)]);
            assert_eq!(again(&mut rig, 2, 0, 0), []);
            assert_eq!(again(&mut rig, 9, 0, 0), [], "never sent");
            rig.now += KEEP;
            assert_eq!(again(&mut rig, 3, 0, 0), [], "too old");
            assert_eq!((rig.queue.repeated, rig.queue.sent_bytes), (8, 0));
        }
    }

    #[test]
    fn a_need_that_stops_coming_ends_the_video() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        rig.need(1, 0, NEED_VIDEO);
        rig.picture(1);
        assert_eq!(rig.sent().len(), 4);
        rig.now += NEEDED_FOR;
        rig.picture(2);
        assert_eq!(rig.sent(), []);
        assert_eq!(rig.queue.ended.unwrap().pictures, 1);
    }

    /// The queue holds 250 ms. A client that lacks more gets only new pictures, and a
    /// repeated NEED does not throw those away.
    #[test]
    fn a_hole_makes_it_jump_to_the_next_picture() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        rig.need(1, 0, 0);
        let idle: u64 = (1..=40).map(|n| rig.picture(n).idle_pictures).sum();
        assert_eq!(idle, 15, "40 pictures less 250 ms");
        assert_eq!(rig.need(3, 0, NEED_VIDEO).late_pictures, 25);
        assert_eq!(rig.sent(), []);
        rig.picture(41);
        rig.need(3, 0, NEED_VIDEO);
        assert_eq!(rig.sent().len(), 4);
        // A path too slow to catch up jumps too.
        for number in 42..=70 {
            if number % 10 == 0 {
                rig.need(42, 0, NEED_VIDEO);
            }
            rig.picture(number);
        }
        let sent = rig.sent();
        assert!(sent.iter().all(|(picture, _)| *picture > 65), "{sent:?}");
    }

    #[test]
    fn a_client_that_never_asks_and_the_other_mode_get_everything_at_once() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        rig.picture(1);
        assert_eq!(rig.sent().len(), 4);
        let mut rig = Rig::new(MultiLinkCopies::All);
        rig.need(1, 0, 0);
        rig.picture(1);
        assert_eq!(rig.sent().len(), 4);
        rig.need(1, 0, NEED_VIDEO);
        assert_eq!(rig.sent(), []);
        assert_eq!(rig.queue.burst, 0);
    }

    /// With `all`, a picture too old goes whole, and so does what still comes of it.
    #[test]
    fn an_old_picture_is_dropped_whole_and_the_next_one_waits() {
        let mut rig = Rig::new(MultiLinkCopies::All);
        rig.picture(1);
        rig.now += 40 * MS;
        let lost = rig.queue.expire(rig.now);
        assert_eq!((lost.dropped, lost.fec, lost.late_pictures), (4, 1, 1));
        assert!(rig.queue.current.unwrap().left_out);
        rig.picture(2);
        assert_eq!(rig.sent().len(), 4);
    }

    #[test]
    fn a_full_queue_keeps_the_newest() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        rig.need(0, 0, 0);
        let big = vec![0; 1 << 20];
        for number in 0..20 {
            let picture = Picture {
                number,
                period: 10 * MS,
                data: 1024,
                planned: 0,
            };
            rig.queue.push(rig.now, 1, picture, &big, 1024);
        }
        assert_eq!(rig.queue.bytes, MAX_BYTES);
        assert_eq!(rig.queue.data.front().unwrap().picture, 12);
    }

    #[test]
    fn a_burst_starts_each_spell() {
        let mut rig = Rig::new(MultiLinkCopies::Standby);
        for _ in 0..2 {
            rig.need(0, 0, 0);
            assert_eq!(rig.queue.bps(rig.now, 50_000_000), 50_000_000);
            rig.need(0, 0, NEED_VIDEO);
            assert_eq!(rig.queue.bps(rig.now, 50_000_000), 100_000_000);
        }
        rig.queue.burst = 0;
        assert_eq!(rig.queue.bps(rig.now, 50_000_000), 50_000_000);
    }

    const PERIOD: Duration = Duration::from_micros(8333);
    /// Pictures from one pause to the next: a little under a second.
    const EVERY: u32 = 118;
    const DATA: usize = 54;
    const FEC: usize = 11;
    const STRIDE: usize = 1204;

    /// A stream of 120 pictures a second and 78 Mbps on the wire, whose main path is silent
    /// for 100 ms a second. The client asks 16 ms into a pause and until 100 ms after it, and
    /// sends KEEPALIVE four times a second.
    struct Pauses {
        queue: Queue,
        limit: u64,
        start: Instant,
        number: u32,
        due: Instant,
        sent: u64,
        /// When each datagram in the link's buffer gets through.
        link: VecDeque<Instant>,
        received: u32,
        /// One datagram in so many is lost.
        lose: u64,
    }

    /// What one pause saw.
    #[derive(Debug, Default)]
    struct Pause {
        /// How long after the main path sent each picture its data had left here too, in ms.
        left: Vec<f64>,
        /// And had come through the link.
        through: Vec<f64>,
        highest_bps: u64,
    }

    impl Pauses {
        fn new(limit: u64) -> Self {
            let mut rig = Rig::new(MultiLinkCopies::Standby);
            rig.need(0, 0, 0);
            Self {
                queue: rig.queue,
                limit,
                start: rig.now,
                number: 0,
                due: rig.now,
                sent: 0,
                link: VecDeque::new(),
                received: 0,
                lose: u64::MAX,
            }
        }

        fn need(&mut self, now: Instant, picture: u32, flags: u16) {
            let need = Need {
                picture,
                skip: 0,
                flags,
                missing: 0,
            };
            self.queue.need(now, need);
        }

        /// The next second and its pause, over a link of `capacity` bits a second.
        fn next(&mut self, capacity: f64) -> Pause {
            let mut pause = Pause::default();
            let mut asked = 0;
            let mut chunk = Vec::new();
            let first = self.number + 60;
            for at in 0..EVERY {
                let number = self.number;
                self.number += 1;
                let sent = self.start + PERIOD * number;
                let mut slab = vec![0; (DATA + FEC) * STRIDE];
                for (at, datagram) in slab.chunks_mut(STRIDE).enumerate() {
                    datagram[..4].copy_from_slice(&number.to_le_bytes());
                    datagram[4] = at as u8;
                }
                let picture = Picture {
                    number,
                    period: PERIOD,
                    data: DATA,
                    planned: DATA * STRIDE,
                };
                self.queue.push(sent, self.limit, picture, &slab, STRIDE);
                for step in 0..83 {
                    let now = sent + MS / 10 * step;
                    while self.link.front().is_some_and(|at| *at <= now) {
                        self.link.pop_front();
                        self.received += 1;
                    }
                    if at % 30 == 0 && step == 0 {
                        self.queue.pace.report(now, self.sent, self.received);
                    }
                    if PERIOD * at + MS / 10 * step >= PERIOD * 60 + 16 * MS && at < 84 {
                        if asked % 500 == 0 {
                            let whole = pause.through.len() as u32;
                            self.need(now, (first + whole).min(number), NEED_VIDEO);
                        }
                        asked += 1;
                    } else if std::mem::take(&mut asked) > 0 {
                        self.need(now, number, 0);
                    }
                    self.queue.expire(now);
                    while self.due <= now {
                        let bps = self.queue.bps(now, self.limit);
                        let Some(stride) = self.queue.take(now, self.limit, 8, &mut chunk) else {
                            break;
                        };
                        pause.highest_bps = pause.highest_bps.max(bps);
                        self.sent += (chunk.len() / stride) as u64;
                        self.queue.pace.leaves(now, self.sent, bps);
                        for (at, datagram) in chunk.chunks(stride).enumerate() {
                            if (self.sent + at as u64) % self.lose == 0 {
                                continue;
                            }
                            let air = Duration::from_secs_f64(1250. * 8. / capacity);
                            let through = (self.link.back()).map_or(now, |at| now.max(*at)) + air;
                            self.link.push_back(through);
                            let number = u32::from_le_bytes(datagram[..4].try_into().unwrap());
                            if datagram[4] as usize == DATA - 1
                                && (first..first + 12).contains(&number)
                            {
                                let ms = |at: Instant| {
                                    let wait = at - (self.start + PERIOD * number);
                                    (wait.as_secs_f64() * 1e4).round() / 10.
                                };
                                pause.left.push(ms(now));
                                pause.through.push(ms(through));
                            }
                        }
                        let bits = (chunk.len() + chunk.len() / stride * 46) as f64 * 8.;
                        self.due =
                            self.due.max(now - MS) + Duration::from_secs_f64(bits / bps as f64);
                    }
                }
            }
            pause
        }
    }

    /// The path's limit is below the stream's rate, and nothing raises it at standby. What
    /// waits must still shrink during each pause, or its last pictures come too late.
    #[test]
    fn the_backlog_of_a_pause_shrinks_whatever_the_limit() {
        let mut pauses = Pauses::new(56_000_000);
        for _ in 0..4 {
            let pause = pauses.next(1e12);
            let ended = pauses.queue.ended.take().unwrap();
            println!("{pause:?} {ended:?}");
            assert_eq!(ended.pictures, 24, "the pause and 100 ms after it");
            assert!(ended.last.unwrap() - ended.since < 200 * MS);
            assert!((1..=66).contains(&ended.fec_left_out));
            assert_eq!(pause.left.len(), 12);
            assert!(pause.left[11] < 10., "{pause:?}");
            assert!(pause.highest_bps <= 110_000_000, "{pause:?}");
        }
    }

    /// A link that cannot carry it gets less, and all of it again when it can.
    #[test]
    fn the_pace_follows_what_the_link_carries() {
        let mut pauses = Pauses::new(56_000_000);
        let mut run = |capacity: f64, lose: u64, seconds: u32| {
            pauses.lose = lose;
            let mut last = Pause::default();
            let mut highest = Vec::new();
            for _ in 0..seconds {
                last = pauses.next(capacity);
                highest.push(last.highest_bps / 1_000_000);
            }
            println!("{:.0} Mbps, 1/{lose}: {highest:?} {last:?}", capacity / 1e6);
            last
        };
        const NONE: u64 = u64::MAX;
        assert!(run(98e6, NONE, 5).highest_bps >= 95_000_000);
        assert!(run(98e6, 33, 10).highest_bps >= 95_000_000, "a few lost");
        assert!(run(30e6, NONE, 20).highest_bps <= 60_000_000);
        assert!(run(98e6, 3, 10).highest_bps <= 60_000_000, "many lost");
        let well = run(98e6, NONE, 20);
        assert!(well.highest_bps >= 95_000_000);
        assert!(well.through[11] < 20., "{well:?}");
    }
}
