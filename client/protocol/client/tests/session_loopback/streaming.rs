//! End-to-end streaming, recovery, input-only, and mouse pacing loopback tests.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nightjar_core::control::ptype;
use nightjar_core::sdp::*;
use nightjar_core::session::{
    HostInfo, Interrupt, Location, Session, SessionConfig, VideoSetup,
};
use nightjar_core::video::FrameType;
use rubylight_protocol::wifi_keepawake::DATAGRAM;

use crate::host::{start_host, Media};
use crate::media::{audio_stream, h264_idr, h264_p, Packetizer, KEY, PACKET_SIZE};
use crate::recorder::{
    input_arrives, roaming_config, send_initial_audio, start_session, until, Record, Recorder,
};

fn run_session(direct_submit: bool, packed_format: Option<u32>) {
    let host = start_host(packed_format);
    let record = Arc::new(Mutex::new(Record::default()));
    let recorder = |need_idr_at| {
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at,
        })
    };
    let config = SessionConfig {
        stream: StreamConfig {
            width: 1280,
            height: 720,
            fps: 60,
            packet_size: PACKET_SIZE as i32,
            remote_input_aes_key: KEY,
            experimental_packed_444: packed_format.is_some(),
            packed444_modes: if packed_format.is_some() { 15 } else { 0 },
            supported_video_formats: packed_format.unwrap_or(VIDEO_FORMAT_H264),
            video_capabilities: if direct_submit {
                CAPABILITY_DIRECT_SUBMIT
            } else {
                0
            },
            ..Default::default()
        },
        location: Location::Auto,
        // As the apps' default.
        receive_coalescing: true,
        ..Default::default()
    };
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        config,
        recorder(Some(3)),
        recorder(None),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();
    {
        let r = record.lock().unwrap();
        assert!(r.started);
        assert_eq!(r.stages.len(), 11);
        // Before the decoder's setup, which names from them why 10-bit packed went 8-bit.
        assert_eq!(
            r.packed_modes,
            Some((if packed_format.is_some() { 15 } else { 0 }, false))
        );
        assert_eq!(
            r.setup,
            Some(VideoSetup {
                format: packed_format.unwrap_or(VIDEO_FORMAT_H264),
                width: 1280,
                height: if packed_format.is_some() { 1440 } else { 720 },
                fps: 60,
                chroma_packing: u8::from(packed_format.is_some()),
                logical_width: 1280,
                logical_height: 720,
                color_space: nightjar_core::sdp::COLORSPACE_REC_709,
                color_range: nightjar_core::sdp::COLOR_RANGE_LIMITED,
            })
        );
        let audio = r.audio_setup.unwrap();
        assert_eq!(
            (audio.opus.channel_count, audio.samples_per_frame),
            (2, 240)
        );
    }
    // Loopback is not private, so Auto streams as remote with 1024-byte packets.
    assert_eq!(session.outcome().config.location, StreamLocation::Remote);
    assert_eq!(session.outcome().config.packet_size, 1024);

    // Video: an IDR and P frames; the decoder needs a key frame at frame 3, so 4 and 5 are
    // dropped and the next IDR (6) recovers.
    let client = host.peer(Media::Video);
    let mut packetizer = Packetizer {
        seq: 100,
        spi: 0,
        frame: 1,
    };
    let idr = if packed_format.is_some() {
        include_bytes!("../../../../app/src/main/assets/packed444/av1-8.bin").to_vec()
    } else {
        h264_idr()
    };
    let p = if packed_format.is_some() {
        vec![0x5a; 2500]
    } else {
        h264_p()
    };
    // Every video and audio datagram the host sends, parity included: the session's wire bytes.
    let mut sent = 0u64;
    let frames = [(&idr, 2), (&p, 1), (&p, 1), (&p, 1), (&p, 1)];
    for (payload, kind) in &frames {
        for (index, packet) in packetizer.frame(payload, *kind).into_iter().enumerate() {
            if packed_format.is_some() && index == 1 {
                continue;
            }
            sent += host.video.send_to(&packet, client).unwrap() as u64;
        }
        thread::sleep(Duration::from_millis(20));
    }
    until("the key frame request", || {
        host.control_messages
            .lock()
            .unwrap()
            .iter()
            .filter(|&&t| t == ptype::REQUEST_IDR_FRAME)
            .count()
            >= 2
    });
    for packet in packetizer.frame(&idr, 2) {
        sent += host.video.send_to(&packet, client).unwrap() as u64;
    }
    until("the recovery frame", || {
        record.lock().unwrap().frames.len() >= 4
    });

    // Audio: 100 packets of backlog are dropped, the rest play in order.
    let client = host.peer(Media::Audio);
    send_initial_audio(&host, client, &session, &record, sent, &audio_stream(200));

    // What Android's getVideoReceiveBufferInfo reads: the real socket's answer, not "unknown".
    let buffer = session
        .video_receive_buffer()
        .expect("the video socket's receive buffer is known");
    assert!(buffer.asked > 0 && buffer.granted > 0, "{buffer:?}");
    // Loopback RTSP ANNOUNCE emitted x-rl-video[0].recvBufKiB and the older/generic FakeHost
    // ignored it cleanly without breaking the stream.
    let sdp = host
        .announce_sdp
        .lock()
        .unwrap()
        .clone()
        .expect("ANNOUNCE SDP captured");
    let recv_buf_line = sdp
        .lines()
        .map(str::trim_end)
        .find(|line| line.starts_with("a=x-rl-video[0].recvBufKiB:"))
        .expect("ANNOUNCE includes x-rl-video[0].recvBufKiB");
    let announced_kib: u32 = recv_buf_line
        .trim_start_matches("a=x-rl-video[0].recvBufKiB:")
        .parse()
        .expect("numeric recvBufKiB");
    assert!(announced_kib > 0, "{recv_buf_line}");

    let stats = session.stats();
    assert!(stats.rtt.is_some());
    assert_eq!(stats.frames_submitted, 4);
    assert_eq!(stats.frames_need_idr, 1);
    // Advertising support alone must leave both media sockets quiet between pings.
    assert_eq!(host.media.lock().unwrap().keepawake, [0; 2]);

    // The host ends the stream: the listener hears it once, then the app stops.
    host.terminate.store(true, Ordering::SeqCst);
    until("termination", || {
        record.lock().unwrap().terminated.is_some()
    });
    session.stop();

    let r = record.lock().unwrap();
    assert_eq!(
        r.frames,
        [
            (1, FrameType::Idr),
            (2, FrameType::P),
            (3, FrameType::P),
            (6, FrameType::Idr)
        ]
    );
    assert!(r.audio.iter().all(Option::is_some));
    // The renderers' start can already ask what the host announced (the Android engine runs the
    // clock sync for the timing CSV only for a host that announced it, and decides in `start`).
    assert_eq!(
        r.startup.first().map(String::as_str),
        Some("control messages [5530, 5531, 5532, 5533, 5534, 5535, 5536, 5537, 5538]"),
        "{:?}",
        r.startup
    );
    assert_eq!(r.startup.get(1).map(String::as_str), Some("video start"));
    assert_eq!(r.audio.len(), 100);
    assert_eq!(r.terminated, Some(0));
    assert_eq!(
        r.lifecycle,
        ["audio cleanup", "video stop", "video cleanup"]
    );
    let messages = host.control_messages.lock().unwrap();
    assert!(messages.contains(&ptype::START_B));
    assert!(messages.contains(&ptype::PERIODIC_PING));
    assert!(messages.contains(&ptype::INPUT_DATA));
}

#[test]
fn wifi_keepawake_sends_padded_returns_only_on_video_without_mic() {
    let host = start_host(None);
    let mut config = roaming_config();
    config.stream.wifi_keepawake = true;
    config.stream.microphone = false;
    let record = Arc::new(Mutex::new(Record::default()));
    let session = start_session(&host, config, &record);
    assert_eq!(session.outcome().wifi_keepawake_ms, 2);
    until("Wi-Fi returns between ordinary video pings", || {
        let media = host.media.lock().unwrap();
        let video_pings = media.pings.iter().filter(|(m, ..)| *m == Media::Video);
        media.keepawake[Media::Video as usize] >= 3 && video_pings.count() >= 2
    });
    assert_eq!(host.media.lock().unwrap().keepawake[Media::Audio as usize], 0);
    session.stop();
}

#[test]
fn a_session_streams_recovers_and_ends_direct_submit() {
    run_session(true, None);
}

#[test]
fn a_session_streams_recovers_and_ends_through_the_decode_queue() {
    run_session(false, None);
}

#[test]
fn a_lost_recovery_is_retried_even_if_video_goes_silent() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let session = start_session(&host, roaming_config(), &record);
    let client = host.peer(Media::Video);
    let mut packetizer = Packetizer {
        seq: 100,
        spi: 0,
        frame: 1,
    };
    let requests = || crate::recorder::count(&host.control_messages, ptype::REQUEST_IDR_FRAME);
    let send = |packets: Vec<Vec<u8>>| {
        for packet in packets {
            host.video.send_to(&packet, client).unwrap();
        }
    };
    send(packetizer.frame(&h264_idr(), 2));
    until("initial IDR", || {
        requests() >= 1 && record.lock().unwrap().frames.len() == 1
    });
    let startup = requests();
    // Frame 2 never arrives. Frame 3 reveals the gap but needs the missing reference.
    let _ = packetizer.frame(&h264_p(), 1);
    send(packetizer.frame(&h264_p(), 1));
    until("initial recovery request", || requests() > startup);
    // The host's answer is lost and a still desktop sends no further video.
    until("network recovery retry without video", || {
        requests() > startup + 1
    });
    assert_eq!(record.lock().unwrap().frames.len(), 1);
    send(packetizer.frame(&h264_idr(), 2));
    send(packetizer.frame(&h264_p(), 1));
    until("recovered playback", || {
        record.lock().unwrap().frames.len() >= 3
    });
    assert_eq!(
        record.lock().unwrap().frames,
        [(1, FrameType::Idr), (4, FrameType::Idr), (5, FrameType::P)]
    );
    session.stop();
}

/// The same with Wi-Fi keep-awakes, which never leave the socket silent.
#[test]
fn a_lost_recovery_is_retried_within_600_ms_while_only_wifi_keepawakes_arrive() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let mut config = roaming_config();
    config.stream.wifi_keepawake = true;
    let session = start_session(&host, config, &record);
    let client = host.peer(Media::Video);
    let mut packetizer = Packetizer {
        seq: 100,
        spi: 0,
        frame: 1,
    };
    let requests = || crate::recorder::count(&host.control_messages, ptype::REQUEST_IDR_FRAME);
    let send = |packets: Vec<Vec<u8>>| {
        for packet in packets {
            host.video.send_to(&packet, client).unwrap();
        }
    };
    let keepawake = || host.video.send_to(&DATAGRAM, client).unwrap();
    send(packetizer.frame(&h264_idr(), 2));
    until("initial IDR", || {
        requests() >= 1 && record.lock().unwrap().frames.len() == 1
    });
    let startup = requests();
    let _ = packetizer.frame(&h264_p(), 1);
    send(packetizer.frame(&h264_p(), 1));
    until("initial recovery request", || requests() > startup);
    // Every answer is lost, so each request is followed by another. A busy machine may hold
    // one of them up, not three in a row.
    let in_time = (0..3).any(|_| {
        let (asked, since) = (requests(), Instant::now());
        until("another request between keep-awakes", || {
            keepawake();
            requests() > asked
        });
        since.elapsed() <= Duration::from_millis(600)
    });
    assert!(in_time, "each request came more than 600 ms after the last");
    send(packetizer.frame(&h264_idr(), 2));
    until("recovered playback", || {
        record.lock().unwrap().frames.len() >= 2
    });
    assert_eq!(
        record.lock().unwrap().frames,
        [(1, FrameType::Idr), (4, FrameType::Idr)]
    );
    session.stop();
}

/// Frames at 60 a second, then a still picture's few, with keep-awakes in every gap.
#[test]
fn wifi_keepawakes_between_frames_ask_for_nothing_and_cost_no_frame() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let mut config = roaming_config();
    config.stream.wifi_keepawake = true;
    let session = start_session(&host, config, &record);
    let client = host.peer(Media::Video);
    let mut packetizer = Packetizer {
        seq: 100,
        spi: 0,
        frame: 1,
    };
    let requests = || crate::recorder::count(&host.control_messages, ptype::REQUEST_IDR_FRAME);
    let mut startup = 0;
    for (number, gap_ms) in (1..=34u32).map(|n| (n, if n <= 30 { 16 } else { 300 })) {
        let (payload, kind) = match number {
            1 => (h264_idr(), 2),
            _ => (h264_p(), 1),
        };
        for packet in packetizer.frame(&payload, kind) {
            host.video.send_to(&packet, client).unwrap();
        }
        until("the frame", || {
            record.lock().unwrap().frames.len() == number as usize && requests() >= 1
        });
        if number == 1 {
            startup = requests();
        }
        let sent = Instant::now();
        while sent.elapsed() < Duration::from_millis(gap_ms) {
            host.video.send_to(&DATAGRAM, client).unwrap();
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(
        requests(),
        startup,
        "no frame was lost, so none is asked for"
    );
    let record = record.lock().unwrap();
    assert!(record.frames.iter().map(|f| f.0).eq(1..=34));
    assert_eq!(record.terminated, None);
    drop(record);
    session.stop();
}

#[test]
fn packed_chroma_recovers_packet_loss_and_key_frames_with_logical_decoder_geometry() {
    run_session(false, Some(VIDEO_FORMAT_AV1_MAIN8));
}

#[test]
fn stop_disconnects_the_control_stream() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let make = || {
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        })
    };
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        SessionConfig {
            stream: StreamConfig {
                remote_input_aes_key: KEY,
                ..Default::default()
            },
            location: Location::Local,
            input_only: true,
            ..Default::default()
        },
        make(),
        make(),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();
    assert_eq!(session.outcome().config.packet_size, 1392);
    session
        .input(|q| q.send_keyboard(0x41, true, 0, 0))
        .unwrap();
    session.stop();
    until("the disconnect", || {
        host.control_disconnected.load(Ordering::SeqCst)
    });
    let r = record.lock().unwrap();
    assert_eq!(r.terminated, None);
    assert!(r.setup.is_none() && r.audio_setup.is_none());
}

/// Regression for nightjar#366: a stalled decoder cleanup must not keep ENet connected and leave
/// the host streaming to a ghost session after the client already began tearing down.
#[test]
fn stop_disconnects_control_before_stalled_decoder_cleanup() {
    use nightjar_core::session::{DecodeStatus, VideoDecoder};
    use nightjar_core::video::Frame;
    use std::sync::mpsc;

    struct BlockingCleanupDecoder {
        entered: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl VideoDecoder for BlockingCleanupDecoder {
        fn setup(&mut self, _setup: &VideoSetup) -> Result<(), i32> {
            Ok(())
        }
        fn submit(&mut self, _frame: &Frame) -> DecodeStatus {
            DecodeStatus::Ok
        }
        fn cleanup(&mut self) {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
    }

    struct ReleaseGuard(Option<mpsc::Sender<()>>);
    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_guard = ReleaseGuard(Some(release_tx));
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        SessionConfig {
            stream: StreamConfig {
                width: 1280,
                height: 720,
                fps: 60,
                packet_size: PACKET_SIZE as i32,
                remote_input_aes_key: KEY,
                supported_video_formats: VIDEO_FORMAT_H264,
                ..Default::default()
            },
            location: Location::Local,
            ..Default::default()
        },
        Box::new(BlockingCleanupDecoder {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(Some(release_rx)),
        }),
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();

    let stopper = thread::spawn(move || session.stop());
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("decoder cleanup should start during session.stop()");
    // While video decoder cleanup is still blocked, the host must already observe ENet disconnect.
    until("host disconnect before decoder cleanup returns", || {
        host.control_disconnected.load(Ordering::SeqCst)
    });
    drop(release_guard);
    stopper.join().unwrap();
}

/// The control thread waits up to two seconds for a silent host's goodbye; the decoder is released
/// meanwhile, or leaving after a lost connection takes both times together.
#[test]
fn the_decoder_does_not_wait_for_the_goodbye_of_a_silent_host() {
    use nightjar_core::session::{DecodeStatus, VideoDecoder};
    use nightjar_core::video::Frame;

    struct Timed(std::sync::mpsc::Sender<Instant>);
    impl VideoDecoder for Timed {
        fn setup(&mut self, _setup: &VideoSetup) -> Result<(), i32> {
            Ok(())
        }
        fn submit(&mut self, _frame: &Frame) -> DecodeStatus {
            DecodeStatus::Ok
        }
        fn cleanup(&mut self) {
            let _ = self.0.send(Instant::now());
        }
    }

    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let (cleaned, cleanup) = std::sync::mpsc::channel();
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        SessionConfig {
            stream: StreamConfig {
                width: 1280,
                height: 720,
                fps: 60,
                packet_size: PACKET_SIZE as i32,
                remote_input_aes_key: KEY,
                supported_video_formats: VIDEO_FORMAT_H264,
                ..Default::default()
            },
            location: Location::Local,
            ..Default::default()
        },
        Box::new(Timed(cleaned)),
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();

    host.silent.store(true, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(50));
    session.stop();
    let stopped = Instant::now();
    let cleaned_at = cleanup.try_recv().expect("the decoder is released");
    assert!(
        stopped.duration_since(cleaned_at) > Duration::from_millis(800),
        "the goodbye was waited for before the decoder"
    );
}

/// Vibepollo and Apollo hosts run their video thread for an input-only session too and end it
/// when no video ping arrives within ten seconds.
#[test]
fn input_only_pings_the_video_port_until_stop() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let make = || {
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        })
    };
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        SessionConfig {
            stream: StreamConfig {
                remote_input_aes_key: KEY,
                ..Default::default()
            },
            location: Location::Local,
            input_only: true,
            ..Default::default()
        },
        make(),
        make(),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();
    // The payload from the RTSP SETUP and a sequence number that counts up.
    let video_pings = || -> Vec<u32> {
        let media = host.media.lock().unwrap();
        let pings = media.pings.iter().filter(|(m, ..)| *m == Media::Video);
        pings.map(|&(_, _, sequence)| sequence).collect()
    };
    until("two video pings", || video_pings().len() >= 2);
    assert_eq!(video_pings()[..2], [1, 2]);
    // The session is up and decoder and renderer were never touched.
    session
        .input(|q| q.send_keyboard(0x41, true, 0, 0))
        .unwrap();
    {
        let r = record.lock().unwrap();
        assert!(r.setup.is_none() && r.audio_setup.is_none());
    }
    session.stop();
    until("the disconnect", || {
        host.control_disconnected.load(Ordering::SeqCst)
    });
    // Stop joined the ping thread: whatever was in flight is drained, then it is quiet.
    thread::sleep(Duration::from_millis(50));
    let pinged = video_pings().len();
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(video_pings().len(), pinged, "pings continued after stop");
    assert_eq!(record.lock().unwrap().terminated, None);
}

/// Unbatched mouse motion leaves at the mouse's pace: 1 kHz moves sent from another thread (as
/// the desktop client's mouse thread does) reach the host in packets of their own about 1 ms
/// apart, not merged until the host's next datagram or the control thread's service tick, and
/// the desktop's 0.5 ms floor for relative motion holds none of them back (on an idle machine).
/// The tests running beside it can starve the control thread, which then merges moves as it
/// should; the best of five tries counts. The gap bound is five batching windows
/// (`MOTION_BATCHING_INTERVAL`): under a parallel gate the whole machine is busy, a
/// scheduled-out control thread merges a few moves and leaves a multi-window gap, yet merging
/// to the service tick (tens of ms) would collapse the packet count far below three quarters
/// of the moves sent, which stays the binding assertion.
#[test]
fn unbatched_mouse_motion_reaches_the_host_at_the_mouse_pace() {
    let host = start_host(None);
    let record = Arc::new(Mutex::new(Record::default()));
    let session = start_session(&host, roaming_config(), &record);
    input_arrives(&session, &host);
    session.input(|q| {
        q.set_unbatched(true);
        q.set_relative_motion_floor(nightjar_core::input::queue::FAST_MOUSE_FLOOR);
    });
    let moves = 300u32;
    // Five batching windows: slack for a starved control thread under parallel load, still far
    // below the service-tick scale a batching regression would merge moves to.
    let max_p90_ms = (nightjar_core::input::queue::MOTION_BATCHING_INTERVAL * 5).as_secs_f64()
        * 1000.0;
    let mut best = (0, f64::MAX);
    for _ in 0..5 {
        let input = session.input_handle();
        let start = Instant::now();
        thread::spawn(move || {
            for i in 0..moves {
                let due = start + Duration::from_millis(u64::from(i));
                while Instant::now() < due {
                    std::hint::spin_loop();
                }
                input.input(|q| q.send_mouse_move(1, 0)).unwrap();
            }
        })
        .join()
        .unwrap();
        thread::sleep(Duration::from_millis(100));
        let arrivals: Vec<Instant> = host
            .input_arrivals
            .lock()
            .unwrap()
            .iter()
            .copied()
            .filter(|&at| at >= start)
            .collect();
        let mut gaps: Vec<f64> = arrivals
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0)
            .collect();
        gaps.sort_by(f64::total_cmp);
        let p90 = gaps.get(gaps.len() * 9 / 10).copied().unwrap_or(f64::MAX);
        eprintln!(
            "{moves} moves arrived in {} packets, gap p90 {p90:.2} ms",
            arrivals.len()
        );
        let passed = arrivals.len() as u32 >= moves * 3 / 4 && p90 < max_p90_ms;
        if passed || arrivals.len() > best.0 {
            best = (arrivals.len(), p90);
        }
        if passed {
            break;
        }
    }
    let (packets, p90) = best;
    assert!(
        packets as u32 >= moves * 3 / 4,
        "{packets} of {moves} moves arrived in packets of their own"
    );
    assert!(
        p90 < max_p90_ms,
        "gap p90 {p90:.2} ms (bound {max_p90_ms:.2} ms)"
    );
    session.stop();
}

#[test]
fn forged_encrypted_video_datagram_does_not_move_transport_feedback_base() {
    use aes_gcm::aead::{AeadInPlace, KeyInit};
    use rubylight_protocol::transport_feedback::TransportFeedback;

    let host = crate::host::start_encrypted_feedback_host();
    let record = Arc::new(Mutex::new(Record::default()));
    let make = || {
        Box::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        })
    };
    let config = SessionConfig {
        stream: StreamConfig {
            width: 1280,
            height: 720,
            fps: 60,
            packet_size: PACKET_SIZE as i32,
            encryption_flags: ENCFLG_VIDEO,
            remote_input_aes_key: KEY,
            supported_video_formats: VIDEO_FORMAT_H264,
            ..Default::default()
        },
        location: Location::Auto,
        receive_coalescing: true,
        ..Default::default()
    };
    let session = Session::start(
        &HostInfo {
            address: "127.0.0.1".into(),
            app_version: "7.1.431.-1".into(),
            rtsp_session_url: Some(format!("rtsp://127.0.0.1:{}", host.rtsp_port)),
            server_codec_mode_support: SCM_H264,
        },
        config,
        make(),
        make(),
        Arc::new(Recorder {
            record: record.clone(),
            need_idr_at: None,
        }),
        &Interrupt::default(),
    )
    .unwrap();
    let client = host.peer(Media::Video);
    let cipher = aes_gcm::Aes128Gcm::new(&KEY.into());
    let mut seq = 0u64;
    let encrypt = |mut pkt: Vec<u8>, n: u64, frame_num: u32| {
        let mut iv = [0u8; 12];
        iv[..8].copy_from_slice(&n.to_le_bytes());
        let tag = cipher
            .encrypt_in_place_detached((&iv).into(), &[], &mut pkt)
            .unwrap();
        let mut out = iv.to_vec();
        out.extend_from_slice(&frame_num.to_le_bytes());
        out.extend_from_slice(&tag);
        out.extend_from_slice(&pkt);
        out
    };

    let mut packetizer = Packetizer {
        seq: 100,
        spi: 0,
        frame: 1,
    };
    let packet_size = session.outcome().config.packet_size as usize;
    let idr = h264_idr();
    for pkt in packetizer.frame_sized(&idr, 2, packet_size) {
        host.video.send_to(&encrypt(pkt, seq, 1), client).unwrap();
        seq += 1;
    }
    until("first encrypted frame", || {
        !record.lock().unwrap().frames.is_empty()
    });

    // A forged datagram advertising packet id +20_000 fails GCM auth and must not move base_seq.
    let mut forged = vec![0u8; 64];
    forged[..2].copy_from_slice(&20_000u16.to_le_bytes());
    forged[12..16].copy_from_slice(&2u32.to_le_bytes());
    host.video.send_to(&forged, client).unwrap();

    // Wait past INTERVAL_US (50 ms) so the next authenticated packet flushes a report.
    thread::sleep(Duration::from_millis(65));
    for pkt in packetizer.frame_sized(&idr, 2, packet_size) {
        host.video.send_to(&encrypt(pkt, seq, 2), client).unwrap();
        seq += 1;
    }
    until("second encrypted frame", || {
        record.lock().unwrap().frames.len() >= 2
    });
    until("transport feedback report", || {
        !host.feedback_reports.lock().unwrap().is_empty()
    });

    assert_eq!(session.stats().video.decrypt_failures, 1);
    let raw = host.feedback_reports.lock().unwrap()[0].clone();
    let report = TransportFeedback::decode(&raw).expect("valid transport feedback wire");
    assert_eq!(report.base, 0);

    session.stop();
    until("the disconnect", || {
        host.control_disconnected.load(Ordering::SeqCst)
    });
    assert_eq!(record.lock().unwrap().terminated, None);
}
