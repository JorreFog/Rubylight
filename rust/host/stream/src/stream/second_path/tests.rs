//! The second path over loopback sockets: opening, closing, not holding up the main path,
//! and a simulation of pauses and loss on either path.
use super::*;
use crate::state::test_support::Fixture;
use butterpollo_crypto::crypto::PacketSealer;
use butterpollo_session::multilink::{Datagram, Keys, PATH_LIFETIME, Payload, open, seal};
use butterpollo_session::session::Role;
use rubylight_protocol::multilink::reason;

const WAIT: Duration = Duration::from_secs(5);

/// The host's control port and a client socket on another loopback address.
struct Rig {
    fixture: Fixture,
    session: Arc<Session>,
    control: ReplySocket,
    link: MultiLink,
    client: UdpSocket,
    sealer: PacketSealer,
    keys: Keys,
    seq: u32,
    enabled: bool,
}

impl Rig {
    fn new() -> Self {
        let fixture = Fixture::new();
        // Its main path is 127.0.0.1.
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        let control = ReplySocket::bind("127.0.0.1:0").unwrap();
        control.set_read_timeout(Some(WAIT)).unwrap();
        let mut link = MultiLink::sharing(Default::default());
        link.insert(&session.launch.id, &session.launch.key);
        let keys = Keys::derive(&session.launch.key);
        Self {
            session,
            control,
            link,
            client: client("127.0.0.2:0"),
            sealer: PacketSealer::new(&keys.key),
            keys,
            seq: 0,
            enabled: true,
            fixture,
        }
    }

    /// Sends `payload` from `from` and lets the host handle it.
    fn send_from(&mut self, from: &UdpSocket, payload: Payload) {
        self.seq += 1;
        let data = seal(&self.sealer, self.keys.session_tag, self.seq, payload);
        from.send_to(&data, self.control.local_addr().unwrap())
            .unwrap();
        let mut buffer = [0; 2048];
        let (size, peer, local) = self.control.receive(&mut buffer).unwrap();
        assert!(self.link.takes(peer, local, &buffer[..size]));
        self.link
            .handle(&self.fixture.host, &self.control, self.enabled);
    }

    fn exchange(&mut self, payload: Payload) -> Payload {
        let from = self.client.try_clone().unwrap();
        self.send_from(&from, payload);
        self.answer()
    }

    fn answer(&self) -> Payload {
        let mut buffer = [0; 2048];
        let (size, from) = self.client.recv_from(&mut buffer).unwrap();
        assert_eq!(from, self.control.local_addr().unwrap());
        open(&self.sealer, &Datagram::decode(&buffer[..size]).unwrap()).unwrap()
    }

    /// Opens the path; returns the copies' ports and the first token.
    fn open(&mut self) -> (u16, u16, u32) {
        let Payload::Challenge { challenge, .. } = self.exchange(Payload::Open { nonce_c: 3 })
        else {
            panic!("no challenge");
        };
        assert!(self.session.second_path().is_none(), "not proved yet");
        let Payload::Accept {
            video_port,
            audio_port,
            token,
            ..
        } = self.exchange(Payload::Confirm { challenge })
        else {
            panic!("no accept");
        };
        (video_port, audio_port, token)
    }
}

fn client(address: &str) -> UdpSocket {
    let socket = UdpSocket::bind(address).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket
}

#[test]
fn a_proved_address_gets_identical_copies_until_it_closes() {
    let mut rig = Rig::new();
    let (video_port, audio_port, token) = rig.open();
    let path = rig.session.second_path().unwrap();
    let video: Vec<u8> = (0..5 * 1000u32).map(|at| (at / 7) as u8).collect();
    path.video(whole(1, 5), &video, 1000);
    path.audio(b"audio");
    let mut got = Vec::new();
    let mut audio = Vec::new();
    let mut buffer = [0; 2048];
    for _ in 0..6 {
        let (size, from) = rig.client.recv_from(&mut buffer).unwrap();
        if from.port() == video_port {
            assert_eq!(size, 1000);
            got.extend_from_slice(&buffer[..size]);
        } else {
            assert_eq!(from.port(), audio_port);
            audio.extend_from_slice(&buffer[..size]);
        }
    }
    assert_eq!((got, audio.as_slice()), (video, &b"audio"[..]));
    let until = Instant::now() + WAIT;
    while path.counts().sent < 6 && Instant::now() < until {
        thread::yield_now();
    }

    let Payload::Status { sent, dropped, .. } = rig.exchange(Payload::Keepalive {
        token,
        received: 6,
        first: 1,
        main: 5,
    }) else {
        panic!("no status");
    };
    assert_eq!((sent, dropped), (6, 0));
    assert_eq!(path.health().first, 1);

    assert_eq!(
        rig.exchange(Payload::Close),
        Payload::Closed {
            reason: reason::ASKED
        }
    );
    assert!(rig.session.second_path().is_none());
}

#[test]
fn the_main_address_an_unproved_one_and_a_closed_setting_get_nothing() {
    let mut rig = Rig::new();
    let main = client("127.0.0.1:0");
    rig.send_from(&main, Payload::Open { nonce_c: 1 });
    assert!(rig.session.second_path().is_none());

    let Payload::Challenge { challenge, .. } = rig.exchange(Payload::Open { nonce_c: 3 }) else {
        panic!("no challenge");
    };
    // Someone else holding a genuine CONFIRM at another address opens nothing.
    let other = client("127.0.0.3:0");
    rig.send_from(&other, Payload::Confirm { challenge });
    assert!(rig.session.second_path().is_none());
    other
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    assert!(other.recv_from(&mut [0; 64]).is_err(), "and hears nothing");

    rig.open();
    assert!(rig.session.second_path().is_some());
    rig.enabled = false;
    rig.link.sweep(&rig.fixture.host, &rig.control, rig.enabled);
    assert!(rig.session.second_path().is_none());
    assert_eq!(
        rig.answer(),
        Payload::Closed {
            reason: reason::DISABLED
        }
    );
}

#[test]
fn a_silent_client_and_a_roam_onto_the_path_end_the_copies() {
    let mut rig = Rig::new();
    rig.open();
    rig.link.sweep(&rig.fixture.host, &rig.control, true);
    assert!(rig.session.second_path().is_some());
    thread::sleep(PATH_LIFETIME + Duration::from_millis(20));
    rig.link.sweep(&rig.fixture.host, &rig.control, true);
    assert!(rig.session.second_path().is_none());

    rig.open();
    rig.session
        .roamed("127.0.0.2".parse().unwrap(), Instant::now());
    rig.link.sweep(&rig.fixture.host, &rig.control, true);
    assert!(rig.session.second_path().is_none());
    assert_eq!(
        rig.answer(),
        Payload::Closed {
            reason: reason::MAIN_PATH
        }
    );
}

#[test]
fn without_an_offer_enet_still_sees_every_datagram() {
    let mut link = MultiLink::sharing(Default::default());
    let data = rubylight_protocol::multilink::vectors::OPEN_DATAGRAM;
    let from = "127.0.0.2:1".parse().unwrap();
    assert!(!link.takes(from, None, &data));
    link.insert("s", &[0; 16]);
    assert!(link.takes(from, None, &data));
    assert!(link.takes(from, None, &data[..20]), "taken, then dropped");
    assert_eq!(link.inbox.len(), 1);
    assert!(!link.takes(from, None, &[0x80; 52]));
    link.retain_launches(&[]);
    assert!(!link.takes(from, None, &data));
}

/// With its thread stuck, a path takes what the queue holds and drops the rest at once.
#[test]
fn a_stuck_path_drops_copies_instead_of_waiting() {
    let path = SecondPath {
        inner: Arc::default(),
        audio: socket("127.0.0.2:9".parse().unwrap(), None).unwrap(),
        peer: "127.0.0.2:9".parse().unwrap(),
        ports: (0, 0),
        _qos: Default::default(),
    };
    let batch = vec![0u8; 40 * 1400];
    let mut slowest = Duration::ZERO;
    let started = Instant::now();
    for number in 0..1000 {
        let at = Instant::now();
        path.video(whole(number, 40), &batch, 1400);
        slowest = slowest.max(at.elapsed());
    }
    println!(
        "1000 batches of 56 KB to a stuck path: {:?} in all, slowest {slowest:?}",
        started.elapsed()
    );
    // What fits in two picture times waits; the rest of the pictures is left out whole.
    let allowed = CopyLimit::START as f64 / 8. / 30.;
    let held = (allowed / batch.len() as f64) as usize;
    assert_eq!(path.counts().skipped_pictures, (1000 - held) as u64);
    assert_eq!(path.counts().dropped, ((1000 - held) * 40) as u64);
    assert_eq!(lock(&path.inner.queue).data.len(), held);
}

fn whole(number: u32, data: usize) -> Picture {
    Picture {
        number,
        period: Duration::from_secs(1) / 60,
        data,
        planned: 0,
    }
}

/// Too old, a picture goes whole, data and FEC, and so does what still comes of it.
#[test]
fn an_old_picture_is_dropped_whole_and_the_next_one_waits() {
    let mut queue = Queue::default();
    let now = Instant::now();
    let later = now + Duration::from_millis(16);
    queue.push(false, 1, now, &[1; 30], 10);
    queue.push(true, 1, now, &[1; 10], 10);
    queue.push(false, 1, now, &[1; 20], 10);
    queue.picture = Some((1, now));
    assert_eq!(queue.expire(now), (6, 1, 1));
    assert!(queue.left_out);
    queue.push(false, 2, later, &[2; 30], 10);
    queue.picture = Some((2, later));
    queue.left_out = false;
    assert_eq!(queue.expire(now), (0, 0, 0));
    assert_eq!(queue.waiting(), 30);
    assert!(!queue.left_out);
}

/// Pauses and loss of one simulated path, applied to real arrivals. As an access point
/// does, a pause holds datagrams and then delivers them together.
struct Air {
    /// Start and end of each pause, since the stream's start.
    pauses: Vec<(Duration, Duration)>,
    loss_percent: u64,
    random: u64,
}

fn next(random: &mut u64) -> u64 {
    // SplitMix64.
    *random = random.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *random;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Air {
    /// A pause of 100 to 300 ms about every `every` (none for zero).
    fn new(seed: u64, length: Duration, every: Duration, loss_percent: u64) -> Self {
        let mut random = seed;
        let mut pauses = Vec::new();
        let mut at = Duration::ZERO;
        while !every.is_zero() {
            at += every.mul_f64(0.5 + next(&mut random) as f64 / u64::MAX as f64);
            if at >= length {
                break;
            }
            let pause = Duration::from_millis(100 + next(&mut random) % 201);
            pauses.push((at, at + pause));
            at += pause;
        }
        Self {
            pauses,
            loss_percent,
            random,
        }
    }

    /// When a datagram that came at `at` gets through; `None` when it is lost.
    fn deliver(&mut self, at: Duration) -> Option<Duration> {
        if next(&mut self.random) % 100 < self.loss_percent {
            return None;
        }
        let pause = self
            .pauses
            .iter()
            .find(|(start, end)| (*start..*end).contains(&at));
        Some(pause.map_or(at, |(_, end)| *end))
    }
}

const FPS: u32 = 60;
const DATA: usize = 60;
const PARITY: usize = 12;
const PACKET: usize = 1200;
/// A frame counts when enough of it came this soon after it was sent: two frame times.
const IN_TIME: Duration = Duration::from_millis(33);

/// Collects (arrival, frame, packet) from `socket` until it is quiet.
fn collect(socket: UdpSocket, start: Instant) -> thread::JoinHandle<Vec<(Duration, u32, u32)>> {
    socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(4 << 20);
    thread::spawn(move || {
        let mut buffer = [0; 2048];
        let mut arrivals = Vec::new();
        while let Ok(size) = socket.recv(&mut buffer) {
            assert_eq!(size, PACKET);
            let word = |at: usize| u32::from_le_bytes(buffer[at..at + 4].try_into().unwrap());
            arrivals.push((start.elapsed(), word(0), word(4)));
        }
        arrivals
    })
}

/// Frames in time over the main path alone, the second alone, and both.
fn frames_in_time(length: Duration, limit: u64, main_air: Air, second_air: Air) -> [f64; 3] {
    let (main, second) = (client("127.0.0.1:0"), client("127.0.0.2:0"));
    let main_peer = main.local_addr().unwrap();
    let path = SecondPath::open(second.local_addr().unwrap(), None, false).unwrap();
    path.inner.limit_bps.store(limit, Ordering::Relaxed);
    let sender = ReplySocket::bind("127.0.0.1:0").unwrap();
    let start = Instant::now();
    let receivers = [collect(main, start), collect(second, start)];
    let frames = length.as_millis() as u32 * FPS / 1000;
    let mut batch = Batch::default();
    let mut sent_at = Vec::new();
    let mut slab = vec![0u8; (DATA + PARITY) * PACKET];
    for frame in 0..frames {
        let due = start + Duration::from_secs(1) * frame / FPS;
        thread::sleep(due.saturating_duration_since(Instant::now()));
        for (at, packet) in slab.chunks_exact_mut(PACKET).enumerate() {
            packet[0..4].copy_from_slice(&frame.to_le_bytes());
            packet[4..8].copy_from_slice(&(at as u32).to_le_bytes());
        }
        sent_at.push(start.elapsed());
        for (index, chunk) in slab.chunks(24 * PACKET).enumerate() {
            batch
                .send_slab(&sender, chunk, PACKET, chunk.len() / PACKET, main_peer)
                .unwrap();
            let picture = Picture {
                planned: DATA * PACKET,
                ..whole(frame, DATA.saturating_sub(index * 24))
            };
            path.video(picture, chunk, PACKET);
        }
    }
    let arrivals = receivers.map(|receiver| receiver.join().unwrap());
    // The sockets themselves lose next to nothing; the simulated paths do.
    let expected = frames as usize * (DATA + PARITY);
    assert!(arrivals[0].len() * 100 >= expected * 95);
    assert!(arrivals[1].len() as u64 * 100 >= path.counts().sent * 95);
    println!(
        "    second path at {} Mbps: {:?}",
        limit / 1_000_000,
        path.counts()
    );
    let mut in_time = [vec![], vec![], vec![]].map(|_: Vec<()>| vec![0u128; frames as usize]);
    for (index, (arrived, mut air)) in arrivals.into_iter().zip([main_air, second_air]).enumerate()
    {
        for (at, frame, packet) in arrived {
            let frame = frame as usize;
            if air
                .deliver(at)
                .is_some_and(|at| at <= sent_at[frame] + IN_TIME)
            {
                in_time[index][frame] |= 1 << packet;
                in_time[2][frame] |= 1 << packet;
            }
        }
    }
    // Reed-Solomon: any DATA different packets of a frame rebuild it.
    in_time.map(|frames| {
        let complete = frames
            .iter()
            .filter(|packets| packets.count_ones() as usize >= DATA)
            .count();
        100. * complete as f64 / frames.len() as f64
    })
}

/// `MULTILINK_SIM_SECONDS` sets the length of each case (4 s).
#[test]
fn two_paths_carry_frames_through_pauses_and_loss() {
    let seconds = std::env::var("MULTILINK_SIM_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let length = Duration::from_secs(seconds);
    let second = Duration::from_secs(1);
    let none = Duration::ZERO;
    let cases = [
        (
            "clean",
            Air::new(1, length, none, 0),
            Air::new(2, length, none, 0),
        ),
        (
            "pauses on main",
            Air::new(3, length, second, 0),
            Air::new(4, length, none, 0),
        ),
        (
            "pauses on second",
            Air::new(5, length, none, 0),
            Air::new(6, length, second, 0),
        ),
        (
            "pauses on both",
            Air::new(7, length, second, 0),
            Air::new(8, length, second, 0),
        ),
        (
            "same pauses on both",
            Air::new(9, length, second, 0),
            Air::new(9, length, second, 0),
        ),
        (
            "15 % loss on both",
            Air::new(10, length, none, 15),
            Air::new(11, length, none, 15),
        ),
        (
            "pauses + 10 % loss on both",
            Air::new(12, length, second, 10),
            Air::new(13, length, second, 10),
        ),
        (
            "pauses on main, slow second",
            Air::new(3, length, second, 0),
            Air::new(4, length, none, 0),
        ),
        (
            "second path 60 % loss",
            Air::new(14, length, none, 1),
            Air::new(15, length, none, 60),
        ),
    ];
    println!("frames complete within {IN_TIME:?}, {seconds} s a case: main, second, both");
    for (name, main, second) in cases {
        // The stream is 35 Mbps of data and 7 of FEC.
        let limit = if name.ends_with("slow second") {
            20_000_000
        } else {
            CopyLimit::MAX
        };
        let [main, second, both] = frames_in_time(length, limit, main, second);
        println!("{name:<28} {main:6.2} % {second:6.2} % {both:6.2} %");
        assert!(both >= main && both >= second, "{name}");
        match name {
            "clean" | "pauses on second" => assert!(both > 95., "{name}: {both}"),
            "pauses on main" => assert!(both > 95. && main < 95., "{name}: {main} {both}"),
            _ => {}
        }
    }
}

/// What a copy costs the main path's thread: the queueing of one 64 KB batch.
#[test]
#[ignore = "a measurement, for release builds"]
fn cost_of_a_copy() {
    let receiver = client("127.0.0.2:0");
    let peer = receiver.local_addr().unwrap();
    let path = SecondPath::open(peer, None, false).unwrap();
    path.inner
        .limit_bps
        .store(CopyLimit::MAX, Ordering::Relaxed);
    let batch = vec![7u8; 46 * 1392];
    let mut costs: Vec<Duration> = (0..2000)
        .map(|number| {
            thread::sleep(Duration::from_millis(5));
            let at = Instant::now();
            path.video(whole(number, 46), &batch, 1392);
            at.elapsed()
        })
        .collect();
    costs.sort();
    println!(
        "64 KB copy: p50 {:?}, p99 {:?}, max {:?}; {:?}",
        costs[1000],
        costs[1980],
        costs[1999],
        path.counts()
    );
}
