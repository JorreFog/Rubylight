//! A synthetic approved game uses the regular encrypted game video packets
//! over loopback UDP. No Work subscription or monitor stream participates.

#[path = "game/audio.rs"]
mod audio;

pub(super) const LOSS_DURING_AUDIO: u8 = 67;
pub(super) const LOSS_DURING_VIDEO: u8 = 68;
pub(super) const LOSS_AFTER_AUDIO: u8 = 69;

// First stereo packet from libopus in restricted low-delay mode, 48 kHz,
// 96 kbit/s CBR. Left channel 880 Hz, right channel 440 Hz.
pub(super) fn tone(packet_ms: u8) -> Vec<u8> {
    hex::decode(match packet_ms {
        5 => concat!(
            "ec734f9f0f911c834abd534ab0fc23ab05f51a1f687714cbb7b1f8ad766064067e1af11b9e620173",
            "6af649e59b58ba15e6ac3e8182dd4c07a546945e",
        ),
        10 => concat!(
            "f47e0c70db0b8b89ced0754dbc23a6812678b3eccda2d546348bd7fc1015bcdbda8b28c3bf6c29fb",
            "d3166b88d6abe3601c22b297b8f88fcc66a23fd99906781d22d4faaa2bd7167ce4272e42e006c1da",
            "67799b17751c2618268b80ba87c964c244725b69760873e47005c6e59d0a2dd678489392b8cecd5e",
        ),
        20 => concat!(
            "fcb41aa7e5b8e6ae5a706b1758b161190919c6d5895bfc13fde8fbd55f7bf2b4538443b50a3127b5",
            "e11b50a0731c784520fbb83830184d49def07fd11ffd43814cec027e46fc95cbb5ad236be9f7a9dc",
            "89f800907c6d4c06ba6eef2e861d541b552705d6e4527da7709ec956cc58cc6675482be780650bfe",
            "60b48da41f8e4524307b1edd6fe16b3807acdeb2381074778346b715a555116f65ebecf0f468c68a",
            "af9e23f0d9c896fe9e00b96127ce16841c3a95f31aa2f0c0c97da2397a9e111db663350eb996deb8",
            "4a53c931cba40d3acd1b3e3e9b39bbd22d1d0d4add24bfb17b576bb131664697c190d43c5416fd6c",
        ),
        _ => panic!("unexpected game audio duration"),
    })
    .unwrap()
}

use super::super::super::{FrameType, Loopback};
use super::*;
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_session::{
    nucleus::mode::{Mode, parse},
    session::{Launch, Role as GameRole, Session, Transport},
    state::Client,
};
use host::game::Game;

fn launch() -> Launch {
    Launch {
        id: "game".into(),
        client: Client {
            name: "fixture".into(),
            cert: String::new(),
            uuid: "device".into(),
            perm: u32::MAX,
            enabled: true,
            extra: Default::default(),
        },
        peer: "127.0.0.1".parse().unwrap(),
        app_id: 45,
        background: Some(true),
        key: [1; 16],
        key_id: 1,
        ping: "ping".into(),
        connect_data: 1,
        role: GameRole::Stream,
        created: Instant::now(),
        rtsp_encrypted: true,
        rtsp_counter: Arc::new(AtomicU32::new(1)),
        rtsp_received: Default::default(),
        preparation: Default::default(),
        limiter_policy: Default::default(),
        vrr_requested: false,
        host_audio: false,
        requested_rate: 0,
        options: Default::default(),
        audio_preparation: Default::default(),
        preparing: Default::default(),
        transport: Default::default(),
        roaming_offered: Default::default(),
        multilink_offered: Default::default(),
        claimed_until: None,
        nucleus: None,
        held: None,
        warnings: Default::default(),
    }
}

fn config() -> Negotiated {
    Negotiated {
        width: 1280,
        height: 720,
        fps: 60,
        bitrate_kbps: 6000,
        whole_frames: true,
        packet_size: 1392,
        encryption: 2,
        ..Default::default()
    }
}

pub(super) fn session() -> Arc<Session> {
    Session::new(launch(), config())
}

fn receive(wire: &mut Loopback, packets: &[Vec<u8>], number: u32, idr: bool) -> Vec<u8> {
    assert!(!packets.is_empty());
    let mut events = Vec::new();
    for packet in packets {
        wire.receive(packet, &mut events);
    }
    let mut frames = events.into_iter().filter_map(|event| match event {
        VideoEvent::Frame(frame) => Some(frame),
        _ => None,
    });
    let frame = frames.next().expect("game frame");
    assert!(frames.next().is_none());
    assert_eq!(frame.number, number);
    assert_eq!(frame.frame_type == FrameType::Idr, idr);
    wire.sender.frame += 1;
    frame.data().to_owned()
}

// A pre-join capture, or a worker still encoding, must emit no packets.
fn expect_wait(
    window: &mut host::game::GameWindow<
        impl WindowSource<Encoded = host::presentation::bridge::AccessUnit>,
    >,
    host: &mut super::super::TestHost,
) {
    assert!(
        !window
            .poll(host, window.next_due().unwrap(), |_| panic!(
                "unexpected batch"
            ))
            .unwrap()
    );
}

#[test]
fn background_game_uses_only_the_approved_window_and_stops_on_withdrawal() {
    let (calls, mut host, device, session) = connected();
    let owner = &session.attachment;
    let default = parse("").unwrap();
    assert!(Game::select(Mode::Nucleus, &device.device, 45).is_none());
    assert!(Game::select(default, &device.device, 0).is_none());
    let game = Game::select(default, &device.device, 45).unwrap();
    assert!(
        Game::select(default, "another", 45)
            .unwrap()
            .launch(&mut host, owner, || true)
            .is_err()
    );
    assert!(
        Game::select(default, &device.device, 46)
            .unwrap()
            .launch(&mut host, owner, || true)
            .is_err()
    );
    assert!(
        game.launch(&mut host, owner, || calls.media.preparations.load(SeqCst)
            == 0)
            .is_err()
    );
    assert_eq!(calls.media.starts.load(SeqCst), 0);
    assert_eq!(calls.media.cancellations.load(SeqCst), 1);
    game.launch(&mut host, owner, || true).unwrap();
    let active = Arc::new(AtomicBool::new(true));
    let check = active.clone();
    let stream = self::session();
    let mut window = game
        .open(&mut host, owner, &stream, 1392, move || check.load(SeqCst))
        .unwrap();
    // A second sender cannot reset the initial packet sequence under this key.
    assert!(game.open(&mut host, owner, &stream, 1392, || true).is_err());
    // The worker still has a pre-join image. Never send it.
    expect_wait(&mut window, &mut host);
    let mut wire = Loopback::new();
    for number in 1..=2 {
        expect_wait(&mut window, &mut host);
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |packets| {
                    assert_eq!(receive(&mut wire, packets, number, true)[512], 66);
                    true
                })
                .unwrap()
        );
        stream.idr.store(true, SeqCst);
    }
    expect_wait(&mut window, &mut host);
    // Withdraw after submission but before receiving the encoded picture.
    active.store(false, SeqCst);
    assert!(
        window
            .poll(&mut host, window.next_due().unwrap(), |_| panic!())
            .is_err()
    );
    active.store(true, SeqCst);
    assert!(window.next_due().is_err());
    assert_eq!(calls.media.starts.load(SeqCst), 1);
    assert!(!calls.signed_out.load(SeqCst));
}

#[test]
fn background_game_rejects_mismatched_launch_and_media_before_delivery() {
    let (calls, mut host, device, live) = connected();
    let owner = &live.attachment;
    let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
    game.launch(&mut host, owner, || true).unwrap();
    let invalid: &[fn(&mut Launch)] = &[
        |l| l.client.uuid = "other".into(),
        |l| l.client.enabled = false,
        |l| l.client.perm = 0,
        |l| l.app_id = 46,
        |l| l.background = None,
        |l| l.background = Some(false),
        |l| l.host_audio = true,
        |l| l.transport = Transport::WebRtc,
    ];
    for change in invalid {
        let mut launch = launch();
        change(&mut launch);
        let stream = Session::new(launch, config());
        assert!(game.open(&mut host, owner, &stream, 1392, || true).is_err());
    }
    let plaintext = Negotiated {
        encryption: 0,
        ..config()
    };
    assert!(
        game.open(
            &mut host,
            owner,
            &Session::new(launch(), plaintext),
            1392,
            || true
        )
        .is_err()
    );
    for mtu in [0, 255, 1393] {
        assert!(
            game.open(&mut host, owner, &session(), mtu, || true)
                .is_err()
        );
    }
    assert_eq!(calls.media.selections.load(SeqCst), 0);
    for changed in [
        Negotiated {
            width: 1920,
            ..config()
        },
        Negotiated {
            bitrate_kbps: 7000,
            ..config()
        },
        Negotiated {
            fps: 90,
            ..config()
        },
        Negotiated {
            codec: 1,
            ..config()
        },
    ] {
        let stream = Session::new(launch(), changed);
        assert!(game.open(&mut host, owner, &stream, 1392, || true).is_err());
    }
    assert_eq!(calls.media.pictures.load(SeqCst), 0);
    assert_eq!(calls.media.starts.load(SeqCst), 1);
}

#[test]
fn background_game_disconnect_and_resume_preserve_only_the_running_game() {
    let (calls, mut host, device, live) = connected();
    let owner = &live.attachment;
    let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
    game.launch(&mut host, owner, || true).unwrap();
    let stream = session();
    let mut old = game.open(&mut host, owner, &stream, 1392, || true).unwrap();
    expect_wait(&mut old, &mut host);
    // The worker still has a pre-join image. Never send it.
    expect_wait(&mut old, &mut host);
    host.detach().unwrap();
    let next = host
        .resume(AttachRequest {
            device,
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation: owner.presentation,
        })
        .unwrap()
        .attachment;
    assert!(
        old.poll(&mut host, old.next_due().unwrap(), |_| panic!())
            .is_err()
    );
    assert!(old.next_due().is_err());
    assert!(game.open(&mut host, &next, &stream, 1392, || true).is_err());
    let mut request = launch();
    request.key = [2; 16];
    let resumed = Session::new(request, config());
    let mut fresh = game
        .open(&mut host, &next, &resumed, 1392, || true)
        .unwrap();
    let mut wire = Loopback::new();
    // The worker still has a pre-join image. Never send it.
    expect_wait(&mut fresh, &mut host);
    wire.receiver = video_receiver(resumed.launch.key);
    expect_wait(&mut fresh, &mut host);
    assert!(
        fresh
            .poll(&mut host, fresh.next_due().unwrap(), |packets| {
                assert_eq!(receive(&mut wire, packets, 1, true)[512], 66);
                true
            })
            .unwrap()
    );
    resumed.idr.store(true, SeqCst);
    expect_wait(&mut fresh, &mut host);
    resumed.stop();
    assert!(
        fresh
            .poll(&mut host, fresh.next_due().unwrap(), |_| panic!())
            .is_err()
    );
    assert_eq!(calls.media.starts.load(SeqCst), 1);
    assert!(!calls.signed_out.load(SeqCst));
}

#[test]
fn background_game_lost_batch_requests_idr_and_interrupted_delivery_stays_closed() {
    for roam in [false, true] {
        let (calls, mut host, device, live) = connected();
        let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
        game.launch(&mut host, &live.attachment, || true).unwrap();
        let stream = session();
        let check_stream = stream.clone();
        let observed = calls.clone();
        let triggered = std::sync::atomic::AtomicBool::new(false);
        let mut window = game
            .open(&mut host, &live.attachment, &stream, 1392, move || {
                // The approved worker emits three fragments per picture. Change
                // the route only on the first recheck after picture three.
                if observed.media.pictures.load(SeqCst) == 9 && !triggered.swap(true, SeqCst) {
                    if roam {
                        check_stream.roamed(check_stream.launch.peer, Instant::now());
                    } else {
                        check_stream.stop();
                    }
                }
                true
            })
            .unwrap();
        expect_wait(&mut window, &mut host);
        expect_wait(&mut window, &mut host);
        let mut lost = false;
        assert!(
            !window
                .poll(&mut host, window.next_due().unwrap(), |packets| {
                    assert!(!packets.is_empty());
                    lost = true;
                    false
                })
                .unwrap()
        );
        assert!(lost && !stream.idr.load(SeqCst));
        // No IDR request from the client. A dropped batch alone triggers one.
        expect_wait(&mut window, &mut host);
        let mut wire = Loopback::new();
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |packets| {
                    assert_eq!(receive(&mut wire, packets, 2, true)[512], 66);
                    true
                })
                .unwrap()
        );
        stream.idr.store(true, SeqCst);
        expect_wait(&mut window, &mut host);
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |_| panic!(
                    "sent to a retired session"
                ))
                .is_err()
        );
        assert_eq!(calls.media.pictures.load(SeqCst), 9);
        assert_eq!(stream.roams(), u32::from(roam));
        assert_eq!(stream.stopping(), !roam);
        assert!(window.next_due().is_err());
    }
}

#[test]
#[ignore = "requires local ffmpeg with libx264"]
fn software_decoded_pixels_background_game_reaches_the_normal_game_receiver() {
    let (calls, mut host, device, live) = connected();
    *calls.media.game_marker.lock().unwrap() = Some(120);
    let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
    game.launch(&mut host, &live.attachment, || true).unwrap();
    let stream = session();
    let mut window = game
        .open(&mut host, &live.attachment, &stream, 1392, || true)
        .unwrap();
    // The worker still has a pre-join image. Never send it.
    expect_wait(&mut window, &mut host);
    let mut wire = Loopback::new();
    let mut data = vec![];
    for frame in 1..=2 {
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |packets| {
                    data.extend(receive(&mut wire, packets, frame, frame == 1));
                    video::check_pixels(&data, frame, [255, 0, 0]);
                    true
                })
                .unwrap()
        );
    }
}
