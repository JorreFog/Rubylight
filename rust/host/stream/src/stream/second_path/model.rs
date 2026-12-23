//! A model of short pauses of the main path in virtual time, without sockets: when each
//! picture gets through a second link that stalls, or is too slow, and what the client would
//! make of it.
use super::queue::Queue;
use butterpollo_config::config::MultiLinkCopies;
use butterpollo_session::multilink::{NEED_AGAIN, NEED_VIDEO, Need, Picture};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);
const STEP: Duration = Duration::from_micros(100);
/// 120 pictures a second at 78 Mbps on the wire, one in six datagrams FEC.
const PERIOD: Duration = Duration::from_micros(8300);
const DATA: usize = 54;
const FEC: usize = 11;
const STRIDE: usize = 1204;
const WIRE_BITS: f64 = 1250. * 8.;
/// Pictures the main path does not bring, and when the client notices.
const LACKING: u32 = 12;
const NOTICED: Duration = Duration::from_millis(16);
/// The client gives up what it lacks when its oldest picture is this late and no copy came
/// for [`SILENCE`], or when it is [`LONGEST`] late.
const PATIENCE: Duration = Duration::from_millis(60);
const SILENCE: Duration = Duration::from_millis(20);
const LONGEST: Duration = Duration::from_millis(120);
/// The path's limit, from an earlier time: less than the stream.
const LIMIT: u64 = 56_000_000;

struct Link {
    /// Bits a second.
    capacity: f64,
    /// Stalls of 20 to 60 ms, this long apart on average; none for zero.
    stalls: Duration,
    /// What the access point holds; it drops the rest.
    buffer: Duration,
    /// One in so many is lost on top.
    lose: u64,
}

/// A link that stalls and then delivers all it holds.
const STALLING: Link = Link {
    capacity: 90e6,
    stalls: Duration::from_millis(150),
    buffer: Duration::from_secs(1),
    lose: u64::MAX,
};
const SLOW: Link = Link {
    capacity: 40e6,
    stalls: Duration::ZERO,
    buffer: Duration::from_millis(100),
    lose: u64::MAX,
};
const GOOD: Link = Link {
    capacity: 98e6,
    stalls: Duration::ZERO,
    buffer: Duration::from_millis(100),
    lose: u64::MAX,
};

#[derive(Debug, Default)]
struct Outcome {
    /// Pauses of which every picture came in time.
    clean: u32,
    /// Pictures in time, of [`LACKING`] a pause.
    pictures: u32,
    /// The lowest pace of each pause in Mbps.
    lowest: Vec<u64>,
    /// How long after the main path sent it the last picture had left the host, in ms.
    last_left: Vec<u128>,
}

fn next(random: &mut u64) -> u64 {
    // SplitMix64.
    *random = random.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *random;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `count` pauses of `lacking` pictures, one a second. The client asks at once, every 50 ms
/// and until 100 ms after the pause, asks again for what the link lost, and sends
/// KEEPALIVE four times a second; the way back takes 4 ms and stalls too.
fn run(link: &Link, seed: u64, rest: u32, count: u32, lacking: u32) -> Outcome {
    let start = Instant::now();
    let mut random = seed;
    let length = Duration::from_secs(u64::from(rest + count + 1));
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
        (stalls.iter())
            .find(|(from, to)| (*from..*to).contains(&at))
            .map_or(at, |(_, to)| *to)
    };
    let mut queue = Queue::default();
    queue.mode = MultiLinkCopies::Standby;
    let need = |picture, flags, missing| Need {
        picture,
        skip: 0,
        flags,
        missing,
    };
    queue.need(start, need(0, 0, 0));
    let mut outcome = Outcome::default();
    // What is on its way to the client: when it arrives, and the picture and place.
    let mut down: VecDeque<(Duration, Option<(u32, usize)>)> = VecDeque::new();
    let mut busy = Duration::ZERO;
    let mut needs: VecDeque<(Duration, Need)> = VecDeque::new();
    let mut keepalives: VecDeque<(Duration, u32)> = VecDeque::new();
    let (mut sent, mut received, mut number) = (0u64, 0u32, 0u32);
    let mut due = start;
    let mut chunk = Vec::new();
    let mut slab = vec![0; (DATA + FEC) * STRIDE];
    // The datagrams of each picture of this pause that came, and when it was whole.
    let mut got = vec![0u128; lacking as usize];
    let mut whole = vec![None; lacking as usize];
    let mut asked: Option<Duration> = None;
    let mut again = vec![Duration::ZERO; lacking as usize];
    let mut newest = 0;
    let (mut latest, mut gave_up) = (Duration::ZERO, false);
    let (mut lowest, mut last_left) = (u64::MAX, Duration::ZERO);
    let mut first = rest * 120 + 60 + (next(&mut random) % 3) as u32;
    let mut second = 0;
    let mut step = 0;
    loop {
        let at = STEP * step;
        let now = start + at;
        step += 1;
        if at >= PERIOD * number {
            for (place, datagram) in slab.chunks_mut(STRIDE).enumerate() {
                datagram[..4].copy_from_slice(&number.to_le_bytes());
                datagram[4] = place as u8;
            }
            let picture = Picture {
                number,
                period: PERIOD,
                data: DATA,
                planned: DATA * STRIDE,
            };
            queue.push(now, LIMIT, picture, &slab, STRIDE);
            number += 1;
        }
        // Audio, 5 ms apart.
        if step % 50 == 0 {
            sent += 1;
            down.push_back((stalled(busy.max(at)) + MS, None));
        }
        while down.front().is_some_and(|(arrives, _)| *arrives <= at) {
            let (_, datagram) = down.pop_front().unwrap();
            received += 1;
            let Some((picture, place)) = datagram else {
                continue;
            };
            newest = newest.max(picture);
            latest = at;
            if let Some(index) = picture.checked_sub(first).map(|index| index as usize)
                && index < got.len()
            {
                got[index] |= 1 << place;
                if got[index].count_ones() as usize >= DATA && !gave_up {
                    whole[index].get_or_insert(at - PERIOD * picture);
                }
            }
        }
        // The client.
        let begins = PERIOD * first;
        let ends = begins + PERIOD * lacking;
        let back = stalled(at) + 4 * MS;
        if at >= begins + NOTICED && at < ends + 100 * MS {
            let lacks = (whole.iter()).position(Option::is_none);
            let oldest = lacks.map_or(first + lacking, |index| first + index as u32);
            let late = at.saturating_sub(PERIOD * oldest);
            gave_up |=
                lacks.is_some() && (late >= LONGEST || late >= PATIENCE && at >= latest + SILENCE);
            if asked.is_none_or(|asked| at >= asked + 50 * MS) {
                asked = Some(at);
                needs.push_back((back, need(oldest, NEED_VIDEO, 0)));
            }
            if let Some(index) = lacks
                && newest > oldest
                && got[index] != 0
                && at >= again[index] + 20 * MS
            {
                again[index] = at;
                let missing = !got[index] as u64;
                needs.push_back((back, need(oldest, NEED_VIDEO | NEED_AGAIN, missing)));
            }
        } else if asked.take().is_some() {
            needs.push_back((back, need(number, 0, 0)));
        }
        if at >= ends + 200 * MS {
            let in_time = whole.iter().flatten().count() as u32;
            gave_up = false;
            outcome.pictures += in_time;
            outcome.clean += u32::from(in_time == lacking);
            outcome.lowest.push(lowest / 1_000_000);
            outcome.last_left.push(last_left.as_millis());
            (lowest, last_left) = (u64::MAX, Duration::ZERO);
            got.fill(0);
            whole.fill(None);
            second += 1;
            if second == count {
                return outcome;
            }
            first = (rest + second) * 120 + 60 + (next(&mut random) % 3) as u32;
        }
        if step % 2500 == 0 {
            keepalives.push_back((back, received));
        }
        // The host.
        while keepalives
            .front()
            .is_some_and(|(arrives, _)| *arrives <= at)
        {
            let (_, received) = keepalives.pop_front().unwrap();
            queue.pace.report(now, sent, received);
        }
        while needs.front().is_some_and(|(arrives, _)| *arrives <= at) {
            queue.need(now, needs.pop_front().unwrap().1);
        }
        queue.expire(now);
        while due <= now {
            let bps = queue.bps(now, LIMIT);
            let Some(stride) = queue.take(now, LIMIT, 8, &mut chunk) else {
                break;
            };
            lowest = lowest.min(bps);
            let count = chunk.len() / stride;
            queue.pace.leaves(now, sent + count as u64, bps);
            for datagram in chunk.chunks(stride) {
                sent += 1;
                let picture = u32::from_le_bytes(datagram[..4].try_into().unwrap());
                let place = datagram[4] as usize;
                if (first..first + lacking).contains(&picture) && place < DATA {
                    last_left = last_left.max(at - PERIOD * picture);
                }
                if sent % link.lose == 0 || busy.saturating_sub(at) > link.buffer {
                    continue;
                }
                let air = Duration::from_secs_f64(WIRE_BITS / link.capacity);
                busy = stalled(busy.max(at)) + air;
                down.push_back((busy + 2 * MS, Some((picture, place))));
            }
            let bits = count as f64 * WIRE_BITS;
            due = due.max(now - MS) + Duration::from_secs_f64(bits / bps as f64);
        }
    }
}

/// Pauses without a picture missing, and pictures in time, in percent, over some seeds.
fn percent(name: &str, link: &Link) -> (u32, u32) {
    let (seeds, pauses) = (5, 15);
    let mut sum = (0, 0);
    for seed in 1..=seeds {
        let outcome = run(link, seed, 5, pauses, LACKING);
        println!("{name}: {outcome:?}");
        sum = (sum.0 + outcome.clean, sum.1 + outcome.pictures);
    }
    let count = seeds as u32 * pauses;
    let percent = (sum.0 * 100 / count, sum.1 * 100 / (count * LACKING));
    println!(
        "{name}: {} % of pauses clean, {} % of pictures in time",
        percent.0, percent.1
    );
    percent
}

/// The path's limit is below the stream's rate, and nothing raises it at standby. What waits
/// must still shrink during each pause.
#[test]
fn the_backlog_of_a_pause_shrinks_whatever_the_limit() {
    assert_eq!(percent("good", &GOOD), (100, 100));
    let outcome = run(&GOOD, 1, 0, 5, LACKING);
    assert!(outcome.last_left.iter().all(|ms| *ms < 30), "{outcome:?}");
}

/// Stalls of the radio, also while the path rests, are no reason to stay slow. A pause in
/// which it stalls twice is lost whatever the host does.
#[test]
fn a_link_that_stalls_keeps_its_pace() {
    let (clean, _) = percent("stalling", &STALLING);
    assert!(clean >= 65, "{clean}");
    let outcome = run(&STALLING, 1, 5, 15, LACKING);
    assert!(outcome.lowest.iter().all(|mbps| *mbps >= 56), "{outcome:?}");
}

/// Half the stream's rate: what the access point drops would be missing.
#[test]
fn a_link_too_slow_still_brings_most_pictures() {
    let (_, pictures) = percent("slow", &SLOW);
    assert!(pictures >= 90, "{pictures}");
}
