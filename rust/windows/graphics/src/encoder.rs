//! The video encoder of a stream.
//!
//! [`Encoder`] is AMF on an AMD GPU, NVENC on an NVIDIA GPU and Intel Quick
//! Sync (QSV) on an Intel GPU for H.264, HEVC and AV1, and PyroWave's own
//! encoder for PyroWave streams. There is no other encoder to fall back to:
//! when the GPU's encoder cannot start, that is the error the stream reports.

use crate::capture::{GpuImage, Image};
use anyhow::{Context, Result};
use butterpollo_media_policy::{WarningSink, encoder_focus, recorded_warnings, rtsp::Negotiated};

mod types;
#[cfg(test)]
use types::require_encoding_among;
pub use types::{Encoded, SizeTooLarge, Unit, focus_cursor, scale_cursor_hotspot};
use types::{
    amf_failed, attach_warnings, backend, nvenc_failed, qsv_failed, require_encoding_gpu,
    retries_on_graphics,
};

pub enum Encoder {
    Amf(Box<crate::amf::Encoder>),
    Nvenc(Box<crate::nvenc::Encoder>),
    Qsv(Box<crate::qsv::Encoder>),
    Pyrowave(Box<crate::pyrowave::Encoder>),
}
impl Encoder {
    /// Best-effort pace-based frame cap. PyroWave ignores it; AMF preserves an
    /// explicit user setting, including driver default. `floor` (two nominal
    /// frames) bounds how far AMF's and NVENC's keyframe cap scale lowers it.
    /// NVENC holds frames to its VBV and lowers that to a smaller cap.
    pub fn set_frame_cap(&mut self, bytes: u64, floor: u64) -> Option<u64> {
        match self {
            Self::Amf(encoder) => encoder.set_frame_cap(bytes, floor),
            Self::Nvenc(encoder) => encoder.set_frame_cap(bytes, floor),
            Self::Qsv(_) | Self::Pyrowave(_) => None,
        }
    }
    pub fn frame_cap(&self) -> Option<u64> {
        match self {
            Self::Amf(encoder) => encoder.frame_cap(),
            Self::Nvenc(encoder) => encoder.frame_cap(),
            Self::Qsv(_) | Self::Pyrowave(_) => None,
        }
    }
    /// The highest bitrate, in Kbps, the encoder takes for pictures that get
    /// more than the stream's own (`BitrateShare`): none where a change costs a
    /// keyframe or the driver refused one, and none for PyroWave, whose budget
    /// follows the time between pictures by itself.
    pub fn raise_limit(&mut self) -> Option<u32> {
        match self {
            Self::Amf(encoder) => encoder.raise_limit(),
            Self::Nvenc(encoder) => encoder.raise_limit(),
            Self::Qsv(encoder) => encoder.raise_limit(),
            Self::Pyrowave(_) => None,
        }
    }
    /// Whether the rate can go down for some pictures and up again without a keyframe.
    pub fn eases(&mut self) -> bool {
        self.raise_limit().is_some()
    }
    /// Whether the next picture's bitrate is such a lower one: every change is made alike here.
    pub fn set_eased(&mut self, _eased: bool) {}
    /// Whether the next picture's bitrate is such a one: a driver that refuses
    /// it keeps its rate, with no warning, as the user asked for no such rate.
    pub fn set_raised(&mut self, raised: bool) {
        match self {
            Self::Amf(encoder) => encoder.set_raised(raised),
            Self::Nvenc(encoder) => encoder.set_raised(raised),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    /// The largest inter frame sent as encoded; AMF and NVENC encode a larger
    /// one again as a keyframe. PyroWave holds every picture to its budget.
    pub fn set_cut_limit(&mut self, bytes: u64) {
        match self {
            Self::Amf(encoder) => encoder.set_cut_limit(bytes),
            Self::Nvenc(encoder) => encoder.set_cut_limit(bytes),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    /// Inter frames encoded again as keyframes since the encoder opened.
    pub fn reencoded_cuts(&self) -> u64 {
        match self {
            Self::Amf(encoder) => encoder.reencoded_cuts(),
            Self::Nvenc(encoder) => encoder.reencoded_cuts(),
            Self::Qsv(_) | Self::Pyrowave(_) => 0,
        }
    }
    pub fn keyframes_over_cap(&self) -> u64 {
        match self {
            Self::Amf(encoder) => encoder.keyframes_over_cap(),
            Self::Nvenc(encoder) => encoder.keyframes_over_cap(),
            Self::Qsv(_) | Self::Pyrowave(_) => 0,
        }
    }
    /// How far under the pace-based target AMF's frame cap or NVENC's VBV is
    /// written; 1 elsewhere.
    pub fn keyframe_cap_scale(&self) -> f64 {
        match self {
            Self::Amf(encoder) => encoder.keyframe_cap_scale(),
            Self::Nvenc(encoder) => encoder.keyframe_cap_scale(),
            Self::Qsv(_) | Self::Pyrowave(_) => 1.,
        }
    }
    pub fn set_hdr_metadata(&mut self, metadata: butterpollo_media_policy::hdr::Metadata) {
        match self {
            Self::Amf(encoder) => encoder.set_hdr_metadata(metadata),
            Self::Nvenc(encoder) => encoder.set_hdr_metadata(metadata),
            Self::Qsv(encoder) => encoder.set_hdr_metadata(metadata),
            Self::Pyrowave(_) => {}
        }
    }
    /// The receiver's display peak, for dynamic metadata that names a target
    /// display. QSV and PyroWave carry none.
    pub fn set_hdr_target(&mut self, nits: u16) {
        match self {
            Self::Amf(encoder) => encoder.set_hdr_target(nits),
            Self::Nvenc(encoder) => encoder.set_hdr_target(nits),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    /// Clamp encoder `[white_nits, linear_scale]` allowing Windows' desktop HDR
    /// SDR content brightness range (`80..=1000` nits) alongside RTX HDR.
    fn clamp_luminance(white_nits: f32, linear_scale: f32) -> [f32; 2] {
        let white_nits = if white_nits.is_finite() {
            white_nits.clamp(80., 1000.)
        } else {
            100.
        };
        let linear_scale = if linear_scale.is_finite() {
            linear_scale.clamp(1., 2.)
        } else {
            1.
        };
        [white_nits, linear_scale]
    }
    /// SDR white is absolute luminance; the scRGB scale expands a 1000-nit ceiling.
    pub fn set_luminance(&mut self, white_nits: f32, linear_scale: f32) {
        let luminance = Self::clamp_luminance(white_nits, linear_scale);
        match self {
            Self::Amf(e) => e.luminance = luminance,
            Self::Nvenc(e) => e.set_luminance(luminance),
            Self::Qsv(e) => e.set_luminance(luminance),
            Self::Pyrowave(e) => e.luminance = luminance,
        }
    }
    /// The next picture repeats the one last encoded. PyroWave sizes a new
    /// picture from the previous new one and caches static repeat bitstreams;
    /// AMF, NVENC, and QSV reuse the last converted frame when the source and
    /// conversion inputs match.
    pub fn set_repeat(&mut self, repeat: bool) {
        match self {
            Self::Amf(e) => e.set_repeat(repeat),
            Self::Nvenc(e) => e.set_repeat(repeat),
            Self::Qsv(e) => e.set_repeat(repeat),
            Self::Pyrowave(e) => e.repeat = repeat,
        }
    }
    pub fn new_gpu(config: &Negotiated, image: &GpuImage) -> Result<Self> {
        Self::new_gpu_options(
            config,
            image,
            &butterpollo_config::config::Config::default(),
        )
    }
    pub fn new_gpu_options(
        config: &Negotiated,
        image: &GpuImage,
        tuning: &butterpollo_config::config::Config,
    ) -> Result<Self> {
        Self::new_gpu_reported(config, image, tuning, &recorded_warnings())
    }
    pub fn new_gpu_reported(
        config: &Negotiated,
        image: &GpuImage,
        tuning: &butterpollo_config::config::Config,
        warnings: &std::sync::Arc<dyn WarningSink>,
    ) -> Result<Self> {
        Self::new_gpu_reported_with_compute(config, image, tuning, warnings, true)
    }
    pub fn new_gpu_reported_with_compute(
        config: &Negotiated,
        image: &GpuImage,
        tuning: &butterpollo_config::config::Config,
        warnings: &std::sync::Arc<dyn WarningSink>,
        allow_compute: bool,
    ) -> Result<Self> {
        warnings.clear("encoder_conversion");
        warnings.clear("encoder_frame_size");
        // A replacement encoder establishes its own refresh policy. Discard
        // the previous AMF fallback before merging fresh startup warnings,
        // including when recovery selects a different codec.
        warnings.clear("encoder_intra_refresh");
        warnings.clear("hdr_dynamic_metadata");
        require_encoding_gpu(&image.gpu)?;
        let mut config = config.clone();
        config.sdr_tone_map = tuning.hdr_sdr_tone_map();
        let config = &config;
        let mut compute_setup = std::time::Duration::ZERO;
        let mut created = if config.codec == 3 {
            if config.hdr {
                // The colour conversion (`gpu_color::constants`) encodes this curve.
                tracing::info!(
                    transfer = if config.hlg() { "HLG" } else { "PQ" },
                    "PyroWave HDR stream"
                );
            }
            if config.hdr && tuning.hdr_dynamic_metadata() {
                tracing::info!(
                    "PyroWave stream: no HDR dynamic metadata (HDR10+, HDR Vivid) is sent"
                );
            }
            Self::Pyrowave(Box::new(crate::pyrowave::Encoder::new_gpu_reported(
                config,
                image,
                tuning,
                warnings.clone(),
                allow_compute,
            )?))
        } else {
            match backend(&image.gpu, tuning, config)? {
                "nvenc" => {
                    // As on AMF: convert on the compute queue and encode on its D3D12
                    // device, or on the graphics queue when that is unavailable.
                    let compute = if crate::nvenc::supports_compute(config)
                        && allow_compute
                        && crate::compute::shareable(&image.texture)
                    {
                        let started = std::time::Instant::now();
                        let compute = crate::compute::Compute::for_device_for_config(
                            &image.gpu.device,
                            tuning,
                        );
                        compute_setup = started.elapsed();
                        match compute {
                            Ok(compute) => Some(compute),
                            Err(error) => {
                                warnings.set("encoder_conversion", &format!("NVENC compute conversion unavailable ({error:#}); converting on the graphics queue. A busy game can delay frames; lower its GPU load or update the NVIDIA driver."));
                                None
                            }
                        }
                    } else {
                        if crate::nvenc::supports_compute(config) && allow_compute {
                            warnings.set("encoder_conversion", "NVENC compute conversion unavailable: the capture texture cannot be shared. Converting on the graphics queue; lower game GPU load or update the NVIDIA driver if frames are delayed.");
                        }
                        None
                    };
                    let created = match crate::nvenc::Encoder::new_gpu(
                        config,
                        image.gpu.clone(),
                        tuning,
                        warnings,
                        compute.clone(),
                    ) {
                        // Past the session limit the graphics queue's device fails
                        // the same way, so it is not tried.
                        Err(error)
                            if crate::nvenc::falls_back_to_d3d11(compute.is_some(), &error) =>
                        {
                            warnings.set("encoder_conversion", &format!("NVENC on the compute queue's D3D12 device failed ({error:#}); converting on the graphics queue. Lower game GPU load or update the NVIDIA driver (522.25 or newer) if frames are delayed."));
                            crate::nvenc::Encoder::new_gpu(
                                config,
                                image.gpu.clone(),
                                tuning,
                                warnings,
                                None,
                            )
                        }
                        created => created,
                    };
                    match created {
                        Ok(mut encoder) => {
                            encoder.conversion_setup += compute_setup;
                            if compute.is_some() && !encoder.converts_on_compute() {
                                encoder.mark_compute_fallback();
                            }
                            Self::Nvenc(Box::new(encoder))
                        }
                        Err(error) => return Err(nvenc_failed(error, &image.gpu.display.adapter)),
                    }
                }
                "qsv" => {
                    let encoder =
                        crate::qsv::Encoder::new_device_options(config, image.gpu.clone(), tuning)
                            .map_err(|error| qsv_failed(error, &image.gpu.display.adapter))?;
                    Self::Qsv(Box::new(encoder))
                }
                "amf" => {
                    // Colour conversion on a compute queue keeps running beside a
                    // game that fills the GPU's graphics queue.
                    // AMF rejects 4:4:4 regardless of which queue converts the input.
                    let compute = if !config.yuv444
                        && allow_compute
                        && crate::compute::shareable(&image.texture)
                    {
                        let started = std::time::Instant::now();
                        let compute = crate::compute::Compute::for_device_for_config(
                            &image.gpu.device,
                            tuning,
                        );
                        compute_setup = started.elapsed();
                        match compute {
                            Ok(compute) => Some(compute),
                            Err(error) => {
                                warnings.set("encoder_conversion", &format!("AMF compute conversion unavailable ({error:#}); converting on the graphics queue. A busy game can delay frames; lower its GPU load or update the AMD driver."));
                                None
                            }
                        }
                    } else {
                        if !config.yuv444 && allow_compute {
                            warnings.set("encoder_conversion", "AMF compute conversion unavailable: the capture texture cannot be shared. Converting on the graphics queue; lower game GPU load or update the AMD driver if frames are delayed.");
                        }
                        None
                    };
                    let created = match crate::amf::Encoder::new_gpu(
                        config,
                        image.gpu.clone(),
                        tuning,
                        compute.clone(),
                    ) {
                        Err(error) if compute.is_some() && retries_on_graphics(&error) => {
                            warnings.set("encoder_conversion", &format!("AMF compute queue initialization failed ({error:#}); retrying conversion on the graphics queue. Lower game GPU load or update the AMD driver if frames are delayed."));
                            crate::amf::Encoder::new_gpu(config, image.gpu.clone(), tuning, None)
                        }
                        created => created,
                    };
                    match created {
                        Ok(mut encoder) => {
                            encoder.conversion_setup += compute_setup;
                            attach_warnings(&mut encoder.warnings, warnings);
                            Self::Amf(Box::new(encoder))
                        }
                        Err(error) => {
                            warnings.clear("encoder_conversion");
                            return Err(amf_failed(error, &image.gpu.display.adapter));
                        }
                    }
                }
                other => anyhow::bail!("unsupported encoder backend {other}"),
            }
        };
        // An HDR desktop (FP16, or PQ that an SDR stream tone-maps) too.
        if config.hdr || image.pixel != crate::capture::Pixel::Bgra8 {
            created.set_luminance(image.gpu.sdr_white_nits(), 1.0);
        }
        Ok(created)
    }
    pub fn encode_gpu(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        match self {
            Self::Amf(e) => e.encode_gpu(image, idr, bitrate),
            Self::Nvenc(e) => e.encode_gpu(image, idr, bitrate),
            Self::Qsv(e) => e.encode_gpu(image, idr, bitrate),
            Self::Pyrowave(e) => e.encode_gpu(image, idr, bitrate),
        }
    }
    /// Whether this encoder's frames are converted on a compute queue.
    pub fn converts_on_compute(&self) -> bool {
        match self {
            Self::Amf(e) => e.converts_on_compute(),
            Self::Nvenc(e) => e.converts_on_compute(),
            Self::Qsv(_) => false,
            Self::Pyrowave(e) => e.converts_on_compute(),
        }
    }
    /// How much of this encoder's creation went into the colour conversion's compute queue and
    /// shaders. The rest is the driver's library and its session. `None` for a backend that does
    /// not tell them apart.
    pub fn conversion_setup(&self) -> Option<std::time::Duration> {
        match self {
            Self::Amf(e) => Some(e.conversion_setup),
            Self::Nvenc(e) => Some(e.conversion_setup),
            Self::Qsv(_) | Self::Pyrowave(_) => None,
        }
    }
    /// Whether NVENC fell back from its D3D12 session to the graphics queue
    /// on this creation.
    pub fn compute_fell_back(&self) -> bool {
        matches!(self, Self::Nvenc(e) if e.compute_fell_back())
    }
    pub fn accepts_gpu_device(&self, image: &GpuImage) -> bool {
        match self {
            Self::Amf(e) => e.accepts_gpu_device(image),
            Self::Nvenc(e) => e.accepts_gpu_device(image),
            Self::Qsv(e) => e.matches_capture_device(image),
            Self::Pyrowave(e) => e.accepts_gpu_device(image),
        }
    }
    /// Whether `image` is on the same D3D11 device as this encoder, ignoring
    /// whether the texture itself is NT-handle shareable.
    pub fn matches_capture_device(&self, image: &GpuImage) -> bool {
        match self {
            Self::Amf(e) => e.matches_capture_device(image),
            Self::Nvenc(e) => e.matches_capture_device(image),
            Self::Qsv(e) => e.matches_capture_device(image),
            Self::Pyrowave(e) => e.matches_capture_device(image),
        }
    }
    pub fn pending(&self) -> bool {
        match self {
            Self::Amf(e) => e.pending(),
            Self::Nvenc(e) => e.pending(),
            Self::Qsv(_) => false,
            Self::Pyrowave(e) => e.pending(),
        }
    }
    /// An event that ends a wait for output as soon as the oldest frame is
    /// done (`nvenc_output_event`, `amd_output_thread`), armed by this call. `None` keeps the
    /// caller's output poll; with an event that poll stays the wait's bound.
    pub fn output_event(&self) -> Option<&crate::timing::Signal> {
        match self {
            Self::Amf(e) => e.output_event(),
            Self::Nvenc(e) => e.output_event(),
            Self::Qsv(_) => None,
            Self::Pyrowave(e) => e.output_event(),
        }
    }
    /// An empty poll consumed output and needs another wake or a lock retry.
    pub fn output_held(&self) -> bool {
        match self {
            Self::Amf(e) => e.output_held(),
            Self::Nvenc(e) => e.output_held(),
            _ => false,
        }
    }
    /// A poll can wait in the driver: AMF's output thread owns QueryOutput,
    /// and the others return at once.
    pub fn poll_blocks(&self) -> bool {
        match self {
            Self::Amf(e) => e.poll_blocks(),
            Self::Nvenc(_) | Self::Qsv(_) | Self::Pyrowave(_) => false,
        }
    }
    /// When the encoder consumed the input of the last encode call, after
    /// its colour conversion: it encoded the picture, served it from its
    /// repeat cache, or deliberately dropped it on a guard (PyroWave's
    /// frame budget, see [`Self::take_dropped`]). A refusal -- AMF shedding
    /// a picture its full queue would not take -- leaves the stamp
    /// unchanged, so the caller offers the same picture again.
    pub fn last_submitted(&self) -> Option<std::time::Instant> {
        match self {
            Self::Amf(e) => e.last_submitted(),
            Self::Nvenc(e) => e.last_submitted(),
            Self::Qsv(e) => e.last_submitted(),
            Self::Pyrowave(e) => e.last_submitted(),
        }
    }
    /// Whether the last `encode_gpu` deliberately dropped its picture
    /// instead of encoding or refusing it; consumed (the submission stamp
    /// advanced, see [`Self::last_submitted`]) and never to be offered
    /// again. Only PyroWave drops this way (its frame-budget guard); AMF,
    /// NVENC and QSV encode or refuse. Taken: reports once per drop.
    pub fn take_dropped(&mut self) -> bool {
        match self {
            Self::Amf(_) | Self::Nvenc(_) | Self::Qsv(_) => false,
            Self::Pyrowave(encoder) => encoder.take_budget_dropped(),
        }
    }
    /// Frames the GPU encoder has accepted and not yet finished.
    pub fn backlog(&self) -> usize {
        match self {
            Self::Amf(e) => e.backlog(),
            Self::Nvenc(e) => e.backlog(),
            Self::Qsv(_) => 0,
            Self::Pyrowave(e) => e.backlog(),
        }
    }
    pub fn backlog_limit(&self) -> usize {
        match self {
            Self::Amf(e) => e.backlog_limit(),
            Self::Nvenc(e) => e.backlog_limit(),
            Self::Qsv(_) => 1,
            Self::Pyrowave(e) => e.backlog_limit(),
        }
    }
    pub fn recovery_backlog_limit(&self) -> usize {
        match self {
            Self::Amf(e) => e.recovery_backlog_limit(),
            _ => self.backlog_limit(),
        }
    }
    pub fn recovery_lead(&self) -> Option<std::time::Duration> {
        match self {
            Self::Amf(e) => e.recovery_lead(),
            _ => None,
        }
    }
    /// Whether a GPU fence still prevents the encoder reading its oldest input.
    pub fn input_pending(&self) -> bool {
        matches!(self, Self::Nvenc(e) if e.input_pending())
    }
    pub fn log_stall(&self) {
        match self {
            Self::Amf(encoder) => encoder.log_stall(),
            Self::Nvenc(encoder) => encoder.log_stall(),
            Self::Qsv(encoder) => encoder.log_stall(),
            Self::Pyrowave(_) => {}
        }
    }
    pub fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        match self {
            Self::Amf(encoder) => encoder.device_removed(),
            Self::Nvenc(encoder) => encoder.device_removed(),
            Self::Qsv(encoder) => encoder.device_removed(),
            Self::Pyrowave(encoder) => encoder.device_removed(),
        }
    }
    /// The GPU an encoder opened on, for wording what it cannot do.
    pub fn adapter(&self) -> Option<&str> {
        match self {
            Self::Amf(encoder) => Some(encoder.adapter()),
            Self::Nvenc(encoder) => Some(encoder.adapter()),
            Self::Qsv(encoder) => Some(encoder.adapter()),
            Self::Pyrowave(_) => None,
        }
    }
    /// An integer capability of the encoder, such as its throughput limit.
    /// QSV and PyroWave report none.
    pub fn capability(&self, name: &str) -> Option<i64> {
        match self {
            Self::Amf(encoder) => encoder.capability(name),
            Self::Nvenc(encoder) => encoder.capability(name),
            Self::Qsv(_) | Self::Pyrowave(_) => None,
        }
    }
    /// The encoder family, as the encoder setting names it.
    pub fn backend(&self) -> &'static str {
        match self {
            Self::Amf(_) => "amf",
            Self::Nvenc(_) => "nvenc",
            Self::Qsv(_) => "qsv",
            Self::Pyrowave(_) => "pyrowave",
        }
    }
    pub fn supports_invalidation(&self) -> bool {
        match self {
            Self::Amf(e) => e.supports_invalidation(),
            Self::Nvenc(e) => e.supports_invalidation(),
            Self::Qsv(_) | Self::Pyrowave(_) => false,
        }
    }
    pub fn invalidate_ref_frames(&mut self, first: u64, last: u64) -> bool {
        match self {
            Self::Amf(encoder) => encoder.invalidate_ref_frames(first, last),
            Self::Nvenc(encoder) => encoder.invalidate_ref_frames(first, last),
            Self::Qsv(_) | Self::Pyrowave(_) => false,
        }
    }
    /// Hands the client's long-term reference confirmations to an encoder that plans its own
    /// repairs (AMF). NVENC's driver picks the reference itself, and QSV and PyroWave have none.
    pub fn acknowledge_references(&mut self, repair: &butterpollo_media_policy::ltr::Repair) {
        if let Self::Amf(encoder) = self {
            encoder.acknowledge_references(repair);
        }
    }
    pub fn needs_recovery_confirmation(&self) -> bool {
        matches!(self, Self::Amf(encoder) if encoder.invalidation_pending())
    }
    pub fn poll(&mut self) -> Result<Vec<Encoded>> {
        match self {
            Self::Amf(e) => e.poll(),
            Self::Nvenc(e) => e.poll(),
            Self::Qsv(_) => Ok(vec![]),
            Self::Pyrowave(e) => e.poll(),
        }
    }
    /// Waits for every frame still in flight and returns them, for a caller
    /// that wants each picture before it goes on, such as a fixture or a
    /// benchmark. PyroWave returns frames; AMF and NVENC keep their output
    /// for [`Self::poll`], and QSV returns every picture from
    /// [`Self::encode_gpu`] at once.
    pub fn finish(&mut self) -> Result<Vec<Encoded>> {
        match self {
            Self::Amf(_) | Self::Nvenc(_) | Self::Qsv(_) => Ok(vec![]),
            Self::Pyrowave(e) => e.finish(),
        }
    }
    /// Blocks a P-frame is sent in as its slices leave the encoder; 0 when
    /// `video_slice_delivery` is off, for AV1, QSV and PyroWave, on an NVENC
    /// driver without subframe readback, and after [`Self::join_slices`].
    pub fn slice_delivery(&self) -> u8 {
        match self {
            Self::Amf(e) => e.slice_delivery(),
            Self::Nvenc(e) => e.slice_delivery(),
            Self::Qsv(_) | Self::Pyrowave(_) => 0,
        }
    }
    /// Slice delivery is off for the rest of the session: later frames come
    /// back whole.
    pub fn join_slices(&mut self) {
        match self {
            Self::Amf(e) => e.join_slices(),
            Self::Nvenc(e) => e.join_slices(),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    /// A recreated encoder must keep the wire frame numbers used by RFI.
    pub fn set_next_frame(&mut self, frame: u64) {
        match self {
            Self::Amf(e) => e.set_next_frame(frame),
            Self::Nvenc(e) => e.set_next_frame(frame),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    pub fn new(config: &Negotiated, display: &str) -> Result<Self> {
        Self::new_options(
            config,
            display,
            &butterpollo_config::config::Config::default(),
        )
    }
    /// An encoder for CPU images, such as the codec probe's.
    pub fn new_options(
        config: &Negotiated,
        display: &str,
        tuning: &butterpollo_config::config::Config,
    ) -> Result<Self> {
        // The GPU the encoding adapter setting names, as capture opens it;
        // the display's own GPU only when nothing is set. A Radeon beside
        // another card that drives the monitor must probe on the Radeon.
        let device = crate::capture::Device::for_probe(
            display,
            tuning.get("adapter_name", ""),
            tuning.get("adapter_pnp_id", ""),
            tuning.get("capture", "auto"),
        )
        .context("the encoder could not open the configured GPU. If Windows is at the sign-in screen or an RDP session was disconnected, sign in to and unlock the console session, then retry. Otherwise check the adapter setting")?;
        require_encoding_gpu(&device)?;
        if config.codec == 3 {
            return Ok(Self::Pyrowave(Box::new(
                crate::pyrowave::Encoder::new_device(config, device, tuning)?,
            )));
        }
        let adapter = device.display.adapter.clone();
        match backend(&device, tuning, config)? {
            "nvenc" => crate::nvenc::Encoder::new_device_options(config, device, tuning)
                .map(|encoder| Self::Nvenc(Box::new(encoder)))
                .map_err(|error| nvenc_failed(error, &adapter)),
            "qsv" => crate::qsv::Encoder::new_device_options(config, device, tuning)
                .map(|encoder| Self::Qsv(Box::new(encoder)))
                .map_err(|error| qsv_failed(error, &adapter)),
            "amf" => crate::amf::Encoder::new_device_options(config, device, tuning)
                .map(|mut encoder| {
                    encoder.probe = true;
                    Self::Amf(Box::new(encoder))
                })
                .map_err(|error| amf_failed(error, &adapter)),
            other => anyhow::bail!("unsupported encoder backend {other}"),
        }
    }
    pub fn encode(&mut self, image: &Image, idr: bool, bitrate: u32) -> Result<Vec<Encoded>> {
        match self {
            Self::Amf(e) => e.encode(image, idr, bitrate),
            Self::Nvenc(e) => e.encode(image, idr, bitrate),
            Self::Qsv(e) => e.encode(image, idr, bitrate),
            Self::Pyrowave(e) => e.encode(image, idr, bitrate),
        }
    }
}
// The couch menu's hook, apart from the rest so the encoder's other features
// can change beside it.
impl Encoder {
    /// Draw the couch menu's panel into the next pictures, or stop with
    /// `None` (docs/couch-menu-design.md 6.1). Only GPU frames get it: a CPU
    /// [`Encoder::encode`] fails while it is set.
    pub fn set_overlay(&mut self, overlay: Option<crate::overlay::Overlay>) {
        match self {
            Self::Amf(e) => e.overlay = overlay,
            Self::Nvenc(e) => e.overlay = overlay,
            Self::Qsv(e) => e.overlay = overlay,
            Self::Pyrowave(e) => e.overlay = overlay,
        }
    }
    /// Whether a panel is set.
    pub fn has_overlay(&self) -> bool {
        match self {
            Self::Amf(e) => e.overlay.is_some(),
            Self::Nvenc(e) => e.overlay.is_some(),
            Self::Qsv(e) => e.overlay.is_some(),
            Self::Pyrowave(e) => e.overlay.is_some(),
        }
    }
}
// Encoder focus (docs/encoder-focus-design.md): AMF's ROI map and NVENC's
// QP delta map. QSV and PyroWave have none: they refuse a map.
impl Encoder {
    /// Why this encoder has no map.
    fn no_focus(&self) -> encoder_focus::Reason {
        match self {
            Self::Pyrowave(_) => encoder_focus::Reason::Pyrowave,
            _ => encoder_focus::Reason::CodecUnsupported,
        }
    }
    /// The map's settings for the next frames, or `None` for no map.
    pub fn set_focus(&mut self, settings: Option<crate::compute::FocusSettings>) -> Result<()> {
        match self {
            Self::Amf(e) => e.set_focus(settings),
            Self::Nvenc(e) => e.set_focus(settings),
            other if settings.is_some() => Err(anyhow::anyhow!(
                "encoder focus: {}",
                other.no_focus().message()
            )),
            _ => Ok(()),
        }
    }
    pub fn set_focus_verify(&mut self, every: Option<u32>) {
        match self {
            Self::Amf(e) => e.set_focus_verify(every),
            Self::Nvenc(e) => e.set_focus_verify(every),
            Self::Qsv(_) | Self::Pyrowave(_) => {}
        }
    }
    pub fn focus_stats(&self) -> std::result::Result<encoder_focus::Stats, encoder_focus::Reason> {
        match self {
            Self::Amf(e) => Ok(e.focus_stats()),
            Self::Nvenc(e) => Ok(e.focus_stats()),
            other => Err(other.no_focus()),
        }
    }
    /// Why a map failed on a frame since the last call. The encoder has
    /// turned focus off; the stream keeps it off and says so.
    pub fn take_focus_failure(&mut self) -> Option<anyhow::Error> {
        match self {
            Self::Amf(e) => e.take_focus_failure(),
            Self::Nvenc(e) => e.take_focus_failure(),
            Self::Qsv(_) | Self::Pyrowave(_) => None,
        }
    }
    /// The startup check (design section 7). An error is the encoder's.
    pub fn probe_focus(&mut self) -> Result<encoder_focus::Support> {
        match self {
            Self::Amf(e) => Ok(e.probe_focus()?.support),
            Self::Nvenc(e) => Ok(e.probe_focus()?.support),
            other => Ok(encoder_focus::Support::Unsupported {
                reason: other.no_focus(),
                message: other.no_focus().message().into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests;
