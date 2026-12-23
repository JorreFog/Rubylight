//! Per-frame encoder preparation (luminance, overlay, HDR metadata, invalidation, client
//! cursor, focus), submission, and encode-failure handling for the video session loop.

use super::super::*;
use super::inline_send::InlineSender;
use super::rebuild::{apply_frame_cap, rollback_mode_switch};
use super::timings::{TimingsWindow, emit_claim_trace};
use crate::stream::capture::Consumer;
use crate::stream::capture_worker::CursorPolicy;

/// What the picture given to the encoder was to the stream's pacing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Picture {
    /// A new one from the source.
    New,
    /// The last one, with another panel or pointer or as a keyframe or repair.
    Changed,
    /// The last one as it was.
    Resend,
}

/// Result of submitting one captured picture to the active encoder.
pub(super) enum EncodeStep {
    Encoded {
        output: Vec<butterpollo_win_graphics::encoder::Encoded>,
        begin: Instant,
        fresh: bool,
        picture: Picture,
        presented_captured: Instant,
        last_submitted: Option<Instant>,
    },
    /// The encoder shed this picture without accepting it (AMF queue full):
    /// `output` holds earlier frames drained during the wait, but this
    /// picture was not submitted, so it earns no claim or pacing credit.
    /// The same picture is offered again next period.
    Shed {
        output: Vec<butterpollo_win_graphics::encoder::Encoded>,
        begin: Instant,
    },
    /// The encoder deliberately dropped this picture without encoding it
    /// (PyroWave's frame-budget guard): consumed, never to be offered
    /// again, so it earns no claim or submitted count but does advance
    /// pacing like an encoded frame. `output` holds frames drained during
    /// the call.
    Dropped {
        output: Vec<butterpollo_win_graphics::encoder::Encoded>,
        begin: Instant,
        fresh: bool,
        picture: Picture,
    },
    /// Cursor-only update on a static desktop whose pointer is drawn client-side: out-of-band
    /// cursor state was already noted, so GPU encode and packet transmission were skipped (#195).
    Skipped,
    /// Recoverable error handled (device loss, mode rollback, or rebuild scheduled).
    Continue,
}

/// Keeps `s.output`, `s.client_cursor`, and `timings`'s display name aligned with
/// the live capture source, including followers tracking a shared monitor override.
pub(super) fn sync_stream_output(
    s: &Session,
    prepared: &crate::display_session::Ready,
    latest: &Source,
    output: &mut String,
) {
    let mut output_changed = false;
    let live = if s.launch.guest().is_some() {
        let live = latest.output();
        if *output != live {
            *output = live.clone();
            output_changed = true;
        }
        live
    } else {
        let display_target = prepared.display_target().0;
        if *output != display_target {
            *output = display_target;
            output_changed = true;
        }
        prepared.output()
    };
    if output_changed {
        s.client_cursor.follow_output(output);
    }
    if s.output.read().unwrap().as_str() != live {
        *s.output.write().unwrap() = live;
    }
}

/// Last evaluated cursor-policy inputs and policy for [`sync_cursor_policy`].
///
/// Every input the desired policy reads is keyed: the runtime configuration
/// revision and the effective `idd_hardware_cursor` / `wgc_cursor_capture`
/// flags it selects, live client-cursor (`0x5540`) and Frame Warp (`0x5543`)
/// state, and whether a Nucleus launch owns cursor hiding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CursorPolicyCache {
    config_revision: u64,
    config_idd_hardware_cursor: bool,
    config_wgc_cursor_capture: bool,
    client_cursor_active: bool,
    frame_warp_enabled: bool,
    nucleus_is_none: bool,
    policy: CursorPolicy,
}

impl CursorPolicyCache {
    fn new(s: &Session, config: &Config, config_revision: u64) -> Self {
        let mut cache = Self {
            config_revision,
            config_idd_hardware_cursor: config::idd_hardware_cursor(config),
            config_wgc_cursor_capture: config::wgc_cursor_capture(config),
            client_cursor_active: s.client_cursor.active(),
            frame_warp_enabled: s.frame_warp.enabled(),
            nucleus_is_none: s.launch.nucleus.is_none(),
            policy: CursorPolicy {
                idd_hardware_cursor: false,
                wgc_cursor_capture: false,
            },
        };
        let policy = cache.desired();
        cache.policy = policy;
        cache
    }

    fn desired(&self) -> CursorPolicy {
        let idd_hardware_cursor =
            butterpollo_media_policy::capture_policy::idd_hardware_cursor_for_stream(
                self.config_idd_hardware_cursor,
                self.client_cursor_active,
                self.frame_warp_enabled,
            );
        // Trackpad mode (`client_cursor == false`) must keep the OS cursor composited in WGC
        // even if `wgc_cursor_capture = false`, unless Nucleus explicitly owns cursor hiding.
        let wgc_cursor_capture =
            (!self.client_cursor_active && self.nucleus_is_none) || self.config_wgc_cursor_capture;
        CursorPolicy {
            idd_hardware_cursor,
            wgc_cursor_capture,
        }
    }

    /// Refreshes the cached inputs and returns the desired policy only when it
    /// changed, preserving the exact transition pushes `sync_cursor_policy` made.
    fn refresh(
        &mut self,
        s: &Session,
        config: &Config,
        config_revision: u64,
    ) -> Option<CursorPolicy> {
        let config_changed = self.config_revision != config_revision;
        if config_changed {
            self.config_revision = config_revision;
            self.config_idd_hardware_cursor = config::idd_hardware_cursor(config);
            self.config_wgc_cursor_capture = config::wgc_cursor_capture(config);
        }
        let client_cursor_active = s.client_cursor.active();
        let frame_warp_enabled = s.frame_warp.enabled();
        let nucleus_is_none = s.launch.nucleus.is_none();
        if !config_changed
            && self.client_cursor_active == client_cursor_active
            && self.frame_warp_enabled == frame_warp_enabled
            && self.nucleus_is_none == nucleus_is_none
        {
            return None;
        }
        self.client_cursor_active = client_cursor_active;
        self.frame_warp_enabled = frame_warp_enabled;
        self.nucleus_is_none = nucleus_is_none;
        let desired = self.desired();
        if desired == self.policy {
            return None;
        }
        self.policy = desired;
        Some(desired)
    }
}

/// Pushes any transition in this stream's desired cursor policy to the shared capture source.
pub(super) fn sync_cursor_policy(
    latest: &Source,
    consumer: &Arc<Consumer>,
    s: &Session,
    config: &Config,
    config_revision: u64,
    last_policy: &mut Option<CursorPolicyCache>,
) {
    match last_policy {
        Some(cache) => {
            if let Some(desired) = cache.refresh(s, config, config_revision) {
                latest.update_cursor_policy(consumer, desired);
            }
        }
        None => {
            let cache = CursorPolicyCache::new(s, config, config_revision);
            latest.update_cursor_policy(consumer, cache.policy);
            *last_policy = Some(cache);
        }
    }
}

/// Lock-free key for caching `apply_frame_cap` across static `fast_repeat` frames.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameCapKey {
    session_ptr: usize,
    peer: SocketAddr,
    period: Duration,
    bitrate: u32,
    fec_percent: usize,
    fec_ceiling: usize,
    packet_size: usize,
    statistical_fec: bool,
    fec_gf16: bool,
    capture_timing: bool,
    client_wireless: bool,
    remote_unknown_link: bool,
    manual_pacing_kbps: i64,
    client_recv_buf_kib: u32,
    adaptive_pacing_bps: u64,
    send_refused: bool,
}

const FRAME_CAP_REFRESH: Duration = Duration::from_millis(250);

thread_local! {
    static FRAME_CAP_CACHE: std::cell::Cell<Option<(FrameCapKey, Instant)>> =
        const { std::cell::Cell::new(None) };
}

/// Configures per-frame encoder state and encodes `image`.
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_frame(
    thread: &SessionThread<'_>,
    c: &Config,
    runtime_config: &Config,
    runtime_revision: u64,
    prepared: &Arc<crate::display_session::Ready>,
    progress: &crate::stall_watch::Progress,
    latest: &Source,
    capture_wake: &Arc<Consumer>,
    last_cursor_policy: &mut Option<CursorPolicyCache>,
    active: &mut Encoder,
    stream: &mut butterpollo_media_policy::rtsp::Negotiated,
    resolution_cap: Option<(u32, u32)>,
    switching: &mut Option<(butterpollo_media_policy::reconfigure::Mode, Instant)>,
    rebuild_encoder: &mut bool,
    applied_luminance: &mut Option<(f32, f32)>,
    metadata_due: &mut Instant,
    confirm_keyframe: &mut Option<(Instant, u64)>,
    menu: &mut crate::couch_menu::VideoOverlay,
    enhancer: &crate::nvidia_enhance::Enhancer,
    focus: &mut crate::stream_focus::Focus,
    focus_verify: Option<u32>,
    pointer_left_out: &mut bool,
    pointer_warned: &mut bool,
    backend: &str,
    inline_sender: &InlineSender,
    recovery: &mut EncoderRecovery,
    counted_failures: &mut CountedFailures,
    recovery_packetizer: &mut VideoPacketizer,
    fec_whole: &mut ((usize, usize, bool), usize),
    fec_whole_due: &mut Instant,
    checks: &mut crate::video_send::link_watch::CheckTimes,
    mut frame_checks: Duration,
    timings: &mut TimingsWindow,
    admission_trace: &mut Option<AdmissionTrace>,
    trace_attempt: &mut u64,
    trace_send: bool,
    start: Instant,
    first_seen: Option<(usize, Instant, Option<Duration>, Option<Instant>)>,
    raw_image: &Arc<GpuImage>,
    image: &Arc<GpuImage>,
    desktop_updated: bool,
    last_image: &Option<std::sync::Weak<GpuImage>>,
    pacing: &capture::PacingSnapshot,
    admission_recovering: bool,
    encoding: usize,
    sending: usize,
    encoding_limit: usize,
    rebuilt: bool,
    still: &butterpollo_media_policy::stream_policy::StillRefresh,
    share: &mut butterpollo_media_policy::stream_policy::BitrateShare,
    peer: SocketAddr,
    period: Duration,
) -> Result<EncodeStep> {
    let SessionThread { m, s, .. } = *thread;
    let begin = Instant::now();
    let repeat_due = begin >= still.due();
    let has_previous_frame = last_image.is_some();
    let fresh = last_image
        .as_ref()
        .is_none_or(|previous| !std::ptr::eq(previous.as_ptr(), Arc::as_ptr(raw_image)));
    let invalidation = if s.invalidation_pending.load(Ordering::Acquire) {
        let mut pending = s.invalidation.lock().unwrap();
        let taken = pending.take();
        s.invalidation_pending.store(false, Ordering::Release);
        taken
    } else {
        None
    };
    if let Some((first, last)) = invalidation {
        // The client's 0x0350 confirmations since the last repair: after recent loss AMF
        // anchors the repair on a reference the client confirmed decoding.
        let repair = s.ltr_acks.lock().unwrap().for_repair(Instant::now());
        active.acknowledge_references(&repair);
        if !active.invalidate_ref_frames(first, last) {
            s.request_recovery_keyframe();
        } else if active.needs_recovery_confirmation() {
            // A decoder that cannot follow the long-term reference stays frozen, and
            // older Moonlight clients do not ask again: schedule a confirming IDR a second
            // later, cancelled early if a `0x0350` LTR ACK confirms decode past the repair.
            // Account for queued encode + send pipeline frames ahead of this repair frame.
            let repair_frame = s
                .stats
                .video_frame
                .load(Ordering::Acquire)
                .saturating_add(encoding as u64)
                .saturating_add(sending as u64)
                .max(1);
            arm_confirm_keyframe(confirm_keyframe, Instant::now(), repair_frame);
        }
    }
    if let Some((at, repair_frame)) = *confirm_keyframe {
        let newest = s.ltr_acks.lock().unwrap().newest();
        if newest > 0 && newest >= repair_frame {
            *confirm_keyframe = None;
        } else if Instant::now() >= at {
            s.request_confirming_keyframe();
        }
    }
    let idr = s.idr.swap(false, Ordering::AcqRel);
    if idr {
        *confirm_keyframe = None;
    }
    let recovering = idr || invalidation.is_some();
    // Stream DVR's keyframe is the host's own: no recovery, nothing skipped or re-sent.
    // Taken either way: a recovery keyframe also serves Stream DVR.
    let dvr_keyframe = s.dvr.take_keyframe();
    let keyframe = idr || dvr_keyframe;
    // The device draws the pointer: Desktop Duplication and cursor-separated `idd-push`
    // supply the pointer apart from the desktop; otherwise DWM already composited the OS
    // pointer into the video, so the pointer stays in the video and the device hides its own.
    // Snapshot `toggle_gen` before reading `active()` so any concurrent enable/disable
    // landing mid-pass stays pending for the next tick.
    let cursor_gen = s.client_cursor.toggle_gen();
    let leave_pointer_out = s.client_cursor.active()
        && {
            let separated = can_leave_pointer_out(backend, image.cursor_separated());
            let raw_pointer = image.pointer().filter(|_| separated);
            let picture = if image.width > 0 && image.height > 0 {
                (stream.width, stream.height)
            } else {
                (0, 0)
            };
            let hotspot_pos = raw_pointer.as_ref().map(|p| {
                let (x, y) = butterpollo_win_graphics::encoder::scale_cursor_hotspot(
                    p.position,
                    p.hotspot,
                    (p.width, p.height),
                    (image.width, image.height),
                    picture,
                );
                [x, y]
            });
            let pointer = raw_pointer.map(|p| butterpollo_input_policy::client_cursor::Pointer {
                width: p.width,
                height: p.height,
                hotspot: p.hotspot,
                logic: p.logic,
                pixels: p.pixels,
            });
            // A cursor state session also hears whether the pointer was separated: while it
            // is not, the cursor is in the video and its state comes from Windows. Reused frames
            // (`!fresh`) pass `None` so re-encoding a pre-input image cannot mark cursor motion
            // fresh and trigger a backwards warp.
            if s.client_cursor.note_frame(
                pointer,
                &image.gpu.display.display_name,
                hotspot_pos,
                picture,
                separated,
                fresh.then_some(raw_image.acquired),
            ) {
                let _ = m.control_wake.send(&[1]);
            }
            if separated {
                *pointer_warned = false;
            } else if !std::mem::replace(pointer_warned, true) {
                if backend == "idd-push" {
                    tracing::warn!(
                        capture = backend,
                        "the Rubylight virtual display hardware cursor is unavailable or inactive; the OS pointer stays in the video"
                    );
                } else {
                    tracing::warn!(
                        capture = backend,
                        "the device-drawn cursor needs Desktop Duplication or Rubylight virtual display hardware cursor capture; the pointer stays in the video"
                    );
                }
            }
            separated
        };
    let pointer_toggled = leave_pointer_out != *pointer_left_out;
    sync_cursor_policy(
        latest,
        capture_wake,
        s,
        runtime_config,
        runtime_revision,
        last_cursor_policy,
    );
    if should_skip_cursor_only_encode(
        fresh,
        has_previous_frame,
        desktop_updated,
        leave_pointer_out,
        pointer_toggled,
        menu.dirty,
        keyframe,
        recovering,
        rebuilt,
        repeat_due,
    ) {
        // The cursor update went out of band and no video pixels changed.
        s.client_cursor.observe_frame(cursor_gen);
        return Ok(EncodeStep::Skipped);
    }
    // Frames of a stream that left slice delivery return whole.
    inline_sender.delivery.sync(&s.stats);
    if inline_sender.delivery.joins() {
        active.join_slices();
    }
    if rebuilt {
        active.set_next_frame(match inline_sender.video_sender.get() {
            Some(sender) => sender.next_wire_frame()?,
            None => inline_sender.next_wire_frame.get(),
        });
    }
    if let Some(admission) = admission_trace.as_mut() {
        emit_claim_trace(
            admission,
            trace_attempt,
            start,
            first_seen,
            raw_image,
            image,
            begin,
            pacing.picture_interval,
            latest,
            recovery,
            s,
            fresh,
            admission_recovering,
            encoding,
            sending,
            encoding_limit,
            rebuilt,
        );
    }
    timings.record_claim_age(fresh, desktop_updated, image, begin);
    // A repeat with a new panel, or with the pointer put in or left out, is a new picture;
    // conversely, a cursor-only static-desktop capture (`!desktop_updated`) whose pointer is
    // left out of the video is identical to the previous encoded picture.
    let repeat_picture = is_repeat_picture(
        fresh,
        desktop_updated,
        leave_pointer_out,
        pointer_toggled,
        menu.dirty,
    );
    let picture = if fresh && (desktop_updated || !leave_pointer_out) {
        Picture::New
    } else if repeat_fast_path(
        repeat_picture,
        rebuilt,
        keyframe,
        recovering,
        menu.dirty,
        pointer_toggled,
    ) {
        Picture::Resend
    } else {
        Picture::Changed
    };
    // When nothing that configures the encoder changed, a resend leaves its
    // luminance, overlay and HDR metadata alone and takes the encoder's repeat
    // cache directly. Anything that may change those state fields (a rebuild,
    // keyframe/recovery, metadata tick, overlay or pointer transition) takes
    // the full path. Frame caps and encoder focus still run every frame so
    // FEC/link budget and `encoder_focus` changes take effect immediately.
    let now = Instant::now();
    let fast_repeat = picture == Picture::Resend && now < *metadata_due;
    // A client-chosen FEC share moves the encoder's part of the
    // budget at a fence (an IDR or a new encoder) or after a
    // statistical FEC report; a new rate needs no keyframe.
    let bitrate = s.encoder_bitrate(idr || rebuilt);
    if !fast_repeat {
        // RTX HDR uses its own SDR white and scale; otherwise follow Windows' SDR brightness for HDR
        // and an HDR desktop (FP16, or PQ that an SDR stream tone-maps). Keep whole-frame
        // `sdrWhiteScale` steady on `image.gpu.sdr_white_nits()` rather than overriding it from a
        // transient pointer snapshot, since `sdrWhiteScale` also scales SDR-of-FP16 desktops and
        // the Couch Menu overlay and would flash when the cursor hides or shows.
        let wanted_luminance = enhancer.luminance().or_else(|| {
            (stream.hdr || image.pixel != butterpollo_win_graphics::capture::Pixel::Bgra8)
                .then(|| (image.gpu.sdr_white_nits(), 1.0))
        });
        if let Some((white, scale)) = wanted_luminance
            && (rebuilt || *applied_luminance != Some((white, scale)))
        {
            active.set_luminance(white, scale);
            *applied_luminance = Some((white, scale));
        }
        if menu.dirty || (rebuilt && menu.has_overlay()) {
            active.set_overlay(menu.for_encoder([stream.width, stream.height]));
        }
        if rebuilt || now >= *metadata_due {
            let checks_started = Instant::now();
            let mut display_metadata = image.gpu.hdr_metadata();
            if let Some(peak) = enhancer.hdr_peak(runtime_config) {
                // RTX HDR generated this picture at its own peak; the
                // SDR monitor's peak does not describe it.
                display_metadata = display_metadata.generated(peak);
            }
            frame_checks += checks_started.elapsed();
            let metadata = m.set_display_hdr_metadata(s, display_metadata);
            active.set_hdr_metadata(metadata);
            // A receiver's report (0x5531) arrives after the stream starts.
            active.set_hdr_target(s.hdr_target_nits());
            *metadata_due = now + Duration::from_secs(1);
        }
    }
    let mut cap_kbps = 0;
    // PyroWave owns its frame budget. Skip both the recovery cap and its
    // cache key, including the per-frame reads of FEC and link state.
    if s.config.codec != 3 {
        let cap_key = FrameCapKey {
            session_ptr: Arc::as_ptr(s) as usize,
            peer,
            period,
            bitrate,
            fec_percent: s.fec_percent(),
            fec_ceiling: s.fec_ceiling(),
            packet_size: recovery_packetizer.packet_size,
            statistical_fec: s.statistical_fec(),
            fec_gf16: s.config.fec_gf16,
            capture_timing: s.config.capture_timing,
            client_wireless: s.client_wireless(),
            remote_unknown_link: s.remote_unknown_link(),
            manual_pacing_kbps: inline_sender.pacing_config.manual_pacing_kbps,
            client_recv_buf_kib: s.config.client_recv_buf_kib,
            adaptive_pacing_bps: s.adaptive_pacing_bps(u64::MAX),
            send_refused: s.send_refusal.recent(now),
        };
        let reuse_frame_cap = fast_repeat
            && FRAME_CAP_CACHE.with(|cache| {
                cache.get().is_some_and(|(cached_key, checked_at)| {
                    cached_key == cap_key
                        && now.saturating_duration_since(checked_at) < FRAME_CAP_REFRESH
                })
            });
        if !reuse_frame_cap {
            cap_kbps = apply_frame_cap(
                s,
                inline_sender.pacing_config,
                active,
                peer,
                period,
                bitrate,
                &inline_sender.link_watch,
                recovery_packetizer,
                fec_whole,
                fec_whole_due,
                &mut frame_checks,
            );
            FRAME_CAP_CACHE.with(|cache| cache.set(Some((cap_key, now))));
        }
    }
    // A game below the stream's rate leaves bits unused: its pictures get them.
    // Everything but the encoder's own rate goes on by the stream's `bitrate`.
    let picture_bitrate = if picture == Picture::New && !recovering && !rebuilt {
        let most = active.raise_limit().map_or(0, |limit| limit.min(cap_kbps));
        share.new_picture(begin, pacing.source_rate, bitrate, most)
    } else {
        share.end(begin);
        bitrate
    };
    // While the client's main path is silent the pictures go over its second one, which is to
    // carry less: smaller ones, from this picture on and without a keyframe.
    let eased = (s.second_path())
        .and_then(|path| path.ease(active.eases()))
        .map(|kbps| butterpollo_session::multilink::eased_kbps(kbps, s.fec_percent()))
        .filter(|kbps| *kbps < bitrate);
    let picture_bitrate = match eased {
        Some(kbps) => {
            share.end(begin);
            kbps
        }
        None => picture_bitrate,
    };
    s.set_eased(eased.is_some());
    active.set_eased(eased.is_some());
    active.set_raised(picture_bitrate > bitrate);
    // A map that failed on a frame turned focus off in
    // the encoder; keep it off for the stream, loudly.
    if let Some(error) = active.take_focus_failure() {
        focus.failed(&error, &s.encoder_focus_state, &s.launch.warnings);
    }
    focus.update(&s.encoder_focus, &s.encoder_focus_state, &s.launch.warnings);
    let wanted = focus.settings(|| {
        butterpollo_win_graphics::encoder::focus_cursor(image, (stream.width, stream.height))
    });
    if let Err(error) = focus.apply(wanted, |settings| {
        active.set_focus_verify(focus_verify);
        active.set_focus(settings)
    }) {
        focus.failed(&error, &s.encoder_focus_state, &s.launch.warnings);
        active.set_focus(None)?;
    }
    checks.record(frame_checks);
    active.set_repeat(repeat_picture);
    let mut modified_image = None;
    let stamped_now = !fresh || still.beat().is_some();
    let presented_image = if stamped_now || leave_pointer_out {
        let copy = modified_image
            .insert(image.clone_for_encode(stamped_now.then_some(now), !leave_pointer_out));
        &*copy
    } else {
        image.as_ref()
    };
    progress.mark(crate::stall_watch::Phase::Encode);
    // The stamp advances iff the encoder consumed this picture (encoded,
    // cache-served, or deliberately dropped: `take_dropped` tells a drop
    // from an encode). An AMF queue-full shed returns earlier frames'
    // drained output with the stamp unchanged: refused, retried next
    // period. See `encode_outcome`.
    let submitted_before = active.last_submitted();
    let encode_trace_started = trace_send.then(Instant::now);
    let encoded = (|| -> Result<Vec<butterpollo_win_graphics::encoder::Encoded>> {
        #[cfg(debug_assertions)]
        crate::soak_fault::check("encoder failure")?;
        #[cfg(debug_assertions)]
        crate::soak_fault::check("DXGI_ERROR_DEVICE_REMOVED")?;
        active.encode_gpu(presented_image, keyframe, picture_bitrate)
    })();
    if let Some(at) = encode_trace_started {
        tracing::trace!(
            target: "pacing",
            stream_id = %s.launch.id,
            attempt = *trace_attempt,
            host_acquired = ?image.acquired,
            submitted_presentation = ?presented_image.captured,
            encode_call_us = at.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
            submitted = active
                .last_submitted()
                .filter(|submitted| *submitted >= at)
                .map_or(0, |submitted| submitted.saturating_duration_since(start).as_micros() as u64),
            outputs = encoded.as_ref().map_or(0, Vec::len),
            ok = encoded.is_ok(),
            idr,
            fresh,
            bitrate_kbps = bitrate,
            picture_kbps = picture_bitrate,
            "encode returned"
        );
    }
    match encoded {
        Ok(output) => {
            let output = recovery.output(output, Instant::now)?;
            let last_submitted = active.last_submitted();
            let dropped = active.take_dropped();
            let outcome = encode_outcome(submitted_before, last_submitted, dropped);
            outcome.observe_ui(
                menu,
                &s.client_cursor,
                cursor_gen,
                pointer_left_out,
                leave_pointer_out,
            );
            match outcome {
                EncodeOutcome::Dropped => Ok(EncodeStep::Dropped {
                    output,
                    begin,
                    fresh,
                    picture,
                }),
                EncodeOutcome::Shed => Ok(EncodeStep::Shed { output, begin }),
                EncodeOutcome::Accepted => {
                    share.sent(begin);
                    Ok(EncodeStep::Encoded {
                        output,
                        begin,
                        fresh,
                        picture,
                        presented_captured: presented_image.captured,
                        last_submitted,
                    })
                }
            }
        }
        Err(error) => {
            let loss = active.device_removed();
            #[cfg(windows)]
            let loss = loss.or_else(|| DeviceLost::d3d11(&image.gpu.device));
            if let Some(loss) = loss.or_else(|| DeviceLost::from_error(&error)) {
                recovery.device_loss = Some(loss);
                recovery.record_failure(Instant::now());
                counted_failures.device_loss(recovery.failure_epoch);
                return Ok(EncodeStep::Continue);
            }
            // The first frame at a size the client asked for failed:
            // go back to the mode the stream had, as when the encoder
            // cannot be created at it.
            if let Some((from, _)) = switching.take() {
                rollback_mode_switch(
                    thread,
                    c,
                    prepared,
                    stream,
                    resolution_cap,
                    from,
                    &error,
                    "reconfigure refused: the encoder failed at this mode; keeping the previous one",
                );
                *rebuild_encoder = true;
                return Ok(EncodeStep::Continue);
            }
            // A stalled or reset GPU costs these frames and a
            // keyframe; the rebuild requests it. Only failures
            // that keep coming end the session.
            let since = recovery.record_failure(Instant::now());
            if since.elapsed() >= ENCODER_RECOVERY {
                return Err(error.context(EncoderFailure("the encoder kept failing")));
            }
            s.launch.warnings.set("encoder_recovery", format!("Encoding failed ({error:#}); recreating the same encoder while the picture freezes. Lower game GPU load or update the graphics driver if this repeats."));
            active.log_stall();
            *rebuild_encoder = true;
            Ok(EncodeStep::Continue)
        }
    }
}

/// Whether an `encode_gpu` that returned `Ok` consumed this frame (encoded
/// it or served its repeat cache), from its submission stamp before and
/// after the call: consumption stamps a new time, a refusal returns the
/// drained output of earlier frames with the stamp of the last consumed
/// frame unchanged. A deliberate drop also stamps (consumed, never offered
/// again) and is told apart by `Encoder::take_dropped`, see `encode_outcome`.
fn submit_accepted(before: Option<Instant>, after: Option<Instant>) -> bool {
    after.is_some() && after != before
}

/// What an `Ok` `encode_gpu` did with this picture. The invariant, shared
/// with the graphics backends: the submission stamp advances iff the
/// encoder consumed the picture -- encoded it, served it from its repeat
/// cache, or deliberately dropped it on a guard (PyroWave's frame budget,
/// flagged by `take_dropped`). A refusal (AMF's queue-full shed) advances
/// neither and is retried; a drop is consumed and never re-offered, which
/// also keeps PyroWave's interval (and so its next budget) advancing at
/// pacing cadence instead of collapsing on an instant retry.
enum EncodeOutcome {
    Accepted,
    Shed,
    Dropped,
}
impl EncodeOutcome {
    /// Keep a refused picture's changes pending. On a static desktop these
    /// flags wake admission before the next idle repeat and force conversion
    /// of the changed pixels. A deliberate budget drop still consumes its tick.
    fn observe_ui(
        &self,
        menu: &mut crate::couch_menu::VideoOverlay,
        cursor: &butterpollo_input_policy::client_cursor::ClientCursor,
        cursor_gen: u64,
        pointer_left_out: &mut bool,
        leave_pointer_out: bool,
    ) {
        if !matches!(self, Self::Shed) {
            menu.dirty = false;
            *pointer_left_out = leave_pointer_out;
            cursor.observe_frame(cursor_gen);
        }
    }
}
fn encode_outcome(before: Option<Instant>, after: Option<Instant>, dropped: bool) -> EncodeOutcome {
    if dropped {
        EncodeOutcome::Dropped
    } else if submit_accepted(before, after) {
        EncodeOutcome::Accepted
    } else {
        EncodeOutcome::Shed
    }
}

/// Schedules or updates the confirming IDR deadline after an AMF reference-frame
/// invalidation repair. Preserves the original deadline once armed so repeated `0x0301`
/// RFIs cannot starve the 1-second confirming IDR indefinitely, while advancing the
/// required `0x0350` LTR confirmation frame number to the latest repair.
fn arm_confirm_keyframe(
    confirm_keyframe: &mut Option<(Instant, u64)>,
    now: Instant,
    repair_frame: u64,
) {
    *confirm_keyframe = Some(match *confirm_keyframe {
        Some((prev_at, prev)) => (prev_at, prev.max(repair_frame)),
        None => (now + RFI_CONFIRM_KEYFRAME, repair_frame),
    });
}

/// Whether `encode_frame` may omit the pointer from the encoded video and hand its shape to
/// the client-drawn cursor. Only Desktop Duplication and `idd-push` frames whose virtual
/// display driver actively separated the OS cursor qualify; any other frame already has the
/// OS cursor composited by DWM.
fn can_leave_pointer_out(backend: &str, cursor_separated: bool) -> bool {
    backend == "ddx" || (backend == "idd-push" && cursor_separated)
}

/// Whether a fresh cursor-only update on a static desktop can skip GPU encoding and packet
/// transmission after noting out-of-band client-cursor state (`#195`).
///
/// Never skips static repeats (`!fresh`), due ones a cursor move arrives with (`repeat_due`),
/// the stream's first frame or post-recovery frame
/// (`!has_previous_frame`), real desktop updates (`desktop_updated`), host-composited cursor
/// streams (`!leave_pointer_out`), client-cursor toggles (`pointer_toggled`), Couch Menu
/// overlay updates (`menu_dirty`), keyframes/recovery (`keyframe || recovering`), or freshly
/// rebuilt encoders (`rebuilt`).
#[allow(clippy::too_many_arguments)]
const fn should_skip_cursor_only_encode(
    fresh: bool,
    has_previous_frame: bool,
    desktop_updated: bool,
    leave_pointer_out: bool,
    pointer_toggled: bool,
    menu_dirty: bool,
    keyframe: bool,
    recovering: bool,
    rebuilt: bool,
    repeat_due: bool,
) -> bool {
    fresh
        && has_previous_frame
        && !desktop_updated
        && leave_pointer_out
        && !pointer_toggled
        && !menu_dirty
        && !keyframe
        && !recovering
        && !rebuilt
        && !repeat_due
}

/// Whether the picture going to the encoder carries the same pixels as the previous frame so
/// the encoder's repeat cache can skip GPU colour conversion.
const fn is_repeat_picture(
    fresh: bool,
    desktop_updated: bool,
    leave_pointer_out: bool,
    pointer_toggled: bool,
    menu_dirty: bool,
) -> bool {
    let unchanged_cursor_only = !desktop_updated && leave_pointer_out;
    (!fresh || unchanged_cursor_only) && !menu_dirty && !pointer_toggled
}

/// Whether an unchanged repeat can skip per-frame encoder configuration
/// (luminance, overlay and HDR metadata) and use the encoder's repeat cache
/// directly. Frame caps and encoder focus are still checked on every frame;
/// any state-changing event takes the full path, and the periodic metadata
/// refresh is checked separately by the caller.
const fn repeat_fast_path(
    repeat_picture: bool,
    rebuilt: bool,
    keyframe: bool,
    recovering: bool,
    menu_dirty: bool,
    pointer_toggled: bool,
) -> bool {
    repeat_picture && !rebuilt && !keyframe && !recovering && !menu_dirty && !pointer_toggled
}

#[cfg(test)]
mod tests {
    use super::{
        CursorPolicy, CursorPolicyCache, EncodeOutcome, RFI_CONFIRM_KEYFRAME, arm_confirm_keyframe,
        can_leave_pointer_out, encode_outcome, is_repeat_picture, repeat_fast_path,
        should_skip_cursor_only_encode, submit_accepted,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn a_shed_frame_leaves_the_submission_stamp_unchanged() {
        let taken = Instant::now();
        // Accepted: the stamp advanced (or was stamped for the first frame).
        assert!(submit_accepted(None, Some(taken)));
        assert!(submit_accepted(
            Some(taken),
            Some(taken + Duration::from_millis(16))
        ));
        // Shed: `encode_gpu` returned the drained output of earlier frames
        // as `Ok`, but the stamp still names the last frame actually taken,
        // so the caller must not count this picture as submitted.
        assert!(!submit_accepted(Some(taken), Some(taken)));
        assert!(!submit_accepted(None, None));
        assert!(!submit_accepted(Some(taken), None));
    }

    #[test]
    fn a_shed_picture_preserves_menu_and_cursor_changes_for_the_retry() {
        use butterpollo_input_policy::client_cursor::{ClientCursor, CursorShapeRequest};

        let mut menu = crate::couch_menu::VideoOverlay::default();
        menu.dirty = true;
        let cursor = ClientCursor::default();
        let enable = CursorShapeRequest {
            enabled: true,
            max_edge: 96,
            want_position: false,
            want_state: false,
        };
        assert_eq!(cursor.on_request(&enable.encode(), true, 1), Some(true));
        let generation = cursor.toggle_gen();
        let mut pointer_left_out = false;
        let stamp = Instant::now();
        let shed = encode_outcome(Some(stamp), Some(stamp), false);
        shed.observe_ui(&mut menu, &cursor, generation, &mut pointer_left_out, true);
        assert!(menu.dirty);
        assert!(cursor.needs_frame());
        assert!(!pointer_left_out);

        let retry = encode_outcome(Some(stamp), Some(stamp + Duration::from_millis(8)), false);
        retry.observe_ui(&mut menu, &cursor, generation, &mut pointer_left_out, true);
        assert!(!menu.dirty);
        assert!(!cursor.needs_frame());
        assert!(pointer_left_out);

        // A toggle during submission still needs a picture of its own.
        cursor.end(1);
        retry.observe_ui(&mut menu, &cursor, generation, &mut pointer_left_out, true);
        assert!(cursor.needs_frame());
    }

    #[test]
    fn a_budget_drop_is_dropped_not_shed_and_a_refusal_still_sheds() {
        let consumed = Instant::now();
        let later = consumed + Duration::from_millis(16);
        // PyroWave's budget guard: drained output returned `Ok`, the stamp
        // advanced (consumed) and the drop flag was taken. It must classify
        // Dropped -- consumed once, pacing advances -- never Shed, whose
        // instant retry would reset PyroWave's interval and starve every
        // following budget.
        assert!(matches!(
            encode_outcome(Some(consumed), Some(later), true),
            EncodeOutcome::Dropped
        ));
        assert!(matches!(
            encode_outcome(None, Some(later), true),
            EncodeOutcome::Dropped
        ));
        // AMF-style refusal: drained output, stamp unchanged, no drop flag.
        // Still Shed, so the same picture is retried (next period).
        assert!(matches!(
            encode_outcome(Some(consumed), Some(consumed), false),
            EncodeOutcome::Shed
        ));
        assert!(matches!(
            encode_outcome(None, None, false),
            EncodeOutcome::Shed
        ));
        // Encoded / cache-served: stamp advanced, no drop flag.
        assert!(matches!(
            encode_outcome(Some(consumed), Some(later), false),
            EncodeOutcome::Accepted
        ));
        assert!(matches!(
            encode_outcome(None, Some(later), false),
            EncodeOutcome::Accepted
        ));
    }

    #[test]
    fn confirm_keyframe_keeps_original_deadline_under_repeated_rfis() {
        let t0 = Instant::now();
        let mut confirm = None;
        arm_confirm_keyframe(&mut confirm, t0, 10);
        let first_deadline = t0 + RFI_CONFIRM_KEYFRAME;
        assert_eq!(confirm, Some((first_deadline, 10)));

        // A second RFI before the deadline must not push out the confirming IDR deadline,
        // while still advancing the required LTR confirmation frame.
        arm_confirm_keyframe(&mut confirm, t0 + Duration::from_millis(500), 25);
        assert_eq!(confirm, Some((first_deadline, 25)));

        // An older or lower frame estimate must keep both the original deadline and max frame.
        arm_confirm_keyframe(&mut confirm, t0 + Duration::from_millis(900), 20);
        assert_eq!(confirm, Some((first_deadline, 25)));
    }

    #[test]
    fn leave_pointer_out_requires_ddx_or_active_idd_push_separation() {
        assert!(can_leave_pointer_out("ddx", true));
        assert!(can_leave_pointer_out("ddx", false));
        assert!(can_leave_pointer_out("idd-push", true));
        // Critical safety invariant: if `rubylight-vdisplay` lacks `CAP_HARDWARE_CURSOR` or
        // setup failed/deactivated, `idd-push` keeps the OS cursor in video.
        assert!(!can_leave_pointer_out("idd-push", false));
        assert!(!can_leave_pointer_out("wgc", true));
        assert!(!can_leave_pointer_out("wgc", false));
        assert!(!can_leave_pointer_out("amd", true));
    }

    #[test]
    fn static_desktop_cursor_update_is_repeat_only_when_pointer_is_left_out() {
        // Cursor-only update with client-drawn cursor active: video pixels did not change.
        assert!(is_repeat_picture(true, false, true, false, false));
        // Cursor-only update with host-drawn cursor: cursor moved in video, must re-convert.
        assert!(!is_repeat_picture(true, false, false, false, false));
        // Real desktop update: must re-convert even when pointer is left out.
        assert!(!is_repeat_picture(true, true, true, false, false));
        // Toggling client cursor or updating Couch Menu always forces a fresh picture.
        assert!(!is_repeat_picture(true, false, true, true, false));
        assert!(!is_repeat_picture(true, false, true, false, true));
    }

    #[test]
    fn repeat_fast_path_only_skips_configuration_for_plain_repeats() {
        assert!(repeat_fast_path(true, false, false, false, false, false));
        assert!(!repeat_fast_path(false, false, false, false, false, false));
        for state in [
            (true, false, false, false, false),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, true),
        ] {
            assert!(!repeat_fast_path(
                true, state.0, state.1, state.2, state.3, state.4
            ));
        }
    }

    #[test]
    fn cursor_only_encode_skip_fires_only_for_steady_client_drawn_cursor_moves() {
        // Steady-state fresh cursor-only update with client-drawn cursor: skip GPU encode (#195).
        assert!(should_skip_cursor_only_encode(
            true, true, false, true, false, false, false, false, false, false
        ));

        // Static repeat (`!fresh`): must still encode so the picture is sharpened.
        assert!(!should_skip_cursor_only_encode(
            false, true, false, true, false, false, false, false, false, false
        ));
        // Due static repeat (`repeat_due`): must encode so continuous mouse motion never
        // starves static repeats.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, false, false, false, false, false, true
        ));
        // First frame of session / after capture release (`!has_previous_frame`): must encode.
        assert!(!should_skip_cursor_only_encode(
            true, false, false, true, false, false, false, false, false, false
        ));
        // Real desktop update (`desktop_updated`): must encode.
        assert!(!should_skip_cursor_only_encode(
            true, true, true, true, false, false, false, false, false, false
        ));
        // Host-drawn cursor (`!leave_pointer_out`, e.g. Trackpad / WebOS / Void Link): must encode!
        assert!(!should_skip_cursor_only_encode(
            true, true, false, false, false, false, false, false, false, false
        ));
        // Client cursor toggled on/off (`pointer_toggled`): must encode immediately.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, true, false, false, false, false, false
        ));
        // Couch Menu overlay dirty (`menu_dirty`): must encode.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, false, true, false, false, false, false
        ));
        // Keyframe (IDR or Stream DVR) requested: must encode.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, false, false, true, false, false, false
        ));
        // Recovery (IDR or reference frame invalidation) requested: must encode.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, false, false, false, true, false, false
        ));
        // Newly rebuilt encoder / mode switch (`rebuilt`): must encode.
        assert!(!should_skip_cursor_only_encode(
            true, true, false, true, false, false, false, false, true, false
        ));
    }

    #[test]
    fn cursor_policy_cache_recomputes_only_when_a_keyed_input_changes() {
        use crate::state::test_support::Fixture;
        use butterpollo_config::config::Config;
        use butterpollo_input_policy::client_cursor::CursorShapeRequest;
        use butterpollo_media_policy::frame_warp::{FrameWarpRequest, RequestV2};
        use butterpollo_session::session::Role;

        let fixture = Fixture::new();
        let session = fixture.session(fixture.client(u32::MAX), Role::Stream);
        let config = Config::parse("wgc_cursor_capture = false\n").unwrap();
        let mut cache = CursorPolicyCache::new(&session, &config, 0);
        assert_eq!(
            cache.policy,
            CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            }
        );
        assert_eq!(cache.refresh(&session, &config, 0), None);

        // Live client-cursor state changes the desired WGC compositing policy.
        let enable = CursorShapeRequest {
            enabled: true,
            max_edge: 96,
            want_position: false,
            want_state: false,
        };
        assert_eq!(
            session.client_cursor.on_request(&enable.encode(), true, 1),
            Some(true)
        );
        assert_eq!(
            cache.refresh(&session, &config, 0),
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: false,
            })
        );
        assert_eq!(cache.refresh(&session, &config, 0), None);

        // Frame Warp state is keyed even when the policy result stays the same.
        let request = RequestV2::new(FrameWarpRequest {
            enabled: true,
            controller: None,
            mask_max_width: 0,
            lens: true,
        })
        .encode();
        assert_eq!(session.frame_warp.on_request(&request), Some(true));
        assert_eq!(cache.refresh(&session, &config, 0), None);
        assert!(cache.frame_warp_enabled);
        assert_eq!(cache.refresh(&session, &config, 0), None);

        // A changed config revision with changed effective flags pushes the transition.
        let config = Config::parse("wgc_cursor_capture = true\n").unwrap();
        assert_eq!(
            cache.refresh(&session, &config, 1),
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            })
        );
        assert_eq!(cache.refresh(&session, &config, 1), None);
    }
}
