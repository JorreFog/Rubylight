//! The opening burst of ordinary pictures for a client behind an access point, over loopback.

use super::*;
use butterpollo_session::session::Role;

const PERIOD: Duration = Duration::from_nanos(8_333_333);

fn wifi_packetizer() -> VideoPacketizer {
    VideoPacketizer {
        packet_size: 1392,
        ..packetizer(None)
    }
}

/// A 1080p120 HEVC stream to a wireless client whose controller probed up to its ceiling.
fn session(fixture: &crate::state::test_support::Fixture) -> Arc<Session> {
    let s = Session::new(
        fixture.launch(fixture.client(0), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            fps: 120,
            bitrate_kbps: 21_388,
            packet_size: 1392,
            client_wireless: true,
            ..Default::default()
        },
    );
    s.configure_automatic_pacing(true);
    s.configure_fec(20);
    let pacing = recovery::PacingConfig::from_config(&Config::default(), false);
    let pace = || {
        recovery::pace_with(
            &s,
            pacing,
            &wifi_packetizer(),
            PERIOD,
            peer(),
            Default::default(),
        )
        .bps
    };
    assert!(pace() < 50_000_000);
    let start = Instant::now();
    let rtt = Duration::from_millis(2);
    s.tick_automatic_pacing_step(start, rtt);
    for step in 1..=40u64 {
        let now = start + Duration::from_millis(500 * step);
        s.stats.frames.store(60 * step, Ordering::Relaxed);
        s.stats.packets.store(60 * step * 18, Ordering::Relaxed);
        s.stats.bytes.store(60 * step * 25_000, Ordering::Relaxed);
        s.stats.video_frame.store(60 * step + 1, Ordering::Release);
        s.record_control_ping(now, &[4, 0, 0, 0, 0, 0, 0, 0]);
        s.tick_automatic_pacing_step(now, rtt);
        pace();
    }
    assert_eq!(pace(), 85_552_000);
    s
}

/// Time from a picture's first datagram to its last at the receiver, for each of `pictures`.
fn spreads(pictures: impl Iterator<Item = (usize, bool)>) -> Vec<(usize, Duration)> {
    let fixture = crate::state::test_support::Fixture::new();
    let session = session(&fixture);
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver.set_read_timeout(Some(WAIT)).unwrap();
    let to = receiver.local_addr().unwrap();
    let mut wifi = wifi_packetizer();
    // Past the frames whose batches are capped for the start of a stream.
    wifi.frame = 100;
    let sender = Sender::new(
        Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
        session,
        Config::default(),
        fixture.host.clone(),
        Instant::now(),
        handoff(wifi),
    )
    .unwrap();
    let mut buffer = [0u8; 2048];
    pictures
        .map(|(bytes, idr)| {
            let mut picture = super::frame(2);
            picture.bytes = vec![7; bytes];
            picture.idr = idr;
            sender
                .submit(vec![picture], to, Duration::ZERO, &mut Claims::default())
                .unwrap();
            // The frame's data shards and 20 % parity, as the packetizer lays them out.
            let data = (bytes + 8).div_ceil(1376);
            let packets = data + (data * 20).div_ceil(100).max(2);
            receiver.recv(&mut buffer).unwrap();
            let first = Instant::now();
            for _ in 1..packets {
                receiver.recv(&mut buffer).unwrap();
            }
            let spread = first.elapsed();
            std::thread::sleep(PERIOD.saturating_sub(spread));
            (packets, spread)
        })
        .collect()
}

#[test]
fn an_average_picture_leaves_at_once_and_a_keyframe_stays_spread() {
    let seen = spreads((0..60).map(|index| (20_600, index % 10 == 9)));
    let of = |keyframe: bool| {
        let mut spreads: Vec<_> = seen
            .iter()
            .enumerate()
            .filter(|(index, _)| (index % 10 == 9) == keyframe)
            .map(|(_, &(packets, spread))| {
                assert_eq!(packets, 18);
                spread
            })
            .collect();
        spreads.sort();
        spreads
    };
    let (ordinary, keyframes) = (of(false), of(true));
    println!(
        "18 datagrams, first to last: ordinary min {:?} median {:?} max {:?}; keyframe median {:?}",
        ordinary[0],
        ordinary[ordinary.len() / 2],
        ordinary[ordinary.len() - 1],
        keyframes[keyframes.len() / 2],
    );
    // The best of many: a busy machine delays the receiver, never the other way round.
    assert!(ordinary[0] < Duration::from_micros(400), "{ordinary:?}");
    assert!(keyframes[0] > Duration::from_millis(1), "{keyframes:?}");
}
