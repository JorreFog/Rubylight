//! Capture admission waits, backpressure handling, and post-encode pacing/phase-lock
//! updates for the video session loop.

use super::super::*;
use super::inline_send::{InlineSender, SendContext};
use butterpollo_media_policy::stream_policy::Pace;

/// Result of checking arrival-pacing, repeat deferral, and encoder/sender backpressure for
/// a captured picture.
pub(super) enum Admission {
    /// Picture is admitted for enhancement and encoding.
    Proceed {
        recovering: bool,
        encoding: usize,
        sending: usize,
        encoding_limit: usize,
    },
    /// Picture was deferred or backpressure was waited on; continue the session loop.
    Wait,
}

/// Recheck after collecting output. A due repeat only needs the watchdog
/// while an input is still pending. Otherwise return to admission immediately.
fn repeat_wait_deadline(
    now: Instant,
    period: Duration,
    timed_until: Option<Instant>,
    pending: bool,
) -> Option<Instant> {
    if let Some(due) = timed_until.filter(|&due| due > now) {
        Some(due.min(now + period))
    } else {
        pending.then(|| now + OUTPUT_EVENT_WATCHDOG.min(period))
    }
}

/// Waits on the fixed grid cadence before polling capture when arrival pacing is disabled.
#[allow(clippy::too_many_arguments)]
pub(super) fn wait_grid_cadence(
    ctx: &SendContext<'_>,
    cadence: &butterpollo_media_policy::stream_policy::Cadence,
    encoder: &mut Option<Encoder>,
    recovery: &mut EncoderRecovery,
    inline_sender: &mut InlineSender,
    peer: SocketAddr,
    latest: &Source,
    admission_trace: &mut Option<AdmissionTrace>,
) -> Result<()> {
    let due = cadence.deadline();
    if Instant::now() >= due {
        return Ok(());
    }
    AdmissionTrace::measure(admission_trace, AdmissionWait::Grid, || -> Result<()> {
        while Instant::now() < due {
            // A poll can block for the encoder's 1 ms query
            // timeout; close to the grid tick it would overshoot.
            if encoder.as_ref().is_some_and(|e| recovery.pending(e))
                && poll_fits(encoder.as_ref(), Instant::now(), due)
            {
                let poll_tick = Instant::now();
                let output = recovery.collect(encoder, &ctx.s.launch.warnings, Instant::now)?;
                inline_sender.send_frames(ctx, output, peer, Duration::ZERO, latest, poll_tick)?;
                let now = Instant::now();
                if now < due {
                    if encoder.as_ref().is_some_and(|e| recovery.pending(e))
                        && poll_fits(encoder.as_ref(), now, due)
                    {
                        let (until, output) = output_wait(encoder.as_ref(), now, due);
                        ctx.timer.until_or_event(until, output)?;
                    } else {
                        ctx.timer.until(due);
                    }
                }
            } else {
                ctx.timer.until(due);
            }
        }
        Ok(())
    })
}

/// Runs arrival-pacing deferral, repeat throttling, and encoder/sender backpressure checks.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_admission(
    ctx: &SendContext<'_>,
    encoder: &mut Option<Encoder>,
    recovery: &mut EncoderRecovery,
    inline_sender: &mut InlineSender,
    pacer: &mut butterpollo_media_policy::stream_policy::Pacer,
    menu: &mut crate::couch_menu::VideoOverlay,
    latest: &Source,
    capture_wake: &capture::Consumer,
    raw_image: &Arc<GpuImage>,
    desktop_updated: bool,
    last_image: &Option<std::sync::Weak<GpuImage>>,
    stream: &butterpollo_media_policy::rtsp::Negotiated,
    still: &butterpollo_media_policy::stream_policy::StillRefresh,
    pacing: &capture::PacingSnapshot,
    arrival_pacing: bool,
    rebuild_encoder: bool,
    peer: SocketAddr,
    capture_tick: Instant,
    first_seen: &mut Option<(usize, Instant, Option<Duration>, Option<Instant>)>,
    admission_trace: &mut Option<AdmissionTrace>,
) -> Result<Admission> {
    let s = ctx.s;
    let period = ctx.stream_period;
    let fresh = last_image
        .as_ref()
        .is_none_or(|previous| !std::ptr::eq(previous.as_ptr(), Arc::as_ptr(raw_image)));
    let pace_candidate =
        arrival_pacing && fresh && !rebuild_encoder && !s.idr.load(Ordering::Acquire);
    // Check the atomic mirror so clean steady-state frames skip the mutex.
    let invalidation_clear = !pace_candidate || !s.invalidation_pending.load(Ordering::Acquire);
    let interval = pacing.picture_interval;
    let pace = if !pace_candidate || !invalidation_clear {
        Pace::Claim
    } else if let Some(due) = still.beat() {
        if Instant::now() < due {
            Pace::WaitUntil(due)
        } else {
            Pace::Claim
        }
    } else if !desktop_updated
        && !s.config.vrr_low_latency
        && !s.client_cursor.active()
        && !s.client_cursor.needs_frame()
    {
        pacer.decide_composited_cursor(
            Instant::now(),
            raw_image.captured,
            interval,
            raw_image.gpu.refresh_hz(),
        )
    } else {
        // Keep the actual capture flag for Phase Lock's source timestamp,
        // even when a pointer snapshot carries a desktop new to this stream.
        pacer.decide_capture(
            Instant::now(),
            raw_image.captured,
            interval,
            raw_image.desktop_updated,
        )
    };
    if let Pace::WaitUntil(deadline) = pace {
        AdmissionTrace::measure(
            admission_trace,
            AdmissionWait::FreshRate,
            || -> Result<()> {
                let key = Arc::as_ptr(raw_image) as usize;
                if first_seen.is_none_or(|(seen, ..)| seen != key) {
                    *first_seen = Some((key, Instant::now(), interval, Some(deadline)));
                }
                // A poll can block for the encoder's 1 ms query
                // timeout; close to the claim it would overshoot.
                if encoder.as_ref().is_some_and(|e| recovery.pending(e))
                    && poll_fits(encoder.as_ref(), Instant::now(), deadline)
                {
                    let output = recovery.collect(encoder, &s.launch.warnings, Instant::now)?;
                    inline_sender.send_frames(
                        ctx,
                        output,
                        peer,
                        Duration::ZERO,
                        latest,
                        capture_tick,
                    )?;
                }
                let now = Instant::now();
                let (until, output) = if encoder.as_ref().is_some_and(|e| recovery.pending(e))
                    && poll_fits(encoder.as_ref(), now, deadline)
                {
                    output_wait(encoder.as_ref(), now, deadline)
                } else {
                    (deadline, None)
                };
                // The claim itself is met precisely; a poll for the
                // encoder's output is not worth spinning for.
                if until == deadline && output.is_none() {
                    latest.wait_if_current_precise(ctx.timer, capture_wake, raw_image, until)?;
                } else {
                    latest.wait_if_current_or(ctx.timer, capture_wake, raw_image, until, output)?;
                }
                Ok(())
            },
        )?;
        return Ok(Admission::Wait);
    }
    // A changed menu panel is encoded at once, like a recovery.
    menu.poll(&s.couch_menu, [stream.width, stream.height]);
    let recovering = menu.dirty
        || s.idr.load(Ordering::Acquire)
        || s.dvr.keyframe_pending()
        || s.client_cursor.needs_frame()
        || s.invalidation_pending.load(Ordering::Acquire);
    // An unchanged picture goes out again when it is due. A recovery request
    // on a moving picture rides the next new frame; only a still one is
    // encoded again at once.
    let reencode_at = if recovering {
        butterpollo_media_policy::stream_policy::reencode_at(
            raw_image.captured,
            period,
            pacing.source_interval,
            still.due(),
        )
    } else {
        still.due()
    };
    let timed_repeat = !fresh && Instant::now() < reencode_at;
    let busy_repeat = !fresh
        && !timed_repeat
        && encoder.as_ref().is_some_and(|active| {
            recovery.pending(active)
                && encoder_backlog::defer_repeat_for_busy_encoder(
                    recovering,
                    recovery.backlog(active),
                    active.backlog_limit(),
                    active
                        .last_submitted()
                        .map_or(Duration::MAX, |at| at.elapsed()),
                )
        });
    if !rebuild_encoder && (timed_repeat || busy_repeat) {
        AdmissionTrace::measure(admission_trace, AdmissionWait::Repeat, || -> Result<()> {
            if encoder.as_ref().is_some_and(|e| recovery.pending(e)) {
                let output = recovery.collect(encoder, &s.launch.warnings, Instant::now)?;
                inline_sender.send_frames(
                    ctx,
                    output,
                    peer,
                    Duration::ZERO,
                    latest,
                    capture_tick,
                )?;
            }
            let now = Instant::now();
            let pending = encoder.as_ref().is_some_and(|e| recovery.pending(e));
            let Some(cap) =
                repeat_wait_deadline(now, period, timed_repeat.then_some(reencode_at), pending)
            else {
                return Ok(());
            };
            let (until, output) = if pending {
                output_wait(encoder.as_ref(), now, cap)
            } else {
                (cap, None)
            };
            latest.wait_if_current_or(ctx.timer, capture_wake, raw_image, until, output)?;
            Ok(())
        })?;
        return Ok(Admission::Wait);
    }
    // A picture claimed while the encoder is behind only
    // waits in its queue: take its output first, then
    // claim the newest picture.
    // A frame still being sent on a paced link counts too.
    // A frame waiting behind it is skipped on a keyframe
    // request: the client would discard it, and the
    // keyframe would wait for it.
    let recovery_lead = encoder
        .as_ref()
        .and_then(Encoder::recovery_lead)
        .map(|lead| lead.min(period));
    let sending = match inline_sender.video_sender.get() {
        Some(sender) => {
            if s.idr.load(Ordering::Acquire) {
                sender.skip_pending()?;
            }
            // Claim the newest picture near the end of an IDR,
            // only when this encoder demonstrated a safe lead.
            sender.claim_backlog(recovery_lead)?
        }
        None => 0,
    };
    let encoding = encoder.as_ref().map_or(0, |e| recovery.backlog(e));
    let encoding_limit = encoder
        .as_ref()
        .map_or(encoder_backlog::DEFAULT_LIMIT, |encoder| {
            if inline_sender.video_sender.get().is_some() {
                encoder.recovery_backlog_limit()
            } else {
                EncoderOutput::backlog_limit(encoder)
            }
        });
    let pressure = encoder_backlog::backpressure(encoding, sending, encoding_limit);
    if !rebuild_encoder && pressure != Backpressure::None {
        if pressure == Backpressure::Sender {
            AdmissionTrace::measure(admission_trace, AdmissionWait::Sender, || -> Result<()> {
                // Network occupancy must not start encoder stall recovery.
                recovery.full_backlog = None;
                if encoder.as_ref().is_some_and(|e| recovery.pending(e)) {
                    let output = recovery.collect(encoder, &s.launch.warnings, Instant::now)?;
                    let idle = output.is_empty();
                    inline_sender.send_frames(
                        ctx,
                        output,
                        peer,
                        Duration::ZERO,
                        latest,
                        capture_tick,
                    )?;
                    if idle {
                        wait_for_output(ctx.timer, recovery, encoder.as_ref())?;
                    }
                } else {
                    inline_sender
                        .video_sender
                        .get()
                        .unwrap()
                        .wait_for_capacity(
                            encoder_backlog::total_limit(encoding_limit),
                            period,
                            recovery_lead,
                        )?;
                }
                Ok(())
            })?;
            return Ok(Admission::Wait);
        }
        // Poll before recreating a silent encoder. A conversion that still
        // blocks the oldest input gets a bounded wait on the same encoder.
        AdmissionTrace::measure(admission_trace, AdmissionWait::Encoder, || -> Result<()> {
            if let Some(output) = recovery.poll_full(encoder, &s.launch.warnings, Instant::now)? {
                let idle = output.is_empty();
                inline_sender.send_frames(
                    ctx,
                    output,
                    peer,
                    Duration::ZERO,
                    latest,
                    capture_tick,
                )?;
                if idle {
                    wait_for_output(ctx.timer, recovery, encoder.as_ref())?;
                }
            }
            Ok(())
        })?;
        return Ok(Admission::Wait);
    }
    recovery.full_backlog = None;
    Ok(Admission::Proceed {
        recovering,
        encoding,
        sending,
        encoding_limit,
    })
}

/// Phase Lock interval for Fixed Grid pacing: keeps continuous steering (no discrete 2x/3x
/// picture steps) while standing aside with hysteresis when the source presents at or below
/// the stream rate. Only desktop pictures vote on source cadence, so pointer-only updates
/// never disturb hysteresis or flap Phase Lock on static menus.
fn grid_phase_interval(
    s: &Session,
    at: Instant,
    period: Duration,
    fresh_desktop: bool,
    pacing: &capture::PacingSnapshot,
    display_hz: Option<u32>,
) -> Option<Duration> {
    let mut sync = s.phase_sync.lock().unwrap();
    let observed_picture = if fresh_desktop {
        let (picture, mean) = butterpollo_media_policy::phase_sync::PhaseSync::grid_source_cadence(
            pacing.picture_interval,
            pacing.picture_mean,
            pacing.source_interval,
            pacing.source_rate,
        );
        let (source_picture, source_mean) =
            effective_phase_source(period, picture, mean, display_hz);
        sync.set_grid_source(source_picture, source_mean, period);
        picture
    } else {
        None
    };
    let log_picture = observed_picture.or(pacing.picture_interval);
    let interval = sync.interval(at, period);
    match sync.aside_changed() {
        Some(true) => tracing::info!(
            client = %s.launch.client.name,
            picture_ns = log_picture.map_or(0, |picture| picture.as_nanos() as u64),
            stream_period_ns = period.as_nanos() as u64,
            "phase lock stands aside on fixed grid: the source presents at the stream rate, so grid cadence aligns to capture readiness instead of holding frames"
        ),
        Some(false) => tracing::info!(
            client = %s.launch.client.name,
            "phase lock steers fixed grid frames again"
        ),
        None => {}
    }
    let interval = interval?;
    if sync.log_due(at) {
        tracing::info!(
            client = %s.launch.client.name,
            interval_ns = interval.as_nanos() as u64,
            stream_period_ns = period.as_nanos() as u64,
            picture_ns = log_picture.map_or(0, |picture| picture.as_nanos() as u64),
            "phase lock applied"
        );
    }
    Some(interval)
}

/// A new picture of the source that went to the encoder.
pub(super) struct NewPicture {
    pub(super) presented: Instant,
    /// When the host had it.
    pub(super) ready: Instant,
    /// Not just a pointer drawn into the video.
    pub(super) desktop_updated: bool,
}

/// Moves the stream's pacing past a new picture encoded at `begin`: arrival pacing or the fixed
/// grid, the client's phase lock, and the capture claim grid. An unchanged picture sent again
/// moves none of them: a resend that spent credit or took a slot held up the next new picture.
#[allow(clippy::too_many_arguments)]
pub(super) fn advance_pacing(
    s: &Session,
    latest: &Source,
    capture_wake: &Arc<capture::Consumer>,
    pacer: &mut butterpollo_media_policy::stream_policy::Pacer,
    cadence: &mut butterpollo_media_policy::stream_policy::Cadence,
    phase_locked: &mut bool,
    grid_period: &mut Duration,
    begin: Instant,
    period: Duration,
    arrival_pacing: bool,
    phase_lock_enabled: bool,
    picture: NewPicture,
    pacing: &capture::PacingSnapshot,
    display_hz: Option<u32>,
) {
    let display_hz = display_hz
        .or_else(|| latest.published_refresh_hz())
        .filter(|&hz| hz > 1);
    if !phase_lock_enabled {
        s.phase_sync.lock().unwrap().set_enabled(false);
    }
    if arrival_pacing {
        // Bank and spend credit at the period that was in force up to `begin`
        // before applying any Phase Lock period step for the next interval.
        // Pass the actual claimed capture timestamp and `desktop_updated` flag so
        // IDR/rebuild pacing bypasses and pointer-only DDX updates always anchor
        // the next step to the underlying desktop picture.
        pacer.claimed_capture(
            begin,
            picture.presented,
            picture.ready,
            picture.desktop_updated,
        );
        // Phase lock: holding frames here would only move the
        // wait from the client to the host, so the lock sets
        // the rate cap to the client's refresh instead. True VRR/ARR
        // clients stop sending 0x5530 reports; a client that requested
        // VRR at launch but fell back to a fixed-refresh latch (Desktop
        // V-Sync fallback or Android non-ARR hostFrameTimes) still sends
        // reports and gets full steering with 0.75 spacing and unity refill.
        match phase_lock_enabled
            .then(|| {
                phase_interval(
                    s,
                    begin,
                    period,
                    pacing.picture_interval,
                    pacing.picture_mean,
                    display_hz,
                )
            })
            .flatten()
        {
            Some((interval, step)) => {
                *phase_locked = true;
                *grid_period = interval;
                pacer.set_phase_locked(begin, true);
                pacer.set_phase_step(step);
                pacer.set_period(begin, interval);
            }
            None => {
                if std::mem::take(phase_locked) {
                    *grid_period = period;
                    pacer.set_phase_locked(begin, false);
                    pacer.set_phase_step(None);
                    pacer.set_period(begin, period);
                }
            }
        }
        latest.update_claim_grid(capture_wake, *grid_period, pacer.allowed_at(begin));
    } else {
        // Phase lock: the grid follows the client's refresh, at a
        // phase that gets frames there just before its latch, while
        // standing aside with hysteresis for sources presenting at or
        // below the stream rate so Fixed Grid aligns naturally to
        // capture readiness.
        // Without reports this is the original fixed-period path.
        match phase_lock_enabled
            .then(|| {
                grid_phase_interval(
                    s,
                    begin,
                    period,
                    picture.desktop_updated,
                    pacing,
                    display_hz,
                )
            })
            .flatten()
        {
            Some(interval) => {
                cadence.submitted_after(begin, interval);
                *phase_locked = true;
                *grid_period = interval;
            }
            None => {
                if picture.desktop_updated {
                    // `ready` is the host acquisition instant (capturing
                    // WGC `present -> acquired` delay before any grid wait; note
                    // `Capture::set_claim_grid` only feeds `idd-push`'s rate hint), so
                    // aligning `Cadence` to it keeps Fixed Grid just behind frame
                    // readiness without forming a feedback loop with `update_claim_grid`.
                    cadence.submitted_captured(begin, picture.ready);
                } else {
                    cadence.submitted(begin);
                }
                if std::mem::take(phase_locked) {
                    *grid_period = period;
                }
            }
        }
        latest.update_claim_grid(capture_wake, *grid_period, cadence.deadline());
    }
}

#[test]
fn repeat_wait_ends_when_the_last_output_is_collected_and_the_repeat_is_due() {
    let now = Instant::now();
    let period = Duration::from_millis(16);
    assert_eq!(
        repeat_wait_deadline(now, period, None, true),
        Some(now + OUTPUT_EVENT_WATCHDOG)
    );
    assert_eq!(repeat_wait_deadline(now, period, None, false), None);
    assert_eq!(repeat_wait_deadline(now, period, Some(now), false), None);
    assert_eq!(
        repeat_wait_deadline(now, period, Some(now + period * 2), false),
        Some(now + period)
    );
}
