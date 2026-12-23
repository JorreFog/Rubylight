//! A model of short pauses of the main path in virtual time, without sockets: when each
//! picture gets through a second link that stalls, is too slow or serves two clients, and
//! what the client would make of it.
use super::queue::Queue;
use butterpollo_config::config::MultiLinkCopies;
use butterpollo_session::multilink::{NEED_AGAIN, NEED_VIDEO, Need, Picture, eased_kbps};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);
const STEP: Duration = Duration::from_micros(100);
/// 120 pictures a second.
const PERIOD: Duration = Duration::from_micros(8300);
const STRIDE: usize = 1204;
const WIRE_BITS: f64 = 1250. * 8.;
/// From the start of a picture's encoding until the main path sent it.
const ENCODING: Duration = Duration::from_millis(5);
/// When the client notices a pause.
const NOTICED: Duration = Duration::from_millis(16);
/// The client gives up what it lacks when its oldest picture is this late and no copy came
/// for [`SILENCE`], or when it is [`LONGEST`] late.
const PATIENCE: Duration = Duration::from_millis(60);
const SILENCE: Duration = Duration::from_millis(20);
const LONGEST: Duration = Duration::from_millis(120);
/// The path's limit, from an earlier time: less than the stream.
const LIMIT: u64 = 56_000_000;

#[derive(Clone, Copy)]
struct Link {
    /// Bits a second.
    capacity: f64,
    /// Stalls of 20 to 60 ms, this long apart on average; none for zero.
    stalls: Duration,
    /// What the access point holds; it drops the rest.
    buffer: Duration,
}

/// A link that stalls and then delivers all it holds.
const STALLING: Link = Link {
    capacity: 90e6,
    stalls: Duration::from_millis(150),
    buffer: Duration::from_secs(1),
};
const SLOW: Link = steady(40e6);
const GOOD: Link = steady(98e6);

const fn steady(capacity: f64) -> Link {
    Link {
        capacity,
        stalls: Duration::ZERO,
        buffer: Duration::from_millis(100),
    }
}

#[derive(Clone, Copy)]
struct Case {
    link: Link,
    /// The encoder's rate, and what the second path is to carry while asked, if the encoder
    /// follows it.
    kbps: u32,
    ease: Option<u32>,
    /// Pictures the main path does not bring.
    lacking: u32,
    /// Clients on the link, whose pauses come together.
    clients: usize,
    mode: MultiLinkCopies,
}

const SHORT: Case = Case {
    link: GOOD,
    kbps: 60_000,
    ease: None,
    lacking: 12,
    clients: 1,
    mode: MultiLinkCopies::Standby,
};

#[derive(Debug, Default)]
struct Outcome {
    /// Pauses of which every picture came in time.
    clean: u32,
    pauses: u32,
    /// Pictures in time, and those that lacked.
    pictures: u32,
    lacked: u32,
    /// The lowest pace of each pause in Mbps.
    lowest: Vec<u64>,
    /// How long after the main path sent it the last picture had left the host, in ms.
    last_left: Vec<u128>,
    /// How late the latest picture came, in ms.
    latest: Vec<u128>,
    /// What left in the second half of each pause, in Mbps.
    carried: Vec<u64>,
}

fn next(random: &mut u64) -> u64 {
    // SplitMix64.
    *random = random.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *random;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The data and FEC datagrams of a picture at `kbps`, one in six of them FEC.
fn datagrams(kbps: u32) -> (usize, usize) {
    let bits = f64::from(kbps) * 1e3 * PERIOD.as_secs_f64();
    let data = (bits / 8. / 1168.).ceil() as usize;
    (data, data.div_ceil(5))
}

/// One client and the host's side of its second path.
struct Client {
    queue: Queue,
    needs: VecDeque<(Duration, Need)>,
    keepalives: VecDeque<(Duration, u32)>,
    sent: u64,
    received: u32,
    due: Instant,
    chunk: Vec<u8>,
    /// The datagrams of each picture of this pause that came, how many its data has, and how
    /// late it was whole.
    got: Vec<u128>,
    data: Vec<usize>,
    whole: Vec<Option<Duration>>,
    again: Vec<Duration>,
    asked: Option<Duration>,
    /// Since when the host's encoder may know that the client asks.
    told: Option<Duration>,
    newest: u32,
    last_copy: Duration,
    gave_up: bool,
    lowest: u64,
    last_left: Duration,
    carried: f64,
    outcome: Outcome,
}

impl Client {
    fn new(case: &Case, start: Instant) -> Self {
        let mut queue = Queue::default();
        queue.mode = case.mode;
        queue.ease = case.ease.map_or(0, |kbps| u64::from(kbps) * 1000);
        let lacking = case.lacking as usize;
        queue.need(start, need(0, 0, 0, 0));
        Self {
            queue,
            needs: VecDeque::new(),
            keepalives: VecDeque::new(),
            sent: 0,
            received: 0,
            due: start,
            chunk: Vec::new(),
            got: vec![0; lacking],
            data: vec![0; lacking],
            whole: vec![None; lacking],
            again: vec![Duration::ZERO; lacking],
            asked: None,
            told: None,
            newest: 0,
            last_copy: Duration::ZERO,
            gave_up: false,
            lowest: u64::MAX,
            last_left: Duration::ZERO,
            carried: 0.,
            outcome: Outcome::default(),
        }
    }

    /// Of the client: a datagram came.
    fn arrived(&mut self, at: Duration, first: u32, datagram: Option<(u32, usize)>) {
        self.received += 1;
        let Some((picture, place)) = datagram else {
            return;
        };
        self.newest = self.newest.max(picture);
        self.last_copy = at;
        if let Some(index) = picture.checked_sub(first).map(|index| index as usize)
            && index < self.got.len()
        {
            self.got[index] |= 1 << place;
            if self.got[index].count_ones() as usize >= self.data[index] && !self.gave_up {
                self.whole[index].get_or_insert(at - PERIOD * picture);
            }
        }
    }

    /// Of the client during a pause: what it asks for, which arrives at `back`.
    fn ask(&mut self, at: Duration, back: Duration, first: u32) {
        let lacks = self.whole.iter().position(Option::is_none);
        let oldest = first + lacks.unwrap_or(self.whole.len()) as u32;
        let late = at.saturating_sub(PERIOD * oldest);
        self.gave_up |= lacks.is_some()
            && (late >= LONGEST || late >= PATIENCE && at >= self.last_copy + SILENCE);
        if self.asked.is_none_or(|asked| at >= asked + 50 * MS) {
            self.asked = Some(at);
            self.needs.push_back((back, need(oldest, 0, NEED_VIDEO, 0)));
        }
        if let Some(index) = lacks
            && self.newest > oldest
            && self.got[index] != 0
            && at >= self.again[index] + 20 * MS
        {
            self.again[index] = at;
            let skip = self.got[index].trailing_ones();
            let missing = !(self.got[index] >> skip) as u64;
            let flags = NEED_VIDEO | NEED_AGAIN;
            (self.needs).push_back((back, need(oldest, skip as u16, flags, missing)));
        }
    }

    fn pause_ends(&mut self, lacking: u32) {
        let in_time = self.whole.iter().flatten().count() as u32;
        let outcome = &mut self.outcome;
        outcome.pictures += in_time;
        outcome.lacked += lacking;
        outcome.pauses += 1;
        outcome.clean += u32::from(in_time == lacking);
        outcome.lowest.push(self.lowest / 1_000_000);
        outcome.last_left.push(self.last_left.as_millis());
        let latest = self.whole.iter().flatten().max();
        outcome.latest.extend(latest.map(Duration::as_millis));
        let over = PERIOD * (lacking - lacking / 2);
        let carried = std::mem::take(&mut self.carried) / over.as_secs_f64();
        outcome.carried.push(carried as u64 / 1_000_000);
        self.gave_up = false;
        (self.lowest, self.last_left) = (u64::MAX, Duration::ZERO);
        self.got.fill(0);
        self.whole.fill(None);
    }
}

fn need(picture: u32, skip: u16, flags: u16, missing: u64) -> Need {
    Need {
        picture,
        skip,
        flags,
        missing,
    }
}

/// `count` pauses, a second of peace between them. The client asks at once, every 50 ms
/// and until 100 ms after the pause, asks again for what the link lost, and sends
/// KEEPALIVE four times a second; the way back takes 4 ms and stalls too.
fn run(case: &Case, seed: u64, rest: u32, count: u32) -> Vec<Outcome> {
    let (link, lacking) = (&case.link, case.lacking);
    let start = Instant::now();
    let mut random = seed;
    let every = 108 + lacking;
    let length = PERIOD * (every * (rest + count + 1));
    let mut stalls = Vec::new();
    let mut at = Duration::ZERO;
    while !link.stalls.is_zero() && at < length {
        at += link
            .stalls
            .mul_f64(0.5 + next(&mut random) as f64 / u64::MAX as f64);
        let end = at + Duration::from_millis(20 + next(&mut random) % 41);
        stalls.push((at, end));
        at = end;
    }
    let stalled = |at: Duration| {
        let next = stalls.partition_point(|(_, to)| *to <= at);
        (stalls.get(next))
            .filter(|(from, _)| *from <= at)
            .map_or(at, |(_, to)| *to)
    };
    let mut clients: Vec<_> = (0..case.clients)
        .map(|_| Client::new(case, start))
        .collect();
    // What is on its way: when it arrives, to whom, and the picture and place.
    let mut down: VecDeque<(Duration, usize, Option<(u32, usize)>)> = VecDeque::new();
    let mut busy = Duration::ZERO;
    let mut number = 0;
    let mut slab = vec![0; 128 * STRIDE];
    let mut first = rest * every + 60 + (next(&mut random) % 3) as u32;
    let mut second = 0;
    let mut step = 0;
    loop {
        let at = STEP * step;
        let now = start + at;
        step += 1;
        if at >= PERIOD * number {
            for client in &mut clients {
                let eased = client.told.is_some_and(|told| told + ENCODING <= at);
                let kbps = match case.ease.filter(|_| eased) {
                    Some(ease) => case.kbps.min(eased_kbps(ease, 20)),
                    None => case.kbps,
                };
                let (data, fec) = datagrams(kbps);
                for (place, datagram) in slab.chunks_mut(STRIDE).enumerate() {
                    datagram[..4].copy_from_slice(&number.to_le_bytes());
                    datagram[4] = place as u8;
                    datagram[5] = data as u8;
                }
                if let Some(index) = number.checked_sub(first)
                    && index < lacking
                {
                    client.data[index as usize] = data;
                }
                let picture = Picture {
                    number,
                    period: PERIOD,
                    data,
                    planned: data * STRIDE,
                };
                let slab = &slab[..(data + fec) * STRIDE];
                client.queue.push(now, LIMIT, picture, slab, STRIDE);
            }
            number += 1;
        }
        // Audio, 5 ms apart.
        if step % 50 == 0 {
            for (index, client) in clients.iter_mut().enumerate() {
                client.sent += 1;
                down.push_back((stalled(busy.max(at)) + MS, index, None));
            }
        }
        while down.front().is_some_and(|(arrives, ..)| *arrives <= at) {
            let (_, client, datagram) = down.pop_front().unwrap();
            clients[client].arrived(at, first, datagram);
        }
        let begins = PERIOD * first;
        let ends = begins + PERIOD * lacking;
        let back = stalled(at) + 4 * MS;
        for (index, client) in clients.iter_mut().enumerate() {
            if at >= begins + NOTICED && at < ends + 100 * MS {
                client.ask(at, back, first);
            } else if client.asked.take().is_some() {
                client.needs.push_back((back, need(number, 0, 0, 0)));
            }
            if at >= ends + 200 * MS {
                client.pause_ends(lacking);
            }
            if step % 2500 == 0 {
                client.keepalives.push_back((back, client.received));
            }
            while (client.keepalives.front()).is_some_and(|(arrives, _)| *arrives <= at) {
                let (_, received) = client.keepalives.pop_front().unwrap();
                client.queue.pace.report(client.sent, received);
            }
            while (client.needs.front()).is_some_and(|(arrives, _)| *arrives <= at) {
                let (_, need) = client.needs.pop_front().unwrap();
                client.queue.need(now, need);
            }
            client.queue.expire(now);
            client.told = (client.queue.asked(now)).then(|| client.told.unwrap_or(at));
            while client.due <= now {
                let bps = client.queue.bps(now, LIMIT);
                let Some(stride) = client.queue.take(now, LIMIT, 8, &mut client.chunk) else {
                    break;
                };
                client.lowest = client.lowest.min(bps);
                let count = client.chunk.len() / stride;
                for datagram in client.chunk.chunks(stride) {
                    client.sent += 1;
                    let picture = u32::from_le_bytes(datagram[..4].try_into().unwrap());
                    let place = datagram[4] as usize;
                    if (first..first + lacking).contains(&picture) && place < datagram[5] as usize {
                        client.last_left = client.last_left.max(at - PERIOD * picture);
                    }
                    if (begins + PERIOD * (lacking / 2)..ends).contains(&at) {
                        client.carried += WIRE_BITS;
                    }
                    if busy.saturating_sub(at) > link.buffer {
                        continue;
                    }
                    let air = Duration::from_secs_f64(WIRE_BITS / link.capacity);
                    busy = stalled(busy.max(at)) + air;
                    down.push_back((busy + 2 * MS, index, Some((picture, place))));
                }
                let bits = count as f64 * WIRE_BITS;
                client.due = client.due.max(now - MS) + Duration::from_secs_f64(bits / bps as f64);
            }
        }
        if at >= ends + 200 * MS {
            second += 1;
            if second == count {
                return clients.into_iter().map(|client| client.outcome).collect();
            }
            first = (rest + second) * every + 60 + (next(&mut random) % 3) as u32;
        }
    }
}

/// Pauses without a picture missing, and pictures in time, in percent, over some seeds.
fn percent(name: &str, case: &Case) -> (u32, u32) {
    let (mut clean, mut pauses, mut pictures, mut lacked) = (0, 0, 0, 0);
    let (mut latest, mut carried) = (0, 0);
    for seed in 1..=5 {
        for outcome in run(case, seed, 5, 15) {
            clean += outcome.clean;
            pauses += outcome.pauses;
            pictures += outcome.pictures;
            lacked += outcome.lacked;
            latest = latest.max(outcome.latest.iter().copied().max().unwrap_or(0));
            carried = carried.max(outcome.carried.iter().copied().max().unwrap_or(0));
        }
    }
    let percent = (clean * 100 / pauses, pictures * 100 / lacked);
    println!(
        "{name}: {} % of pauses clean, {} % of pictures in time, {latest} ms late at most, {carried} Mbps at most in the second half",
        percent.0, percent.1
    );
    percent
}

/// The path's limit is below the stream's rate, and nothing raises it at standby. What waits
/// must still shrink during each pause.
#[test]
fn the_backlog_of_a_pause_shrinks_whatever_the_limit() {
    assert_eq!(percent("good", &SHORT), (100, 100));
    let outcome = run(&SHORT, 1, 0, 5).remove(0);
    assert!(outcome.last_left.iter().all(|ms| *ms < 30), "{outcome:?}");
}

/// Stalls of the radio, also while the path rests, are no reason to stay slow. A pause in
/// which it stalls twice is lost whatever the host does.
#[test]
fn a_link_that_stalls_keeps_its_pace() {
    let case = Case {
        link: STALLING,
        ..SHORT
    };
    let (clean, _) = percent("stalling", &case);
    assert!(clean >= 65, "{clean}");
    let outcome = run(&case, 1, 5, 15).remove(0);
    assert!(outcome.lowest.iter().all(|mbps| *mbps >= 56), "{outcome:?}");
}

/// Half the stream's rate, and an access point that drops what it cannot hold.
#[test]
fn a_link_too_slow_still_brings_most_pictures() {
    let case = Case {
        link: SLOW,
        ..SHORT
    };
    let (_, pictures) = percent("slow", &case);
    assert!(pictures >= 85, "{pictures}");
}

/// A client on 80 Mbps whose pictures get smaller while it asks: a link of 40 Mbps then
/// carries pauses of any length, and one of 90 Mbps those of two clients at once. At the full
/// rate neither does.
#[test]
fn smaller_pictures_fit_a_slow_link_and_two_clients() {
    let case = |capacity: f64, clients, ease| Case {
        link: steady(capacity),
        kbps: 80_000,
        ease,
        lacking: 40,
        clients,
        ..SHORT
    };
    for (capacity, clients) in [(40e6, 1), (90e6, 2)] {
        for outcome in run(&case(capacity, clients, Some(35_000)), 1, 0, 5) {
            assert_eq!(outcome.clean, 5, "{outcome:?}");
            assert!(
                outcome.carried.iter().all(|mbps| *mbps <= 35),
                "{outcome:?}"
            );
        }
        let full = run(&case(capacity, clients, None), 1, 0, 5).remove(0);
        assert_eq!(full.clean, 0, "{full:?}");
    }
}

/// What smaller pictures during a pause are worth, for the notes of a change.
#[test]
#[ignore = "prints a table"]
fn what_smaller_pictures_are_worth() {
    let burst = STALLING.stalls;
    for clients in [1, 2] {
        for (mbps, stalls) in [
            (40., Duration::ZERO),
            (90., Duration::ZERO),
            (90., burst),
            (150., Duration::ZERO),
        ] {
            for kbps in [80_000, 100_000] {
                for ms in [100, 300, 1000] {
                    for ease in [None, Some(35_000)] {
                        let case = Case {
                            link: Link {
                                stalls,
                                ..steady(mbps * 1e6)
                            },
                            kbps,
                            ease,
                            lacking: (ms * 10_u32).div_ceil(83),
                            clients,
                            ..SHORT
                        };
                        let name = format!(
                            "{clients} on {mbps} Mbps{}, {} Mbps, {ms} ms, {}",
                            if stalls.is_zero() { "" } else { " stalling" },
                            kbps / 1000,
                            if ease.is_some() { "eased" } else { "full" }
                        );
                        percent(&name, &case);
                    }
                }
            }
        }
    }
}
