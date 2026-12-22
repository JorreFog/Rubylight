//! NVENC dynamic reconfiguration (bitrate, VBV frame cap, QP delta map)
//! and reference frame invalidation.

use super::rate_control::clamp_vbv_bits;
use super::*;

impl Session {
    /// Turn the delta map on for encoder focus: a reconfigure without a
    /// reset or keyframe, with frames in flight.
    pub(super) fn enable_qp_map(&mut self) -> Result<()> {
        if self.qp_map {
            return Ok(());
        }
        if self.functions.nvEncReconfigureEncoder.is_none() {
            bail!("this NVENC driver cannot turn on the QP delta map");
        }
        let _guard = self.guard()?;
        let mut config = Box::new(*self.config);
        config.rcParams.qpMapMode = _NV_ENC_QP_MAP_MODE_NV_ENC_QP_MAP_DELTA;
        self.apply(config, false, true, "turn on the QP delta map")?;
        self.qp_map = true;
        Ok(())
    }
    /// Whether [`KeyframeCapScale`] can tighten `vbvBufferSize` below the
    /// unscaled `target` VBV at `ceiling` while staying at or above `floor`
    /// (`two_frames`) and [`MIN_VBV_BITS`], in whole-frame mode.
    fn can_scale_keyframe_cap_at(&self, ceiling: u32, target: u64, floor: u64) -> bool {
        if ceiling == 0 || !self.dynamic_bitrate || self.subframe || target == 0 {
            return false;
        }
        let min_bytes = ((target as f64 * KeyframeCapScale::FLOOR).round() as u64)
            .clamp(floor.min(target), target);
        clamp_vbv_bits(min_bytes, ceiling) < clamp_vbv_bits(target, ceiling)
    }
    pub(super) fn can_scale_keyframe_cap(&self) -> bool {
        self.frame_cap_target.is_some_and(|target| {
            self.can_scale_keyframe_cap_at(self.vbv_ceiling, target, self.frame_cap_floor)
        })
    }
    fn scaled_cap_bytes_at(&self, ceiling: u32, target: u64, floor: u64) -> (u64, f64) {
        let scales = self.can_scale_keyframe_cap_at(ceiling, target, floor);
        let slice_blocks = if self.subframe {
            self.slice_blocks.max(1)
        } else {
            0
        };
        let bytes = butterpollo_media_policy::encoder_policy::keyframe_cap_bytes(
            scales,
            slice_blocks,
            &self.keyframe_cap,
            target,
            floor,
        );
        let scale = if scales {
            self.keyframe_cap.scale()
        } else {
            1.
        };
        (bytes, scale)
    }
    /// The bound the session targets for every frame: its active VBV when
    /// lowered below the session ceiling, or the higher of its VBV and the
    /// scaled host cap when the VBV ceiling already sits at or below that cap.
    /// `None` when the driver controls buffering.
    pub(super) fn frame_cap(&self) -> Option<u64> {
        let vbv_bits = self.config.rcParams.vbvBufferSize;
        if vbv_bits == 0 {
            return None;
        }
        let vbv = u64::from(vbv_bits).div_ceil(8);
        if self.vbv_ceiling > 0 && vbv_bits < self.vbv_ceiling {
            Some(vbv)
        } else {
            Some(vbv.max(self.frame_cap_scaled.unwrap_or(0)))
        }
    }
    #[cfg(test)]
    pub(super) fn set_frame_cap(&mut self, bytes: u64) -> Result<Option<u64>> {
        self.set_frame_cap_toward(bytes, 0)
    }
    /// The host's pace-based frame cap, which AMF writes as its frame size
    /// limit. NVENC targets it for every frame, keyframes too, with
    /// `lowDelayKeyFrameScale` 1 and `vbvBufferSize` / `vbvInitialDelay`
    /// (`nvEncodeAPI.h`: `NvEncReconfigureEncoder` with `resetEncoder = 0`).
    /// When keyframes overshoot `1.1 * bytes`, [`KeyframeCapScale`] tightens
    /// the requested VBV down toward `0.5 * bytes` (never below `floor`,
    /// `two_frames`) and relaxes back by `1.125x` when keyframes fit. Link
    /// jitter within a tenth is skipped while every scale step reaches the
    /// driver, and a cap above `vbv_ceiling` returns the VBV to its ceiling.
    pub(super) fn set_frame_cap_toward(&mut self, bytes: u64, floor: u64) -> Result<Option<u64>> {
        if bytes == 0 {
            return Ok(self.frame_cap());
        }
        self.frame_cap_target = Some(bytes);
        self.frame_cap_floor = floor;
        let (scaled, effective_scale) = self.scaled_cap_bytes_at(self.vbv_ceiling, bytes, floor);
        self.frame_cap_scaled = Some(scaled);
        let current = self.config.rcParams.vbvBufferSize;
        if self.vbv_ceiling == 0 || !self.dynamic_bitrate || current == 0 {
            return Ok(self.frame_cap());
        }
        let wanted = clamp_vbv_bits(scaled, self.vbv_ceiling);
        let scale_stepped = (effective_scale - self.cap_scale_applied).abs() > f64::EPSILON;
        let small = u64::from(wanted.abs_diff(current)) * 10 <= u64::from(current);
        if wanted == current || (!scale_stepped && small && wanted != self.vbv_ceiling) {
            if wanted == current {
                self.cap_scale_applied = effective_scale;
            }
            self.cap_refused = false;
            return Ok(self.frame_cap());
        }
        // A cap the driver refused is not asked for again each frame, and stays refused.
        if self.cap_requested == Some(scaled) {
            return Ok(self.frame_cap());
        }
        self.cap_requested = Some(scaled);
        let reconfigured = self.reconfigure(
            self.config.rcParams.averageBitRate,
            wanted,
            false,
            "frame cap",
        );
        self.cap_refused = reconfigured.is_err();
        reconfigured?;
        self.cap_scale_applied = effective_scale;
        Ok(self.frame_cap())
    }
    pub(super) fn queue_frame_cap(&mut self, bytes: u64, floor: u64) -> Option<u64> {
        if bytes > 0 {
            self.frame_cap_target = Some(bytes);
            self.frame_cap_floor = floor;
            let (scaled, _) = self.scaled_cap_bytes_at(self.vbv_ceiling, bytes, floor);
            self.frame_cap_scaled = Some(scaled);
        }
        self.frame_cap()
    }
    #[cfg(test)]
    pub(super) fn bitrate(&mut self, bitrate: u32) -> Result<()> {
        let _ = self.apply_bitrate(bitrate, false)?;
        Ok(())
    }
    /// The frame cap alone, for a bitrate call that must not reconfigure:
    /// the rate already applied, a refused rate not asked for again, or a
    /// small increase coalesced into a later one.
    fn frame_cap_only(&mut self, with_cap: bool) -> Result<()> {
        match (with_cap, self.frame_cap_target) {
            (true, Some(bytes)) => self
                .set_frame_cap_toward(bytes, self.frame_cap_floor)
                .map(|_| ()),
            _ => Ok(()),
        }
    }
    /// The outcome of a call that does not reconfigure the bitrate: the
    /// frame cap alone was applied, and its failure is a cap failure, never
    /// a bitrate refusal.
    fn deferred(&mut self, with_cap: bool, applied: bool) -> BitrateOutcome {
        match self.frame_cap_only(with_cap) {
            Ok(()) if applied => BitrateOutcome::Applied,
            Ok(()) => BitrateOutcome::Deferred,
            Err(error) => BitrateOutcome::CapFailed(error),
        }
    }
    /// The highest bitrate a raise may ask for, in Kbps: none where a change
    /// resets the encoder, or once the driver refused one.
    pub(super) fn raise_limit(&self) -> Option<u32> {
        (self.dynamic_bitrate && !self.raise_refused)
            .then_some(butterpollo_media_policy::rtsp::MAX_BITRATE_KBPS)
    }
    pub(super) fn apply_bitrate(&mut self, bitrate: u32, with_cap: bool) -> Result<BitrateOutcome> {
        if bitrate == 0 {
            bail!("NVENC bitrate out of range");
        }
        let requested = bitrate;
        let bitrate = bitrate.min(butterpollo_media_policy::rtsp::MAX_BITRATE_KBPS);
        if bitrate != requested {
            tracing::warn!(
                requested,
                bitrate,
                "NVENC bitrate above the stream's maximum; using the maximum"
            );
        }
        if bitrate == self.stream.bitrate_kbps {
            return Ok(self.deferred(with_cap, true));
        }
        if self.raw.is_null() {
            bail!("the NVENC session is closed");
        }
        // A rate the driver refused is not asked for again each frame: that
        // reconfigured (and off the dynamic path, drained and reset) every
        // tick. Another requested bitrate gets its own attempt.
        if self.bitrate_requested == Some(bitrate) {
            return Ok(self.deferred(with_cap, false));
        }
        // AIMD recovery grows the wanted rate a little per tick, and every
        // ask is a reconfigure. Coalesce small increases: one lands at 5%
        // over the applied rate or 250 ms after the last applied change.
        // Decreases always go through at once on the in-place path below. A
        // deferred increase is not latched, so a later frame applies it once
        // it is due.
        if bitrate > self.stream.bitrate_kbps
            && !butterpollo_media_policy::encoder_backlog::bitrate_increase_due(
                self.stream.bitrate_kbps,
                bitrate,
                self.bitrate_changed_at.map_or(Duration::MAX, |at| {
                    Instant::now().saturating_duration_since(at)
                }),
            )
        {
            return Ok(self.deferred(with_cap, false));
        }
        let reset = !self.dynamic_bitrate;
        // Without in-place dynamic bitrate every change drains the encoder
        // and forces an IDR, so coalesce small decreases symmetrically: a
        // drop of 20% or one 250 ms after the last applied change lands at
        // once; a smaller drop inside that window waits for a later frame.
        if bitrate < self.stream.bitrate_kbps
            && !butterpollo_media_policy::encoder_backlog::bitrate_decrease_due(
                self.stream.bitrate_kbps,
                bitrate,
                self.bitrate_changed_at.map_or(Duration::MAX, |at| {
                    Instant::now().saturating_duration_since(at)
                }),
                reset,
            )
        {
            return Ok(self.deferred(with_cap, false));
        }
        self.bitrate_requested = Some(bitrate);
        if self.functions.nvEncReconfigureEncoder.is_none() {
            return Ok(BitrateOutcome::Refused(anyhow::anyhow!(
                "NVENC driver cannot change bitrate in this session"
            )));
        }
        let before = self.config.rcParams.averageBitRate;
        let after = bitrate * 1000;
        let ceiling = if self.vbv_ceiling > 0 {
            Tuning::vbv_bits(bitrate, self.stream.fps_millihz(), self.vbv_increase)
                .max(MIN_VBV_BITS as u32)
        } else {
            0
        };
        let scale = |bits: u32| {
            if bits > 0 && before > 0 {
                (u64::from(after) * u64::from(bits) / u64::from(before))
                    .clamp(MIN_VBV_BITS, u64::from(u32::MAX)) as u32
            } else {
                bits
            }
        };
        let scaled_vbv = if ceiling > 0 {
            scale(self.config.rcParams.vbvBufferSize).min(ceiling)
        } else {
            scale(self.config.rcParams.vbvBufferSize)
        };
        let planned_cap = (with_cap && ceiling > 0 && self.dynamic_bitrate)
            .then(|| {
                self.frame_cap_target.map(|target| {
                    let (scaled, eff_scale) =
                        self.scaled_cap_bytes_at(ceiling, target, self.frame_cap_floor);
                    (scaled, eff_scale, clamp_vbv_bits(scaled, ceiling))
                })
            })
            .flatten();
        let capped_vbv = planned_cap.map(|(_, _, vbv)| vbv);
        let mut cap_result = Ok(());
        let mut applied_cap = capped_vbv.is_some();
        if let Err(error) = self.reconfigure(
            after,
            capped_vbv.unwrap_or(scaled_vbv),
            reset,
            "change bitrate",
        ) {
            if self.raised {
                // The latch is for the stream's own rates: a client may ask for this one.
                self.bitrate_requested = None;
                self.raise_refused = true;
                tracing::warn!(error = %format!("{error:#}"), bitrate, applied = self.stream.bitrate_kbps, "NVENC refused a higher bitrate for a game below the stream's frame rate; keeping the stream's own");
                return Ok(BitrateOutcome::Refused(error));
            }
            if reset {
                // Refused outright: keep the old rate (the latch above stops
                // this exact value being asked for again every frame).
                tracing::warn!(error = %format!("{error:#}"), bitrate, applied = self.stream.bitrate_kbps, "NVENC refused a bitrate change; continuing at the previous bitrate");
                return Ok(BitrateOutcome::Refused(error));
            }
            if capped_vbv.is_some_and(|vbv| vbv != scaled_vbv) {
                if let Err(err) = self.reconfigure(after, scaled_vbv, false, "change bitrate") {
                    tracing::warn!(error = %format!("{err:#}"), bitrate, "NVENC refused a bitrate change in place; resetting the encoder with a keyframe");
                    if let Err(error) =
                        self.reconfigure(after, scaled_vbv, true, "change bitrate with a reset")
                    {
                        tracing::warn!(error = %format!("{error:#}"), bitrate, applied = self.stream.bitrate_kbps, "NVENC refused a bitrate change; continuing at the previous bitrate");
                        return Ok(BitrateOutcome::Refused(error));
                    }
                }
                cap_result = Err(error);
            } else {
                tracing::warn!(error = %format!("{error:#}"), bitrate, "NVENC refused a bitrate change in place; resetting the encoder with a keyframe");
                if let Err(error) =
                    self.reconfigure(after, scaled_vbv, true, "change bitrate with a reset")
                {
                    tracing::warn!(error = %format!("{error:#}"), bitrate, applied = self.stream.bitrate_kbps, "NVENC refused a bitrate change; continuing at the previous bitrate");
                    return Ok(BitrateOutcome::Refused(error));
                }
                applied_cap = false;
            }
        }
        self.bitrate_changed_at = Some(Instant::now());
        self.vbv_ceiling = ceiling;
        if let Some((scaled, eff_scale, _)) = planned_cap {
            self.frame_cap_scaled = Some(scaled);
            self.cap_requested = Some(scaled);
            if cap_result.is_ok() && applied_cap {
                self.cap_scale_applied = eff_scale;
            }
        } else {
            self.cap_requested = None;
            self.cap_scale_applied = 1.;
        }
        self.cap_refused = cap_result.is_err();
        self.stream.bitrate_kbps = bitrate;
        Ok(match cap_result {
            Ok(()) => BitrateOutcome::Applied,
            Err(error) => BitrateOutcome::CapFailed(error),
        })
    }
    /// Reconfigure the rate control to `bitrate` bits per second and a VBV of
    /// `vbv` bits. With `reset` the encoder resets and forces a keyframe,
    /// after the frames in flight are collected. Without it the change
    /// applies with frames in flight, as FFmpeg reconfigures, so it adds no
    /// wait and no keyframe.
    fn reconfigure(
        &mut self,
        bitrate: u32,
        vbv: u32,
        reset: bool,
        operation: &'static str,
    ) -> Result<()> {
        if reset {
            // A timeout here would count as the driver refusing this bitrate,
            // which is then not asked for again.
            self.drain_within(COMPLETION_TIMEOUT)?;
        }
        let _guard = self.guard()?;
        let mut config = Box::new(*self.config);
        rate_control::apply_rc_reconfigure(&mut config, self.rate_control, bitrate, vbv);
        self.apply(config, reset, false, operation)
    }
    /// Hand the driver `config` in place of the session's. `reset` resets
    /// the encoder and forces a keyframe.
    fn apply(
        &mut self,
        mut config: Box<NV_ENC_CONFIG>,
        reset: bool,
        qp_map_only: bool,
        operation: &'static str,
    ) -> Result<()> {
        let mut reconfigure = Padded::new(NV_ENC_RECONFIGURE_PARAMS {
            version: self.api.reconfigure(),
            reInitEncodeParams: **self.initialize,
            ..Default::default()
        });
        reconfigure.reInitEncodeParams.encodeConfig = config.as_mut();
        reconfigure.set_resetEncoder(u32::from(reset));
        reconfigure.set_forceIDR(u32::from(reset));
        rate_control::audit_reconfigure(&reconfigure, &config, self.dynamic_bitrate, qp_map_only)?;
        reconfigure.place_flags(self.api);
        self.check(
            // SAFETY: Callers check that nvEncReconfigureEncoder exists (`bitrate`,
            // `dynamic_bitrate` or `enable_qp_map`), and the boxed `config` is kept as
            // `self.config` after the call.
            unsafe {
                (self.functions.nvEncReconfigureEncoder.unwrap())(
                    self.raw,
                    reconfigure.as_mut_ptr(),
                )
            },
            operation,
        )?;
        self.config = config;
        self.initialize.encodeConfig = self.config.as_mut();
        self.force_idr |= reset;
        Ok(())
    }
    pub(super) fn invalidate(&mut self, first: u64, last: u64) -> Result<bool> {
        recovery_tuning::invalidate_session(self, first, last)
    }
}
