//! A session thread's teardown: the failure report, the session's end, and its workers,
//! records and leases released in a fixed order.
use super::*;
use butterpollo_media_policy::stutter_report::Stage;
use std::sync::PoisonError;

// The moved code still borrows `m`, `h`, `s` and the other values it now receives by
// reference, as it did when it owned them.
#[allow(clippy::needless_borrow)]
impl SessionThread<'_> {
    /// Ends the session with the setup and loop's `result`. The workers and leases are
    /// bound in the order the thread created them, so what is not released explicitly
    /// (the co-op watch) drops last, as before.
    #[rustfmt::skip]
    pub(super) fn teardown(&self, result: Result<()>, workers: Workers, leases: Leases) {
        let SessionThread { m, h, s } = *self;
        let Leases { com, priority, display_power, streaming, stream_preparation, privacy_curtain, app_window, latest, encoder } = leases;
        let Workers {
            client_commands,
            audio,
            pyrowave_sender,
            webrtc_sender,
            keyframe_loss_memory,
            timing_record,
            #[cfg(any(test, feature = "test-support"))]
            fixture_preparation,
            coop_watch: _coop_watch,
        } = workers;
        if let Err(e) = result {
            s.launch.warnings.set("stream_failure", format!("Stream ended: {e:#}"));
            s.fail_with(&e);
            tracing::error!(error=%format!("{e:#}"),client=%s.launch.client.name,"session failed; check the reported encoder, capture or socket error before reconnecting");
        }
        // The control stream records it as it tells the client; this covers a client it no
        // longer reaches.
        h.record_failure(&s);
        s.stop();
        s.monitor_switch_eligible.store(false, Ordering::Release);
        s.monitor_switch_generation.store(0, Ordering::Release);
        // A recording is finished and a clip being written completes (at most a few seconds).
        crate::stream::dvr::end(&h, &s);
        // Congestion control over the whole stream, for the A/B (`congestion_ab.py`).
        if s.congestion_active() {
            let cc = s.congestion_snapshot();
            tracing::info!(client=%s.launch.client.name, shadow=cc["shadow"].as_bool().unwrap_or(false), reports=cc["reports"].as_u64(), packets=cc["packets"].as_u64(), lost=cc["lost"].as_u64(), late=cc["late"].as_u64(), unmatched=cc["unmatched"].as_u64(), overuse_cuts=cc["overuse_cuts"].as_u64(), overuse_held=cc["overuse_held"].as_u64(), loss_cuts=cc["loss_cuts"].as_u64(), queue_p50_ms=cc["queue_p50_ms"].as_f64(), queue_p95_ms=cc["queue_p95_ms"].as_f64(), recovery_p50_ms=cc["recovery_p50_ms"].as_u64(), recovery_max_ms=cc["recovery_max_ms"].as_u64(), feedback_bytes=cc["feedback_bytes"].as_u64(), "congestion summary");
        }
        // Where this stream's pictures lost time, from the stamps the send path
        // took: one line for the log and the support bundle, naming the stage.
        let period = s.stream_mode().period();
        let stutter = s.stats.stutter_window().report(period);
        if stutter.pictures() > 0 {
            let ms = |us: u64| (us as f64 / 100.0).round() / 10.0;
            let dominant = stutter.dominant();
            let counts = s.pipeline_counts();
            tracing::info!(
                client = %s.launch.client.name,
                windows = stutter.windows(),
                pictures = stutter.pictures(),
                late_pictures = stutter.late_pictures(),
                lost_ms = ms(stutter.total_lost_us()),
                dominant = dominant.map_or("none", Stage::name),
                dominant_percent = dominant.map_or(0, |stage| stutter.share_percent(stage)),
                capture_ms = ms(stutter.lost_us(Stage::Capture)),
                convert_ms = ms(stutter.lost_us(Stage::Convert)),
                encode_ms = ms(stutter.lost_us(Stage::Encode)),
                packetize_ms = ms(stutter.lost_us(Stage::Packetize)),
                send_ms = ms(stutter.lost_us(Stage::Send)),
                source_frames = counts.source,
                repeated_frames = counts.repeat,
                "stream stutter report"
            );
        }
        // A failed stream must not count as a healthy fast-rate probe.
        drop(keyframe_loss_memory);
        // A panic on the session thread may have poisoned what the teardown takes; it
        // must still finish, so its own locks recover.
        h.sessions.lock().unwrap_or_else(PoisonError::into_inner).begin_teardown(&s);
        // For the Sessions page: one entry per stream, with why it ended.
        let reason = if s.failed() {
            butterpollo_session::session_history::REASON_FAILED
        } else {
            butterpollo_session::session_history::REASON_ENDED
        };
        h.record_session(&s, reason);
        h.session_webhook("session.ended", &s);
        for (audio, peer) in m.peers.lock().unwrap_or_else(PoisonError::into_inner).remove(&s.launch.id) {
            if audio { &m.audio } else { &m.video }.forget(peer);
        }
        // Keep capture and display leases owned until the encoder has
        // terminated, even if a driver blocks its drop indefinitely.
        drop(pyrowave_sender);
        // Frees the WebRTC media port; a link the worker never took goes with it.
        drop(webrtc_sender);
        h.webrtc_links.discard(&s.launch.id);
        drop(timing_record);
        drop(client_commands);
        drop(encoder);
        drop(latest);
        drop(app_window);
        drop(privacy_curtain);
        drop(stream_preparation);
        #[cfg(any(test, feature = "test-support"))]
        drop(fixture_preparation);
        // Release display leases before joining the audio worker and dropping the
        // session's audio route so Windows restores display topology first (#217).
        if let Some(audio) = audio {
            finish_worker(audio, "audio");
        }
        let audio_preparation = s
            .launch
            .audio_preparation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(audio_preparation);
        drop(streaming);
        // The display may switch off again once the stream is gone (#117).
        drop(display_power);
        drop(priority);
        drop(com);
        // The encoders' reused frame buffers go with the last stream that used them; this
        // session's streaming scope ended above, after the encoder, capture and display leases.
        butterpollo_win_graphics::frame_pool::clear_after_stream();
        butterpollo_win_graphics::compute::drain_retained();
        if s.launch.role == Role::RemoteMonitor && !crate::remote_display::has_newer_stream(&h, &s) {
            if h.config
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .removes_remote_monitor_at_stream_end()
            {
                crate::remote_display::disconnect(&h, Some(&s.launch.client.uuid));
            } else {
                // Keep any Windows Display Settings move the user made while the
                // remote monitor stays attached for resume.
                crate::remote_display::remember_placement(&h, &s.launch.client.uuid);
            }
        }
        h.monitor_targets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&s.launch.id);
        let device_still_streaming = {
            let mut sessions = h
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            sessions.teardown.remove(&s.launch.id);
            sessions.active.values().any(|other| {
                other.launch.id != s.launch.id
                    && !other.stopping()
                    && other.launch.client.uuid == s.launch.client.uuid
            })
        };
        if !device_still_streaming {
            crate::stream::clipboard_blobs::CLIPBOARD_BLOBS
                .release_device_blobs(&s.launch.client.uuid);
        }
        tracing::info!(client=%s.launch.client.name,"CLIENT DISCONNECTED");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScopeCheck(Arc<AtomicBool>);
    impl butterpollo_session::session::Preparation<crate::display_session::StreamPreparation>
        for ScopeCheck
    {
        fn prepared(&self) -> &crate::display_session::StreamPreparation {
            unreachable!("unused in teardown test")
        }
        fn into_prepared(self: Box<Self>) -> crate::display_session::StreamPreparation {
            unreachable!("unused in teardown test")
        }
    }
    impl Drop for ScopeCheck {
        fn drop(&mut self) {
            self.0.store(
                butterpollo_win_graphics::timing::StreamingScope::active() > 0,
                Ordering::Release,
            );
        }
    }

    #[test]
    fn teardown_keeps_streaming_scope_active_until_leases_drop() -> Result<()> {
        let f = crate::state::test_support::Fixture::new();
        let client = f.client(u32::MAX);
        let session = f.session(client, Role::Stream);
        let media = Arc::new(Media {
            video: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            audio: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            control_wake: Arc::new(UdpSocket::bind("127.0.0.1:0")?),
            ping_wake: None,
            mic_wake: None,
            workers_stop: Arc::new(AtomicBool::new(false)),
            mic: None,
            peers: Mutex::default(),
            captures: Mutex::new(HashMap::new()),
            bind: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            shutdown_requested: AtomicBool::new(false),
            shutdown_told: std::sync::atomic::AtomicUsize::new(0),
            shutdown_elapsed_ms: std::sync::atomic::AtomicU64::new(0),
            shutdown_done: AtomicBool::new(false),
            roam_seqs: Default::default(),
            second_paths: Default::default(),
            control_seqs: Default::default(),
        });
        let thread = SessionThread {
            m: &media,
            h: &f.host,
            s: &session,
        };
        let scope_was_active = Arc::new(AtomicBool::new(false));
        let mut workers = Workers::new(&session);
        workers.fixture_preparation = Some(Box::new(ScopeCheck(scope_was_active.clone())));
        let before = butterpollo_win_graphics::timing::StreamingScope::active();
        let leases = Leases {
            streaming: Some(butterpollo_win_graphics::timing::StreamingScope::enter()),
            ..Leases::default()
        };
        thread.teardown(Ok(()), workers, leases);
        assert!(
            scope_was_active.load(Ordering::Acquire),
            "StreamingScope dropped before encoder, capture and display leases finished tearing down"
        );
        assert_eq!(
            butterpollo_win_graphics::timing::StreamingScope::active(),
            before,
            "StreamingScope was not released by teardown"
        );
        Ok(())
    }

    #[test]
    fn teardown_releases_display_preparation_before_joining_and_dropping_audio_route() -> Result<()>
    {
        struct PrepOrder(Arc<Mutex<Vec<&'static str>>>);
        impl butterpollo_session::session::Preparation<crate::display_session::StreamPreparation>
            for PrepOrder
        {
            fn prepared(&self) -> &crate::display_session::StreamPreparation {
                unreachable!("unused in teardown test")
            }
            fn into_prepared(self: Box<Self>) -> crate::display_session::StreamPreparation {
                unreachable!("unused in teardown test")
            }
        }
        impl Drop for PrepOrder {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("preparation");
            }
        }

        struct AudioRouteOrder {
            route: Arc<butterpollo_win_io::audio_route::Route>,
            order: Arc<Mutex<Vec<&'static str>>>,
        }
        impl butterpollo_session::session::AudioPreparation<butterpollo_win_io::audio_route::Route>
            for AudioRouteOrder
        {
            fn route(&self) -> Arc<butterpollo_win_io::audio_route::Route> {
                self.route.clone()
            }
        }
        impl Drop for AudioRouteOrder {
            fn drop(&mut self) {
                self.order.lock().unwrap().push("audio_route");
            }
        }

        let f = crate::state::test_support::Fixture::new();
        let client = f.client(u32::MAX);
        let session = f.session(client, Role::Stream);
        let order = Arc::new(Mutex::new(Vec::new()));
        *session.launch.audio_preparation.lock().unwrap() = Some(Box::new(AudioRouteOrder {
            route: Arc::new(butterpollo_win_io::audio_route::Route::detached(
                &f.host.directory,
            )),
            order: order.clone(),
        }));

        let media = Arc::new(Media {
            video: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            audio: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            control_wake: Arc::new(UdpSocket::bind("127.0.0.1:0")?),
            ping_wake: None,
            mic_wake: None,
            workers_stop: Arc::new(AtomicBool::new(false)),
            mic: None,
            peers: Mutex::default(),
            captures: Mutex::new(HashMap::new()),
            bind: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            shutdown_requested: AtomicBool::new(false),
            shutdown_told: std::sync::atomic::AtomicUsize::new(0),
            shutdown_elapsed_ms: std::sync::atomic::AtomicU64::new(0),
            shutdown_done: AtomicBool::new(false),
            roam_seqs: Default::default(),
            second_paths: Default::default(),
            control_seqs: Default::default(),
        });
        let thread = SessionThread {
            m: &media,
            h: &f.host,
            s: &session,
        };
        let audio_session = session.clone();
        let mut workers = Workers::new(&session);
        workers.fixture_preparation = Some(Box::new(PrepOrder(order.clone())));
        workers.audio = Some(thread::spawn(move || {
            while !audio_session.stopping() {
                thread::sleep(Duration::from_millis(2));
            }
        }));

        thread.teardown(Ok(()), workers, Leases::default());

        assert_eq!(
            *order.lock().unwrap(),
            vec!["preparation", "audio_route"],
            "display preparation must drop strictly before audio route"
        );
        assert!(session.launch.audio_preparation.lock().unwrap().is_none());
        Ok(())
    }

    #[test]
    fn a_stuck_remote_monitor_stream_that_ends_late_leaves_the_newer_ones_monitor() -> Result<()> {
        let f = crate::state::test_support::Fixture::new();
        f.host
            .config
            .write()
            .unwrap()
            .values
            .insert("remove_remote_monitor".into(), "stream_end".into());
        let client = f.client(u32::MAX);
        let stuck = f.session(client.clone(), Role::RemoteMonitor);
        // The host gave it up, and the device opened its Remote Monitor again.
        f.host
            .sessions
            .lock()
            .unwrap()
            .active
            .remove(&stuck.launch.id);
        let newer = f.session(client.clone(), Role::RemoteMonitor);
        f.host.monitors.lock().unwrap().insert(
            client.uuid.clone(),
            Arc::new(butterpollo_win_display::display::Retained::inert("newer")),
        );
        let media = Arc::new(Media {
            video: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            audio: Arc::new(ReplySocket::bind("127.0.0.1:0")?),
            control_wake: Arc::new(UdpSocket::bind("127.0.0.1:0")?),
            ping_wake: None,
            mic_wake: None,
            workers_stop: Arc::new(AtomicBool::new(false)),
            mic: None,
            peers: Mutex::default(),
            captures: Mutex::new(HashMap::new()),
            bind: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            shutdown_requested: AtomicBool::new(false),
            shutdown_told: std::sync::atomic::AtomicUsize::new(0),
            shutdown_elapsed_ms: std::sync::atomic::AtomicU64::new(0),
            shutdown_done: AtomicBool::new(false),
            roam_seqs: Default::default(),
            second_paths: Default::default(),
            control_seqs: Default::default(),
        });
        let thread = SessionThread {
            m: &media,
            h: &f.host,
            s: &stuck,
        };
        thread.teardown(Ok(()), Workers::new(&stuck), Leases::default());
        assert!(!newer.stopping());
        assert!(f.host.monitors.lock().unwrap().contains_key(&client.uuid));
        Ok(())
    }

    #[test]
    fn teardown_drops_stream_preparation_before_audio_worker_and_route() {
        let source = include_str!("teardown.rs").replace("\r\n", "\n");
        let prod = &source[..source.find("#[cfg(test)]").expect("teardown test module")];
        let stream_prep = prod
            .find("drop(stream_preparation);")
            .expect("drop(stream_preparation) in teardown");
        let audio_join = prod
            .find("finish_worker(audio, \"audio\");")
            .expect("finish_worker(audio) in teardown");
        let audio_prep_drop = prod
            .find("drop(audio_preparation);")
            .expect("drop(audio_preparation) in teardown");
        let streaming_drop = prod
            .find("drop(streaming);")
            .expect("drop(streaming) in teardown");
        assert!(
            stream_prep < audio_join
                && audio_join < audio_prep_drop
                && audio_prep_drop < streaming_drop,
            "teardown must drop stream_preparation before joining audio and dropping audio_preparation, while keeping StreamingScope active"
        );
    }
}
