//! Encoder input: preparing and submitting a surface, the per-frame bitrate
//! and frame cap, waiting for queue capacity, and re-encoding a cut as a
//! keyframe.
use super::repeat_cache::{CachedConverted, CachedTexture, RepeatKey};
use super::*;

/// Queue-drain wait duration that triggers a slow-drain diagnostic (~one 120 Hz
/// frame interval, catching VCN5 high-refresh backpressure stalls early).
const SLOW_QUEUE_DRAIN: Duration = Duration::from_millis(8);
/// The pre-existing queue-drain bound. Recovery/IDR frames keep it: they must
/// go through, so blocking there is correct and expiry still fails the encode.
pub(super) const QUEUE_DRAIN_LEGACY_BUDGET: Duration = Duration::from_millis(100);
/// How long an ordinary submission may wait for queue capacity before it is
/// shed instead: one negotiated frame interval (`1 s / fps`), clamped to
/// [`QUERY_TIMEOUT`] below (one driver poll) and the legacy bound above.
/// Derivation source: `Negotiated::fps_millihz`, the same rate `SetDuration`
/// is written from; a zero rate (unreachable in a live config, which divides
/// by it) falls back to the legacy bound.
pub(super) fn capacity_wait_budget(fps_millihz: u32) -> Duration {
    if fps_millihz == 0 {
        return QUEUE_DRAIN_LEGACY_BUDGET;
    }
    let interval_ns = 1_000_000_000_000u64 / u64::from(fps_millihz);
    Duration::from_nanos(interval_ns).clamp(QUERY_TIMEOUT, QUEUE_DRAIN_LEGACY_BUDGET)
}
/// A long-term reference repair is an inter frame, but the client cannot
/// resume decoding until it arrives. Both queue waits must protect it.
fn recovery_submission(idr: bool, ltr_repair: bool) -> bool {
    idr || ltr_repair
}
/// An expired capacity wait may shed only an ordinary frame.
pub(super) fn should_skip_submit(must_submit: bool, elapsed: Duration, budget: Duration) -> bool {
    !must_submit && elapsed >= budget
}
/// Deadline for an `AMF_INPUT_FULL` wait, from the first full response: the
/// same origin [`should_skip_submit`]'s elapsed is measured from. A deadline
/// taken before the submit loop instead could expire while the frame had
/// waited less than its budget since the first full response, firing the
/// rebuild bail where shedding the frame was due.
pub(super) fn input_full_deadline(
    first_full: Instant,
    must_submit: bool,
    budget: Duration,
) -> Instant {
    first_full
        + if must_submit {
            QUEUE_DRAIN_LEGACY_BUDGET
        } else {
            budget
        }
}
/// Whether a run of consecutive sheds has lasted long enough to be a stalled
/// encoder rather than backpressure: `span` (first shed of the run to now)
/// reaches the 2 s `UNRETURNED_AFTER` bound from `amf.rs`, the same bound
/// after which an accepted frame still held by AMF is recovered as lost. A
/// permanent stall whose output completes but whose inputs are never
/// released would otherwise shed every frame as an empty success forever,
/// never tripping `expire_unreturned` or the host stall watchdog; escalating
/// here fails the encode so the existing host rebuild path fires instead.
pub(super) fn skip_escalation_due(consecutive_skips: u64, span: Duration) -> bool {
    consecutive_skips > 0 && span >= UNRETURNED_AFTER
}
/// Outcome of [`Encoder::wait_capacity`]: the queue drained, or an ordinary
/// submission was shed before it was prepared (the encoder's reference chain
/// only ever contains frames actually submitted, so shedding is safe). The
/// carried output is whatever completed during the wait, either way.
pub(super) enum CapacityWait {
    Ready(Vec<Encoded>),
    Skipped(Vec<Encoded>),
}

/// High-refresh (VCN5 / RDNA 4) encoder queue-drain telemetry accumulated
/// around [`Encoder::wait_capacity`] and `SubmitInput` backpressure loops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct QueueDrainTelemetry {
    pub(super) capacity_waits: u64,
    pub(super) capacity_iterations: u64,
    pub(super) capacity_wait_us: u64,
    pub(super) max_capacity_wait_us: u64,
    pub(super) ownership_waits: u64,
    pub(super) ownership_wait_us: u64,
    pub(super) max_ownership_wait_us: u64,
    pub(super) input_full_retries: u64,
    pub(super) input_full_waits: u64,
    pub(super) input_full_wait_us: u64,
    pub(super) max_input_full_wait_us: u64,
    pub(super) slow_drains: u64,
    pub(super) capacity_skips: u64,
    pub(super) input_full_skips: u64,
    /// Sheds since the last SubmitInput acceptance; resets on acceptance.
    pub(super) consecutive_skips: u64,
    /// When the current run of consecutive sheds began (its first shed).
    consecutive_skip_since: Option<Instant>,
    /// When the previous shed happened: a shed after an idle gap at least
    /// the escalation bound long starts a fresh run instead of inheriting
    /// the pre-gap span (which would escalate on the first resumed frame).
    last_consecutive_skip: Option<Instant>,
}

impl QueueDrainTelemetry {
    pub(super) fn record_capacity_wait(&mut self, elapsed: Duration, iterations: u64) -> bool {
        let us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        self.capacity_waits += 1;
        self.capacity_iterations += iterations;
        self.capacity_wait_us = self.capacity_wait_us.saturating_add(us);
        self.max_capacity_wait_us = self.max_capacity_wait_us.max(us);
        let slow = elapsed >= SLOW_QUEUE_DRAIN;
        if slow {
            self.slow_drains += 1;
        }
        slow
    }

    pub(super) fn record_ownership_wait(&mut self, elapsed: Duration) {
        let us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        self.ownership_waits += 1;
        self.ownership_wait_us = self.ownership_wait_us.saturating_add(us);
        self.max_ownership_wait_us = self.max_ownership_wait_us.max(us);
    }

    pub(super) fn record_input_full_wait(&mut self, elapsed: Duration, retries: u64) -> bool {
        let us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        self.input_full_waits += 1;
        self.input_full_retries = self.input_full_retries.saturating_add(retries);
        self.input_full_wait_us = self.input_full_wait_us.saturating_add(us);
        self.max_input_full_wait_us = self.max_input_full_wait_us.max(us);
        let slow = elapsed >= SLOW_QUEUE_DRAIN;
        if slow {
            self.slow_drains += 1;
        }
        slow
    }

    pub(super) fn record_capacity_skip(&mut self) {
        self.capacity_skips = self.capacity_skips.saturating_add(1);
        self.record_consecutive_skip(Instant::now());
    }

    pub(super) fn record_input_full_skip(&mut self) {
        self.input_full_skips = self.input_full_skips.saturating_add(1);
        self.record_consecutive_skip(Instant::now());
    }

    /// Extend the current run of consecutive sheds, starting it at `now` if
    /// the last shed was already followed by a SubmitInput acceptance, or if
    /// encoding was idle at least the escalation bound since the last shed
    /// (a resumed stream must not escalate on its first shed from a span
    /// accumulated before the gap).
    pub(super) fn record_consecutive_skip(&mut self, now: Instant) {
        let stale = self
            .last_consecutive_skip
            .is_some_and(|last| now.saturating_duration_since(last) >= UNRETURNED_AFTER);
        if self.consecutive_skips == 0 || stale {
            self.consecutive_skip_since = Some(now);
            self.consecutive_skips = 1;
        } else {
            self.consecutive_skips = self.consecutive_skips.saturating_add(1);
        }
        self.last_consecutive_skip = Some(now);
    }

    /// SubmitInput accepted a frame: the stall run, if any, is over.
    pub(super) fn record_submit_accepted(&mut self) {
        self.consecutive_skips = 0;
        self.consecutive_skip_since = None;
        self.last_consecutive_skip = None;
    }

    /// How long the current run of consecutive sheds has spanned.
    pub(super) fn consecutive_skip_span(&self, now: Instant) -> Duration {
        self.consecutive_skip_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    pub(super) fn total_wait_us(&self) -> u64 {
        self.capacity_wait_us
            .saturating_add(self.input_full_wait_us)
    }

    pub(super) fn max_wait_us(&self) -> u64 {
        self.max_capacity_wait_us
            .max(self.max_input_full_wait_us)
            .max(self.max_ownership_wait_us)
    }
}

pub(super) fn acknowledge_keyframe(
    idr: bool,
    result: AMF_RESULT,
    recover: &mut bool,
    metadata: &mut metadata::State,
) {
    // All reasons are satisfied by the same accepted keyframe. A non-IDR
    // must retain a recovery request raised by poll() during backpressure.
    if idr && result == AMF_RESULT_AMF_OK {
        *recover = false;
        metadata.submitted(result);
    }
}
/// The pace-based cap target keyframes are measured against: none for an
/// explicit `amd_max_frame_size` (including driver default), which is the
/// user's limit, not the host's.
pub(super) fn frame_cap_target(automatic: bool, bytes: u64) -> Option<u64> {
    (automatic && bytes > 0).then_some(bytes)
}

impl Encoder {
    pub(super) fn prepare_surface(
        &mut self,
        surface: *mut AMFSurface,
        idr: bool,
    ) -> Result<(butterpollo_media_policy::ltr::Plan, bool)> {
        let (plan, idr, ltr_rejected) =
            self.prepare_surface_at(surface, self.index as u64 + 1, idr)?;
        if ltr_rejected {
            self.references.disable();
        }
        Ok((plan, idr))
    }
    /// [`Self::prepare_surface`] for wire frame `frame`: a re-encode prepares
    /// the frame already submitted again. It changes only the surface: when
    /// the surface rejects the LTR properties, the plan is the keyframe of
    /// disabled references and the caller disables them (the third value)
    /// once that is certain.
    fn prepare_surface_at(
        &mut self,
        surface: *mut AMFSurface,
        frame: u64,
        mut idr: bool,
    ) -> Result<(butterpollo_media_policy::ltr::Plan, bool, bool)> {
        let mut plan = self.references.plan(frame, idr);
        let [_, _, mark, reference] = self.ltr_properties();
        let apply = |name: &'static str, value: AMFVariantStruct| -> Result<()> {
            // SAFETY: Both callers own surface throughout preparation. These local
            // variants have matching scalar tags, and AMF copies them and the terminated
            // property name synchronously while the runtime remains loaded.
            unsafe {
                check(((*(*surface).pVtbl).SetProperty.unwrap())(
                    surface,
                    static_wide(name).as_ptr(),
                    value,
                ))
            }
        };
        let ltr = (|| -> Result<()> {
            if let Some(slot) = plan.mark {
                apply(mark, int(slot as i64))?;
            }
            if let Some(slot) = plan.reference {
                apply(reference, int(1 << slot))?;
            }
            Ok(())
        })();
        let ltr_rejected = ltr.is_err();
        if let Err(error) = ltr {
            tracing::warn!(%error,"AMF LTR surface rejected; requesting a larger IDR recovery frame. Disable amd_ltr_frames if this repeats");
            idr = true;
            plan = butterpollo_media_policy::ltr::References::disabled_keyframe_plan();
        }
        if idr {
            apply(
                match self.codec {
                    0 => "ForcePictureType",
                    1 => "HevcForcePictureType",
                    _ => "Av1ForceFrameType",
                },
                int(if self.codec == 2 { 1 } else { 2 }),
            )?;
            // A requested keyframe must start a fresh decoder: a client that
            // reset its decoder otherwise stays frozen. AV1 repeats its
            // sequence header only when asked, as the original backend did.
            let headers: &[&str] = match self.codec {
                0 => &["InsertSPS", "InsertPPS"],
                1 => &["HevcInsertHeader"],
                _ => &["Av1ForceInsertSequenceHeader"],
            };
            for header in headers {
                apply(header, gpu::boolean(true))?;
            }
        }
        // LTR rejection can force a keyframe here even when the caller did not
        // request one. Retain that effective type for acknowledgements and output.
        Ok((plan, idr, ltr_rejected))
    }
    /// A CPU image, such as the codec probe's, goes through the same GPU
    /// conversion as a capture.
    pub fn encode(&mut self, image: &Image, idr: bool, bitrate: u32) -> Result<Vec<Encoded>> {
        anyhow::ensure!(
            self.overlay.is_none(),
            "couch menu: needs wgc_direct_encoder_input"
        );
        let image = GpuImage::upload(&self._device, image).context("AMF image upload")?;
        self.encode_gpu(&image, idr, bitrate)
    }
    /// Apply a pace-based encoded-byte budget. An explicit user setting,
    /// including driver default (zero), is preserved. Optional property failures
    /// warn without interrupting the stream; return only the observed limit.
    /// An automatic cap in frame mode is written under `bytes` while AMF's
    /// keyframes overshoot it ([`KeyframeCapScale`]), never under `floor`;
    /// submissions keep `bytes` as their target.
    pub fn set_frame_cap(&mut self, bytes: u64, floor: u64) -> Option<u64> {
        let target = bytes;
        self.frame_cap_target = frame_cap_target(self.frame_cap.automatic(), target);
        let bytes = butterpollo_media_policy::encoder_policy::keyframe_cap_bytes(
            self.frame_cap.automatic(),
            self.slice_blocks,
            &self.keyframe_cap,
            target,
            floor,
        );
        let component = self.component;
        self.frame_cap
            .update_toward(self.codec, bytes, target, &self.warnings, |name, bits| {
                // SAFETY: Self owns the live component/runtime for this entire
                // update. SetProperty copies the terminated name and integer.
                unsafe {
                    let result = check(((*(*component).pVtbl).SetProperty.unwrap())(
                        component,
                        static_wide(name).as_ptr(),
                        int(bits),
                    ));
                    (result, Self::read_static_component(component, name))
                }
            })
    }
    pub fn frame_cap(&self) -> Option<u64> {
        self.frame_cap.effective()
    }
    /// The largest inter frame sent as encoded ([`reencodes_cut`]), with an
    /// automatic frame cap only: an explicit `amd_max_frame_size` is kept.
    pub fn set_cut_limit(&mut self, bytes: u64) {
        self.cut_limit = (self.frame_cap.automatic() && bytes > 0).then_some(bytes);
    }
    pub fn reencoded_cuts(&self) -> u64 {
        self.reencoded_cuts
    }
    /// Keyframes AMF made more than 1.1 times the cap the host asked for.
    pub fn keyframes_over_cap(&self) -> u64 {
        self.keyframes_over_cap
    }
    pub fn keyframe_cap_scale(&self) -> f64 {
        self.keyframe_cap.scale()
    }
    /// See [`crate::encoder::Encoder::raise_limit`].
    pub fn raise_limit(&self) -> Option<u32> {
        self.rate_control.raise_limit()
    }
    pub fn set_raised(&mut self, raised: bool) {
        self.rate_control.raised = raised;
    }
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        let component = self.component;
        let updated = self.rate_control.update(
            self.codec,
            bitrate,
            Instant::now(),
            &self.warnings,
            |name| {
                // SAFETY: Self retains the component/runtime and its borrowed
                // property info. Null checks and INT64 tags precede all reads;
                // only copied integers escape this call.
                unsafe {
                    let mut current = int(0);
                    let mut info = ptr::null();
                    let table = &*(*component).pVtbl;
                    let wide_name = static_wide(name).as_ptr();
                    if (table.GetProperty.unwrap())(component, wide_name, &mut current)
                        != AMF_RESULT_AMF_OK
                        || current.type_ != AMF_VARIANT_TYPE_AMF_VARIANT_INT64
                        || (table.GetPropertyInfo.unwrap())(component, wide_name, &mut info)
                            != AMF_RESULT_AMF_OK
                        || info.is_null()
                    {
                        return None;
                    }
                    Some(rate_control::Limit {
                        value: current.__bindgen_anon_1.int64Value,
                        minimum: ((*info).minValue.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64)
                            .then(|| (*info).minValue.__bindgen_anon_1.int64Value),
                        maximum: ((*info).maxValue.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64)
                            .then(|| (*info).maxValue.__bindgen_anon_1.int64Value),
                    })
                }
            },
            |name, value| {
                // SAFETY: The live component copies the terminated name and
                // the correctly tagged integer during SetProperty.
                unsafe {
                    check(((*(*component).pVtbl).SetProperty.unwrap())(
                        component,
                        static_wide(name).as_ptr(),
                        int(value),
                    ))
                    .with_context(|| format!("AMF property {name}"))
                }
            },
        );
        if updated {
            self.frame_cap
                .observe(self.read_static(rate_control::frame_cap_name(self.codec)));
        }
        Ok(())
    }
    pub fn accepts_gpu_device(&self, image: &GpuImage) -> bool {
        self.matches_capture_device(image)
            && (self.compute.is_none() || crate::compute::shareable(&image.texture))
    }
    pub fn matches_capture_device(&self, image: &GpuImage) -> bool {
        self._device.device.as_raw() == image.gpu.device.as_raw()
    }
    fn wait_capacity(&mut self, must_submit: bool) -> Result<CapacityWait> {
        // Only a full queue waits: a poll blocks for the query timeout while a
        // frame is in flight, which delayed submitting the next frame.
        if self.in_flight.len() < AMF_SURFACE_LIMIT && self.ownership.retained() < AMF_SURFACE_LIMIT
        {
            return Ok(CapacityWait::Ready(Vec::new()));
        }
        let budget = capacity_wait_budget(self.config.fps_millihz());
        let mut output = Vec::new();
        let started = Instant::now();
        let deadline = started
            + if must_submit {
                QUEUE_DRAIN_LEGACY_BUDGET
            } else {
                budget
            };
        let mut iterations = 0u64;
        while self.in_flight.len() >= AMF_SURFACE_LIMIT
            || self.ownership.retained() >= AMF_SURFACE_LIMIT
        {
            iterations += 1;
            let queried = Instant::now();
            output.extend(self.poll_now()?);
            let remaining = deadline.saturating_duration_since(Instant::now());
            // One lock for the count and, while the driver owns every
            // input, the wait for its release notification. Output can be
            // complete while AMF still owns every input: QueryOutput then
            // returns immediately, so the release notification is the wait.
            // At the deadline the wait is zero and only reads the count.
            let waiting_ownership = self.ownership.retained() >= AMF_SURFACE_LIMIT;
            let ownership_started = waiting_ownership.then(Instant::now);
            let retained = self
                .ownership
                .wait_below(AMF_SURFACE_LIMIT, remaining.min(QUERY_TIMEOUT));
            if let Some(own_start) = ownership_started {
                self.drain_telemetry
                    .record_ownership_wait(own_start.elapsed());
            }
            // A completion at the deadline still frees capacity successfully.
            if self.in_flight.len() < AMF_SURFACE_LIMIT && retained < AMF_SURFACE_LIMIT {
                break;
            }
            if remaining.is_zero() {
                let elapsed = started.elapsed();
                let _ = self
                    .drain_telemetry
                    .record_capacity_wait(elapsed, iterations);
                if should_skip_submit(must_submit, elapsed, budget) {
                    self.drain_telemetry.record_capacity_skip();
                    let shed_span = self.drain_telemetry.consecutive_skip_span(Instant::now());
                    if skip_escalation_due(self.drain_telemetry.consecutive_skips, shed_span) {
                        tracing::warn!(
                            wait_us = elapsed.as_micros() as u64,
                            iterations,
                            in_flight = self.in_flight.len(),
                            retained,
                            capacity_skips = self.drain_telemetry.capacity_skips,
                            consecutive_skips = self.drain_telemetry.consecutive_skips,
                            shed_us = shed_span.as_micros() as u64,
                            "AMF submission shed too long; treating as stalled encoder"
                        );
                        bail!(
                            "AMF submission shed for {:?}; treating as stalled encoder",
                            shed_span
                        );
                    }
                    tracing::warn!(
                        wait_us = elapsed.as_micros() as u64,
                        iterations,
                        in_flight = self.in_flight.len(),
                        retained,
                        capacity_skips = self.drain_telemetry.capacity_skips,
                        consecutive_skips = self.drain_telemetry.consecutive_skips,
                        "AMF queue full; skipping frame submission instead of blocking the stream thread"
                    );
                    return Ok(CapacityWait::Skipped(output));
                }
                tracing::warn!(
                    wait_us = elapsed.as_micros() as u64,
                    iterations,
                    in_flight = self.in_flight.len(),
                    retained,
                    ownership_waits = self.drain_telemetry.ownership_waits,
                    "AMF queue-drain capacity wait timed out"
                );
                bail!("AMF GPU queue failed to drain");
            }
            if retained < AMF_SURFACE_LIMIT {
                if let Some(thread) = &self.output_thread {
                    // The output thread waits in the driver; wait for what it queues.
                    thread.wait(remaining.min(QUERY_TIMEOUT));
                } else {
                    // Some drivers ignore QueryTimeout or return REPEAT early.
                    // Bound those retries too, without extending a real driver wait.
                    let pause = QUERY_TIMEOUT
                        .saturating_sub(queried.elapsed())
                        .min(remaining);
                    if !pause.is_zero() {
                        std::thread::sleep(pause);
                    }
                }
            }
        }
        let elapsed = started.elapsed();
        if self
            .drain_telemetry
            .record_capacity_wait(elapsed, iterations)
        {
            tracing::warn!(
                wait_us = elapsed.as_micros() as u64,
                iterations,
                in_flight = self.in_flight.len(),
                retained = self.ownership.retained(),
                ownership_waits = self.drain_telemetry.ownership_waits,
                max_wait_us = self.drain_telemetry.max_wait_us(),
                "slow AMF queue-drain wait in wait_capacity"
            );
        }
        Ok(CapacityWait::Ready(output))
    }
    /// Submit `cut`'s converted input again as a keyframe, in place of the
    /// inter frame AMF made of it ([`reencodes_cut`]). The keyframe takes the
    /// frame's index and resets the long-term references, so a later repair
    /// names only the keyframe. SubmitInput is the last step that can fail:
    /// before it, nothing has changed.
    pub(super) fn reencode_as_idr(&mut self, cut: &Submission) -> Result<()> {
        let (surface, reencoded_converted) =
            match (&cut._converted, &cut._converted12, self.compute.as_ref()) {
                (Some(texture), _, _) => (
                    gpu::wrap(self.context, texture, &mut self.ownership)?.0,
                    Some(texture.clone()),
                ),
                (None, Some(texture), Some(input)) => {
                    (input.context.wrap(texture, &mut self.ownership)?, None)
                }
                _ => bail!("the frame's converted input was not kept"),
            };
        let frame = cut.pts as u64 + 1;
        // SAFETY: As in `encode_gpu`: the fresh surface wraps the converted
        // texture the submission kept, which no later conversion has reused.
        unsafe {
            let v = &*(*surface.0).pVtbl;
            check((slot(v.SetCrop, "surface SetCrop")?)(
                surface.0,
                0,
                0,
                self.config.coded_size().0 as i32,
                self.config.coded_size().1 as i32,
            ))
            .context("AMF native surface crop")?;
            (slot(v.SetPts, "surface SetPts")?)(surface.0, cut.pts);
            (slot(v.SetDuration, "surface SetDuration")?)(
                surface.0,
                10_000_000_000 / i64::from(self.config.fps_millihz()),
            );
            let (plan, _, ltr_rejected) = self.prepare_surface_at(surface.0, frame, true)?;
            // Disable off-thread extraction BEFORE `SubmitInput` whenever focus QP feedback may
            // be needed so `amf-output` never extracts and releases the raw `AMFBuffer` first.
            if let Some(thread) = &self.output_thread
                && self.focus.needs_raw_buffer()
            {
                thread.set_extract(false);
            }
            let result = timed("AMF SubmitInput", || {
                ((*(*self.component).pVtbl).SubmitInput.unwrap())(self.component, surface.0.cast())
            });
            self.last_submit = Some(result);
            check(result).context("AMF SubmitInput of the keyframe")?;
            // Only now: had SubmitInput failed, the references stay as they were.
            if ltr_rejected {
                self.references.disable();
            }
            acknowledge_keyframe(true, result, &mut self.recover, &mut self.hdr_metadata);
            let accepted = Instant::now();
            // This replaces an earlier picture. A capacity poll may do this
            // while the new input is still waiting and may yet be shed.
            // Keep the new-picture stamp unchanged for the host's retry check.
            self.drain_telemetry.record_submit_accepted();
            self.in_flight.push_back(Submission {
                pts: cut.pts,
                // From the first submission: the frame's encode time counts both.
                started: cut.started,
                accepted,
                presentation: cut.presentation,
                idr: true,
                after_invalidation: false,
                ltr_marked: plan.mark.is_some(),
                frame_cap_bytes: cut.frame_cap_bytes,
                frame_cap_target: cut.frame_cap_target,
                skipped: plan.skipped,
                cut_limit: cut.cut_limit,
                reencoded: true,
                _capture: cut._capture.clone(),
                _converted: reencoded_converted,
                _converted12: None,
            });
            if let Some(thread) = &self.output_thread {
                if self.focus.verify.is_some() || self.focus.fixed.is_some() {
                    thread.set_extract(false);
                }
                thread.want(true);
            }
            self.references.accepted(frame, &plan);
            self.focus.keyframe_out();
            self.reencoded_cuts += 1;
            Ok(())
        }
    }
    pub fn encode_gpu(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        let started = Instant::now();
        let repeat = std::mem::take(&mut self.repeat);
        // Snapshot of the recovery state for the capacity wait: a recovery
        // frame must never be shed. The authoritative resolution below still
        // runs after the wait; a recovery raised by the wait's own polls
        // (an unreturned frame) then applies to the next frame instead of
        // this shed one, never to a frame already encoded.
        let needs_idr = idr
            || self.hdr_metadata.needs_idr()
            || self.recover
            || self.references.needs_idr_rollover(self.index as u64 + 1);
        let must_submit = recovery_submission(needs_idr, self.invalidation_pending());
        let mut output = match self.wait_capacity(must_submit)? {
            CapacityWait::Ready(output) => output,
            // Shed before anything was prepared: index, references and the
            // backlog are untouched, so the next frame reuses this frame's
            // number. Returning the drained output is the same success the
            // caller already sees for a frame still in flight.
            CapacityWait::Skipped(output) => {
                self.repeat = repeat;
                return Ok(output);
            }
        };
        let rollover_idr = !idr
            && !self.hdr_metadata.needs_idr()
            && !self.recover
            && self.references.needs_idr_rollover(self.index as u64 + 1);
        if rollover_idr {
            tracing::info!(
                frame = self.index as u64 + 1,
                "forcing HEVC keyframe rollover before 2^15 picture order count"
            );
        }
        let idr = idr || self.hdr_metadata.needs_idr() || self.recover || rollover_idr;
        if self._device.device.as_raw() != image.gpu.device.as_raw() {
            bail!("GPU frame and encoder must use the same D3D11 device");
        }
        let source = (image.width, image.height, image.pixel);
        let display_in_hdr = image.gpu.display_in_hdr();
        let hdr_max_nits =
            crate::gpu_color::source_max_nits(self.config.sdr_tone_map && !self.config.hdr, image);
        let repeat_key = RepeatKey {
            source,
            luminance: [self.luminance[0].to_bits(), self.luminance[1].to_bits()],
            display_in_hdr,
            hdr_max_nits,
        };
        let cacheable =
            self.overlay.is_none() && self.focus.settings.is_none() && self.focus.fixed.is_none();
        let mut reused = false;
        let mut to_cache = None;
        let cached_surface = if cacheable
            && self
                .last_converted
                .as_ref()
                .is_some_and(|cached| cached.matches(image, repeat_key, repeat))
        {
            match (
                &self.last_converted.as_ref().unwrap().texture,
                self.compute.as_ref(),
            ) {
                (CachedTexture::D3d12(texture), Some(input)) => {
                    // AMF tracks the D3D12 resource state and fence value in private data
                    // after the previous submission, just like `reencode_as_idr`.
                    let surface = timed("AMF surface wrap", || {
                        input.context.wrap(texture, &mut self.ownership)
                    })?;
                    let kept = (self.cut_limit.is_some() && self.slice_blocks == 0 && !idr)
                        .then(|| texture.clone());
                    Some((surface, (None, kept), None))
                }
                (CachedTexture::D3d11(texture), None) => {
                    let (surface, texture) = gpu::wrap(self.context, texture, &mut self.ownership)?;
                    Some((surface, (Some(texture), None), None))
                }
                _ => None,
            }
        } else {
            None
        };
        let (surface, converted, conversion) = if let Some(cached) = cached_surface {
            reused = true;
            #[cfg(test)]
            {
                self.converted_reuses += 1;
            }
            cached
        } else {
            let constants = crate::gpu_color::frame_constants_for(
                &self.config,
                image,
                self.luminance,
                display_in_hdr,
                hdr_max_nits,
            );
            // Release any previously cached target back to the pool before converting.
            self.last_converted = None;
            if let Some(input) = self.compute.as_mut() {
                let compute = input.converter.compute().clone();
                let texture = timed("compute open", || compute.open(&image.texture))?;
                let pointer = image
                    .cursor
                    .as_ref()
                    .map(|cursor| input.converter.pointer(cursor))
                    .transpose()?;
                input.converter.values = constants;
                input.converter.set_overlay(self.overlay.as_ref());
                let converted = timed("compute conversion", || {
                    input.converter.convert(
                        &texture,
                        crate::compute::format(image.pixel),
                        pointer.as_ref(),
                        image,
                    )
                })?;
                timed("conversion fence wait", || {
                    input
                        .context
                        .synchronize(&converted.texture, &converted.fence, converted.value)
                })?;
                let surface = timed("AMF surface wrap", || {
                    input.context.wrap(&converted.texture, &mut self.ownership)
                })?;
                if cacheable {
                    to_cache = Some(CachedTexture::D3d12(converted.texture.clone()));
                }
                // Kept while the frame may need encoding again (`reencodes_cut`).
                let kept = (self.cut_limit.is_some() && self.slice_blocks == 0 && !idr)
                    .then(|| converted.texture.clone());
                (surface, (None, kept), Some(converted.conversion))
            } else {
                if self
                    .gpu_convert
                    .as_ref()
                    .is_none_or(|converter| converter.source != source)
                {
                    self.gpu_convert =
                        Some(gpu::Converter::new(&self._device, &self.config, source)?);
                }
                let color = &mut self.gpu_convert.as_mut().unwrap().color;
                color.set_luminance(self.luminance);
                color.set_overlay(self.overlay.as_ref());
                let (surface, texture) = timed("graphics conversion", || {
                    self.gpu_convert.as_mut().unwrap().convert(
                        self.context,
                        image,
                        &mut self.ownership,
                    )
                })?;
                if cacheable {
                    to_cache = Some(CachedTexture::D3d11(texture.clone()));
                }
                // Submitted with `sample_dynamic`, once the frame went to the encoder.
                if let Some(stats) = self.graphics_stats.as_deref_mut() {
                    stats.queue_values(image, constants);
                }
                (surface, (Some(texture), None), None)
            }
        };
        let (converted, converted12) = converted;
        self.set_bitrate(bitrate)?;
        // SAFETY: surface owns a live AMF interface backed by this encoder's device;
        // conversion has synchronized the GPU writes and the boxed ownership observer
        // retains textures until AMF releases them. SubmitInput retains its own surface
        // reference, while self keeps the component, context and runtime alive.
        unsafe {
            let v = &*(*surface.0).pVtbl;
            check(slot(v.SetCrop, "surface SetCrop")?(
                surface.0,
                0,
                0,
                self.config.coded_size().0 as i32,
                self.config.coded_size().1 as i32,
            ))
            .context("AMF native surface crop")?;
            slot(v.SetPts, "surface SetPts")?(surface.0, self.index);
            slot(v.SetDuration, "surface SetDuration")?(
                surface.0,
                10_000_000_000 / i64::from(self.config.fps_millihz()),
            );
            let (plan, idr) = self.prepare_surface(surface.0, idr)?;
            // Polling may have changed the reference chain, and preparation
            // can turn a rejected LTR request into an IDR.
            let must_submit = recovery_submission(idr, plan.after_invalidation);
            // Taken before attachment: if SubmitInput sheds this frame, its
            // focus effects are undone below, so the next frame at this same
            // index does not inherit a discarded frame's settle count, map
            // marks or queued ask.
            let focus_undo = self.focus.undo_snapshot();
            self.attach_focus(surface.0, idr, plan.after_invalidation, conversion)?;
            // Disable off-thread extraction BEFORE `SubmitInput` so a mid-stream focus activation
            // cannot race with `amf-output` extracting and releasing the raw `AMFBuffer`.
            if let Some(thread) = &self.output_thread
                && self.focus.needs_raw_buffer()
            {
                thread.set_extract(false);
            }
            let budget = capacity_wait_budget(self.config.fps_millihz());
            // The deadline starts at the first INPUT_FULL response (see
            // `input_full_deadline`), not here: the wait being budgeted is
            // the one from that response.
            let mut full_deadline: Option<Instant> = None;
            let mut full_retries = 0u64;
            let mut full_started: Option<Instant> = None;
            loop {
                let result = timed("AMF SubmitInput", || {
                    ((*(*self.component).pVtbl).SubmitInput.unwrap())(
                        self.component,
                        surface.0.cast(),
                    )
                });
                self.last_submit = Some(result);
                acknowledge_keyframe(idr, result, &mut self.recover, &mut self.hdr_metadata);
                if result != AMF_RESULT_AMF_INPUT_FULL {
                    if let Some(wait_started) = full_started {
                        let elapsed = wait_started.elapsed();
                        if self
                            .drain_telemetry
                            .record_input_full_wait(elapsed, full_retries)
                        {
                            tracing::warn!(
                                wait_us = elapsed.as_micros() as u64,
                                retries = full_retries,
                                in_flight = self.in_flight.len(),
                                max_wait_us = self.drain_telemetry.max_wait_us(),
                                "slow AMF SubmitInput backpressure drain"
                            );
                        }
                    }
                    check(result)?;
                    break;
                }
                self.input_full += 1;
                full_retries += 1;
                let wait_started = *full_started.get_or_insert_with(Instant::now);
                let deadline = *full_deadline
                    .get_or_insert_with(|| input_full_deadline(wait_started, must_submit, budget));
                // This input's references are planned: a re-encode now would
                // drop the ones it may name.
                self.preparing = true;
                let queried = Instant::now();
                let polled = self.poll_now();
                self.preparing = false;
                let polled = polled?;
                output.extend(polled);
                if Instant::now() >= deadline {
                    let elapsed = wait_started.elapsed();
                    let _ = self
                        .drain_telemetry
                        .record_input_full_wait(elapsed, full_retries);
                    if should_skip_submit(must_submit, elapsed, budget) {
                        // Nothing was accepted: `references.accepted`, the
                        // backlog and `index` below all stay untouched, and
                        // the surface drops unsubmitted as on any early
                        // error return above. The prepared plan named only
                        // already-submitted references, which stay valid.
                        // Focus was attached before the loop, so its effects
                        // for this discarded frame are undone explicitly:
                        // its settle count, map marks and queued ask must
                        // not carry into the next frame at this same index.
                        self.focus.undo_frame(focus_undo, self.index);
                        self.drain_telemetry.record_input_full_skip();
                        let shed_span = self.drain_telemetry.consecutive_skip_span(Instant::now());
                        if skip_escalation_due(self.drain_telemetry.consecutive_skips, shed_span) {
                            tracing::warn!(
                                wait_us = elapsed.as_micros() as u64,
                                retries = full_retries,
                                in_flight = self.in_flight.len(),
                                input_full_skips = self.drain_telemetry.input_full_skips,
                                consecutive_skips = self.drain_telemetry.consecutive_skips,
                                shed_us = shed_span.as_micros() as u64,
                                "AMF submission shed too long; treating as stalled encoder"
                            );
                            bail!(
                                "AMF submission shed for {:?}; treating as stalled encoder",
                                shed_span
                            );
                        }
                        tracing::warn!(
                            wait_us = elapsed.as_micros() as u64,
                            retries = full_retries,
                            in_flight = self.in_flight.len(),
                            input_full_skips = self.drain_telemetry.input_full_skips,
                            consecutive_skips = self.drain_telemetry.consecutive_skips,
                            "AMF SubmitInput queue full; skipping frame submission instead of blocking the stream thread"
                        );
                        self.repeat = repeat;
                        return Ok(output);
                    }
                    tracing::warn!(
                        wait_us = elapsed.as_micros() as u64,
                        retries = full_retries,
                        in_flight = self.in_flight.len(),
                        "AMF SubmitInput queue-drain wait timed out"
                    );
                    bail!("AMF GPU input queue failed to drain");
                }
                // Every branch waits briefly instead of re-polling at once:
                // a progress-making poll used to yield and immediately ask
                // again, spinning while the GPU was saturated. The wait is
                // the remaining query timeout, bounded by the drain deadline
                // and ending early on the output thread's ready event.
                let remaining = deadline.saturating_duration_since(Instant::now());
                match &self.output_thread {
                    // A query that blocked used to pace this loop.
                    Some(thread) => thread.wait(remaining.min(QUERY_TIMEOUT)),
                    // As in `wait_capacity`: a driver that ignores QueryTimeout
                    // would otherwise spin a core while the GPU is saturated.
                    None => {
                        let pause = QUERY_TIMEOUT
                            .saturating_sub(queried.elapsed())
                            .min(remaining);
                        if !pause.is_zero() {
                            std::thread::sleep(pause);
                        }
                    }
                }
            }
            // Compute keeps the capture until conversion completes; graphics
            // still retains it until the encoder returns its output.
            let accepted = Instant::now();
            self.last_accepted = Some(accepted);
            self.drain_telemetry.record_submit_accepted();
            if let Some(texture) = to_cache {
                self.last_converted = Some(CachedConverted::new(image, repeat_key, texture));
            }
            self.in_flight.push_back(Submission {
                pts: self.index,
                started,
                accepted,
                presentation: image.captured,
                idr,
                after_invalidation: plan.after_invalidation,
                ltr_marked: plan.mark.is_some(),
                frame_cap_bytes: self.frame_cap.effective(),
                frame_cap_target: self.frame_cap_target,
                skipped: plan.skipped,
                cut_limit: self.cut_limit,
                reencoded: false,
                _capture: (self.compute.is_none() && !reused).then(|| image.clone()),
                _converted: converted,
                _converted12: converted12,
            });
            drop(surface);
            self.backlog.submitted();
            if let Some(thread) = &self.output_thread {
                if self.focus.verify.is_some() || self.focus.fixed.is_some() {
                    thread.set_extract(false);
                }
                thread.want(true);
            }
            self.references.accepted(self.index as u64 + 1, &plan);
            self.index += 1;
            // Before the poll, so the frame it returns carries the newest
            // finished sample; the frames already collected stay either way.
            self.sample_dynamic();
            output.extend(self.poll()?);
            Ok(output)
        }
    }
}

#[cfg(test)]
mod queue_drain_tests {
    use super::*;

    #[test]
    fn queue_drain_telemetry_tracks_waits_retries_max_us_and_slow_threshold() {
        let mut t = QueueDrainTelemetry::default();
        assert_eq!(t.total_wait_us(), 0);
        assert_eq!(t.max_wait_us(), 0);
        assert_eq!(t.slow_drains, 0);

        // Short capacity wait (< 8 ms) does not trip slow-drain counter.
        assert!(!t.record_capacity_wait(Duration::from_micros(1_200), 2));
        assert_eq!(t.capacity_waits, 1);
        assert_eq!(t.capacity_iterations, 2);
        assert_eq!(t.capacity_wait_us, 1_200);
        assert_eq!(t.max_capacity_wait_us, 1_200);
        assert_eq!(t.slow_drains, 0);

        // Ownership wait tracks separately and contributes to max_wait_us without double-counting total_wait_us.
        t.record_ownership_wait(Duration::from_micros(4_500));
        assert_eq!(t.ownership_waits, 1);
        assert_eq!(t.ownership_wait_us, 4_500);
        assert_eq!(t.max_ownership_wait_us, 4_500);
        assert_eq!(t.total_wait_us(), 1_200);
        assert_eq!(t.max_wait_us(), 4_500);

        // Slow AMF_INPUT_FULL drain (>= 8 ms) increments retries, total/max, and slow_drains.
        assert!(t.record_input_full_wait(Duration::from_millis(12), 3));
        assert_eq!(t.input_full_waits, 1);
        assert_eq!(t.input_full_retries, 3);
        assert_eq!(t.input_full_wait_us, 12_000);
        assert_eq!(t.max_input_full_wait_us, 12_000);
        assert_eq!(t.total_wait_us(), 13_200);
        assert_eq!(t.max_wait_us(), 12_000);
        assert_eq!(t.slow_drains, 1);

        // A second slow capacity wait raises slow_drains and keeps the higher max.
        assert!(t.record_capacity_wait(Duration::from_millis(9), 4));
        assert_eq!(t.capacity_waits, 2);
        assert_eq!(t.capacity_iterations, 6);
        assert_eq!(t.total_wait_us(), 22_200);
        assert_eq!(t.max_wait_us(), 12_000);
        assert_eq!(t.slow_drains, 2);
    }

    #[test]
    fn capacity_wait_budget_is_one_frame_interval_clamped() {
        // 60 Hz: 1e12 ns / 60_000 millihz, unclamped.
        assert_eq!(
            capacity_wait_budget(60_000),
            Duration::from_nanos(16_666_666)
        );
        // 240 Hz (VCN5 high-refresh).
        assert_eq!(
            capacity_wait_budget(240_000),
            Duration::from_nanos(4_166_666)
        );
        // No negotiated rate: the legacy bound.
        assert_eq!(capacity_wait_budget(0), QUEUE_DRAIN_LEGACY_BUDGET);
        // 1 fps would wait a second: capped at the legacy bound.
        assert_eq!(capacity_wait_budget(1_000), QUEUE_DRAIN_LEGACY_BUDGET);
        // 10 kHz would expire before one driver poll: floored at one poll.
        assert_eq!(capacity_wait_budget(10_000_000), QUERY_TIMEOUT);
    }

    #[test]
    fn should_skip_submit_never_sheds_an_idr() {
        let budget = Duration::from_millis(16);
        // An IDR/recovery frame blocks to the legacy bound, however long.
        assert!(!should_skip_submit(true, Duration::from_secs(1), budget));
        assert!(!should_skip_submit(true, budget, budget));
        // An ordinary frame is shed only once the budget has elapsed.
        assert!(!should_skip_submit(
            false,
            Duration::from_millis(15),
            budget
        ));
        assert!(should_skip_submit(false, budget, budget));
        assert!(should_skip_submit(
            false,
            Duration::from_millis(100),
            budget
        ));
    }

    #[test]
    fn both_queue_waits_protect_a_non_idr_ltr_repair_until_accepted() {
        use butterpollo_media_policy::ltr::{Counter, References};

        let mut references = References::new(2, Counter::Explicit);
        references.accepted(1, &references.plan(1, true));
        references.accepted(2, &references.plan(2, false));
        assert!(references.invalidate(2, 2));
        let pending = recovery_submission(false, references.invalidation_pending());
        let repair = references.plan(3, false);
        assert!(repair.reference.is_some());
        let prepared = recovery_submission(false, repair.after_invalidation);
        let start = Instant::now();
        let budget = capacity_wait_budget(120_000);
        assert!(!should_skip_submit(pending, budget, budget));
        assert_eq!(
            input_full_deadline(start, prepared, budget),
            start + QUEUE_DRAIN_LEGACY_BUDGET
        );
        assert!(!should_skip_submit(
            prepared,
            QUEUE_DRAIN_LEGACY_BUDGET,
            budget
        ));

        references.accepted(3, &repair);
        let ordinary = recovery_submission(false, references.invalidation_pending());
        assert!(should_skip_submit(ordinary, budget, budget));
    }

    #[test]
    fn input_full_deadline_starts_at_the_first_full_response() {
        let budget = Duration::from_millis(16);
        let attempt = Instant::now();
        let first_full = attempt + Duration::from_millis(10);
        // The deadline is the budget from the first INPUT_FULL response...
        let deadline = input_full_deadline(first_full, false, budget);
        assert_eq!(deadline, first_full + budget);
        // ...so at the deadline the frame has waited exactly its budget
        // since that response and sheds. A deadline taken at the attempt
        // would have expired while the frame had waited only part of its
        // budget since the first full response, and the elapsed comparison
        // then bailed (rebuild) instead of shedding.
        assert!(should_skip_submit(
            false,
            deadline.duration_since(first_full),
            budget
        ));
        let attempt_deadline = attempt + budget;
        assert!(attempt_deadline < deadline);
        assert!(!should_skip_submit(
            false,
            attempt_deadline.duration_since(first_full),
            budget
        ));
        // An IDR keeps the legacy bound, from the same origin.
        assert_eq!(
            input_full_deadline(first_full, true, budget),
            first_full + QUEUE_DRAIN_LEGACY_BUDGET
        );
    }

    #[test]
    fn queue_drain_telemetry_counts_capacity_and_input_full_skips() {
        let mut t = QueueDrainTelemetry::default();
        assert_eq!(t.capacity_skips, 0);
        assert_eq!(t.input_full_skips, 0);

        t.record_capacity_skip();
        t.record_capacity_skip();
        t.record_input_full_skip();
        assert_eq!(t.capacity_skips, 2);
        assert_eq!(t.input_full_skips, 1);
        // Both shed paths also extend the consecutive-shed run...
        assert_eq!(t.consecutive_skips, 3);
        // ...which a SubmitInput acceptance resets.
        t.record_submit_accepted();
        assert_eq!(t.consecutive_skips, 0);
    }

    #[test]
    fn skip_escalation_due_only_after_bound_of_consecutive_sheds() {
        // The bound is the existing unreturned-frame bound from amf.rs.
        assert_eq!(UNRETURNED_AFTER, Duration::from_secs(2));
        // (a) Below the bound a shed stays a shed, however many came before.
        assert!(!skip_escalation_due(1, Duration::ZERO));
        assert!(!skip_escalation_due(120, Duration::from_millis(1_999)));
        // No run in progress never escalates.
        assert!(!skip_escalation_due(0, Duration::from_secs(60)));
        // (b) At or past the bound the run is a stalled encoder: escalate.
        assert!(skip_escalation_due(1, Duration::from_secs(2)));
        assert!(skip_escalation_due(12, Duration::from_secs(3)));
    }

    #[test]
    fn consecutive_skip_run_spans_from_first_shed_and_resets_on_accept() {
        let mut t = QueueDrainTelemetry::default();
        let start = Instant::now();
        t.record_consecutive_skip(start);
        t.record_consecutive_skip(start + Duration::from_millis(500));
        assert_eq!(t.consecutive_skips, 2);
        // (c) The span counts from the run's first shed, and below the bound
        // completion of output alone (in_flight empty) never escalates.
        let mid = start + Duration::from_millis(500);
        assert_eq!(t.consecutive_skip_span(mid), Duration::from_millis(500));
        assert!(!skip_escalation_due(
            t.consecutive_skips,
            t.consecutive_skip_span(mid)
        ));
        let bound = start + UNRETURNED_AFTER;
        assert!(skip_escalation_due(
            t.consecutive_skips,
            t.consecutive_skip_span(bound)
        ));
        // Acceptance resets the run; the next shed starts a fresh span.
        t.record_submit_accepted();
        assert_eq!(t.consecutive_skips, 0);
        assert_eq!(t.consecutive_skip_span(bound), Duration::ZERO);
        t.record_consecutive_skip(bound);
        assert_eq!(t.consecutive_skips, 1);
        assert_eq!(
            t.consecutive_skip_span(bound + Duration::from_millis(100)),
            Duration::from_millis(100)
        );
    }

    #[test]
    fn idle_gap_restarts_the_skip_run() {
        // A shed, then encoding idle past the bound, then a resumed-stream
        // shed: the resumed shed starts a fresh run instead of escalating
        // immediately on the pre-gap span.
        let mut t = QueueDrainTelemetry::default();
        let start = Instant::now();
        t.record_consecutive_skip(start);
        let resumed = start + Duration::from_secs(10);
        t.record_consecutive_skip(resumed);
        assert_eq!(t.consecutive_skips, 1);
        assert_eq!(t.consecutive_skip_span(resumed), Duration::ZERO);
        assert!(!skip_escalation_due(
            t.consecutive_skips,
            t.consecutive_skip_span(resumed)
        ));
    }
}
