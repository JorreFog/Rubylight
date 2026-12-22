//! Mid-stream reconfigure requests, encoder rebuild and compute-demotion policy, frame-cap
//! sizing, and encode-error recovery for the video session loop.

use super::super::*;
use super::inline_send::InlineSender;

/// Applies a pending client reconfigure request (`0x5532` / `0x553C`) if due.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_pending_reconfigure(
    thread: &SessionThread<'_>,
    runtime_config: &Config,
    prepared: &Arc<crate::display_session::Ready>,
    stream: &mut butterpollo_media_policy::rtsp::Negotiated,
    resolution_cap: Option<(u32, u32)>,
    switching: &mut Option<(butterpollo_media_policy::reconfigure::Mode, Instant)>,
    rebuild_encoder: &mut bool,
) {
    let s = thread.s;
    let requested = {
        let mut reconfigure = s.reconfigure.lock().unwrap();
        let requested = reconfigure.take_due(Instant::now());
        if let Some(to) = requested {
            s.rate_changes.taken(to);
        }
        requested
    };
    let Some(to) = requested else { return };
    let from = butterpollo_media_policy::reconfigure::Mode::of(stream);
    let enabled = true;
    match butterpollo_media_policy::reconfigure::refusal(stream, enabled) {
        Some(reason) => {
            refuse_switch(
                s,
                from,
                butterpollo_media_policy::reconfigure::Mode::applied(stream),
                butterpollo_media_policy::rate_change::refusal_reason(enabled),
            );
            tracing::info!(
                client = %s.launch.client.name,
                from = %from,
                to = %to,
                reason,
                "reconfigure refused"
            );
        }
        None => {
            tracing::info!(
                client = %s.launch.client.name,
                from = %from,
                to = %to,
                "reconfigure requested"
            );
            to.apply_to(stream, resolution_cap);
            report_stream_resolution_cap(stream, resolution_cap, &s.launch.warnings);
            if (to.width, to.height) != (from.width, from.height) {
                thread.follow_size(prepared, stream.display_size());
            }
            if to.fps_millihz != from.fps_millihz {
                follow_rate_change(thread, runtime_config, prepared, stream);
            }
            s.rebuild_link_rate(
                stream,
                runtime_config.link_rate_adaptation(),
                max_bitrate_kbps(s, runtime_config),
            );
            rebuild_congestion(s, stream, runtime_config);
            s.set_applied_mode(butterpollo_media_policy::reconfigure::Mode::applied(stream));
            switching.get_or_insert((from, Instant::now()));
            *rebuild_encoder = true;
        }
    }
}

/// Rolls back a mid-stream mode switch when the encoder fails to create or encode at the
/// requested mode.
#[allow(clippy::too_many_arguments)]
pub(super) fn rollback_mode_switch(
    thread: &SessionThread<'_>,
    c: &Config,
    prepared: &Arc<crate::display_session::Ready>,
    stream: &mut butterpollo_media_policy::rtsp::Negotiated,
    resolution_cap: Option<(u32, u32)>,
    from: butterpollo_media_policy::reconfigure::Mode,
    error: &anyhow::Error,
    message: &'static str,
) {
    let s = thread.s;
    let to = butterpollo_media_policy::reconfigure::Mode::of(stream);
    from.apply_to(stream, resolution_cap);
    report_stream_resolution_cap(stream, resolution_cap, &s.launch.warnings);
    // The link rate, and the display or co-op window, were
    // already set for the refused mode.
    s.rebuild_link_rate(stream, c.link_rate_adaptation(), max_bitrate_kbps(s, c));
    rebuild_congestion(s, stream, c);
    if (to.width, to.height) != (from.width, from.height) {
        thread.follow_size(prepared, stream.display_size());
    }
    if to.fps_millihz != from.fps_millihz {
        follow_rate_change(thread, c, prepared, stream);
    }
    refuse_switch(
        s,
        from,
        butterpollo_media_policy::reconfigure::Mode::applied(stream),
        butterpollo_media_policy::rate_change::Reason::EncoderFailed,
    );
    tracing::info!(
        client = %s.launch.client.name,
        from = %from,
        to = %to,
        error = %format!("{error:#}"),
        "{message}"
    );
}

/// Re-resolves frame-limiter policy, retargets the active RTSS lease, and retimes an owned
/// virtual display off the encode thread when a live reconfigure changes the stream FPS.
fn follow_rate_change(
    thread: &SessionThread<'_>,
    runtime_config: &Config,
    prepared: &Arc<crate::display_session::Ready>,
    stream: &butterpollo_media_policy::rtsp::Negotiated,
) {
    use butterpollo_media_policy::framegen::{Policy, Rate};

    let s = thread.s;
    if s.launch.nucleus.is_some() || prepared.is_game_window() {
        return;
    }
    let app = crate::stream::launch_app(thread.h, &s.launch);
    if let Err(error) = prepared.follow_settings(app.as_ref(), &s.launch, stream, runtime_config) {
        tracing::warn!(
            client = %s.launch.client.name,
            error = %format!("{error:#}"),
            "could not refresh display session settings after live FPS change"
        );
    }

    let output = prepared.prepared_display_target().0;
    let is_virtual = !output.is_empty()
        && butterpollo_win_display::display::monitors()
            .ok()
            .and_then(|monitors| monitors.into_iter().find(|m| m.matches(&output)))
            .is_some_and(|m| m.is_rubylight());

    let option = |key: &str| {
        app.as_ref()
            .and_then(|a| a.extra.get(key))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let generation = option("frame-generation-mode")
        .or_else(|| option("frame-generation-provider"))
        .unwrap_or("none");
    let generation_enabled = if option("frame-generation-mode").is_some() {
        butterpollo_media_policy::framegen::generation_provider(generation) != "none"
    } else {
        app.as_ref().is_some_and(|a| {
            [
                "frame-generation-enabled",
                "gen1-framegen-fix",
                "gen2-framegen-fix",
                "frame-generation-capture-fix",
            ]
            .iter()
            .any(|key| crate::process::app_bool(a, key, false))
        })
    };
    let device_mode = s
        .launch
        .client
        .extra
        .get("display_mode")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .and_then(butterpollo_media_policy::display_policy::parse_display_mode);
    let Ok(mut framegen) = Policy::resolve(
        runtime_config,
        crate::stream::client_refresh::current_game_rate(thread.h, s, stream),
        is_virtual,
        generation,
        generation_enabled,
    ) else {
        return;
    };
    if let Some((_, _, rate)) = device_mode {
        framegen.display_rate = butterpollo_media_policy::framegen::display_rate(
            rate,
            is_virtual,
            butterpollo_media_policy::framegen::virtual_refresh(runtime_config),
        );
    }
    framegen = framegen.with_vrr(
        runtime_config,
        is_virtual,
        stream.vrr_low_latency || s.launch.vrr_requested,
    );
    if let Some(limit) = app
        .as_ref()
        .and_then(|a| serde_json::to_value(a).ok())
        .and_then(|a| {
            butterpollo_media_policy::lossless::options(
                &a,
                runtime_config,
                f64::from(stream.fps_millihz()) / 1000.,
            )
        })
        .and_then(|options| options.frame_limit)
    {
        framegen.rate = Rate(limit.saturating_mul(1000).min(1_000_000));
        framegen.enabled = true;
        framegen.follows_display = false;
    }
    let provider = butterpollo_win_io::limiter::provider_usable(runtime_config);
    framegen = framegen.with_provider_available(provider);
    if framegen.enabled {
        #[cfg(not(any(test, feature = "test-support")))]
        let nvidia = butterpollo_win_graphics::capture::stream_gpu_vendor(runtime_config)
            .is_some_and(butterpollo_media_policy::encoder_gpu::is_nvidia);
        #[cfg(any(test, feature = "test-support"))]
        let nvidia = false;
        framegen = framegen.for_gpu(nvidia);
    }

    *s.launch.limiter_policy.lock().unwrap() = Some(framegen.clone());
    let h = thread.h.clone();
    butterpollo_win_io::limiter::retarget_rate(runtime_config, &framegen, move || {
        crate::runtime::refresh_limiter_warnings(&h);
    });

    if is_virtual && !prepared.has_monitor_override() && prepared.active_streams() <= 1 {
        let (width, height) = stream.display_size();
        let request = butterpollo_media_policy::display_policy::display_request_rate(
            runtime_config,
            width,
            height,
            framegen.display_rate,
            stream.hdr,
            true,
        )
        .ok();
        let target_rate = if device_mode.is_some() {
            framegen.display_rate
        } else {
            request
                .as_ref()
                .and_then(|request| request.refresh)
                .map_or(framegen.display_rate, Rate)
        };
        let requested_hdr = request.and_then(|request| request.hdr);
        let gen_token = prepared.next_live_retime_gen();
        let display = Arc::clone(prepared);
        let stream_rate = stream.fps_millihz();
        let client_name = s.launch.client.name.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("retime-display".into())
            .spawn(move || {
                if display.live_retime_gen() != gen_token {
                    return;
                }
                let applied = butterpollo_win_io::input::on_input_desktop(|| {
                    display.retime_virtual_live(target_rate, stream_rate, requested_hdr)
                });
                if applied.is_none() {
                    tracing::warn!(
                        client = %client_name,
                        output = %output,
                        rate = ?target_rate.rational(),
                        "virtual display refresh could not follow live FPS change"
                    );
                }
            })
        {
            tracing::warn!(%error, "could not spawn virtual display retime thread");
        }
    }
}

/// Gives the stream's display the HDR state it needs when RTX HDR is turned on or off during the
/// stream (#208): RTX HDR reads an SDR picture, and without it the display shows HDR itself.
#[derive(Default)]
pub(super) struct RtxHdrDisplay {
    /// The display was asked for SDR during this stream, for RTX HDR.
    lent: bool,
}

impl RtxHdrDisplay {
    /// The settings went from `before` to `after`.
    pub(super) fn follow(
        &mut self,
        thread: &SessionThread<'_>,
        before: &Config,
        after: &Config,
        prepared: &Arc<crate::display_session::Ready>,
        enhancer: &crate::nvidia_enhance::Enhancer,
    ) {
        let s = thread.s;
        let Some(requested) = prepared.rtx_hdr_change(before, after, s.config.hdr) else {
            return;
        };
        let browser = s.launch.transport == butterpollo_session::session::Transport::WebRtc;
        let on = butterpollo_media_policy::nvidia_enhance::rtx_hdr_runs(after);
        if self.follows(on, browser, enhancer.rtx_hdr_usable()) {
            switch_display_hdr(s, prepared, requested);
        }
    }

    /// Whether the display changes when RTX HDR is turned `on` or off. `usable` says whether RTX
    /// HDR can make this capture's pictures.
    fn follows(&mut self, on: bool, browser: bool, usable: bool) -> bool {
        // A browser stream has no SDR to fall back to: it ends when its display is out of HDR for
        // two seconds. It keeps the display it has, and its card says why RTX HDR does not run.
        let follows = !browser && (usable || !on);
        self.lent = follows && on;
        follows
    }

    /// RTX HDR failed after the display went to SDR for it: the display shows HDR itself again, so
    /// the stream goes on as it was before RTX HDR was turned on.
    pub(super) fn take_back(
        &mut self,
        thread: &SessionThread<'_>,
        config: &Config,
        prepared: &Arc<crate::display_session::Ready>,
        enhancer: &crate::nvidia_enhance::Enhancer,
    ) {
        if !self.lent || enhancer.rtx_hdr_usable() {
            return;
        }
        self.lent = false;
        let mut without = config.clone();
        without.values.insert("rtx_hdr".into(), "false".into());
        if let Some(requested) = prepared.rtx_hdr_change(config, &without, thread.s.config.hdr) {
            tracing::info!(client = %thread.s.launch.client.name, "RTX HDR does not run; the display goes back to its own HDR");
            switch_display_hdr(thread.s, prepared, requested);
        }
    }
}

/// Changes the HDR state of the stream's display off the encode thread.
fn switch_display_hdr(
    s: &Arc<Session>,
    prepared: &Arc<crate::display_session::Ready>,
    requested: Option<bool>,
) {
    let generation = prepared.next_live_hdr_gen();
    // Not `display`: in a tracing macro that names tracing's own function.
    let ready = Arc::clone(prepared);
    let client = s.launch.client.name.clone();
    let spawned = std::thread::Builder::new()
        .name("switch-display-hdr".into())
        .spawn(move || {
            let switched = butterpollo_win_io::input::on_input_desktop(|| {
                ready.switch_hdr_live(generation, requested)
            });
            match switched {
                Ok(Some(true) | None) => {}
                Ok(Some(false)) => tracing::warn!(client = %client, output = %ready.output(), ?requested, "RTX HDR was switched, but the display keeps its HDR state"),
                Err(error) => tracing::warn!(client = %client, output = %ready.output(), ?requested, error = %format!("{error:#}"), "the display could not follow RTX HDR"),
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not start the thread that switches the display's HDR");
    }
}

/// Outcome of attempting to rebuild the encoder inside the session loop.
pub(super) enum RebuildOutcome {
    /// Encoder rebuilt and a fresh image matching it is ready to encode.
    Ready {
        raw_image: Arc<GpuImage>,
        image: Arc<GpuImage>,
        pacing: capture::PacingSnapshot,
    },
    /// Caller should `continue` to the next loop iteration (retry or wait for frame).
    Continue,
}

fn apply_runtime_compute_fallback(
    compute_fell_back: bool,
    compute_demotion: &mut ComputeDemotion,
    at: Instant,
) -> bool {
    if compute_fell_back && !compute_demotion.sticky() {
        compute_demotion.demote_sticky(at);
        true
    } else {
        false
    }
}

/// Pause before retrying a failed encoder recreation in one recovery
/// episode: 100 ms initially, doubling each second of the episode and
/// capped at 1 s, so a 20 s [`ENCODER_RECOVERY`] window asks for the
/// encoder tens of times, not hundreds. Keyed to the episode start
/// [`EncoderRecovery::record_failure`] returns, so the next episode (after
/// a produced frame cleared `failing`) starts again at 100 ms.
fn encoder_retry_delay(elapsed: Duration) -> Duration {
    let doublings = elapsed.as_secs().min(4) as u32;
    Duration::from_millis((100u64 << doublings).min(1_000))
}

/// Rebuilds the encoder with compute-demotion and VPE-fallback tuning, refreshing `image`
/// after creation.
#[allow(clippy::too_many_arguments)]
pub(super) fn rebuild_encoder_now(
    thread: &SessionThread<'_>,
    encoder: &mut Option<Encoder>,
    runtime_config: &Config,
    runtime_revision: u64,
    prepared: &Arc<crate::display_session::Ready>,
    timer: &butterpollo_win_graphics::timing::Timer,
    progress: &crate::stall_watch::Progress,
    latest: &Source,
    stream: &mut butterpollo_media_policy::rtsp::Negotiated,
    resolution_cap: Option<(u32, u32)>,
    switching: &mut Option<(butterpollo_media_policy::reconfigure::Mode, Instant)>,
    recovery: &mut EncoderRecovery,
    counted_failures: &mut CountedFailures,
    compute_demotion: &mut ComputeDemotion,
    converting_on_compute: &mut bool,
    nvenc_on_compute: &mut bool,
    inline_sender: &InlineSender,
    focus: &mut crate::stream_focus::Focus,
    enhancer: &mut crate::nvidia_enhance::Enhancer,
    pacer: &mut butterpollo_media_policy::stream_policy::Pacer,
    arrival_pacing: bool,
    image: &Arc<GpuImage>,
) -> Result<RebuildOutcome> {
    let s = thread.s;
    let fell_back_from_compute = recovery.take_compute_fell_back()
        || encoder.as_ref().is_some_and(Encoder::compute_fell_back);
    *encoder = None;
    if apply_runtime_compute_fallback(fell_back_from_compute, compute_demotion, Instant::now()) {
        tracing::warn!(
            client = %s.launch.client.name,
            "NVENC's D3D12 compute path fell back during encoding; keeping the graphics queue for this stream"
        );
    }
    // Failures while compute converted can move conversion
    // to the graphics queue for a while ([`ComputeDemotion`]).
    // Each failure event counts once, not each rebuild: a
    // failure whose first rebuild yields no frame yet, or an
    // enhancement change, must not count twice. An NVENC
    // D3D12 path that fails, rebuilds on D3D12 and fails again
    // counts both failures.
    if count_rebuild_failure(
        recovery,
        counted_failures,
        compute_demotion,
        Instant::now(),
        *converting_on_compute || *nvenc_on_compute,
        *nvenc_on_compute,
    ) {
        tracing::warn!(
            client = %s.launch.client.name,
            window_secs = COMPUTE_FAILURE_WINDOW.as_secs(),
            retry_quiet_secs = COMPUTE_RETRY_QUIET.as_secs(),
            sticky = *nvenc_on_compute,
            "encoder conversion moves to the graphics queue: a second encoder failure within the window while the compute queue converted"
        );
    }
    let allow_compute = !compute_demotion.demoted();
    if compute_demotion.demoted() {
        let retry = if compute_demotion.sticky() {
            "Compute is not tried again for this stream."
        } else {
            "Compute is tried again after 5 minutes without a failure."
        };
        s.launch.warnings.set(
            "encoder_compute_recovery",
            format!("Compute conversion paused after an encoder failure on the compute path; converting on the graphics queue, where a busy game can delay frames. {retry} Lower game GPU load or update the graphics driver if this repeats."),
        );
    }
    progress.mark(crate::stall_watch::Phase::EncoderCreate);
    match crate::win_bridge::new_encoder_gpu(
        stream,
        image,
        runtime_config,
        &s.launch.warnings,
        allow_compute,
    ) {
        Ok(mut created) => {
            if created.compute_fell_back() {
                compute_demotion.demote_sticky(Instant::now());
                tracing::warn!(
                    client = %s.launch.client.name,
                    "NVENC's D3D12 session failed at creation; keeping the graphics queue for this stream"
                );
            }
            *converting_on_compute = created.converts_on_compute();
            *nvenc_on_compute = *converting_on_compute && created.backend() == "nvenc";
            *s.encoder.write().unwrap() = created.backend().into();
            created.set_hdr_target(s.hdr_target_nits());
            // A mode switch can turn `auto` slices on or off.
            if inline_sender.delivery.follow(if s.config.fec_gf16 {
                0
            } else {
                usize::from(created.slice_delivery())
            }) {
                tracing::info!(
                    client = %s.launch.client.name,
                    slice_blocks = inline_sender.delivery.blocks(),
                    width = stream.width,
                    height = stream.height,
                    "video slice delivery follows the rebuilt encoder"
                );
            }
            if let Some(sender) = inline_sender.video_sender.get() {
                sender.follow_slice_blocks(inline_sender.delivery.blocks());
            }
            *encoder = Some(created);
            focus.encoder_recreated();
        }
        Err(error) => {
            #[cfg(windows)]
            let loss = DeviceLost::d3d11(&image.gpu.device);
            #[cfg(not(windows))]
            let loss = None;
            if let Some(loss) = loss.or_else(|| DeviceLost::from_error(&error)) {
                recovery.device_loss = Some(loss);
                recovery.record_failure(Instant::now());
                counted_failures.device_loss(recovery.failure_epoch);
                return Ok(RebuildOutcome::Continue);
            }
            // The encoder cannot make the size or rate the client
            // asked for: the stream goes back to the mode it had.
            if let Some((from, _)) = switching.take() {
                rollback_mode_switch(
                    thread,
                    runtime_config,
                    prepared,
                    stream,
                    resolution_cap,
                    from,
                    &error,
                    "reconfigure refused: the encoder cannot make this mode; keeping the previous one",
                );
                return Ok(RebuildOutcome::Continue);
            }
            let since = recovery.record_failure(Instant::now());
            if since.elapsed() >= ENCODER_RECOVERY {
                return Err(error.context(EncoderFailure("the encoder could not be recreated")));
            }
            s.launch.warnings.set(
                "encoder_recovery",
                format!("Encoder recreation failed ({error:#}); retrying the same backend while the picture freezes. Check the driver and lower game GPU load; the session will fail if frames do not resume."),
            );
            timer.until(Instant::now() + encoder_retry_delay(since.elapsed()));
            return Ok(RebuildOutcome::Continue);
        }
    }
    // Encoder creation can outlast several source frames. Read the newest
    // capture and its matching cadence snapshot atomically under one lock so
    // pacer observations, repeat checks, and `advance_pacing` never pair an
    // older image with a newer capture's metadata.
    let Some((raw_image, pacing)) = latest.current_with_pacing()? else {
        return Ok(RebuildOutcome::Continue);
    };
    let (current, enhancement) =
        enhancer.apply(s, runtime_config, runtime_revision, raw_image.clone());
    if enhancement.requires_rebuild || !encoder.as_ref().unwrap().accepts_gpu_device(&current) {
        // Bound this like a failed creation above: without a failure
        // record, a backed-off pause and the recovery deadline, an
        // enhancer that always asks for a rebuild (or an encoder that
        // never accepts this device) recreated the encoder every source
        // frame for the rest of the session.
        let since = recovery.record_failure(Instant::now());
        if since.elapsed() >= ENCODER_RECOVERY {
            return Err(EncoderFailure("the encoder kept requiring a rebuild").into());
        }
        timer.until(Instant::now() + encoder_retry_delay(since.elapsed()));
        return Ok(RebuildOutcome::Continue);
    }
    if arrival_pacing {
        if !pacing.extends_picture {
            pacer.observe_source(raw_image.captured);
        }
        pacer.observe_source_rate(pacing.source_rate);
        pacer.observe_sustained_rate(pacing.sustained_rate);
        pacer.observe_picture(pacing.picture_start, pacing.late_picture_interval);
        pacer.observe_extension(pacing.extends_picture);
    }
    recovery.recreated(s);
    Ok(RebuildOutcome::Ready {
        raw_image,
        image: current,
        pacing,
    })
}

/// Computes `(frame_cap_bytes, cut_limit_bytes)` from the pace-sized recovery cap.
///
/// Legacy GF(2^8) framing holds both the VBV frame cap and the scene-cut re-encode
/// threshold to `fec_whole_gf8` (the largest payload that keeps full parity within
/// Moonlight's 4 FEC blocks). GF(2^16) framing keeps full parity up to
/// `FecScheme::Gf16.max_frame_bytes_for_header(...)`, so it bypasses the 4-block
/// clamp and scene-cut re-encode threshold while still bounding `cap` to the
/// GF(2^16) wire frame limit.
pub(super) fn resolve_frame_cap(
    cap: u64,
    fec_gf16: bool,
    capture_timing: bool,
    fec_whole_gf8: usize,
    packet_size: usize,
    bitrate: u32,
    period: Duration,
) -> (u64, u64) {
    if fec_gf16 {
        let header_bytes = butterpollo_media_policy::pyrowave::frame_header_bytes(capture_timing);
        let gf16_limit = butterpollo_media_policy::fec_gf16::FecScheme::Gf16
            .max_frame_bytes_for_header(packet_size, header_bytes);
        let capped = if gf16_limit > 0 {
            cap.min(gf16_limit as u64)
        } else {
            cap
        };
        (capped, 0)
    } else {
        let capped = butterpollo_media_policy::network_pacing::fec_whole_frame_cap(
            cap,
            fec_whole_gf8,
            bitrate,
            period,
        );
        let cut_limit = butterpollo_media_policy::network_pacing::fec_whole_frame_limit(
            fec_whole_gf8,
            bitrate,
            period,
        )
        .unwrap_or(0);
        (capped, cut_limit)
    }
}

/// Computes and sets the recovery frame cap and scene-cut limit on `active` for non-PyroWave
/// streams, updating `frame_checks` with the route lookup cost. Returns the bitrate, in Kbps,
/// up to which ordinary frames keep to the cap, to the size that has its full parity and to
/// the time one more bit may cost (`raised_kbps`).
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_frame_cap(
    s: &Session,
    pacing_config: crate::video_send::recovery::PacingConfig,
    active: &mut Encoder,
    peer: SocketAddr,
    period: Duration,
    bitrate: u32,
    link_watch: &crate::video_send::link_watch::LinkWatch,
    recovery_packetizer: &mut VideoPacketizer,
    fec_whole: &mut ((usize, usize, bool), usize),
    fec_whole_due: &mut Instant,
    frame_checks: &mut Duration,
) -> u32 {
    let now = Instant::now();
    let encode_route = link_watch.get(peer);
    *frame_checks += now.elapsed();
    // Budget for the parity a recovery picture uses,
    // even while ordinary frames use adaptive FEC.
    recovery_packetizer.fec_percent = s.recovery_fec_percent();
    let pace = crate::video_send::recovery::preview_pace_with(
        s,
        pacing_config,
        recovery_packetizer,
        period,
        peer,
        encode_route,
    );
    let recovery_bps = butterpollo_media_policy::network_pacing::recovery_pace_bps(
        pace.bps,
        pace.safe,
        pacing_config.manual_pacing_kbps,
        encode_route.wireless,
        s.client_wireless(),
        s.remote_unknown_link(),
    );
    let cap = butterpollo_media_policy::network_pacing::recovery_frame_cap_for_receiver(
        recovery_bps,
        bitrate,
        period,
        recovery_packetizer.fec_percent,
        recovery_packetizer.packet_size,
        peer.ip().to_canonical().is_ipv6(),
        if pacing_config.manual_pacing_kbps > 0 {
            0
        } else {
            s.config.client_recv_buf_kib
        },
    );
    let cap = if pacing_config.manual_pacing_kbps <= 0 && s.send_refusal.recent(now) {
        butterpollo_media_policy::network_pacing::recovery_cap_after_refusal(
            cap,
            recovery_bps,
            bitrate,
            period,
            recovery_packetizer.fec_percent,
            recovery_packetizer.packet_size,
            peer.ip().to_canonical().is_ipv6(),
        )
    } else {
        cap
    };
    let (cap, cut_limit) = if s.config.fec_gf16 {
        resolve_frame_cap(
            cap,
            true,
            s.config.capture_timing,
            0,
            recovery_packetizer.packet_size,
            bitrate,
            period,
        )
    } else {
        // Moonlight takes four FEC blocks a frame: a recovery keyframe
        // past them leaves with less parity or none, and one lost
        // packet costs it. Without FEC the cap is the four-block packet
        // limit, so a cut exposes as few packets as it can. Statistical
        // FEC picks parity by frame size; its search runs once a second.
        let statistical = s.statistical_fec();
        let key = (
            recovery_packetizer.fec_percent,
            recovery_packetizer.packet_size,
            statistical,
        );
        if fec_whole.0 != key || (statistical && now >= *fec_whole_due) {
            let whole = s.statistical_fec_whole_payload(now).unwrap_or_else(|| {
                let header =
                    butterpollo_media_policy::pyrowave::frame_header_bytes(s.config.capture_timing);
                recovery_packetizer.fec_whole_payload_limit_for_header(header)
            });
            *fec_whole = (key, whole);
            *fec_whole_due = now + Duration::from_secs(1);
        }
        resolve_frame_cap(
            cap,
            false,
            s.config.capture_timing,
            fec_whole.1,
            recovery_packetizer.packet_size,
            bitrate,
            period,
        )
    };
    let _ = active.set_frame_cap(
        cap,
        butterpollo_media_policy::network_pacing::two_frames(bitrate, period),
    );
    // AMF does not hold a scene cut's inter frame to the cap: one
    // past this bound is encoded again as a keyframe, on NVENC too.
    active.set_cut_limit(cut_limit);
    let whole = if s.config.fec_gf16 {
        cap
    } else {
        cap.min(fec_whole.1 as u64)
    };
    let quick = crate::video_send::recovery::raised_kbps(
        s,
        pacing_config,
        recovery_packetizer,
        bitrate,
        period,
        peer,
        encode_route,
    );
    butterpollo_media_policy::network_pacing::two_frame_kbps(whole, period).min(quick)
}

#[cfg(test)]
mod runtime_config_tests {
    use super::*;
    use butterpollo_media_policy::link_rate::State as LinkRateState;

    /// Taking a display out of HDR for an RTX HDR that does not run would cost the stream its HDR,
    /// and end a browser's.
    #[test]
    fn the_display_leaves_hdr_only_for_an_rtx_hdr_that_can_run() {
        let follows = |on, browser, usable| {
            let mut display = RtxHdrDisplay::default();
            (display.follows(on, browser, usable), display.lent)
        };
        assert_eq!(follows(true, false, true), (true, true));
        // The capture is on another card, or RTX HDR failed on it: native HDR goes on.
        assert_eq!(follows(true, false, false), (false, false));
        // Turned off, the display always goes back.
        assert_eq!(follows(false, false, true), (true, false));
        assert_eq!(follows(false, false, false), (true, false));
        for (on, usable) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(follows(on, true, usable), (false, false), "{on} {usable}");
        }
        let mut display = RtxHdrDisplay::default();
        assert!(display.follows(true, false, true) && display.follows(false, false, true));
        assert!(!display.lent, "nothing is left to take back");
    }

    #[test]
    fn encoder_retry_delay_doubles_from_100ms_and_caps_at_1s() {
        assert_eq!(
            encoder_retry_delay(Duration::ZERO),
            Duration::from_millis(100)
        );
        assert_eq!(
            encoder_retry_delay(Duration::from_millis(999)),
            Duration::from_millis(100)
        );
        assert_eq!(
            encoder_retry_delay(Duration::from_secs(1)),
            Duration::from_millis(200)
        );
        assert_eq!(
            encoder_retry_delay(Duration::from_secs(2)),
            Duration::from_millis(400)
        );
        assert_eq!(
            encoder_retry_delay(Duration::from_secs(3)),
            Duration::from_millis(800)
        );
        assert_eq!(
            encoder_retry_delay(Duration::from_secs(4)),
            Duration::from_millis(1_000)
        );
        assert_eq!(
            encoder_retry_delay(ENCODER_RECOVERY),
            Duration::from_millis(1_000)
        );
    }

    #[test]
    fn roam_restart_applies_per_device_effective_config_overrides() {
        let f = crate::state::test_support::Fixture::new();
        {
            let mut global = f.host.config.write().unwrap();
            global
                .values
                .insert("link_rate_adaptation".into(), "false".into());
            global
                .values
                .insert("congestion_control".into(), "false".into());
            global.values.insert("max_bitrate".into(), "0".into());
        }
        let mut client = f.client(u32::MAX);
        client.extra.insert(
            "config_overrides".into(),
            serde_json::json!({
                "link_rate_adaptation": "true",
                "max_bitrate": "25000",
            }),
        );
        let session = f.session(client, Role::Stream);
        // Start with global config (link rate off).
        session.configure_link_rate(false, 0);
        assert_eq!(
            session.link_rate.lock().unwrap().rate.state(),
            LinkRateState::Off
        );

        // Roaming must resolve `effective_config` so per-device overrides take effect.
        crate::stream::restart_roamed_session(&f.host, &session);
        assert_ne!(
            session.link_rate.lock().unwrap().rate.state(),
            LinkRateState::Off,
            "roam restart must honor per-device link_rate_adaptation override"
        );
    }

    #[test]
    fn video_session_loop_uses_live_runtime_config_not_startup_snapshot() {
        let run_src = include_str!("../run.rs").replace("\r\n", "\n");
        let loop_start = run_src
            .find("while !s.stopping() && !h.stop.load(Ordering::Acquire)")
            .unwrap();
        let loop_end = run_src.find("fn release_capture_resources").unwrap();
        let loop_body = &run_src[loop_start..loop_end];
        let has_startup_c = loop_body.match_indices("&c").any(|(idx, _)| {
            loop_body[idx + 2..]
                .chars()
                .next()
                .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_')
        });
        assert!(
            !has_startup_c,
            "video session loop must read live &runtime_config rather than startup &c"
        );
    }

    #[test]
    fn startup_enhancer_runs_before_configure_encoder_and_live_switch_avoids_picture_stall() {
        let setup_src = include_str!("../setup.rs").replace("\r\n", "\n");
        let fallback_pos = setup_src
            .find("fallback_hdr_if_sdr")
            .expect("fallback_hdr_if_sdr in setup.rs");
        let apply_pos = setup_src
            .find("enhancer.apply(&s, &c, 0, first.clone())")
            .expect("initial enhancer.apply in setup.rs");
        let configure_pos = setup_src
            .find("m.configure_encoder(&s, &c, &first_for_encoder")
            .expect("configure_encoder with enhanced first frame in setup.rs");
        assert!(
            fallback_pos < apply_pos && apply_pos < configure_pos,
            "initial enhancement must run after HDR fallback and before configure_encoder"
        );

        let run_src = include_str!("../run.rs").replace("\r\n", "\n");
        assert!(
            !run_src.contains("Enhancer::default()"),
            "run.rs must reuse the initialized Enhancer carried on Captured"
        );
        let tune_in_run = run_src
            .find("enhancer.tune(&h, &raw_image, &base_config)")
            .expect("enhancer.tune in run.rs");
        let apply_in_run = run_src
            .find("enhancer.apply(&s, &runtime_config, runtime_revision, raw_image.clone())")
            .expect("enhancer.apply in run.rs");
        assert!(tune_in_run < apply_in_run);
        let between_tune_and_apply = &run_src[tune_in_run..apply_in_run];
        let will_change_pos = between_tune_and_apply
            .find("enhancer.will_change(")
            .expect("enhancer.will_change guard before enhancer.apply");
        let phase_pos = between_tune_and_apply
            .find("Phase::EncoderCreate")
            .expect("Phase::EncoderCreate mark before enhancer.apply");
        assert!(
            will_change_pos < phase_pos,
            "live enhancement switch must mark Phase::EncoderCreate under enhancer.will_change before enhancer.apply"
        );
    }

    #[test]
    fn runtime_compute_fallback_demotes_sticky_before_dropping_encoder() {
        let now = Instant::now();
        let mut demotion = ComputeDemotion::default();
        assert!(apply_runtime_compute_fallback(true, &mut demotion, now));
        assert!(demotion.demoted());
        assert!(demotion.sticky());
        assert!(!apply_runtime_compute_fallback(true, &mut demotion, now));

        let rebuild_src = include_str!("rebuild.rs").replace("\r\n", "\n");
        let fn_start = rebuild_src
            .find("pub(super) fn rebuild_encoder_now(")
            .expect("rebuild_encoder_now in rebuild.rs");
        let fn_body = &rebuild_src[fn_start..];
        let fell_back_pos = fn_body
            .find("compute_fell_back")
            .expect("compute_fell_back check in rebuild_encoder_now");
        let drop_pos = fn_body
            .find("*encoder = None;")
            .expect("*encoder = None in rebuild_encoder_now");
        assert!(
            fell_back_pos < drop_pos,
            "compute_fell_back must be read before *encoder = None drops the active encoder"
        );
        assert!(
            fn_body.contains("recovery.take_compute_fell_back()"),
            "rebuild_encoder_now must consume recovery's latched compute_fell_back flag when *encoder is already None"
        );
    }

    #[test]
    fn gf16_frame_cap_bypasses_legacy_four_block_clamp_and_cut_limit() {
        let period = Duration::from_secs_f64(1. / 60.);
        let bitrate = 200_000u32;
        let packet_size = 1392usize;
        let packetizer = VideoPacketizer {
            sequence: 0,
            iv_counter: 0,
            frame: 1,
            packet_size,
            fec_percent: 20,
            min_fec: 2,
            key: Some([0; 16]),
        };
        let fec_whole_gf8 = packetizer.fec_whole_payload_limit();
        // 200 Mbps at 60 fps on an 800 Mbps route: ~2.4 MB pace-sized cap (> 1.17 MB GF(2^8) limit).
        let cap = butterpollo_media_policy::network_pacing::recovery_frame_cap(
            800_000_000,
            bitrate,
            period,
            20,
            packet_size,
            false,
        );
        assert!(cap > fec_whole_gf8 as u64);

        // Legacy GF(2^8): clamps both VBV cap and scene-cut re-encode limit to 4-block limit.
        let (gf8_cap, gf8_cut) = resolve_frame_cap(
            cap,
            false,
            false,
            fec_whole_gf8,
            packet_size,
            bitrate,
            period,
        );
        assert_eq!(gf8_cap, fec_whole_gf8 as u64);
        assert_eq!(gf8_cut, fec_whole_gf8 as u64);

        // GF(2^16): keeps full pace-sized VBV cap and disables unnecessary scene-cut re-encodes.
        let (gf16_cap, gf16_cut) = resolve_frame_cap(
            cap,
            true,
            false,
            fec_whole_gf8,
            packet_size,
            bitrate,
            period,
        );
        assert_eq!(gf16_cap, cap);
        assert_eq!(gf16_cut, 0);

        // GF(2^16) still bounds gigantic caps to the GF(2^16) wire frame limit.
        let gf16_max = butterpollo_media_policy::fec_gf16::FecScheme::Gf16
            .max_frame_bytes_for_header(packet_size, 8) as u64;
        let (clamped_cap, clamped_cut) = resolve_frame_cap(
            gf16_max + 1_000_000,
            true,
            false,
            fec_whole_gf8,
            packet_size,
            bitrate,
            period,
        );
        assert_eq!(clamped_cap, gf16_max);
        assert_eq!(clamped_cut, 0);
    }
}
