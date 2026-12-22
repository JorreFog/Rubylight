//! The session loop: pacing and admission of captured pictures, encoder recovery and
//! mode switches, the 5 s stream timings, and the video send (inline, or handed to the
//! sender thread).

mod admission;
mod encode;
mod inline_send;
mod rebuild;
mod timings;

use super::setup::{Captured, Configured, Started, StreamDisplay};
use super::*;
use crate::stream::capture::Consumer;
use admission::{Admission, advance_pacing, check_admission, wait_grid_cadence};
use encode::{EncodeStep, encode_frame, sync_cursor_policy, sync_stream_output};
use inline_send::{InlineSender, SendContext};
use rebuild::{RebuildOutcome, apply_pending_reconfigure, follow_rtx_hdr, rebuild_encoder_now};
use timings::TimingsWindow;

// The moved code still borrows `m`, `h`, `s` and the other values it now receives by
// reference, as it did when it owned them.
#[allow(clippy::needless_borrow)]
impl SessionThread<'_> {
    /// Streams until the session stops or fails.
    /// They are bound in the order the phases created them, so they drop in reverse.
    pub(super) fn run(
        &self,
        encoder: &mut Option<Encoder>,
        workers: &Workers,
        config: Configured,
        display: StreamDisplay,
        capture: Captured<'_>,
        started: Started,
    ) -> Result<()> {
        let SessionThread { m, h, s } = *self;
        let Workers {
            pyrowave_sender,
            webrtc_sender,
            ..
        } = workers;
        let Configured {
            mut config_version,
            c,
            timer,
        } = config;
        let StreamDisplay {
            prepared,
            mut output,
        } = display;
        let Captured {
            latest,
            capture_wake,
            mut enhancer,
            mut focus,
            focus_verify,
            gpu_adapter,
        } = capture;
        let trace_send = tracing::enabled!(target: "pacing", tracing::Level::TRACE);
        let Started {
            automatic_pacing,
            packetizer,
            next_wire_frame,
            claims,
            start,
            present_stamper,
        } = started;
        let mut inline_sender = InlineSender::new(
            &s,
            &c,
            encoder,
            workers,
            automatic_pacing,
            packetizer,
            next_wire_frame,
            start,
            present_stamper,
            trace_send,
        );
        let mut recovery_packetizer = inline_sender.packetizer.clone();
        // The stream's size and rate. A client whose display changes can ask
        // for others mid-stream (0x5532); the encoder is rebuilt from this copy.
        // The host's `max_stream_resolution` cap shrinks only the coded picture.
        let mut stream = s.effective_config();
        let mut resolution_cap = c.max_stream_resolution();
        let mut rates = butterpollo_media_policy::reconfigure::Rates::new(
            &stream,
            config::minimum_fps_target(&c),
        );
        latest.update_claim_grid(&capture_wake, rates.period, Instant::now());
        struct CursorPolicyGuard<'a> {
            latest: &'a Source,
            consumer: &'a Arc<Consumer>,
        }
        impl Drop for CursorPolicyGuard<'_> {
            fn drop(&mut self) {
                self.latest.remove_cursor_policy(self.consumer);
            }
        }
        let _cursor_policy_guard = CursorPolicyGuard {
            latest,
            consumer: &capture_wake,
        };
        // The runtime configuration's revision, raised whenever it is
        // replaced: cached derivations (the enhancement choice and cursor
        // policy inputs below) are parsed again only then, not for every
        // picture.
        let mut runtime_revision = 0_u64;
        let mut last_cursor_policy = None;
        sync_cursor_policy(
            latest,
            &capture_wake,
            s,
            &c,
            runtime_revision,
            &mut last_cursor_policy,
        );
        // The rate pacing follows, and the period the send path reads.
        let mut paced_rate = stream.fps_millihz();
        let mut stream_period = rates.period;
        // A mode change being applied: the mode before it, and since when.
        let mut switching: Option<(butterpollo_media_policy::reconfigure::Mode, Instant)> = None;
        let mut cadence = butterpollo_media_policy::stream_policy::Cadence::new(
            Instant::now(),
            rates.period,
            true,
        );
        // VRR claims each frame as it arrives, but no faster than the
        // stream rate. The encoder budgets every frame from that rate,
        // and the VRR virtual display runs at 1000 Hz: uncapped, a game
        // or desktop faster than the stream starved every frame of
        // bits (a blurry picture, fringed text) and flooded the link.
        // Predictive waits apply to a source whose frames are at least
        // 2 ms apart (a 120 or 240 Hz game on the 1000 Hz display
        // is claimed as it arrives, not a quarter period late); a
        // source at the display's own 1000 Hz is claimed on arrival.
        // A stable surplus of WGC compositions can also be aligned
        // with the game's updates.
        let vrr = s.config.vrr_low_latency;
        let pacing = butterpollo_media_policy::stream_policy::Pacing::from_config(&c);
        let arrival_pacing =
            vrr || pacing == butterpollo_media_policy::stream_policy::Pacing::Arrival;
        let hybrid_pacing =
            !vrr && pacing == butterpollo_media_policy::stream_policy::Pacing::Arrival;
        let source_phase_eligible = vrr || config::frame_pacing_predictive(&c);
        let new_pacer = |rates: &butterpollo_media_policy::reconfigure::Rates, cfg: &Config| {
            let predictive = config::frame_pacing_predictive(cfg);
            butterpollo_media_policy::stream_policy::Pacer::new(Instant::now(), rates.period)
                .with_static_period(rates.static_period)
                .with_prediction(predictive)
                .with_hybrid(hybrid_pacing)
                .with_prediction_floor(if vrr {
                    Duration::from_millis(2)
                } else {
                    Duration::ZERO
                })
                // Source phase follows the opened backend, read again after
                // a capture recovery.
                .with_source_phase(false)
                .with_spacing(if vrr { 0.5 } else { 0.75 })
        };
        let mut pacer = new_pacer(&rates, &c);
        // Whether this stream's local pacer/cadence is currently phase-locked, and the
        // local claim-grid period it contributes to the shared capture's fastest-consumer grid.
        let mut phase_locked = false;
        let mut grid_period = rates.period;
        let mut live_at = cadence.deadline();
        let mut rebuild_encoder = false;
        let mut applied_luminance: Option<(f32, f32)> = None;
        let mut hdr_fallback = butterpollo_media_policy::hdr::HdrFallback::default();
        if stream.hdr && encoder.is_some() {
            hdr_fallback.note_hdr_active();
        }
        // Where this thread is, should it stop making progress.
        let progress = crate::stall_watch::register(
            "session",
            &s.launch.id,
            Some(crate::stall_watch::GpuProbe::start(&output, &s.launch.id)),
        );
        progress.set_period(rates.period);
        // Since when encoding has failed without a frame getting through.
        let mut recovery = EncoderRecovery {
            progress: Some(progress.clone()),
            queries: trace_send.then(Vec::new),
            ..Default::default()
        };
        // Encoder failures in this session, each counted once, and whether
        // they moved conversion off the compute queue.
        let mut compute_demotion = ComputeDemotion::default();
        if encoder
            .as_ref()
            .is_some_and(|encoder| encoder.compute_fell_back())
        {
            compute_demotion.demote_sticky(Instant::now());
        }
        // The encoder failure events already counted towards
        // [`ComputeDemotion`], so a rebuild that does not follow a new failure
        // does not count the same one again.
        let mut counted_failures = CountedFailures::default();
        // Whether the last encoder made converted on a compute queue: a
        // failing one is dropped before its failure is counted.
        let mut converting_on_compute = encoder
            .as_ref()
            .is_some_and(|encoder| encoder.converts_on_compute());
        // Whether that compute conversion was NVENC's D3D12 session, the
        // unverified path that a failed session leaves for good.
        let mut nvenc_on_compute = encoder
            .as_ref()
            .is_some_and(|encoder| encoder.converts_on_compute() && encoder.backend() == "nvenc");
        let mut base_config = c.clone();
        let mut runtime_config = c.clone();
        s.phase_sync
            .lock()
            .unwrap()
            .set_enabled(config::phase_lock_enabled(&runtime_config));
        // The capture backend, read once and again only after a recovery:
        // every backend change goes through a capture reset, and the worker
        // writes the backend it opened before the capture's first new
        // picture. Whether claims wait for the capture's learned phase
        // follows the backend, and its setting is the session's.
        let mut backend = latest.backend();
        let mut backend_due = false;
        let mut source_phase = source_phase_eligible
            && butterpollo_media_policy::stream_policy::source_phase(&c, backend);
        let mut calibration_due = s
            .launch
            .client
            .extra
            .get("hdr_profile")
            .and_then(serde_json::Value::as_str)
            .filter(|profile| !profile.is_empty())
            .map(|_| Instant::now() + Duration::from_secs(30));
        // The fullscreen game on this display, for quitting a game
        // that a store client started outside the app's processes.
        let mut quit_scan: Option<butterpollo_win_graphics::foreground::Tracker> = None;
        let mut quit_scan_due = Instant::now() + Duration::from_secs(1);
        let _background_windows =
            if s.launch.role == Role::Stream && butterpollo_session::background::enabled(&c) {
                background::GameWindows::start(h.clone(), s.clone())
                    .inspect_err(|error| {
                        tracing::warn!(%error, "background stream window placement unavailable")
                    })
                    .ok()
            } else {
                None
            };
        // The first picture updates HDR metadata after the enhancer has chosen
        // its conversion: RTX HDR's peak comes from that selection, not only
        // from the configuration the encoder was made with.
        let mut metadata_due = Instant::now();
        // A keyframe a while after an AMF reference-invalidation recovery.
        let mut confirm_keyframe: Option<(Instant, u64)> = None;
        // Pipeline frame rates: the capture slot's counts this stream
        // has taken, and the 5 s timing log's own window.
        let mut pipeline_follow = butterpollo_media_policy::pipeline_rates::Follow::default();
        let mut timings = TimingsWindow::new(&s, stream_period, gpu_adapter);
        // Identity only: a weak reference releases the previous capture's
        // texture and ring slot once it is encoded, while the live `Weak`
        // still pins the allocation so its address can't be reused by a new
        // `GpuImage` and compare equal.
        let mut last_image: Option<std::sync::Weak<GpuImage>> = None;
        // A cursor snapshot can supersede an unclaimed desktop. Keep the
        // origin this encoder accepted, independently of the last Arc seen.
        let mut submitted_origin = 0;
        // Only a Desktop launch has idle refresh rates of its own. Check once,
        // outside the frame loop, without relying on the app's display name.
        let mut still_desktop = h
            .current_app
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|app| app.id == s.launch.app_id && app.is_desktop())
            .then(|| butterpollo_media_policy::reconfigure::StillDesktop::new(Instant::now()));
        // The couch menu's panel; one atomic load a frame while closed.
        let mut menu = crate::couch_menu::VideoOverlay::default();
        // Frame Warp's passes over captures, for a client that asked (0x5543).
        let mut frame_warp = crate::stream::frame_warp::VideoFrameWarp::default();
        // The device draws the pointer (0x5540): it is left out of the video.
        let mut pointer_left_out = false;
        let mut pointer_warned = false;
        let mut encoded_at = Instant::now();
        // The first pacing decision for the newest fresh frame, kept
        // for the per-claim trace.
        let mut first_seen: Option<(usize, Instant, Option<Duration>, Option<Instant>)> = None;
        let mut video_qos = crate::stream::qos::Tagged::default();
        let mut cached_peer: Option<SocketAddr> = None;
        let mut cached_peer_roams = s.roams();
        let mut peer_checked_at: Option<Instant> = None;
        let mut admission_trace = trace_send.then(AdmissionTrace::default);
        let mut trace_attempt = 0_u64;
        // The checks the encode loop still makes a frame (display
        // colour and route reads), for the timing log.
        let mut checks = crate::video_send::link_watch::CheckTimes::default();
        // The largest frame with full parity, for the FEC percentage,
        // packet size and FEC choice it was found at.
        let mut fec_whole = ((usize::MAX, 0, false), 0);
        let mut fec_whole_due = Instant::now();

        macro_rules! send_ctx {
            ($stream_period:expr, $cfg:expr) => {
                SendContext {
                    m,
                    h,
                    s,
                    c: $cfg,
                    timer: &timer,
                    progress: &progress,
                    prepared: &prepared,
                    claims: &claims,
                    pyrowave_sender,
                    webrtc_sender,
                    stream_period: $stream_period,
                }
            };
        }

        while !s.stopping() && !h.stop.load(Ordering::Acquire) {
            progress.mark(crate::stall_watch::Phase::Loop);
            if let Some(sender) = inline_sender.video_sender.get() {
                sender.backlog()?;
            }
            if let Some(loss) = recovery.device_loss.take() {
                // A GPU reset or device loss is not the compute path's
                // fault, so its failure event never counts against it.
                counted_failures.device_loss(recovery.failure_epoch);
                latest
                    .latest
                    .device_lost(loss, &latest.warnings, Instant::now())?;
                *encoder = None;
            }
            if Instant::now() >= live_at {
                live_at = Instant::now() + Duration::from_millis(250);
                // Release retained GPU work whose fences completed since
                // teardown, without waiting for session teardown: encoder
                // rebuilds reuse the healthy Compute, so nothing else in a
                // live session drains completed bundles. No-ops fast when
                // nothing is retained.
                butterpollo_win_graphics::compute::drain_retained();
                let version = h.config_version.load(Ordering::Acquire);
                if version != config_version
                    || calibration_due.is_some_and(|due| Instant::now() >= due)
                {
                    let before =
                        std::mem::replace(&mut base_config, effective_config(&h, &s.launch)?);
                    follow_rtx_hdr(self, &before, &base_config, &prepared);
                    config_version = version;
                    runtime_config = base_config.clone();
                    s.phase_sync
                        .lock()
                        .unwrap()
                        .set_enabled(config::phase_lock_enabled(&runtime_config));
                    resolution_cap = runtime_config.max_stream_resolution();
                    runtime_revision = runtime_revision.wrapping_add(1);
                    if let Some(due) = &mut calibration_due {
                        *due = Instant::now() + Duration::from_secs(30);
                    }
                }
                sync_cursor_policy(
                    latest,
                    &capture_wake,
                    s,
                    &runtime_config,
                    runtime_revision,
                    &mut last_cursor_policy,
                );
                sync_stream_output(s, &prepared, latest, &mut output);
                timings.live_tick(
                    h,
                    s,
                    &prepared,
                    &output,
                    &stream,
                    stream_period,
                    backend,
                    encoder,
                    Some(&focus),
                    &mut checks,
                    &inline_sender.link_watch,
                    webrtc_sender,
                );
            }
            // The client's display changed and it asked for another size or
            // rate (0x5532). Its latest request is applied here, between
            // frames: the encoder is rebuilt at the new size and starts it
            // with a keyframe. The display keeps its mode, and the colour
            // conversion scales its picture to the new size, unless the
            // stream turned and the device's display follows it
            // (dd_rotation_option = auto): the heartbeat reshapes or
            // turns it then, off this loop.
            apply_pending_reconfigure(
                self,
                &runtime_config,
                &prepared,
                &mut stream,
                resolution_cap,
                &mut switching,
                &mut rebuild_encoder,
            );
            // Pacing follows the stream's rate: a new rate starts a new
            // cadence, and a phase lock locks again at it.
            if stream.fps_millihz() != paced_rate {
                paced_rate = stream.fps_millihz();
                rates = butterpollo_media_policy::reconfigure::Rates::new(
                    &stream,
                    config::minimum_fps_target(&runtime_config),
                );
                stream_period = rates.period;
                // Nightjar takes a new rate as failed unless pictures come at it.
                still_desktop = still_desktop.map(|_| {
                    butterpollo_media_policy::reconfigure::StillDesktop::new(Instant::now())
                });
                progress.set_period(rates.period);
                cadence = butterpollo_media_policy::stream_policy::Cadence::new(
                    Instant::now(),
                    rates.period,
                    true,
                );
                pacer = new_pacer(&rates, &runtime_config);
                phase_locked = false;
                grid_period = rates.period;
                latest.update_claim_grid(&capture_wake, rates.period, Instant::now());
                s.phase_sync.lock().unwrap().reset();
            }
            let period = stream_period;
            if latest.check_and_release_needed(&capture_wake)? {
                release_capture_resources(
                    encoder,
                    &mut last_image,
                    &mut enhancer,
                    &mut frame_warp,
                    &mut pacer,
                    &mut cadence,
                    s,
                    latest,
                    &capture_wake,
                    &mut backend_due,
                );
                continue;
            }
            if let Some(sender) = webrtc_sender
                && !sender.has_receivers()
            {
                // Park GPU conversion and hardware encode while a PC-owned guest room has zero
                // viewers, waking immediately when the first guest attaches or every 20 ms to
                // stay responsive to session stop/teardown and stall watch progress marks.
                // Clear stale stall timing and drain in-flight encoder outputs first so GPU
                // surfaces and AMF's output thread go idle cleanly and the next viewer never
                // hits a false encoder stall recreate.
                if drain_encoder_before_park(encoder, &mut recovery, &s.launch.warnings, &claims)? {
                    if recovery.device_loss.is_none() {
                        sender.wait_for_receivers(Duration::from_millis(5));
                    }
                    continue;
                }
                sender.wait_for_receivers(Duration::from_millis(20));
                continue;
            }
            // A WebRTC client has no video ping: its address is the pair ICE chose.
            // A PC-owned guest room fans out directly to follower transports with no owner UDP
            // peer, so once at least one follower is attached it proceeds immediately.
            let peer = match webrtc_sender {
                Some(sender) => sender.peer().or_else(|| {
                    s.launch
                        .is_guest_room()
                        .then_some(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)))
                }),
                None => {
                    const PEER_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
                    let roams = s.roams();
                    if cached_peer.is_none()
                        || roams != cached_peer_roams
                        || peer_checked_at.is_none_or(|at| at.elapsed() >= PEER_REFRESH_INTERVAL)
                    {
                        cached_peer = m.peers.lock().unwrap().get(&s.launch.id, false);
                        cached_peer_roams = roams;
                        peer_checked_at = Some(Instant::now());
                    }
                    cached_peer
                }
            };
            let Some(peer) = peer else {
                // A roam drops the old path's address until the new one pings.
                if s.media_wait_start(start).elapsed()
                    > crate::network::ping_timeout(&runtime_config)
                {
                    anyhow::bail!("client video ping timed out");
                }
                timer.until(Instant::now() + Duration::from_millis(1));
                continue;
            };
            if s.config.video_qos {
                video_qos.follow(&m.video, peer, false);
            }
            let ctx = send_ctx!(period, &runtime_config);
            if !arrival_pacing {
                wait_grid_cadence(
                    &ctx,
                    &cadence,
                    encoder,
                    &mut recovery,
                    &mut inline_sender,
                    peer,
                    latest,
                    &mut admission_trace,
                )?;
            }
            progress.mark(crate::stall_watch::Phase::Picture);
            let capture_tick = Instant::now();
            let capture_deadline = Instant::now() + period.min(Duration::from_millis(50));
            let image =
                AdmissionTrace::measure(&mut admission_trace, AdmissionWait::Capture, || {
                    wait_for_capture_or_recovery(
                        &s,
                        &mut menu,
                        [stream.width, stream.height],
                        encoder,
                        &mut recovery,
                        latest,
                        &timer,
                        &capture_wake,
                        &last_image,
                        capture_deadline,
                        |output, poll_tick| {
                            inline_sender.send_frames(
                                &ctx,
                                output,
                                peer,
                                Duration::ZERO,
                                latest,
                                poll_tick,
                            )
                        },
                    )
                })?;
            // Drop the waited `Arc` before reading the atomic `(image, PacingSnapshot)`
            // pair so a recovery clearing `latest` in between can never keep a GPU
            // image alive when `release_capture_resources` acknowledges the reset.
            let Some((mut raw_image, mut pacing)) = pair_waited_capture(latest, image)? else {
                release_capture_resources(
                    encoder,
                    &mut last_image,
                    &mut enhancer,
                    &mut frame_warp,
                    &mut pacer,
                    &mut cadence,
                    s,
                    latest,
                    &capture_wake,
                    &mut backend_due,
                );
                continue;
            };
            if backend_due {
                // The capture reopened: the worker has named the
                // backend it opened before this, its first new picture.
                backend = latest.backend();
                backend_due = false;
                sync_stream_output(s, &prepared, latest, &mut output);
                source_phase = source_phase_eligible
                    && butterpollo_media_policy::stream_policy::source_phase(
                        &runtime_config,
                        backend,
                    );
            }
            let checks_started = Instant::now();
            // WebRTC HDR: a transient SDR frame (mode switch, exclusive
            // fullscreen) is held back inside the fallback grace instead of
            // ending the stream; only sustained SDR ends it. The held frame
            // is dropped, so the client keeps the last HDR picture meanwhile.
            if m.webrtc_hdr_gate(
                &s,
                &mut hdr_fallback,
                raw_image.gpu.display_in_hdr(),
                enhancer.makes_hdr(&s, &runtime_config, runtime_revision, &raw_image),
                Instant::now(),
            )? {
                continue;
            }
            let frame_checks = checks_started.elapsed();
            // Check whether a format-changing enhancement transition (RTX HDR)
            // is pending before pacing, repeat deferral and backpressure.
            // RTX Video toggles preserve pixel format and swap via GPU fence
            // without tearing down the encoder.
            rebuild_encoder |=
                enhancer.will_change_format(&s, &runtime_config, runtime_revision, &raw_image);
            // Resolution changes or DXGI loss can recreate the capture device.
            // Check D3D11 device identity only here: an enhancer (RTX Video /
            // RTX HDR) can output an NT-handle shared texture from a non-shared
            // capture surface, so texture shareability is checked on the
            // post-enhancement `image` below.
            rebuild_encoder |= encoder
                .as_ref()
                .is_none_or(|encoder| !encoder.matches_capture_device(&raw_image));
            if compute_demotion.demoted() && compute_demotion.retry_due(Instant::now()) {
                rebuild_encoder = true;
                s.launch.warnings.clear("encoder_compute_recovery");
                tracing::info!(
                    client = %s.launch.client.name,
                    quiet_secs = COMPUTE_RETRY_QUIET.as_secs(),
                    "encoder conversion returns to the compute queue: no encoder failure since it moved to the graphics queue"
                );
            }
            if rebuild_encoder {
                pacer.reset_source_phase();
            }
            // A reopen can change the backend, e.g. to WGC after the
            // driver's frame push failed; the cached value is read again
            // once the capture recovers.
            pacer.set_source_phase(source_phase);
            if arrival_pacing {
                // Another window's update next to the focus window's
                // picture is no update of the source: learned as one, a
                // window composed at 240 Hz beside a 60 Hz game could
                // move the phase onto its compositions, and each game
                // frame then waited for the next of them.
                if !pacing.extends_picture {
                    pacer.observe_source(raw_image.captured);
                }
                pacer.observe_source_rate(pacing.source_rate);
                pacer.observe_picture(pacing.picture_start, pacing.late_picture_interval);
                pacer.observe_extension(pacing.extends_picture);
            }
            let mut desktop_updated = last_image.is_none()
                || butterpollo_media_policy::capture_policy::desktop_changed(
                    raw_image.desktop_updated,
                    raw_image.origin,
                    submitted_origin,
                );
            // Use one interval for admission, repeat checks and the resend grid.
            let resend = rates.resend(still_desktop, Instant::now());
            let (admission_recovering, encoding, sending, encoding_limit) = match check_admission(
                &ctx,
                encoder,
                &mut recovery,
                &mut inline_sender,
                &mut pacer,
                &mut menu,
                latest,
                &capture_wake,
                &raw_image,
                desktop_updated,
                &last_image,
                &stream,
                resend.limited,
                resend.period,
                &pacing,
                arrival_pacing,
                rebuild_encoder,
                encoded_at,
                peer,
                capture_tick,
                &mut first_seen,
                &mut admission_trace,
            )? {
                Admission::Proceed {
                    recovering,
                    encoding,
                    sending,
                    encoding_limit,
                } => (recovering, encoding, sending, encoding_limit),
                Admission::Wait => continue,
            };
            if s.launch.role == Role::Stream && Instant::now() >= quit_scan_due {
                quit_scan_due = Instant::now() + Duration::from_secs(1);
                // The scan runs on its own thread; this reads its last result.
                if let Some((program, pid)) = quit_scan
                    .get_or_insert_with(butterpollo_win_graphics::foreground::Tracker::default)
                    .poll_process(&[], &raw_image.gpu.display)
                {
                    progress.mark(crate::stall_watch::Phase::AppTracking);
                    if !observe_foreground_game(&h, &s.launch.client.uuid, &program, pid) {
                        quit_scan_due = Instant::now() + QUIT_SCAN_RETRY;
                    }
                    progress.mark(crate::stall_watch::Phase::Picture);
                }
            }
            // The picture the encoder receives: enhanced where the
            // stream runs an enhancement, deferred past pacing and
            // backpressure so dropped or deferred frames run no NGX work.
            if let Some(tuned) = enhancer.tune(&h, &raw_image, &base_config) {
                runtime_config = tuned;
                runtime_revision = runtime_revision.wrapping_add(1);
            }
            if enhancer.will_change(&s, &runtime_config, runtime_revision, &raw_image) {
                // One-time NGX model/shader initialization can take >150 ms; mark
                // EncoderCreate so live toggles do not fire a false Phase::Picture stall.
                progress.mark(crate::stall_watch::Phase::EncoderCreate);
            }
            let (mut image, enhancement) =
                enhancer.apply(&s, &runtime_config, runtime_revision, raw_image.clone());
            if enhancement.refreshed {
                // Static-desktop repeats must encode the freshly toggled or
                // retuned texture instead of reusing the previous frame.
                last_image = None;
                desktop_updated = true;
            }
            if m.sync_hdr_state(
                &s,
                &mut stream,
                &raw_image,
                &prepared,
                enhancer.hdr_peak(&runtime_config).is_some(),
                encoder.is_none(),
                &mut hdr_fallback,
                Instant::now(),
            ) {
                rebuild_encoder = true;
                pacer.reset_source_phase();
                runtime_revision = runtime_revision.wrapping_add(1);
                applied_luminance = None;
            }
            if enhancement.requires_rebuild
                || (!rebuild_encoder
                    && encoder
                        .as_ref()
                        .is_none_or(|encoder| !encoder.accepts_gpu_device(&image)))
            {
                rebuild_encoder = true;
                pacer.reset_source_phase();
            }
            let rebuilt = rebuild_encoder;
            if rebuild_encoder {
                match rebuild_encoder_now(
                    self,
                    encoder,
                    &runtime_config,
                    runtime_revision,
                    &prepared,
                    &timer,
                    &progress,
                    latest,
                    &mut stream,
                    resolution_cap,
                    &mut switching,
                    &mut recovery,
                    &mut counted_failures,
                    &mut compute_demotion,
                    &mut converting_on_compute,
                    &mut nvenc_on_compute,
                    &inline_sender,
                    &mut focus,
                    &mut enhancer,
                    &mut pacer,
                    arrival_pacing,
                    &image,
                )? {
                    RebuildOutcome::Ready {
                        raw_image: fresh_raw,
                        image: fresh_img,
                        pacing: fresh_pacing,
                    } => {
                        // The rebuilt encoder has no earlier desktop to repeat.
                        desktop_updated = true;
                        raw_image = fresh_raw;
                        image = fresh_img;
                        pacing = fresh_pacing;
                        metadata_due = Instant::now();
                        rebuild_encoder = false;
                    }
                    RebuildOutcome::Continue => continue,
                }
            }
            let repeat_due = if !(vrr || resend.limited || arrival_pacing) {
                Instant::now() >= cadence.deadline()
            } else {
                let now = Instant::now();
                let repeat_deadline = if arrival_pacing {
                    let due = pacer.repeat_deadline(
                        encoded_at + resend.period,
                        raw_image.captured,
                        pacing.source_interval,
                    );
                    pacer.resend_at(due, now)
                } else {
                    encoded_at + resend.period
                };
                now >= repeat_deadline
            };
            let active = encoder
                .as_mut()
                .expect("a missing encoder is rebuilt above");
            let (output, begin, fresh, recovering, presented_captured, last_submitted, submitted) =
                match encode_frame(
                    self,
                    &runtime_config,
                    &runtime_config,
                    runtime_revision,
                    &prepared,
                    &progress,
                    latest,
                    &capture_wake,
                    &mut last_cursor_policy,
                    active,
                    &mut stream,
                    resolution_cap,
                    &mut switching,
                    &mut rebuild_encoder,
                    &mut applied_luminance,
                    &mut metadata_due,
                    &mut confirm_keyframe,
                    &mut menu,
                    &enhancer,
                    &mut focus,
                    focus_verify,
                    &mut pointer_left_out,
                    &mut pointer_warned,
                    backend,
                    &inline_sender,
                    &mut recovery,
                    &mut counted_failures,
                    &mut recovery_packetizer,
                    &mut fec_whole,
                    &mut fec_whole_due,
                    &mut checks,
                    frame_checks,
                    &mut timings,
                    &mut admission_trace,
                    &mut trace_attempt,
                    trace_send,
                    start,
                    first_seen,
                    &raw_image,
                    &image,
                    desktop_updated,
                    &last_image,
                    &pacing,
                    admission_recovering,
                    encoding,
                    sending,
                    encoding_limit,
                    rebuilt,
                    repeat_due,
                    peer,
                    period,
                )? {
                    EncodeStep::Encoded {
                        output,
                        begin,
                        fresh,
                        recovering,
                        presented_captured,
                        last_submitted,
                    } => (
                        output,
                        begin,
                        fresh,
                        recovering,
                        presented_captured,
                        last_submitted,
                        true,
                    ),
                    // Deliberately dropped (PyroWave's budget guard):
                    // consumed, never re-offered. It rides the Encoded tail
                    // below with `submitted = false` -- captured and pacing
                    // advance and the picture is marked seen, so attempts
                    // hold cadence and PyroWave's interval (hence its next
                    // budget) grows by a period each time -- but it counts
                    // neither as submitted nor as a claim, and no warp pass
                    // runs for a picture that never reached the client.
                    EncodeStep::Dropped {
                        output,
                        begin,
                        fresh,
                        recovering,
                    } => (
                        output,
                        begin,
                        fresh,
                        recovering,
                        image.captured,
                        None,
                        false,
                    ),
                    EncodeStep::Shed { output, begin } => {
                        // The encoder refused this picture (AMF queue full):
                        // the output drained during its wait still goes out,
                        // but nothing was submitted, so no claim is fabricated
                        // for it, the pipeline does not count it as submitted,
                        // and pacing credit is not spent. `last_image` stays
                        // on the last accepted picture, so this one is claimed
                        // fresh again -- next period at the earliest: the wait
                        // below keeps a still-full queue from spinning this
                        // loop on instant retries (the shed attempt's own
                        // queue wait is the only other brake).
                        first_seen = None;
                        let call_latency = begin.elapsed();
                        let send_context = send_ctx!(period, &runtime_config);
                        inline_sender.send_frames(
                            &send_context,
                            output,
                            peer,
                            call_latency,
                            latest,
                            capture_tick,
                        )?;
                        let retry_at = begin + period;
                        if Instant::now() < retry_at {
                            timer.until(retry_at);
                        }
                        continue;
                    }
                    EncodeStep::Skipped => {
                        // Record the cursor-only capture as seen so the next iteration enters
                        // the static repeat wait cleanly without advancing `encoded_at` or
                        // spending pacing credit (#195).
                        last_image = Some(Arc::downgrade(&raw_image));
                        first_seen = None;
                        // Drain ready outputs from an async encoder so a real desktop frame still
                        // in flight is never stranded during continuous mouse motion.
                        if encoder.as_ref().is_some_and(|e| recovery.pending(e)) {
                            let poll_tick = Instant::now();
                            let output =
                                recovery.collect(encoder, &s.launch.warnings, Instant::now)?;
                            let send_context = send_ctx!(period, &runtime_config);
                            inline_sender.send_frames(
                                &send_context,
                                output,
                                peer,
                                Duration::ZERO,
                                latest,
                                poll_tick,
                            )?;
                        }
                        continue;
                    }
                    EncodeStep::Continue => continue,
                };
            if rebuilt && let Some((from, started)) = switching.take() {
                timings.on_mode_switched(s, from, started, &stream, &image);
            }
            let call_latency = begin.elapsed();
            let (slot, pictures, captures) = latest.frame_counts();
            let (pictures, captures) = pipeline_follow.advance(slot, pictures, captures);
            s.stats.pipeline.captured(pictures, captures);
            // A deliberately dropped picture (PyroWave's budget guard) was
            // captured and consumed but not submitted: no count, no claim.
            if submitted {
                submitted_origin = raw_image.origin;
                // Cursor-only captures have new timestamps even when the device
                // draws the pointer separately and the desktop pixels are unchanged.
                if fresh && let Some(still) = &mut still_desktop {
                    still.submitted(raw_image.captured, desktop_updated, !pointer_left_out);
                }
                s.stats.pipeline.submitted(!fresh);
            }
            if fresh && submitted {
                claims
                    .borrow_mut()
                    .push(butterpollo_media_policy::performance::Claim {
                        key: presented_captured,
                        presented: image.captured,
                        detected: image.detected,
                        acquired: image.acquired,
                        published: image.published,
                        claimed: begin,
                        submitted: last_submitted.filter(|at| *at >= begin).unwrap_or(begin),
                        ready: begin,
                    });
            }
            advance_pacing(
                s,
                latest,
                &capture_wake,
                &mut pacer,
                &mut cadence,
                &mut phase_locked,
                &mut grid_period,
                &mut encoded_at,
                begin,
                period,
                resend.period,
                arrival_pacing,
                config::phase_lock_enabled(&runtime_config),
                fresh,
                (fresh && raw_image.desktop_updated).then_some(raw_image.acquired),
                fresh.then_some((image.captured, raw_image.desktop_updated)),
                recovering,
                &pacing,
                raw_image.gpu.refresh_hz(),
            );
            last_image = Some(Arc::downgrade(&raw_image));
            // An allocation can later reuse this image's address;
            // its trace observation belongs only to this submission.
            first_seen = None;
            let send_context = send_ctx!(period, &runtime_config);
            inline_sender.send_frames(
                &send_context,
                output,
                peer,
                call_latency,
                latest,
                capture_tick,
            )?;
            // After the frame went out, off its path: Frame Warp's passes. Use `raw_image` rather
            // than RTX-enhanced `image` so Frame Warp does not wait on RTX D3D11 fences or silently
            // skip when RTX Video falls back to a non-shared surface pool. A dropped picture
            // never reached the client, so no warp pass runs for it.
            if submitted {
                frame_warp.frame(h, s, &raw_image, fresh, (stream.width, stream.height));
            }
        }
        Ok(())
    }
}

/// Releases the encoder, held GPU frames/passes, and capture generation so Windows can recreate
/// the capture device cleanly even while waiting on a video peer.
#[allow(clippy::too_many_arguments)]
fn release_capture_resources(
    encoder: &mut Option<Encoder>,
    last_image: &mut Option<std::sync::Weak<GpuImage>>,
    enhancer: &mut crate::nvidia_enhance::Enhancer,
    frame_warp: &mut crate::stream::frame_warp::VideoFrameWarp,
    pacer: &mut butterpollo_media_policy::stream_policy::Pacer,
    cadence: &mut butterpollo_media_policy::stream_policy::Cadence,
    s: &Session,
    latest: &Arc<Source>,
    capture_wake: &Arc<capture::Consumer>,
    backend_due: &mut bool,
) {
    if let Some(released) = encoder.take() {
        tracing::info!(
            client = %s.launch.client.name,
            in_flight = released.backlog(),
            "releasing the encoder while the capture recovers"
        );
        drop(released);
    }
    *last_image = None;
    enhancer.reset();
    frame_warp.reset();
    pacer.reset_source_phase();
    cadence.reset_phase();
    latest.release_generation(capture_wake);
    *backend_due = true;
}

fn recovery_or_menu_pending(
    s: &Session,
    menu: &mut crate::couch_menu::VideoOverlay,
    target: [u32; 2],
) -> bool {
    menu.poll(&s.couch_menu, target);
    menu.dirty
        || s.idr.load(Ordering::Acquire)
        || s.dvr.keyframe_pending()
        || s.client_cursor.needs_frame()
        || s.invalidation.lock().unwrap().is_some()
}

/// Consumes the image returned by `wait_for_capture_or_recovery`, dropping its
/// `Arc` before reading the atomic `(image, PacingSnapshot)` pair so a capture
/// recovery clearing `latest` in between can never leave a GPU image reference
/// alive when `release_capture_resources` acknowledges the generation reset.
fn pair_waited_capture<T>(
    latest: &capture::Latest<T>,
    waited: Option<Arc<T>>,
) -> Result<Option<(Arc<T>, capture::PacingSnapshot)>> {
    match waited {
        Some(waited) => {
            drop(waited);
            latest.current_with_pacing()
        }
        None => Ok(None),
    }
}

/// Waits for a newer captured picture, pending encoder output, or recovery/menu
/// wake without bouncing on `wait_for_frame_or` when `current` is still live
/// or sleeping past an already-consumed `capture_wake` for IDR/menu updates.
#[allow(clippy::too_many_arguments)]
fn wait_for_capture_or_recovery<T, E: EncoderOutput>(
    s: &Session,
    menu: &mut crate::couch_menu::VideoOverlay,
    target: [u32; 2],
    encoder: &mut Option<E>,
    recovery: &mut EncoderRecovery,
    latest: &capture::Latest<T>,
    timer: &butterpollo_win_graphics::timing::Timer,
    capture_wake: &Consumer,
    last_image: &Option<std::sync::Weak<T>>,
    capture_deadline: Instant,
    mut send_output: impl FnMut(Vec<butterpollo_win_graphics::encoder::Encoded>, Instant) -> Result<()>,
) -> Result<Option<Arc<T>>> {
    loop {
        // Finished encoder output otherwise waits until the next frame's encode
        // or an admission poll collects it, quantizing its send to the frame
        // period. While no newer picture than the claimed one is current, wait
        // on the encoder's output event too: waking on encode completion
        // collects and sends it here, then re-waits for the capture.
        let output = match encoder.as_ref() {
            Some(active) if recovery.pending(active) => {
                output_wait(Some(active), Instant::now(), capture_deadline).1
            }
            _ => None,
        };
        let claimed = last_image.as_ref().and_then(|held| held.upgrade());
        match (output, claimed) {
            (Some(event), Some(current)) => {
                if recovery_or_menu_pending(s, menu, target) {
                    break Ok(Some(current));
                }
                latest.wait_if_current_or(
                    timer,
                    capture_wake,
                    &current,
                    capture_deadline,
                    Some(event),
                )?;
                match latest.current()? {
                    None => {
                        break latest.wait_for_frame_or(
                            timer,
                            capture_wake,
                            capture_deadline,
                            Some(event),
                        );
                    }
                    Some(newest) if !Arc::ptr_eq(&newest, &current) => {
                        break Ok(Some(newest));
                    }
                    Some(newest) if Instant::now() >= capture_deadline => {
                        break Ok(Some(newest));
                    }
                    Some(_) => {
                        let poll_tick = Instant::now();
                        let output = recovery.collect(encoder, &s.launch.warnings, Instant::now)?;
                        // A joined slice, a scene-cut replacement or a busy
                        // NVENC lock can consume a wake without yielding bytes.
                        // Resume the encoder's event or timed poll even when
                        // the desktop stays still for the rest of this period.
                        let idle = output.is_empty()
                            && !encoder.as_ref().is_some_and(EncoderOutput::output_held);
                        send_output(output, poll_tick)?;
                        if recovery_or_menu_pending(s, menu, target) {
                            break latest.current();
                        }
                        if idle {
                            // The event woke us with nothing ready to collect; keep
                            // waiting while `current` stays newest without `event` so
                            // we neither spin nor bounce through `wait_for_frame_or`.
                            latest.wait_if_current_or(
                                timer,
                                capture_wake,
                                &current,
                                capture_deadline,
                                None,
                            )?;
                            break match latest.current()? {
                                None => latest.wait_for_frame_or(
                                    timer,
                                    capture_wake,
                                    capture_deadline,
                                    None,
                                ),
                                Some(newest) => Ok(Some(newest)),
                            };
                        }
                    }
                }
            }
            (output, _) => {
                break latest.wait_for_frame_or(timer, capture_wake, capture_deadline, output);
            }
        }
    }
}

/// Clears stale encoder stall timing and drains one batch of completed in-flight
/// encoder outputs before parking a PC-owned guest room with zero viewers.
/// Returns `true` while more in-flight output or a newly detected device loss
/// still needs another pass before sleeping the full park interval.
fn drain_encoder_before_park<E: EncoderOutput>(
    encoder: &mut Option<E>,
    recovery: &mut EncoderRecovery,
    warnings: &butterpollo_session::session::Warnings,
    claims: &std::cell::RefCell<butterpollo_media_policy::performance::Claims>,
) -> Result<bool> {
    recovery.full_backlog = None;
    if !encoder.as_ref().is_some_and(EncoderOutput::pending) {
        return Ok(false);
    }
    let drained = recovery.collect(encoder, warnings, Instant::now)?;
    for frame in drained {
        let _ = claims.borrow_mut().take(frame.presentation, frame.ready_at);
    }
    Ok(recovery.device_loss.is_some() || encoder.as_ref().is_some_and(EncoderOutput::pending))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakePendingEncoder {
        outputs: std::collections::VecDeque<Vec<butterpollo_win_graphics::encoder::Encoded>>,
        pending_count: usize,
        event: Option<Arc<butterpollo_win_graphics::timing::Signal>>,
    }

    impl EncoderOutput for FakePendingEncoder {
        fn poll(&mut self) -> Result<Vec<butterpollo_win_graphics::encoder::Encoded>> {
            let batch = self.outputs.pop_front().unwrap_or_default();
            self.pending_count = self.pending_count.saturating_sub(batch.len());
            Ok(batch)
        }
        fn pending(&self) -> bool {
            self.pending_count > 0
        }
        fn backlog(&self) -> usize {
            self.pending_count
        }
        fn backlog_limit(&self) -> usize {
            4
        }
        fn log_stall(&self) {}
        fn output_event(&self) -> Option<&butterpollo_win_graphics::timing::Signal> {
            self.event.as_deref()
        }
        fn output_held(&self) -> bool {
            // An empty batch before another scripted batch models a held slice.
            !self.outputs.is_empty()
        }
    }

    #[test]
    fn admission_capture_wait_drains_joined_slices_without_another_capture() -> Result<()> {
        let fixture = crate::state::test_support::Fixture::new();
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        session.idr.store(false, Ordering::Release);
        let latest = capture::Latest::new();
        let image = Arc::new(7u8);
        latest.publish_captured(image.clone(), Instant::now())?;
        let wake = latest.subscribe(std::sync::Weak::new())?;
        let signal = Arc::new(butterpollo_win_graphics::timing::Signal::new()?);
        signal.set()?;
        // All three slices belong to a keyframe. Each next slice is ready
        // by the time the video thread returns to its wait.
        let mut encoder = Some(FakePendingEncoder {
            outputs: std::collections::VecDeque::from([
                vec![],
                vec![],
                vec![crate::stream::encoder_tests::frame(true)],
            ]),
            pending_count: 1,
            event: Some(signal),
        });
        let mut sent = 0;
        let got = wait_for_capture_or_recovery(
            &session,
            &mut crate::couch_menu::VideoOverlay::default(),
            [3840, 2160],
            &mut encoder,
            &mut EncoderRecovery::default(),
            &latest,
            &butterpollo_win_graphics::timing::Timer::new()?,
            &wake,
            &Some(Arc::downgrade(&image)),
            Instant::now() + Duration::from_millis(200),
            |batch, _| {
                sent += batch.len();
                Ok(())
            },
        )?;
        assert!(Arc::ptr_eq(&got.unwrap(), &image));
        assert_eq!(sent, 1, "the encoder completed before the next capture");
        Ok(())
    }

    #[test]
    fn drain_encoder_before_park_clears_full_backlog_and_drains_in_flight_frames() {
        let warnings = butterpollo_session::session::Warnings::default();
        let claims =
            std::cell::RefCell::new(butterpollo_media_policy::performance::Claims::default());
        let stale_since = Instant::now() - Duration::from_secs(10);
        let mut recovery = EncoderRecovery {
            full_backlog: Some(encoder_backlog::StallTimer::new(stale_since)),
            ..Default::default()
        };
        let t1 = Instant::now();
        let t2 = t1 + Duration::from_millis(16);
        let mut encoder = Some(FakePendingEncoder {
            outputs: std::collections::VecDeque::from([
                vec![butterpollo_win_graphics::encoder::Encoded {
                    bytes: vec![1, 2, 3],
                    framing: None,
                    unit: butterpollo_win_graphics::encoder::Unit::Whole,
                    idr: true,
                    after_invalidation: false,
                    ltr_marked: false,
                    frame_cap_bytes: None,
                    reencoded: false,
                    frame_cap_target: None,
                    latency: None,
                    ready_at: None,
                    presentation: Some(t1),
                }],
                vec![butterpollo_win_graphics::encoder::Encoded {
                    bytes: vec![4, 5, 6],
                    framing: None,
                    unit: butterpollo_win_graphics::encoder::Unit::Whole,
                    idr: false,
                    after_invalidation: false,
                    ltr_marked: false,
                    frame_cap_bytes: None,
                    reencoded: false,
                    frame_cap_target: None,
                    latency: None,
                    ready_at: None,
                    presentation: Some(t2),
                }],
            ]),
            pending_count: 2,
            event: None,
        });

        // First pass clears stale full_backlog, drains frame 1, and reports more pending.
        assert!(
            drain_encoder_before_park(&mut encoder, &mut recovery, &warnings, &claims).unwrap()
        );
        assert!(recovery.full_backlog.is_none());
        assert_eq!(encoder.as_ref().unwrap().pending_count, 1);

        // Second pass drains frame 2 and leaves the encoder completely idle.
        assert!(
            !drain_encoder_before_park(&mut encoder, &mut recovery, &warnings, &claims).unwrap()
        );
        assert!(recovery.full_backlog.is_none());
        assert!(!encoder.as_ref().unwrap().pending());

        // Even with nothing pending, a stale full_backlog is cleared before parking.
        recovery.full_backlog = Some(encoder_backlog::StallTimer::new(stale_since));
        assert!(
            !drain_encoder_before_park(&mut encoder, &mut recovery, &warnings, &claims).unwrap()
        );
        assert!(recovery.full_backlog.is_none());
    }

    #[test]
    fn admission_capture_wait_avoids_spurious_bounce_and_serves_recovery_without_delay()
    -> Result<()> {
        let fixture = crate::state::test_support::Fixture::new();
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        session.idr.store(false, Ordering::Release);
        let latest = capture::Latest::<u8>::new();
        let image = Arc::new(7u8);
        latest.publish_captured(image.clone(), Instant::now())?;
        let wake = latest.subscribe(std::sync::Weak::new())?;
        wake.wake_on_recovery(&session);
        let last_image = Some(Arc::downgrade(&image));
        let timer = butterpollo_win_graphics::timing::Timer::new()?;
        let mut menu = crate::couch_menu::VideoOverlay::default();
        let mut recovery = EncoderRecovery::default();

        // 1. Spurious encoder output signal (`idle == true`) while `current` is still live
        // must keep waiting until `capture_deadline` rather than bouncing immediately.
        let signal = Arc::new(butterpollo_win_graphics::timing::Signal::new()?);
        signal.set()?;
        let mut idle_encoder = Some(FakePendingEncoder {
            outputs: std::collections::VecDeque::new(),
            pending_count: 1,
            event: Some(signal),
        });
        let started = Instant::now();
        let deadline = started + Duration::from_millis(20);
        let got = wait_for_capture_or_recovery(
            &session,
            &mut menu,
            [1920, 1080],
            &mut idle_encoder,
            &mut recovery,
            &latest,
            &timer,
            &wake,
            &last_image,
            deadline,
            |_, _| Ok(()),
        )?;
        assert!(Arc::ptr_eq(&got.unwrap(), &image));
        assert!(
            started.elapsed() >= Duration::from_millis(12),
            "spurious output wake bounced early in {:?}",
            started.elapsed()
        );

        // 2. Output event wakes wait, 1 of 2 pending frames drains (`idle == false`), and
        // `request_idr()` fires before re-wait: must break immediately instead of sleeping
        // past the consumed `capture_wake` up to `capture_deadline`.
        let out_signal = Arc::new(butterpollo_win_graphics::timing::Signal::new()?);
        out_signal.set()?;
        let mut busy_encoder = Some(FakePendingEncoder {
            outputs: std::collections::VecDeque::from([vec![
                butterpollo_win_graphics::encoder::Encoded {
                    bytes: vec![1, 2, 3],
                    framing: None,
                    unit: butterpollo_win_graphics::encoder::Unit::Whole,
                    idr: false,
                    after_invalidation: false,
                    ltr_marked: false,
                    frame_cap_bytes: None,
                    reencoded: false,
                    frame_cap_target: None,
                    latency: None,
                    ready_at: None,
                    presentation: None,
                },
            ]]),
            pending_count: 2,
            event: Some(out_signal),
        });
        // Far enough that returning before it can only be the pending IDR's doing.
        let started = Instant::now();
        let far = started + Duration::from_secs(30);
        let mut drained = 0usize;
        let got = wait_for_capture_or_recovery(
            &session,
            &mut menu,
            [1920, 1080],
            &mut busy_encoder,
            &mut recovery,
            &latest,
            &timer,
            &wake,
            &last_image,
            far,
            |batch, _| {
                drained += batch.len();
                session.request_idr();
                Ok(())
            },
        )?;
        assert!(Arc::ptr_eq(&got.unwrap(), &image));
        assert_eq!(drained, 1);
        assert!(
            Instant::now() < far,
            "pending IDR stalled until the capture deadline: {:?}",
            started.elapsed()
        );
        // Second call with `idr` still set (after `capture_wake` was already consumed)
        // breaks immediately at the top without waiting for `capture_deadline`.
        let far = Instant::now() + Duration::from_secs(30);
        let got = wait_for_capture_or_recovery(
            &session,
            &mut menu,
            [1920, 1080],
            &mut busy_encoder,
            &mut recovery,
            &latest,
            &timer,
            &wake,
            &last_image,
            far,
            |_, _| Ok(()),
        )?;
        assert!(Arc::ptr_eq(&got.unwrap(), &image));
        assert!(Instant::now() < far);
        Ok(())
    }

    #[test]
    fn pair_waited_capture_drops_waited_image_before_recovery_release() -> Result<()> {
        let latest = capture::Latest::new();
        let wake = latest.subscribe(std::sync::Weak::new())?;
        let start = Instant::now();
        let ms = |at: u64| start + Duration::from_millis(at);
        let waited_image = Arc::new(1u8);
        let old = Arc::downgrade(&waited_image);
        latest.publish_captured(waited_image, ms(0))?;
        let waited = latest.current()?;
        // Capture recovery clears `latest` between the wait and the paired read.
        latest.begin_recovery()?;
        let paired = pair_waited_capture(&latest, waited)?;
        assert!(paired.is_none());
        // The waited `Arc` must already be released before acknowledging the generation.
        assert!(
            old.upgrade().is_none(),
            "waited GPU image was still alive when capture recovery acknowledged release"
        );
        latest.release_generation(&wake);
        assert!(latest.consumers_released());

        // When a newer picture publishes between the wait and the paired read, the paired
        // read returns the newer image with its own matching pacing snapshot.
        for frame in 0..40u8 {
            latest.publish_focus(Arc::new(frame + 10), ms(16 * u64::from(frame)), Some(true))?;
        }
        let first = Arc::new(100u8);
        latest.publish_focus(first.clone(), ms(640), Some(true))?;
        let waited = latest.current()?;
        assert!(Arc::ptr_eq(waited.as_ref().unwrap(), &first));
        let newer = Arc::new(101u8);
        latest.publish_focus(newer.clone(), ms(648), Some(false))?;
        let (paired_image, paired_pacing) =
            pair_waited_capture(&latest, waited)?.expect("paired newer image");
        assert!(Arc::ptr_eq(&paired_image, &newer));
        assert!(paired_pacing.extends_picture);
        assert_eq!(paired_pacing.picture_start, Some(ms(640)));
        Ok(())
    }
}
