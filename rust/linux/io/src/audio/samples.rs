//! Captured samples on their way to the encoder.

/// PCM queued across PipeWire buffers: the Windows host's own bounding and drift rules.
pub(super) struct CaptureSamples {
    pub(super) channels: usize,
    pub(super) resampler: butterpollo_media_policy::audio::Resampler,
    pub(super) output_rate: u32,
    pub(super) matrix: Vec<Vec<f32>>,
    /// Whether the matrix only copies each channel to its own output, decided
    /// once here rather than per sample: such a capture queues its converted
    /// samples without the mix, and they are clamped already.
    pub(super) identity: bool,
    pub(super) input: Vec<f32>,
    pub(super) output: Vec<f32>,
    /// Frames, at the resampler's input rate, this host discarded from the queue since
    /// they were last taken: audio PipeWire delivered and nothing sent.
    pub(super) trimmed: u64,
}
impl CaptureSamples {
    /// The audio discarded since the last call, as 48 kHz samples of a device running at `rate`.
    pub(super) fn take_trimmed(&mut self, rate: u32) -> u64 {
        std::mem::take(&mut self.trimmed) * 48_000 / u64::from(rate)
    }
    /// The audio queued and not yet read, as 48 kHz samples of a device running at `rate`.
    pub(super) fn queued(&self, rate: u32) -> u64 {
        self.resampler.queued() as u64 * 48_000 / u64::from(rate)
    }
    pub(super) fn push_packet(&mut self, samples: &[f32]) {
        if self.identity {
            self.input.resize(samples.len(), 0.);
            for (d, v) in self.input.iter_mut().zip(samples) {
                *d = clamp_sample(*v);
            }
            self.trimmed += self.resampler.push_slice_clamped(&self.input) as u64;
            return;
        }
        let count = samples.len() / self.channels;
        let out_channels = self.matrix.len();
        self.output.resize(count * out_channels, 0.);
        for (src, dst) in samples
            .chunks_exact(self.channels)
            .zip(self.output.chunks_exact_mut(out_channels))
        {
            for (dest, row) in dst.iter_mut().zip(&self.matrix) {
                let mixed: f32 = src
                    .iter()
                    .zip(row)
                    .map(|(v, gain)| clamp_sample(*v) * gain)
                    .sum();
                *dest = clamp_sample(mixed);
            }
        }
        self.trimmed += self.resampler.push_slice_clamped(&self.output) as u64;
    }
    /// One packet of `frames` into `out` (emptied first), when that much is queued.
    pub(super) fn read_into(&mut self, frames: usize, out: &mut Vec<f32>) -> bool {
        // Steady state queues under one graph cycle plus a packet;
        // keep two full packets once a stall left more than 30 ms. Round up
        // so non-integer-ms packet sizes (e.g. 44.1 kHz 5 ms = 221 frames or
        // 24-bit Hi-Res PCM) never trim below two full packets.
        let rate = u64::from(self.output_rate.max(1));
        let limit_ms = (frames as u64).saturating_mul(3000).div_ceil(rate).max(30) as u32;
        let target_ms = (frames as u64).saturating_mul(2000).div_ceil(rate).max(1) as u32;
        self.read_bounded(frames, out, limit_ms, target_ms, true)
            .read
            .is_some()
    }

    pub(super) fn read_bounded(
        &mut self,
        frames: usize,
        out: &mut Vec<f32>,
        limit_ms: u32,
        target_ms: u32,
        adjust_drift: bool,
    ) -> BoundedRead {
        let trimmed_frames = self.resampler.bound(limit_ms, target_ms);
        if trimmed_frames > 0 {
            self.trimmed += trimmed_frames as u64;
            tracing::debug!("audio capture backlog dropped");
        }
        let read = self.resampler.read_into_tracked(frames, out);
        if read.is_some() && adjust_drift {
            self.resampler.step_drift(target_ms);
        }
        BoundedRead {
            trimmed_frames,
            read,
        }
    }
}

/// Exact input-frame accounting from [`CaptureSamples::read_bounded`] so timed
/// loopback capture keeps `CaptureTimes` aligned across backlog trims and PI
/// clock-drift resampling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BoundedRead {
    pub(super) trimmed_frames: usize,
    pub(super) read: Option<butterpollo_media_policy::audio::ResampleRead>,
}
#[inline]
fn clamp_sample(v: f32) -> f32 {
    // Mask non-finite lanes to +0.0 branchlessly so LLVM can auto-vectorize
    // float capture while preserving exact NaN/Inf -> +0.0 and -0.0 semantics.
    let finite = (v.to_bits() & 0x7FFF_FFFF) < 0x7F80_0000;
    let clamped = v.clamp(-1.0, 1.0);
    f32::from_bits(clamped.to_bits() & (finite as u32).wrapping_neg())
}
