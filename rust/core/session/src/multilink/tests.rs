//! The path check, token expiry, refusals and closing of the second path.
use super::*;
use rubylight_protocol::multilink::vectors;

const RIKEY: [u8; 16] = vectors::RIKEY;
const MAIN: &str = "192.0.2.10";

fn address(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn second() -> SocketAddr {
    address("198.51.100.7:40000")
}

/// A client that seals with its own seq, and the host's table with counted "random" numbers.
struct Rig {
    table: Table<u8>,
    sealer: PacketSealer,
    keys: Keys,
    seq: u32,
    now: Instant,
    facts: Facts,
}

impl Rig {
    fn new() -> Self {
        let mut next = 100;
        let mut table = Table::with_random(move || {
            next += 1;
            next
        });
        table.insert(1, &RIKEY);
        let keys = Keys::derive(&RIKEY);
        Self {
            table,
            sealer: PacketSealer::new(&keys.key),
            keys,
            seq: 0,
            now: Instant::now(),
            facts: Facts {
                main: MAIN.parse().unwrap(),
                enabled: true,
                counts: Counts::default(),
            },
        }
    }

    fn sealed(&mut self, payload: Payload) -> [u8; DATAGRAM_BYTES] {
        self.seq += 1;
        seal(&self.sealer, self.keys.session_tag, self.seq, payload)
    }

    fn raw(&mut self, from: SocketAddr, data: &[u8]) -> Result<Action<u8>, Refusal> {
        // Enough time for the rate windows not to matter unless a test holds the clock.
        let facts = self.facts;
        self.table
            .on_datagram(self.now, from, data, |_| Some(facts))
    }

    fn send(&mut self, from: SocketAddr, payload: Payload) -> Result<Action<u8>, Refusal> {
        let data = self.sealed(payload);
        self.raw(from, &data)
    }

    fn read(&self, datagram: &[u8]) -> Payload {
        open(&self.sealer, &Datagram::decode(datagram).unwrap()).unwrap()
    }

    fn challenge(&mut self, from: SocketAddr) -> u64 {
        let Ok(Action::Reply { to, datagram }) = self.send(from, Payload::Open { nonce_c: 9 })
        else {
            panic!("no challenge");
        };
        assert_eq!(to, from);
        let Payload::Challenge {
            nonce_c: 9,
            challenge,
        } = self.read(&datagram)
        else {
            panic!("not a challenge");
        };
        challenge
    }

    /// Opens the path at `from` and returns the first token.
    fn open(&mut self, from: SocketAddr) -> u32 {
        let challenge = self.challenge(from);
        assert_eq!(
            self.send(from, Payload::Confirm { challenge }),
            Ok(Action::Open {
                id: 1,
                peer: from,
                challenge
            })
        );
        let accept = self
            .table
            .opened(self.now, &1, from, challenge, Some((5000, 5001)))
            .unwrap();
        let Payload::Accept {
            video_port: 5000,
            audio_port: 5001,
            token,
            ..
        } = self.read(&accept)
        else {
            panic!("not an accept");
        };
        token
    }

    /// Sends a KEEPALIVE and returns the next token.
    fn keepalive(&mut self, token: u32) -> u32 {
        let result = self.send(
            second(),
            Payload::Keepalive {
                token,
                received: 5,
                first: 2,
                main: 7,
            },
        );
        let Ok(Action::Health {
            to,
            datagram,
            health,
            ..
        }) = result
        else {
            panic!("{result:?}");
        };
        assert_eq!(to, second());
        assert_eq!((health.received, health.first, health.main), (5, 2, 7));
        let Payload::Status {
            echo_seq, token, ..
        } = self.read(&datagram)
        else {
            panic!("not a status");
        };
        assert_eq!(echo_seq, self.seq);
        token
    }

    fn sweep(&mut self) -> Vec<Action<u8>> {
        let facts = self.facts;
        self.table.sweep(self.now, |_| Some(facts))
    }

    fn closed(&self, action: &Action<u8>) -> u32 {
        let (Action::Reply { datagram, .. }
        | Action::Close {
            datagram: Some(datagram),
            ..
        }) = action
        else {
            panic!("{action:?}");
        };
        let Payload::Closed { reason } = self.read(datagram) else {
            panic!("not closed");
        };
        reason
    }
}

#[test]
fn seals_the_known_answers() {
    let keys = Keys::derive(&vectors::RIKEY);
    assert_eq!(
        (keys.key, keys.session_tag),
        (vectors::KEY, vectors::SESSION_TAG)
    );
    let sealer = PacketSealer::new(&keys.key);
    for (seq, payload, wire) in [
        (1, vectors::OPEN, vectors::OPEN_DATAGRAM),
        (2, vectors::ACCEPT, vectors::ACCEPT_DATAGRAM),
        (3, vectors::KEEPALIVE, vectors::KEEPALIVE_DATAGRAM),
    ] {
        assert_eq!(seal(&sealer, keys.session_tag, seq, payload), wire);
        assert_eq!(
            open(&sealer, &Datagram::decode(&wire).unwrap()),
            Some(payload)
        );
    }
}

#[test]
fn a_path_opens_only_with_the_challenge_from_the_address_it_went_to() {
    let mut rig = Rig::new();
    let challenge = rig.challenge(second());
    assert_eq!(
        rig.challenge(second()),
        challenge,
        "a repeated OPEN hears the same challenge"
    );
    let victim = address("203.0.113.9:40000");
    let other_port = address("198.51.100.7:40001");
    for from in [victim, other_port] {
        assert_eq!(
            rig.send(from, Payload::Confirm { challenge }),
            Err(Refusal::NoPending)
        );
    }
    let wrong = challenge + 1;
    assert_eq!(
        rig.send(second(), Payload::Confirm { challenge: wrong }),
        Err(Refusal::Challenge)
    );
    assert!(matches!(
        rig.send(second(), Payload::Confirm { challenge }),
        Ok(Action::Open { .. })
    ));
}

#[test]
fn a_challenge_expires() {
    let mut rig = Rig::new();
    let challenge = rig.challenge(second());
    rig.now += PENDING_LIFETIME;
    assert_eq!(
        rig.send(second(), Payload::Confirm { challenge }),
        Err(Refusal::NoPending)
    );
}

#[test]
fn a_lost_accept_is_said_again_without_opening_twice() {
    let mut rig = Rig::new();
    rig.open(second());
    let challenge = rig.table.entries[0].path.as_ref().unwrap().challenge;
    let Ok(Action::Reply { datagram, .. }) = rig.send(second(), Payload::Confirm { challenge })
    else {
        panic!("no accept");
    };
    assert!(matches!(
        rig.read(&datagram),
        Payload::Accept {
            video_port: 5000,
            ..
        }
    ));
}

/// REPORT and NEED count only from the open path, and do not keep it open.
#[test]
fn reports_and_needs_count_from_the_open_path_only() {
    let mut rig = Rig::new();
    let report = Payload::Report {
        main_lost: 1,
        frames_saved: 2,
        lag_us: 3,
        pauses: 4,
        both_pauses: 5,
    };
    let need = Payload::Need {
        picture: 7,
        skip: 8,
        flags: NEED_VIDEO,
        missing: 0,
    };
    for payload in [report, need] {
        assert!(matches!(
            rig.send(second(), payload),
            Ok(Action::Reply { .. })
        ));
    }
    rig.open(second());
    assert!(matches!(
        rig.send(second(), need),
        Ok(Action::Need {
            need: Need { picture: 7, .. },
            ..
        })
    ));
    assert!(!matches!(
        rig.send(address("203.0.113.9:1"), need),
        Ok(Action::Need { .. })
    ));
    let Ok(Action::Report { report: heard, .. }) = rig.send(second(), report) else {
        panic!("not taken");
    };
    assert_eq!((heard.main_lost, heard.pauses), (1, 4));
    rig.now += PATH_LIFETIME;
    for payload in [report, need] {
        assert!(!matches!(
            rig.send(second(), payload),
            Ok(Action::Report { .. } | Action::Need { .. })
        ));
    }
}

#[test]
fn forged_replayed_and_foreign_datagrams_are_dropped() {
    let mut rig = Rig::new();
    let opening = rig.sealed(Payload::Open { nonce_c: 1 });
    let mut forged = opening;
    forged[40] ^= 1;
    assert_eq!(rig.raw(second(), &forged), Err(Refusal::Authentication));
    let mut other_seq = opening;
    other_seq[16] = 9;
    assert_eq!(rig.raw(second(), &other_seq), Err(Refusal::Authentication));
    assert!(rig.raw(second(), &opening).is_ok());
    assert_eq!(
        rig.raw(address("203.0.113.9:1"), &opening),
        Err(Refusal::Replay),
        "a captured OPEN from a spoofed address"
    );
    let mut unknown = opening;
    unknown[8] ^= 1;
    assert_eq!(rig.raw(second(), &unknown), Err(Refusal::UnknownSession));
    assert!(matches!(
        rig.raw(second(), &opening[..51]),
        Err(Refusal::Decode(_))
    ));
    assert_eq!(
        rig.send(
            second(),
            Payload::Challenge {
                nonce_c: 1,
                challenge: 1
            }
        ),
        Err(Refusal::Direction)
    );
}

#[test]
fn requests_are_rate_limited() {
    let mut rig = Rig::new();
    let accepted = (0..100)
        .filter(|_| rig.send(second(), Payload::Open { nonce_c: 1 }).is_ok())
        .count();
    assert_eq!(accepted as u32, SESSION_PER_SECOND);
    rig.now += Duration::from_secs(1);
    assert!(rig.send(second(), Payload::Open { nonce_c: 1 }).is_ok());
}

#[test]
fn returned_tokens_keep_the_path_open_and_silence_ends_it() {
    let mut rig = Rig::new();
    let mut token = rig.open(second());
    for _ in 0..40 {
        rig.now += Duration::from_millis(250);
        token = rig.keepalive(token);
        assert!(rig.sweep().is_empty());
    }
    rig.now += PATH_LIFETIME - Duration::from_millis(251);
    assert!(rig.sweep().is_empty());
    rig.now += Duration::from_millis(251);
    assert_eq!(
        rig.sweep(),
        [Action::Close {
            id: 1,
            to: second(),
            datagram: None,
            reason: reason::NOT_OPEN
        }]
    );
    assert!(rig.sweep().is_empty());
    let late = rig
        .send(
            second(),
            Payload::Keepalive {
                token,
                received: 0,
                first: 0,
                main: 0,
            },
        )
        .unwrap();
    assert_eq!(rig.closed(&late), reason::NOT_OPEN);
}

/// A sender that no longer receives (or never did, behind a spoofed address) has no new
/// tokens to return: its keepalives alone do not hold the path open.
#[test]
fn keepalives_without_fresh_tokens_do_not_extend_the_path() {
    let mut rig = Rig::new();
    let token = rig.open(second());
    for step in 0..11 {
        rig.now += Duration::from_millis(250);
        rig.keepalive(if step % 2 == 0 { token } else { 0xBAD });
        assert!(rig.sweep().is_empty(), "step {step}");
    }
    rig.now += Duration::from_millis(250);
    assert_eq!(rig.sweep().len(), 1);
}

#[test]
fn close_the_setting_and_a_roam_onto_the_path_end_it() {
    let mut rig = Rig::new();
    rig.open(second());
    let elsewhere = rig.send(address("203.0.113.9:1"), Payload::Close).unwrap();
    assert!(
        matches!(elsewhere, Action::Reply { .. }),
        "only the path's address closes it"
    );
    let asked = rig.send(second(), Payload::Close).unwrap();
    assert!(matches!(asked, Action::Close { .. }));
    assert_eq!(rig.closed(&asked), reason::ASKED);

    rig.open(second());
    rig.facts.enabled = false;
    let off = rig.sweep();
    assert_eq!(rig.closed(&off[0]), reason::DISABLED);
    let refused = rig.send(second(), Payload::Open { nonce_c: 1 }).unwrap();
    assert_eq!(rig.closed(&refused), reason::DISABLED);
    rig.facts.enabled = true;

    rig.now += Duration::from_secs(1);
    rig.open(second());
    rig.facts.main = "203.0.113.20".parse().unwrap();
    assert!(
        rig.sweep().is_empty(),
        "a roam to a third address changes nothing"
    );
    rig.facts.main = "::ffff:198.51.100.7".parse().unwrap();
    let roamed = rig.sweep();
    assert_eq!(rig.closed(&roamed[0]), reason::MAIN_PATH);
    let refused = rig.send(second(), Payload::Open { nonce_c: 1 }).unwrap();
    assert_eq!(rig.closed(&refused), reason::MAIN_PATH);
}

#[test]
fn a_confirmed_new_address_replaces_the_open_one() {
    let mut rig = Rig::new();
    let token = rig.open(second());
    let third = address("203.0.113.9:50000");
    rig.challenge(third);
    rig.keepalive(token);
    rig.open(third);
    let old = rig
        .send(
            second(),
            Payload::Keepalive {
                token,
                received: 0,
                first: 0,
                main: 0,
            },
        )
        .unwrap();
    assert_eq!(rig.closed(&old), reason::NOT_OPEN);
    assert!(rig.sweep().is_empty());
}

#[test]
fn a_failed_setup_is_told_and_a_gone_session_is_not() {
    let mut rig = Rig::new();
    let failed = rig.table.opened(rig.now, &1, second(), 1, None).unwrap();
    assert_eq!(
        rig.read(&failed),
        Payload::Closed {
            reason: reason::FAILED
        }
    );
    rig.open(second());
    let gone = rig.table.sweep(rig.now, |_| None);
    assert!(matches!(gone[0], Action::Close { datagram: None, .. }));
    let data = rig.sealed(Payload::Open { nonce_c: 1 });
    assert_eq!(
        rig.table.on_datagram(rig.now, second(), &data, |_| None),
        Err(Refusal::UnknownSession)
    );
}

#[test]
fn seqs_outlive_a_reconnect_and_end_with_the_launch() {
    let mut rig = Rig::new();
    let first = rig.sealed(Payload::Open { nonce_c: 1 });
    assert!(rig.raw(second(), &first).is_ok());
    let host_seq = rig.table.entries[0].host_seq;
    rig.table.insert(1, &RIKEY);
    rig.table.insert(2, &RIKEY);
    assert_eq!(rig.table.entries.len(), 1);
    assert_eq!(rig.raw(second(), &first), Err(Refusal::Replay));
    assert_eq!(rig.table.entries[0].host_seq, host_seq);
    rig.table.retain_launches([&RIKEY]);
    assert!(!rig.table.is_empty());
    rig.table.retain_launches([]);
    assert!(rig.table.is_empty());
}

/// A link of `capacity` behind the limit: the limit ends near it, and rises again when the
/// link gets better.
#[test]
fn the_limit_follows_what_arrives() {
    let mut limit = CopyLimit::default();
    let mut counts = Counts::default();
    let mut received = u32::MAX - 100;
    let mut now = Instant::now();
    let mut run = |capacity: u64, seconds: u32| {
        for _ in 0..seconds * 4 {
            let demand = 86_000_000;
            let sent = limit.bps().min(demand) / 4 / 8 / 1250;
            counts.sent += sent;
            counts.sent_bytes += sent * 1250;
            counts.dropped_fec += (demand / 4 / 8 / 1250).saturating_sub(sent);
            received = received.wrapping_add(sent.min(capacity / 4 / 8 / 1250) as u32);
            now += Duration::from_millis(250);
            limit.report(now, counts, received, false);
        }
        limit.bps() / 1_000_000
    };
    let slow = run(20_000_000, 20);
    assert!((14..=24).contains(&slow), "{slow} Mbps on a 20 Mbps link");
    let fast = run(200_000_000, 30);
    assert!(fast >= 86, "{fast} Mbps where all fits");
    let dead = run(0, 30);
    assert_eq!(dead, CopyLimit::MIN / 1_000_000);
}

/// One bad second, even without a single arrival, does not lower the limit, and two do so
/// by less than a third.
#[test]
fn a_bad_second_keeps_the_limit() {
    let mut limit = CopyLimit::default();
    let mut counts = Counts::default();
    let start = Instant::now();
    let mut run = |second: u64, received: u32| {
        counts.sent = second * 8000;
        counts.sent_bytes = counts.sent * 1250;
        limit.report(start + Duration::from_secs(second), counts, received, false)
    };
    for (second, received) in [(0, 0), (1, 8000), (2, 8000), (3, 24_000), (4, 25_000)] {
        assert_eq!(run(second, received), CopyLimit::START, "second {second}");
    }
    assert_eq!(run(5, 26_000), CopyLimit::START / 10 * 7);
}

/// Lost audio on its own must not close the path to video.
#[test]
fn a_nearly_idle_path_keeps_the_limit() {
    let mut limit = CopyLimit::default();
    let mut counts = Counts::default();
    let start = Instant::now();
    for second in 0..6 {
        counts.sent = second * 200;
        counts.sent_bytes = counts.sent * 200;
        let received = counts.sent as u32 / 3;
        limit.report(start + Duration::from_secs(second), counts, received, false);
    }
    assert_eq!(limit.bps(), CopyLimit::START);
}

/// Copies that all arrive but late lower the limit; a limit under which no picture fits
/// rises until one does.
#[test]
fn late_copies_lower_the_limit_and_a_shut_path_tries_again() {
    let mut limit = CopyLimit::default();
    let mut counts = Counts::default();
    let start = Instant::now();
    let mut run = |seconds: std::ops::Range<u64>, sent: u64, skipped: u64| {
        for second in seconds {
            counts.sent += sent;
            counts.sent_bytes += sent * 1250;
            counts.skipped_pictures += skipped;
            limit.report(
                start + Duration::from_secs(second),
                counts,
                counts.sent as u32,
                sent > 0,
            );
        }
        limit.bps()
    };
    let low = run(0..9, 4000, 0);
    assert_eq!(low, 32_000_000);
    assert!(run(9..13, 0, 120) > low * 2);
}

#[test]
fn auto_rests_when_copies_come_late_and_tries_again_less_and_less_often() {
    let mut auto = AutoStandby::default();
    let mut now = Instant::now();
    let mut run = |auto: &mut AutoStandby, seconds: u32, late: bool| {
        let mut standby = false;
        for _ in 0..seconds * 4 {
            now += Duration::from_millis(250);
            standby = auto.report(now, late, false);
        }
        standby
    };
    assert!(!run(&mut auto, 100, false));
    now += Duration::from_millis(250);
    assert!(!auto.report(now, true, false), "one late report");
    now += Duration::from_millis(250);
    assert!(!auto.report(now, false, false));
    now += Duration::from_millis(250);
    assert!(!auto.report(now, false, true));
    now += Duration::from_millis(250);
    assert!(auto.report(now, false, true), "held back twice");
    let mut run = |auto: &mut AutoStandby, seconds: u32, late: bool| {
        let mut resting = 0;
        for _ in 0..seconds * 4 {
            now += Duration::from_millis(250);
            resting += u32::from(auto.report(now, late, false));
        }
        resting / 4
    };
    // Each trial lasts half a second; the rests are 30, 60, 120, 240 and then 480 s.
    assert!(run(&mut auto, 1_000, true) >= 996);
    assert_eq!(auto.rest, AutoStandby::LONGEST);
    run(&mut auto, 600, false);
    assert_eq!(run(&mut auto, 100, false), 0);
    run(&mut auto, 1, true);
    assert_eq!(auto.rest, AutoStandby::REST, "a good minute forgives");
}

#[test]
fn a_stream_above_the_limit_rests_at_once_and_until_it_has_been_below_for_a_while() {
    let mut auto = AutoStandby::default();
    let start = Instant::now();
    assert!(!auto.report(start, false, false));
    auto.too_fast(start);
    assert!(auto.report(start, false, false));
    let later = start + AutoStandby::REST - Duration::from_millis(1);
    assert!(auto.report(later, false, false));
    auto.too_fast(later);
    assert!(auto.report(start + AutoStandby::REST, false, false));
    assert!(!auto.report(later + AutoStandby::REST, false, false));
}

#[test]
fn eased_pictures_fit_the_path() {
    // 1168 bytes of video in 1250 on the wire, 20 % FEC, and the sound.
    for wire in [30_000, 35_000, 40_000] {
        let kbps = f64::from(eased_kbps(wire, 20));
        let all = kbps * 1250. / 1168. * 1.2 + 600.;
        let wire = f64::from(wire);
        assert!(all < wire * 1.01 && all > wire * 0.97, "{all}");
    }
    assert_eq!(eased_kbps(0, 20), 1);
}
