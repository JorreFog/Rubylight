//! Keep each rate-control limit tied to the bitrate at which its last write
//! succeeded. A target-rate update can succeed while an individual limit fails.
use anyhow::{Context, Result};
use butterpollo_media_policy::WarningSink as Warnings;
use butterpollo_media_policy::encoder_policy::Property;
use std::time::Instant;

pub(super) fn frame_cap_name(codec: u8) -> &'static str {
    match codec {
        0 => "MaxAUSize",
        1 => "HevcMaxAUSize",
        _ => "Av1MaxCompressedFrameSize",
    }
}

/// Runtime AMF properties are bit budgets; the host and recovery logs use
/// encoded bytes. Keep the observed value separate from the requested one:
/// drivers can reject, clamp, or silently ignore a successful write.
pub(super) struct FrameCap {
    automatic: bool,
    requested: Option<u64>,
    effective: Option<u64>,
    /// The last cap was written under its target (`KeyframeCapScale`).
    scaled: bool,
}

impl FrameCap {
    pub(super) fn new(automatic: bool) -> Self {
        Self {
            automatic,
            requested: None,
            effective: None,
            scaled: false,
        }
    }

    /// [`FrameCap::update`] for a cap `bytes` written for `target`. The step
    /// back to the unscaled target always reaches the driver, even a rise the
    /// 10% filter would skip, so the driver never stays under a target the
    /// scale says it is back at. Unscaled caps are filtered as before.
    pub(super) fn update_toward(
        &mut self,
        codec: u8,
        bytes: u64,
        target: u64,
        warnings: &dyn Warnings,
        apply: impl FnMut(&'static str, i64) -> (Result<()>, Option<i64>),
    ) -> Option<u64> {
        if std::mem::replace(&mut self.scaled, bytes < target) && bytes == target {
            self.requested = None;
        }
        self.update(codec, bytes, warnings, apply)
    }

    pub(super) fn observe(&mut self, bits: Option<i64>) {
        self.effective = bits
            .and_then(|bits| u64::try_from(bits).ok())
            .map(|bits| bits.div_ceil(8));
    }

    pub(super) fn effective(&self) -> Option<u64> {
        self.effective
    }

    /// The host sets the cap from the route (not an explicit setting).
    pub(super) fn automatic(&self) -> bool {
        self.automatic
    }

    pub(super) fn update(
        &mut self,
        codec: u8,
        bytes: u64,
        warnings: &dyn Warnings,
        mut apply: impl FnMut(&'static str, i64) -> (Result<()>, Option<i64>),
    ) -> Option<u64> {
        if !self.automatic || bytes == 0 {
            return self.effective;
        }
        // First update applies before the first input, even if the initial
        // two-frame property failed. Avoid driver writes for small upward
        // jitter, but immediately honor decreases in the recovery budget.
        // Compare with the last attempt so a refused value is not retried on
        // every frame. A material route change gets another attempt.
        if self.requested.is_some_and(|previous| {
            bytes >= previous && u128::from(bytes - previous) * 10 <= u128::from(previous)
        }) {
            return self.effective;
        }
        self.requested = Some(bytes);
        let bits = bytes.saturating_mul(8).min(i64::MAX as u64) as i64;
        let name = frame_cap_name(codec);
        let (result, actual) = apply(name, bits);
        self.observe(actual);
        let error = match result {
            Err(error) => Some(format!("{error:#}")),
            Ok(()) if actual == Some(bits) => None,
            Ok(()) => Some(format!(
                "requested {bits} bits but driver reports {actual:?}"
            )),
        };
        if let Some(error) = error {
            warnings.set("encoder_frame_size", &format!(
                "AMF could not apply the pace-based maximum frame size ({name}: {error}); streaming continues with the driver's effective limit, so recovery frames may be larger. Update the AMD driver or set Maximum frame size to Driver default to opt out."
            ));
        } else {
            warnings.clear("encoder_frame_size");
        }
        self.effective
    }
}

/// Frame caps must not prevent streaming on a driver that cannot apply them.
/// Peak and VBV limits retain their existing strict validation. `apply`
/// verifies both the write and readback, so clamped/ignored caps warn too.
pub(super) fn configure(
    properties: &[Property],
    warnings: &dyn Warnings,
    mut apply: impl FnMut(&Property) -> Result<()>,
) -> Result<()> {
    for property in properties {
        if let Err(error) = apply(property) {
            if property.required {
                return Err(error).with_context(|| format!("AMF setting {}", property.name));
            }
            warnings.set("encoder_frame_size", &format!(
                "AMF could not apply the requested maximum frame size ({}: {error:#}); streaming continues with the driver's effective limit, so recovery frames may be larger. Update the AMD driver or set Maximum frame size to Driver default to opt out.",
                property.name,
            ));
        }
    }
    Ok(())
}

/// The encoder's bitrate ceiling in bits from what the driver reports: the
/// target property's range and the `MaxBitrate` cap, the lower where both are
/// known. Nonpositive reports say nothing.
pub(super) fn ceiling(range: Option<i64>, cap: Option<i64>) -> Option<i64> {
    [range, cap]
        .into_iter()
        .flatten()
        .filter(|bits| *bits > 0)
        .min()
}

/// Holds the start-up peak and VBV limits to their property ranges
/// (`maximum`), and the peak to the bitrate `ceiling` too, as
/// `State::update` does mid-stream: an explicit peak ratio over a target
/// already at its ceiling is refused with AMF_OUT_OF_RANGE (an RX 7900 XT
/// reports no range for `Av1PeakBitrate`, only the 1 Gbps cap). Returns each
/// held property with its asked value.
pub(super) fn hold_to_ranges(
    properties: &mut [Property],
    ceiling: Option<i64>,
    maximum: impl Fn(&str) -> Option<i64>,
) -> Vec<(String, i64, i64)> {
    use butterpollo_media_policy::encoder_policy::Value;
    let mut held = Vec::new();
    for property in properties {
        let limit = if property.name.ends_with("PeakBitrate") {
            self::ceiling(maximum(&property.name), ceiling)
        } else if property.name.ends_with("VBVBufferSize") {
            maximum(&property.name).filter(|bits| *bits > 0)
        } else {
            continue;
        };
        let Value::Integer(value) = property.value else {
            continue;
        };
        if let Some(limit) = limit.filter(|limit| value > *limit) {
            property.value = Value::Integer(limit);
            held.push((property.name.clone(), value, limit));
        }
    }
    held
}

/// A requested bitrate in Kbps held to a ceiling in bits.
pub(super) fn held(bitrate: u32, ceiling: Option<i64>) -> u32 {
    ceiling.map_or(bitrate, |bits| {
        bitrate.min(u32::try_from(bits / 1000).unwrap_or(u32::MAX).max(1))
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Limit {
    pub(super) value: i64,
    pub(super) minimum: Option<i64>,
    pub(super) maximum: Option<i64>,
}

struct AppliedLimit {
    bitrate: u32,
    /// What the last write would have been before the ceiling (or, at start,
    /// a range) held it: the next one scales from it, so the hold never
    /// becomes the basis and an explicit peak ratio comes back below the
    /// ceiling. A range met mid-stream stays the basis, as before.
    asked: Option<i64>,
    warning: Option<String>,
}

pub(super) struct State {
    requested: u32,
    /// The driver's bitrate ceiling in bits ([`ceiling`]).
    ceiling: Option<i64>,
    /// The target the driver was last given, at most the ceiling.
    applied: u32,
    /// When the last bitrate change was attempted at the driver; small
    /// increases inside [`butterpollo_media_policy::encoder_backlog::BITRATE_INCREASE_MIN_INTERVAL`]
    /// of it are coalesced instead of writing properties every frame.
    applied_at: Instant,
    scale_frame_cap: bool,
    limits: [AppliedLimit; 3],
    /// The next target is above the stream's own for a while
    /// ([`butterpollo_media_policy::stream_policy::BitrateShare`]): what the
    /// driver refuses then is no warning, and ends such targets.
    pub(super) raised: bool,
    raise_refused: bool,
}

impl State {
    /// The highest target a raise may ask for, in Kbps; none once the driver
    /// refused one.
    pub(super) fn raise_limit(&self) -> Option<u32> {
        (!self.raise_refused).then(|| held(u32::MAX, self.ceiling))
    }

    pub(super) fn new(bitrate: u32, scale_frame_cap: bool) -> Self {
        Self {
            requested: bitrate,
            ceiling: None,
            applied: bitrate,
            applied_at: Instant::now(),
            scale_frame_cap,
            limits: std::array::from_fn(|_| AppliedLimit {
                bitrate,
                asked: None,
                warning: None,
            }),
            raised: false,
            raise_refused: false,
        }
    }

    /// Hold every target to the driver's `ceiling`, the initial one included:
    /// its limits were written for the held rate.
    pub(super) fn with_ceiling(mut self, ceiling: Option<i64>) -> Self {
        self.ceiling = ceiling;
        self.applied = held(self.requested, ceiling);
        for limit in &mut self.limits {
            limit.bitrate = self.applied;
        }
        self
    }

    /// The start-up limits [`hold_to_ranges`] held, by their asked values.
    pub(super) fn held_at_start(&mut self, held: &[(String, i64, i64)]) {
        for (name, asked, _) in held {
            let index = if name.ends_with("PeakBitrate") { 0 } else { 1 };
            self.limits[index].asked = Some(*asked);
        }
    }

    #[cfg(test)]
    pub(super) fn requested(&self) -> u32 {
        self.requested
    }

    /// Returns `true` when `TargetBitrate` was actually written to the driver.
    pub(super) fn update(
        &mut self,
        codec: u8,
        bitrate: u32,
        now: Instant,
        warnings: &dyn Warnings,
        mut read: impl FnMut(&'static str) -> Option<Limit>,
        mut set: impl FnMut(&'static str, i64) -> Result<()>,
    ) -> bool {
        if bitrate == self.requested {
            return false;
        }
        // Above the driver's ceiling the target stays at it, and says so.
        let requested = bitrate;
        let bitrate = held(bitrate, self.ceiling);
        if bitrate < requested {
            warnings.set("encoder_bitrate_ceiling", &format!("The encoder runs at {bitrate} Kbps, not the requested {requested} Kbps: that is the most the AMD driver's encoder takes at this size and frame rate. Lower the bitrate on the device to match."));
        } else {
            warnings.clear("encoder_bitrate_ceiling");
        }
        if bitrate == self.applied {
            // The driver already runs at it, even after a refused step.
            self.requested = requested;
            warnings.clear("encoder_bitrate");
            return false;
        }
        // AIMD recovery grows the wanted rate by a fraction of a percent per
        // feedback tick; writing the target and limits every frame costs
        // several driver calls each time. Coalesce small increases: they are
        // re-evaluated next frame (the requested latch stays put, so a
        // refused target's no-retry rule is not weakened), and one lands once
        // it reaches 5% over the applied rate or 250 ms have passed.
        // Decreases always go through at once.
        if bitrate > self.applied
            && !butterpollo_media_policy::encoder_backlog::bitrate_increase_due(
                self.applied,
                bitrate,
                now.saturating_duration_since(self.applied_at),
            )
        {
            return false;
        }
        // Preserve the existing policy: do not retry a refused target on every
        // frame. Another requested bitrate gets its own attempt.
        self.requested = requested;
        self.applied_at = now;
        let target_name = match codec {
            0 => "TargetBitrate",
            1 => "HevcTargetBitrate",
            _ => "Av1TargetBitrate",
        };
        if let Err(error) = set(target_name, i64::from(bitrate) * 1000) {
            if self.raised {
                self.raise_refused = true;
                tracing::warn!(error = %format!("{error:#}"), bitrate, applied = self.applied, "AMF refused a higher bitrate for a game below the stream's frame rate; keeping the stream's own");
                return false;
            }
            warnings.set("encoder_bitrate", &format!("AMF rejected the requested bitrate {bitrate} Kbps ({error:#}); the driver kept its previous rate, so the displayed target is not the applied bitrate. Reconnect at the desired bitrate or update the AMD driver."));
            return false;
        }
        warnings.clear("encoder_bitrate");
        self.applied = bitrate;
        let names = match codec {
            0 => ["PeakBitrate", "VBVBufferSize", "MaxAUSize"],
            1 => ["HevcPeakBitrate", "HevcVBVBufferSize", "HevcMaxAUSize"],
            _ => [
                "Av1PeakBitrate",
                "Av1VBVBufferSize",
                "Av1MaxCompressedFrameSize",
            ],
        };
        for (index, (limit, name)) in self.limits.iter_mut().zip(names).enumerate() {
            if index == 2 && !self.scale_frame_cap {
                // The sender's pace can change independently of bitrate.
                // Only set_frame_cap owns the automatic recovery budget.
                // Explicit driver default also forbids writes, even when the
                // driver's default happens to read as a nonzero bit limit.
                continue;
            }
            let Some(current) = read(name).filter(|current| current.value > 0) else {
                // Unsupported/disabled optional properties remain nonfatal.
                // A missing read after a failed write is not evidence that the
                // prior problem healed, and must not erase its warning/basis.
                if limit.warning.is_some() {
                    limit.warning = Some(format!(
                        "AMF {name} cannot be verified after its rejected update; its rate-control limit may still exceed the expected frame budget."
                    ));
                }
                continue;
            };
            let wanted = super::scale_rate_control(
                limit.asked.unwrap_or(current.value),
                limit.bitrate,
                bitrate,
            );
            let mut ranged = wanted;
            if let Some(minimum) = current.minimum {
                ranged = ranged.max(minimum);
            }
            if let Some(maximum) = current.maximum {
                ranged = ranged.min(maximum);
            }
            let mut scaled = ranged;
            if index == 0 {
                // The peak is a bitrate: above the ceiling the driver refuses it.
                if let Some(ceiling) = self.ceiling {
                    scaled = scaled.min(ceiling);
                }
            }
            match set(name, scaled) {
                Ok(()) => {
                    limit.bitrate = bitrate;
                    // Back from a raise the limit is what it was before it.
                    let asked = if self.raised { wanted } else { ranged };
                    limit.asked = (scaled != asked).then_some(asked);
                    limit.warning = None;
                }
                Err(error) => {
                    limit.warning = Some(format!(
                        "AMF {name} update rejected ({error:#}); the driver retained its old rate-control limit and may exceed the expected frame budget."
                    ));
                }
            }
        }
        let messages: Vec<_> = self
            .limits
            .iter()
            .filter_map(|limit| limit.warning.as_deref())
            .collect();
        if messages.is_empty() {
            warnings.clear("encoder_buffer");
        } else if self.raised {
            self.raise_refused = true;
            tracing::warn!(refused = %messages.join(" "), bitrate, "AMF kept limits of the stream's own bitrate at a higher one; going back to it");
        } else {
            warnings.set(
                "encoder_buffer",
                &format!(
                    "{} Reconnect at the desired bitrate or update the AMD driver.",
                    messages.join(" ")
                ),
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_caps_use_codec_bit_units_and_filter_only_small_increases() {
        for codec in 0..=2 {
            let warnings = butterpollo_media_policy::RecordedWarnings::default();
            let mut cap = FrameCap::new(true);
            cap.observe(Some(800_000));
            let mut writes = Vec::new();
            for bytes in [100_000, 100_000, 105_000, 110_000, 110_001, 109_999, 90_000] {
                cap.update(codec, bytes, &warnings, |name, bits| {
                    writes.push((name.to_string(), bits));
                    (Ok(()), Some(bits))
                });
            }
            assert_eq!(
                writes.iter().map(|(_, bits)| *bits).collect::<Vec<_>>(),
                [800_000, 880_008, 879_992, 720_000]
            );
            assert!(writes.iter().all(|(name, _)| name == frame_cap_name(codec)));
            assert_eq!(cap.effective(), Some(90_000));
            assert!(warnings.snapshot().is_empty());
        }
    }

    #[test]
    fn each_keyframe_cap_relax_step_reaches_the_driver() {
        use butterpollo_media_policy::encoder_policy::KeyframeCapScale;
        let warnings = butterpollo_media_policy::RecordedWarnings::default();
        let mut cap = FrameCap::new(true);
        let mut writes = Vec::new();
        let mut bytes = 583_447u64;
        for _ in 0..4 {
            cap.update(2, bytes, &warnings, |_, bits| {
                writes.push(bits);
                (Ok(()), Some(bits))
            });
            bytes = (bytes as f64 * KeyframeCapScale::RELAX) as u64;
        }
        assert_eq!(writes.len(), 4, "{writes:?}");
    }

    #[test]
    fn the_clamped_last_relax_step_back_to_the_target_reaches_the_driver() {
        const TARGET: u64 = 1_166_893;
        let warnings = butterpollo_media_policy::RecordedWarnings::default();
        let mut cap = FrameCap::new(true);
        let mut writes = Vec::new();
        let mut write = |cap: &mut FrameCap, bytes: u64| {
            cap.update_toward(2, bytes, TARGET, &warnings, |_, bits| {
                writes.push(bits as u64 / 8);
                (Ok(()), Some(bits))
            })
        };
        // A scale of 0.95, then RELAX clamped at 1: a 5% rise.
        write(&mut cap, 1_108_548);
        assert_eq!(write(&mut cap, TARGET), Some(TARGET));
        // Back at the target, small rises of the target itself are filtered
        // as before.
        let unscaled = |cap: &mut FrameCap, bytes: u64| {
            cap.update_toward(2, bytes, bytes, &warnings, |_, _| panic!("{bytes}"))
        };
        unscaled(&mut cap, 1_200_000);
        assert_eq!(writes, [1_108_548, TARGET]);
    }

    #[test]
    fn explicit_cap_and_driver_default_are_observed_but_never_overridden() {
        for bits in [0, 800_000, 800_001] {
            let warnings = butterpollo_media_policy::RecordedWarnings::default();
            let mut cap = FrameCap::new(false);
            cap.observe(Some(bits));
            let actual = cap.update(0, 450_000, &warnings, |_, _| {
                panic!("explicit profile must win")
            });
            assert_eq!(actual, Some((bits as u64).div_ceil(8)));
            assert!(warnings.snapshot().is_empty());
        }
    }

    #[test]
    fn rejected_or_clamped_caps_report_observed_limits_and_suppress_identical_retries() {
        let warnings = butterpollo_media_policy::RecordedWarnings::default();
        let mut cap = FrameCap::new(true);
        cap.observe(Some(800_000));
        assert_eq!(
            cap.update(1, 450_000, &warnings, |_, _| (
                Err(anyhow::anyhow!("unsupported")),
                Some(800_000)
            )),
            Some(100_000)
        );
        assert!(warnings.snapshot()[0].message.contains("unsupported"));
        assert_eq!(
            cap.update(1, 450_000, &warnings, |_, _| panic!("retry on every frame")),
            Some(100_000)
        );
        // A decrease gets an immediate attempt even below the 10% threshold.
        assert_eq!(
            cap.update(1, 449_999, &warnings, |_, _| (Ok(()), Some(1_600_000))),
            Some(200_000)
        );
        assert!(warnings.snapshot()[0].message.contains("driver reports"));
        // A read failure must not masquerade as the previously applied value.
        assert_eq!(
            cap.update(1, 300_000, &warnings, |_, _| (Ok(()), None)),
            None
        );
        assert!(warnings.snapshot()[0].message.contains("None"));
        assert_eq!(
            cap.update(1, 200_000, &warnings, |_, bits| (Ok(()), Some(bits))),
            Some(200_000)
        );
        assert!(warnings.snapshot().is_empty());
    }

    #[test]
    fn cap_conversion_bounds_values_without_overflow_or_disabling_on_zero() {
        let warnings = butterpollo_media_policy::RecordedWarnings::default();
        let mut cap = FrameCap::new(true);
        cap.observe(Some(800_000));
        assert_eq!(
            cap.update(0, 0, &warnings, |_, _| panic!(
                "zero pace input cannot disable cap"
            )),
            Some(100_000)
        );
        assert_eq!(
            cap.update(0, u64::MAX, &warnings, |_, bits| {
                assert_eq!(bits, i64::MAX);
                (Ok(()), Some(bits))
            }),
            Some((i64::MAX as u64).div_ceil(8))
        );
        cap.observe(Some(-1));
        assert_eq!(cap.effective(), None);
    }
}
