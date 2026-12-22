//! Public NVENC `Encoder` implementation: creation, D3D12 compute / D3D11 / CUDA
//! conversion dispatch, repeat-frame caching, dynamic HDR splicing, and polling.

use super::*;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST,
};

/// What the session codes for `config`: a packed 4:4:4 stream is a larger
/// full-range BT.709 SDR 4:2:0 picture (`Negotiated::coded_size`), as AMF
/// codes it; the device unpacks it and takes HDR from the control channel.
pub(super) fn coded(config: &Negotiated) -> Negotiated {
    let mut coded = config.clone();
    if config.chroma_packing != 0 {
        (coded.width, coded.height) = config.coded_size();
        coded.sdr_10bit = config.ten_bit();
        coded.hdr = false;
        coded.csc_mode = 3;
        coded.chroma_packing = 0;
    }
    coded
}
/// A native 4:4:4 stream the SDK this host uses cannot configure (AV1, see
/// `nvenc::sdk_444_refusal`) is refused before a session opens; the GPU's
/// `NV_ENC_CAPS_SUPPORT_YUV444_ENCODE` decides the rest in `configure`.
/// Packed 4:4:4 codes 4:2:0 and is unaffected. A refused stream fails with
/// this reason: it is never encoded in 4:2:0 instead.
pub(super) fn refuse_native_444(coded: &Negotiated) -> Result<()> {
    if !coded.yuv444 {
        return Ok(());
    }
    match butterpollo_media_policy::nvenc::sdk_444_refusal(coded.codec) {
        Some(reason) => bail!(
            "NVENC cannot encode {} 4:4:4: {reason}",
            codec_name(coded.codec)
        ),
        None => Ok(()),
    }
}

/// The statistics pass behind the conversion a frame takes: the compute
/// queue's, or the D3D11 conversion's (as `amf::stats`).
pub(super) enum HdrStatsBox {
    Gpu(Box<crate::gpu_color::HdrStats>),
    #[cfg(test)]
    Mock(Box<dyn crate::amf::dynamic::Stats + Send>),
}
impl HdrStatsBox {
    fn as_dyn_mut(&mut self) -> &mut dyn crate::amf::dynamic::Stats {
        match self {
            Self::Gpu(stats) => stats.as_mut(),
            #[cfg(test)]
            Self::Mock(stats) => stats.as_mut(),
        }
    }
}
fn stats<'a>(
    compute: Option<&'a mut crate::compute::Converter>,
    graphics: Option<&'a mut HdrStatsBox>,
) -> Option<&'a mut dyn crate::amf::dynamic::Stats> {
    match compute {
        Some(converter) => Some(converter),
        None => graphics.map(HdrStatsBox::as_dyn_mut),
    }
}
/// Minimum, maximum, and alignment of per-slot D3D12 READBACK buffers for encoded bitstreams.
const READBACK_MIN_BYTES: u64 = 2 * 1024 * 1024;
const READBACK_MAX_BYTES: u64 = 8 * 1024 * 1024;
const READBACK_ALIGN_BYTES: u64 = 64 * 1024;

/// A D3D12 session's READBACK buffer: sized to `max(8x one-frame VBV, 2x configured VBV)`
/// (clamped to 2–8 MiB and 64 KiB aligned), giving headroom for IDR spikes and `"reference"`
/// preset VBV expansion without pinning 16 MiB per conversion slot at 4K. A VBV that lets one
/// picture outgrow 8 MiB raises the limit to a quarter over that VBV, up to `MAX_FRAME_BYTES`.
pub(super) fn readback_size(stream: &Negotiated, vbv_increase: u32) -> u32 {
    let one_frame_vbv_bytes = u64::from(Tuning::vbv_bits(
        stream.bitrate_kbps,
        stream.fps_millihz(),
        0,
    ))
    .div_ceil(8);
    let configured_vbv_bytes = u64::from(Tuning::vbv_bits(
        stream.bitrate_kbps,
        stream.fps_millihz(),
        vbv_increase,
    ))
    .div_ceil(8);
    let target = one_frame_vbv_bytes
        .saturating_mul(8)
        .max(configured_vbv_bytes.saturating_mul(2))
        .clamp(
            READBACK_MIN_BYTES,
            (configured_vbv_bytes + configured_vbv_bytes / 4)
                .clamp(READBACK_MAX_BYTES, MAX_FRAME_BYTES as u64),
        );
    target.next_multiple_of(READBACK_ALIGN_BYTES) as u32
}
/// Extra buffer headroom reserved for static HDR10 SEI/OBU fallback when
/// dynamic HDR metadata is disabled (64 bytes comfortably covers Mastering
/// Display + Content Light Level units).
pub(super) fn static_hdr_headroom(stream: &Negotiated) -> usize {
    if stream.hdr && !stream.sdr_10bit && !stream.hlg() && stream.codec != 0 {
        64
    } else {
        0
    }
}

/// Inserts static HDR10 mastering-display and content-light-level units into the
/// first unit of a PQ HDR IDR frame when NVENC omitted them (observed on D3D12
/// NVENC 13.0 and older NVENC APIs, nightjar#7). Runs before dynamic HDR splicing.
pub(super) fn ensure_static_hdr_frame(
    stream: &Negotiated,
    metadata: &butterpollo_media_policy::hdr::Metadata,
    frame: &mut Encoded,
) -> usize {
    if !frame.idr || !stream.hdr || stream.sdr_10bit || stream.hlg() {
        return 0;
    }
    let first = matches!(
        frame.unit,
        crate::encoder::Unit::Whole
            | crate::encoder::Unit::Slice { index: 0 }
            | crate::encoder::Unit::Last { index: 0 }
    );
    if !first {
        return 0;
    }
    let Some(codec) = butterpollo_media_policy::hdr_dynamic::Codec::from_video_format(stream.codec)
    else {
        return 0;
    };
    let added = butterpollo_media_policy::hdr_static_sei::ensure_static_hdr_metadata(
        codec,
        &mut frame.bytes,
        metadata,
    );
    if added > 0
        && let Some(cap) = frame.frame_cap_bytes.as_mut()
    {
        *cap = cap.saturating_add(added as u64);
    }
    added
}

/// Dynamic HDR metadata spliced into each picture or unit
/// ([`crate::amf::dynamic::output`]): before the first slice, the Dolby
/// Vision RPU after the last.
pub(super) fn splice(dynamic: Option<&mut crate::amf::dynamic::Dynamic>, frame: &mut Encoded) {
    let (bytes, cap) = crate::amf::dynamic::output(
        dynamic,
        frame.unit,
        std::mem::take(&mut frame.bytes),
        frame.frame_cap_bytes,
        frame.idr,
    );
    frame.bytes = bytes;
    frame.frame_cap_bytes = cap;
}

/// Whether an arming failure should warn now: once per failure episode. The
/// latch (`warned`) sets on the first failure and clears only when arming
/// actually succeeds (`Ok(true)`); no frame pending (`Ok(false)`) neither
/// warns nor clears it, mirroring PyroWave's output-event latch.
fn output_event_should_warn(warned: &std::cell::Cell<bool>, armed: &anyhow::Result<bool>) -> bool {
    match armed {
        Ok(true) => {
            warned.set(false);
            false
        }
        Ok(false) => false,
        Err(_) => !warned.replace(true),
    }
}

impl Encoder {
    pub fn new_device_options(config: &Negotiated, gpu: Device, options: &Config) -> Result<Self> {
        Self::new_device_reported(config, gpu, options, &recorded_warnings())
    }
    pub fn new_device_reported(
        config: &Negotiated,
        gpu: Device,
        options: &Config,
        warnings: &Arc<dyn Warnings>,
    ) -> Result<Self> {
        Self::new_gpu(config, gpu, options, warnings, None)
    }
    /// NVENC on the capture's D3D11 device, or with `compute` on the compute
    /// queue's D3D12 device, encoding what its conversion writes as AMF does
    /// (API 12.0, driver 522.25 and newer).
    pub fn new_gpu(
        config: &Negotiated,
        gpu: Device,
        options: &Config,
        warnings: &Arc<dyn Warnings>,
        compute: Option<Arc<crate::compute::Compute>>,
    ) -> Result<Self> {
        let runtime = Runtime::load()?;
        Self::new_with_runtime(config, gpu, options, warnings, compute, runtime)
    }
    pub(super) fn new_with_runtime(
        config: &Negotiated,
        gpu: Device,
        options: &Config,
        warnings: &Arc<dyn Warnings>,
        compute: Option<Arc<crate::compute::Compute>>,
        runtime: Arc<Runtime>,
    ) -> Result<Self> {
        if config.chroma_packing != 0 {
            config.validate()?;
        }
        let coded = coded(config);
        refuse_native_444(&coded)?;
        let mut tuning = Tuning::new(options, &coded)?;
        // 8-bit native 4:4:4 (AYUV) can convert on the D3D12 compute queue and
        // encode on its D3D12 device (Rubylight #150); 10-bit 4:4:4 stays on
        // D3D11 + CUDA because NVENC's D3D12 interface refuses YUV444_10BIT.
        let compute = compute.filter(|_| supports_compute(&coded));
        // When AV1 10-bit SDR runs on API 12.2+, feed 8-bit NV12 so NVENC's
        // hardware performs 8->10-bit upconversion (`nvEncodeAPI.h:2116-2119`),
        // halving compute output and NVENC input VRAM bandwidth.
        let planned_av1_8_to_10 = butterpollo_media_policy::nvenc::av1_hw_8_to_10_input(
            coded.codec,
            runtime.maximum,
            coded.sdr_10bit,
            coded.hdr,
            coded.yuv444,
            config.chroma_packing,
        );
        let converter_ten_bit = config.ten_bit() && !planned_av1_8_to_10;
        let setup_started = Instant::now();
        let converter = compute
            .clone()
            .map(|compute| -> Result<_> {
                let mut converter = if coded.yuv444 {
                    crate::compute::Converter::new_ayuv(compute, coded.width, coded.height)?
                } else {
                    crate::compute::Converter::new(
                        compute,
                        coded.width,
                        coded.height,
                        converter_ten_bit,
                    )?
                };
                converter.set_max_targets(tuning.d3d12_max_in_flight() + 2);
                if config.chroma_packing != 0 {
                    converter.pack_chroma()?;
                }
                converter.prepare_yuv()?;
                Ok(Box::new(converter))
            })
            .transpose()?;
        let mut conversion_setup = setup_started.elapsed();
        if coded.yuv444 {
            use butterpollo_media_policy::nvenc::Input444;
            let input = match (
                butterpollo_media_policy::nvenc::input_444(coded.ten_bit()),
                converter.is_some(),
            ) {
                (Input444::Ayuv, true) => "AYUV on the D3D12 compute device",
                (Input444::Ayuv, false) => "AYUV on the D3D11 device",
                (Input444::Planar16, _) => "three 16-bit planes copied through CUDA",
            };
            tracing::info!(
                codec = codec_name(coded.codec),
                ten_bit = coded.ten_bit(),
                d3d12 = converter.is_some(),
                input,
                "NVENC native 4:4:4 stream"
            );
        }
        let cuda = if converter.is_none() && coded.yuv444 && coded.ten_bit() {
            Some(cuda::Context::new(&gpu)?)
        } else {
            None
        };
        let (device, kind, fence) = if let Some(context) = &cuda {
            (
                context.raw(),
                _NV_ENC_DEVICE_TYPE_NV_ENC_DEVICE_TYPE_CUDA,
                None,
            )
        } else {
            let (device, fence) = directx_device(converter.as_deref(), &gpu)?;
            (
                device,
                _NV_ENC_DEVICE_TYPE_NV_ENC_DEVICE_TYPE_DIRECTX,
                fence,
            )
        };
        // A stream turns the delta map on with focus (`enable_qp_map`).
        tuning.qp_map = false;
        let mut session = Session::open(
            runtime,
            device,
            kind,
            cuda,
            fence,
            &coded,
            config.chroma_packing,
            &tuning,
        )?;
        // If `Session::open` negotiated an API below 12.2 after we built an 8-bit
        // NV12 compute converter for AV1 10-bit SDR, rebuild it as 10-bit P010.
        let actual_av1_8_to_10 = session.av1_nv12.is_some();
        let converter = if planned_av1_8_to_10 != actual_av1_8_to_10
            && let Some(compute) = compute
        {
            // Release the previous converter's D3D12 descriptor heaps and YUV pools
            // before allocating the rebuilt one so both are never live at once.
            drop(converter);
            let rebuild_started = Instant::now();
            let mut rebuilt = crate::compute::Converter::new(
                compute,
                coded.width,
                coded.height,
                config.ten_bit() && !actual_av1_8_to_10,
            )?;
            rebuilt.set_max_targets(tuning.d3d12_max_in_flight() + 2);
            if config.chroma_packing != 0 {
                rebuilt.pack_chroma()?;
            }
            rebuilt.prepare_yuv()?;
            conversion_setup += rebuild_started.elapsed();
            Some(Box::new(rebuilt))
        } else {
            converter
        };
        if let Err(error) = session.start_output_thread() {
            tracing::warn!(
                %error,
                "NVENC output thread unavailable; collecting async bitstreams on the stream thread"
            );
        }
        let api_warning = (!session.api_fallbacks.is_empty())
            .then(|| api_fallback_warning(&session.api_fallbacks, session.api, &coded, &tuning));
        let metadata = gpu.hdr_metadata();
        let mut encoder = Self {
            session,
            compute: converter,
            gpu,
            config: config.clone(),
            converter: None,
            compute_fallback: false,
            source: None,
            luminance: [100., 1.],
            overlay: None,
            warnings: warnings.clone(),
            dynamic: None,
            stats: None,
            last_submitted: None,
            cap_warned: false,
            tuning,
            focus: Default::default(),
            asked: VecDeque::new(),
            answers: Vec::new(),
            probing: false,
            repeat: false,
            last_converted: None,
            rtx_pool: format_444_rtx::RtxPoolTransition::default(),
            output_event_warned: std::cell::Cell::new(false),
            conversion_setup,
            output_event: OutputEvent::Off,
        };
        if encoder.session.d3d12.is_some() {
            match crate::timing::Signal::new() {
                Ok(event) => encoder.output_event = OutputEvent::D3d12(event),
                Err(error) => {
                    tracing::warn!("NVENC output event unavailable ({error:#}); polling for output")
                }
            }
        } else if encoder.session.initialize.enableEncodeAsync != 0 {
            encoder.output_event = OutputEvent::Async;
        }
        if let Some(warning) = api_warning {
            // The older API drops HDR10 metadata or split encoding; say so
            // rather than leave it to a log line.
            encoder.warnings.set("nvenc_api", &warning);
        }
        encoder.dynamic = encoder.enable_dynamic(options);
        if encoder.dynamic.is_some() {
            encoder.session.dynamic_headroom = DYNAMIC_HEADROOM;
        } else {
            encoder.session.dynamic_headroom = static_hdr_headroom(&encoder.session.stream);
        }
        encoder.set_hdr_metadata(metadata);
        Ok(encoder)
    }
    /// HDR10+ and HDR Vivid for an HDR stream with `hdr_dynamic_metadata`
    /// on, and Dolby Vision RPUs for a stream that picked it, as AMF sends
    /// them ([`crate::amf::dynamic::start`]). Asks with the negotiated
    /// stream, not the coded one: a packed 4:4:4 stream codes SDR.
    fn enable_dynamic(&mut self, options: &Config) -> Option<Box<crate::amf::dynamic::Dynamic>> {
        let wanted = crate::amf::dynamic::wanted(&self.config, options)?;
        let packed = self.config.chroma_packing != 0;
        if !packed && self.compute.is_none() {
            self.stats = Some(HdrStatsBox::Gpu(Box::new(crate::gpu_color::HdrStats::new(
                &self.gpu,
            ))));
        }
        let dynamic = crate::amf::dynamic::start(
            wanted,
            packed,
            stats(self.compute.as_deref_mut(), self.stats.as_mut()),
            &self.warnings,
        );
        if !dynamic
            .as_deref()
            .is_some_and(crate::amf::dynamic::Dynamic::is_measuring)
        {
            self.stats = None;
        }
        dynamic
    }
    pub fn set_luminance(&mut self, luminance: [f32; 2]) {
        if self.luminance != luminance {
            self.luminance = luminance;
            self.last_converted = None;
        }
    }
    pub fn set_repeat(&mut self, repeat: bool) {
        self.repeat = repeat;
    }
    /// HDR10 static metadata for the bitstream (API 13 and newer) and as the
    /// stand-in of dynamic metadata.
    pub fn set_hdr_metadata(&mut self, metadata: butterpollo_media_policy::hdr::Metadata) {
        if let Some(dynamic) = self.dynamic.as_deref_mut() {
            dynamic.set_metadata(metadata);
        }
        self.session.set_hdr_metadata(metadata);
    }
    /// The receiver's display peak, for dynamic metadata that names one.
    pub fn set_hdr_target(&mut self, nits: u16) {
        if let Some(dynamic) = self.dynamic.as_deref_mut() {
            dynamic.set_target(nits);
        }
    }
    pub fn set_next_frame(&mut self, frame: u64) {
        debug_assert!(self.session.pending.is_empty() && self.session.ready.is_empty());
        self.session.next = frame.max(1);
    }
    pub fn supports_invalidation(&self) -> bool {
        self.session.invalidation
    }
    pub fn invalidate_ref_frames(&mut self, first: u64, last: u64) -> bool {
        match self.session.invalidate(first, last) {
            Ok(applied) => applied,
            Err(error) => {
                tracing::warn!(%error, "NVENC reference recovery failed; requesting a larger IDR recovery frame. Reduce bitrate on lossy links or update the NVIDIA driver");
                self.session.force_idr = true;
                false
            }
        }
    }
    pub fn pending(&self) -> bool {
        !self.session.pending.is_empty() || !self.session.ready.is_empty()
    }
    /// Frames submitted and not yet encoded.
    pub fn backlog(&self) -> usize {
        self.session.pending.len()
    }
    /// Maximum frames admitted into NVENC concurrently. On D3D12 sessions this
    /// matches the session's `max_in_flight` (`1` in `lowest_latency`, `2` by
    /// default) so admission back-pressures cleanly instead of stalling inside
    /// `encode_gpu`; on D3D11/CUDA sessions it keeps `DEFAULT_LIMIT`.
    pub fn backlog_limit(&self) -> usize {
        self.session
            .d3d12_max_in_flight()
            .min(butterpollo_media_policy::encoder_backlog::DEFAULT_LIMIT)
    }
    /// When NVENC accepted the last submitted picture.
    pub fn last_submitted(&self) -> Option<Instant> {
        self.last_submitted
    }
    /// The GPU this encoder opened on.
    pub fn adapter(&self) -> &str {
        &self.gpu.display.adapter
    }
    pub fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        crate::device_loss::DeviceLost::d3d11(&self.gpu.device).or_else(|| {
            self.compute.as_ref().and_then(|converter| {
                crate::device_loss::DeviceLost::d3d12(&converter.compute().device)
            })
        })
    }
    /// AMF's throughput names answered from `NV_ENC_CAPS_MB_PER_SEC_MAX`, in
    /// 16x16 macroblocks per second, for the session's own codec.
    pub fn capability(&self, name: &str) -> Option<i64> {
        if throughput_codec(name)? != self.session.stream.codec {
            return None;
        }
        let _guard = self.session.guard().ok()?;
        self.session
            .cap(_NV_ENC_CAPS_NV_ENC_CAPS_MB_PER_SEC_MAX)
            .ok()
            .filter(|rate| *rate > 0)
            .map(i64::from)
    }
    /// The frame budget guard's verdict on this session's preset.
    pub fn budget(&self) -> Option<Budget> {
        self.session.budget
    }
    /// The host's pace-based frame cap ([`Session::set_frame_cap_toward`]);
    /// coalesced with any bitrate change on the next submission.
    pub fn set_frame_cap(&mut self, bytes: u64, floor: u64) -> Option<u64> {
        self.session.queue_frame_cap(bytes, floor)
    }
    /// See [`crate::encoder::Encoder::raise_limit`].
    pub fn raise_limit(&self) -> Option<u32> {
        self.session.raise_limit()
    }
    pub fn set_raised(&mut self, raised: bool) {
        self.session.raised = raised;
    }
    pub fn frame_cap(&self) -> Option<u64> {
        self.session.frame_cap()
    }
    pub fn keyframe_cap_scale(&self) -> f64 {
        self.session.keyframe_cap.scale()
    }
    /// The largest inter frame sent as encoded; a larger one is encoded again
    /// as a keyframe, as AMF does.
    pub fn set_cut_limit(&mut self, bytes: u64) {
        self.session.cut_limit = (bytes > 0).then_some(bytes);
    }
    /// Inter frames encoded again as keyframes since the encoder opened.
    pub fn reencoded_cuts(&self) -> u64 {
        self.session.reencoded_cuts
    }
    /// Keyframes more than 1.1 times the cap the host asked for.
    pub fn keyframes_over_cap(&self) -> u64 {
        self.session.keyframes_over_cap
    }
    /// Blocks a P-frame is sent in as NVENC writes its slices; 0 when
    /// `video_slice_delivery` is off, the driver has no subframe readback,
    /// and after [`Self::join_slices`].
    pub fn slice_delivery(&self) -> u8 {
        if self.session.subframe && !self.session.slices_joined {
            self.session.slice_blocks
        } else {
            0
        }
    }
    /// Return every later frame whole, from the next one on. A frame whose
    /// first unit has left is finished as it began.
    pub fn join_slices(&mut self) {
        self.session.slices_joined = true;
    }
    /// A failed fence read cannot justify postponing stall recovery.
    pub(crate) fn input_pending(&self) -> bool {
        self.session.input_pending(|fence| fence?.completed().ok())
    }
    /// Snapshot only at failure/recreation, before dropping the driver state.
    pub fn log_stall(&self) {
        let oldest = self.session.pending.front();
        // SAFETY: the D3D11 device is owned by this encoder and outlives the
        // call; GetDeviceRemovedReason only reads its state.
        let removed = unsafe { self.gpu.device.GetDeviceRemovedReason() };
        let ring = self.session.d3d12_ring_stats();
        let surf_444 = self.session.surfaces_444.stats();
        let rtx_pool = self.rtx_pool.stats();
        tracing::warn!(
            in_flight = self.session.pending.len(),
            ready = self.session.ready.len(),
            oldest_frame = ?oldest.map(|pending| pending.frame),
            oldest_ms = ?oldest.map(|pending| pending.started.elapsed().as_millis()),
            next_frame = self.session.next,
            asynchronous = self.session.initialize.enableEncodeAsync != 0,
            d3d12 = self.compute.is_some(),
            d3d12_ring = ?ring,
            surfaces_444 = ?surf_444,
            rtx_pool = ?rtx_pool,
            last_submit = ?self.last_submitted.map(|at| at.elapsed().as_millis()),
            d3d11_removed = ?removed,
            "NVENC stall snapshot"
        );
        if let Some(converter) = &self.compute {
            converter.log_stall();
        }
    }
    fn handle_d3d12_error<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(ref error) = result
            && d3d12_async::safe_drain_and_demote(&mut self.session, error, &self.warnings)
        {
            self.mark_compute_fallback();
        }
        result
    }
    pub fn poll(&mut self) -> Result<Vec<Encoded>> {
        self.finish_poll(true)
    }
    pub(crate) fn output_held(&self) -> bool {
        self.session.output_held
    }
    fn finish_poll(&mut self, collect: bool) -> Result<Vec<Encoded>> {
        if let Some(converter) = self.compute.as_deref_mut() {
            converter.release_completed();
        }
        let mut frames = if collect {
            let polled = self.session.poll();
            self.handle_d3d12_error(polled)?
        } else {
            self.session.ready.drain(..).collect()
        };
        self.focus_feedback();
        if let Some(error) = self.session.reencode_failure.take() {
            tracing::warn!(error = %error, "NVENC could not encode an oversize scene cut again as a keyframe");
            self.warnings.event("encoder_reencode", "NVENC could not encode an oversize scene cut again as a keyframe; the frame goes without full FEC and may freeze the picture briefly. Report this with the host log.", butterpollo_media_policy::EVENT_PERIOD);
        }
        for frame in &mut frames {
            splice(self.dynamic.as_deref_mut(), frame);
        }
        Ok(frames)
    }
    /// An event set once the oldest frame in flight is written, armed by
    /// this call (or the oldest pending slot's completion event on async
    /// D3D11/CUDA sessions); `None` when there is nothing to wait for or
    /// `nvenc_output_event` is off.
    pub fn output_event(&self) -> Option<&crate::timing::Signal> {
        match &self.output_event {
            OutputEvent::Off => None,
            OutputEvent::Async => self.session.async_output_event(),
            OutputEvent::D3d12(event) => {
                let armed = self.session.arm_output(event);
                if output_event_should_warn(&self.output_event_warned, &armed)
                    && let Err(error) = &armed
                {
                    tracing::warn!(error = %format!("{error:#}"), "NVENC could not arm its output event; polling for output instead");
                    self.warnings.event(
                        "encoder_output_event",
                        "NVENC could not arm its output event; polling for output instead. Report this with the host log.",
                        butterpollo_media_policy::EVENT_PERIOD,
                    );
                }
                match armed {
                    Ok(armed) => armed.then_some(event),
                    Err(_) => None,
                }
            }
        }
    }
    pub fn accepts_gpu_device(&self, image: &GpuImage) -> bool {
        self.matches_capture_device(image)
            && (self.compute.is_none() || crate::compute::shareable(&image.texture))
    }
    /// Whether `image` lives on the same D3D11 device as this encoder, without
    /// checking texture shareability (an enhancer such as RTX Video / RTX HDR
    /// can emit a shared texture from a non-shared capture surface).
    pub fn matches_capture_device(&self, image: &GpuImage) -> bool {
        self.gpu.device.as_raw() == image.gpu.device.as_raw()
    }
    /// Whether this encoder's frames are converted on the D3D12 compute queue.
    pub fn converts_on_compute(&self) -> bool {
        self.compute.is_some()
    }
    /// Record that the caller fell back to the graphics queue because the
    /// D3D12 session failed; later rebuilds must not retry it this stream.
    pub fn mark_compute_fallback(&mut self) {
        self.compute_fallback = true;
    }
    /// Whether this encoder was built after a D3D12 fallback.
    pub fn compute_fell_back(&self) -> bool {
        self.compute_fallback
    }
    /// A CPU image, such as the codec probe's, goes through the same GPU
    /// conversion as a capture.
    pub fn encode(&mut self, image: &Image, idr: bool, bitrate: u32) -> Result<Vec<Encoded>> {
        anyhow::ensure!(
            self.overlay.is_none(),
            "couch menu: needs wgc_direct_encoder_input"
        );
        let gpu = GpuImage::upload(&self.gpu, image)?;
        self.encode_gpu(&gpu, idr, bitrate)
    }
    pub fn encode_gpu(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        let result = self.encode_gpu_inner(image, idr, bitrate);
        self.handle_d3d12_error(result)
    }
    fn encode_gpu_inner(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        self.session.check_unmap_healthy()?;
        let repeat = std::mem::take(&mut self.repeat);
        if self.gpu.device.as_raw() != image.gpu.device.as_raw() {
            bail!("NVENC capture device changed; recreate the encoder");
        }
        // Only the D3D12 queue opens NT handles. D3D11 conversion can skip
        // the texture GetDesc call even when the RTX pool rotates surfaces;
        // static repeats of the exact cached texture also reuse its immutable
        // shareability flag without calling GetDesc.
        let on_compute = self.compute.is_some();
        let shareable = if on_compute {
            let cached = (repeat || !image.desktop_updated)
                .then_some(self.last_converted.as_ref())
                .flatten()
                .and_then(|cached| cached.shareable_if_same(image));
            super::cache::cached_shareable(cached.is_some(), cached.unwrap_or(false), || {
                crate::compute::shareable(&image.texture)
            })
        } else {
            false
        };
        let pool_action = self.rtx_pool.evaluate(
            format_444_rtx::PoolSurfaceDesc::from_image(image, shareable),
            on_compute,
        );
        if pool_action == format_444_rtx::PoolAction::DrainAndRebuildSession {
            self.last_converted = None;
            let _ = self.session.drain();
            bail!(
                "NVENC input texture is no longer shareable with D3D12 compute; recreate the encoder"
            );
        }
        if !self.session.pending.is_empty() {
            self.session.collect()?;
        }
        let clamped = bitrate.min(butterpollo_media_policy::rtsp::MAX_BITRATE_KBPS);
        match self.session.apply_bitrate(bitrate, true)? {
            BitrateOutcome::Applied => {
                if !self.session.cap_refused && std::mem::take(&mut self.cap_warned) {
                    self.warnings.clear("encoder_frame_size");
                }
                if self.session.stream.bitrate_kbps == clamped {
                    self.warnings.clear("encoder_bitrate");
                }
            }
            BitrateOutcome::Deferred => {
                // Latched or coalesced: the bitrate was already reported
                // when it was refused or deferred; only a cap that holds
                // again clears its warning.
                if !self.session.cap_refused && std::mem::take(&mut self.cap_warned) {
                    self.warnings.clear("encoder_frame_size");
                }
            }
            BitrateOutcome::CapFailed(error) => {
                // A frame-cap failure however the bitrate call went: say
                // so, never as a bitrate refusal.
                let bytes = self.session.frame_cap_target.unwrap_or(0);
                self.cap_warned = true;
                tracing::warn!(error = %format!("{error:#}"), bytes, "NVENC could not hold frames to the frame cap; keeping its one-frame VBV");
                self.warnings.set("encoder_frame_size", &format!("NVENC could not lower its frame size limit to {bytes} bytes; large frames may leave without full FEC. Update the NVIDIA driver."));
                if self.session.stream.bitrate_kbps == clamped {
                    self.warnings.clear("encoder_bitrate");
                }
            }
            BitrateOutcome::Refused(error) => {
                if self.session.stream.bitrate_kbps != clamped && !self.session.raised {
                    // The bitrate itself was refused (and is latched in the
                    // session): say so, at the rate that stays in force, not
                    // as a frame-cap failure.
                    let applied = self.session.stream.bitrate_kbps;
                    tracing::warn!(error = %format!("{error:#}"), bitrate = clamped, applied, "NVENC refused a bitrate change; continuing at the previous bitrate");
                    self.warnings.set("encoder_bitrate", &format!("NVENC refused the requested bitrate {clamped} Kbps; the encoder keeps its previous rate of {applied} Kbps, so the displayed target is not the applied bitrate. Reconnect at the desired bitrate or update the NVIDIA driver."));
                }
            }
        }
        self.session.enforce_pending_bound()?;
        let conversion = self.session.conversion_config(&self.config);
        let hdr_max_nits =
            crate::gpu_color::source_max_nits(conversion.sdr_tone_map && !conversion.hdr, image);
        let focus_active = self.focus.settings.is_some() || self.focus.fixed.is_some();
        let format_changed = pool_action == format_444_rtx::PoolAction::DrainAndRebuildConverter;
        let cached_hit = if (repeat || !image.desktop_updated)
            && !focus_active
            && !format_changed
            && let Some(cached) = &self.last_converted
            && cached.matches(image, self.luminance, self.overlay.as_ref(), hdr_max_nits)
            && !self.session.slot_pending(cached.slot)
            && self.session.slot_has_key(cached.slot, cached.slot_key)
        {
            Some((cached.slot, cached.kept.clone()))
        } else {
            None
        };
        if let Some((slot, kept)) = cached_hit {
            self.attach_focus(idr, None);
            self.session
                .submit_frame(slot, Some(kept), idr, image.captured, None, true)?;
            self.last_submitted = Some(Instant::now());
            // Harvest any completed GPU HDR statistics pass from the last fresh
            // frame so static repeat screens do not carry stale dynamic metadata.
            crate::amf::dynamic::sample(
                &mut self.dynamic,
                stats(self.compute.as_deref_mut(), self.stats.as_mut()),
                &self.warnings,
            );
            if !self
                .dynamic
                .as_deref()
                .is_some_and(crate::amf::dynamic::Dynamic::is_measuring)
            {
                self.stats = None;
            }
            if self.dynamic.is_none() {
                self.session.dynamic_headroom = static_hdr_headroom(&self.session.stream);
            }
            return self.finish_poll(self.session.pending.len() > 1);
        }
        self.last_converted = None;
        let source = (image.width, image.height, image.pixel);
        if self.compute.is_some() {
            if format_changed {
                // Pixel format or dimensions changed (e.g., SDR <-> FP16 RTX HDR):
                // drain in-flight slots deterministically before converting the new surface.
                self.session.drain_for_new_surface()?;
            }
            let converter = self.compute.as_deref_mut().unwrap();
            let texture = converter.compute().open(&image.texture)?;
            let pointer = image
                .cursor
                .as_ref()
                .map(|cursor| converter.pointer(cursor))
                .transpose()?;
            converter.values = crate::gpu_color::frame_constants(
                self.session.conversion_config(&self.config),
                image,
                self.luminance,
            );
            converter.set_overlay(self.overlay.as_ref());
            let converted = converter.convert(
                &texture,
                crate::compute::format(image.pixel),
                pointer.as_ref(),
                image,
            )?;
            let slot_key = converted.texture.as_raw() as usize;
            let slot = self.session.resource_slot(
                &converted.texture,
                Some((converted.fence.as_raw(), converted.value)),
                |size| {
                    crate::compute::focus_buffer(
                        &converter.compute().device,
                        D3D12_HEAP_TYPE_READBACK,
                        u64::from(size),
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )
                    .context("NVENC D3D12 output buffer")
                },
            )?;
            let kept = Kept::D3d12 {
                fence: converted.fence.as_raw(),
                value: converted.value,
                _texture: Some(converted.texture),
                _fence: Some(converted.fence),
            };
            self.attach_focus(idr, Some(converted.conversion));
            self.session
                .submit(slot, Some(kept.clone()), idr, image.captured)?;
            if !focus_active {
                self.last_converted = Some(CachedConversion::new(
                    image,
                    self.luminance,
                    self.overlay.as_ref(),
                    hdr_max_nits,
                    shareable,
                    slot,
                    slot_key,
                    kept,
                ));
            }
            self.last_submitted = Some(Instant::now());
            crate::amf::dynamic::sample(
                &mut self.dynamic,
                stats(self.compute.as_deref_mut(), None),
                &self.warnings,
            );
            if !self
                .dynamic
                .as_deref()
                .is_some_and(crate::amf::dynamic::Dynamic::is_measuring)
            {
                self.stats = None;
            }
            if self.dynamic.is_none() {
                self.session.dynamic_headroom = static_hdr_headroom(&self.session.stream);
            }
            return self.finish_poll(self.session.pending.len() > 1);
        }
        if format_changed || self.source != Some(source) {
            self.session.clear_inputs()?;
            self.converter = Some(crate::gpu_color::Converter::new(
                &self.gpu,
                self.session.conversion_config(&self.config),
                source,
            )?);
            self.source = Some(source);
        }
        // Order D3D11 conversion behind any shared producer fence (e.g. RTX Video / RTX HDR)
        // without blocking on the CPU.
        image.order_d3d11()?;
        let converter = self.converter.as_mut().unwrap();
        converter.set_luminance(self.luminance);
        converter.set_overlay(self.overlay.as_ref());
        let converted = converter.convert(image)?;
        // Submitted with `dynamic::sample`, once the frame went to NVENC.
        if let (Some(HdrStatsBox::Gpu(stats)), Some(converter)) =
            (self.stats.as_mut(), &self.converter)
        {
            stats.queue(image, converter);
        }
        let slot_key = converted.as_raw() as usize;
        let slot = self.session.texture_slot(converted.as_ref())?;
        let kept = Kept::D3d11 {
            _texture: converted,
        };
        self.attach_focus(idr, None);
        self.session
            .submit(slot, Some(kept.clone()), idr, image.captured)?;
        if !focus_active {
            self.last_converted = Some(CachedConversion::new(
                image,
                self.luminance,
                self.overlay.as_ref(),
                hdr_max_nits,
                shareable,
                slot,
                slot_key,
                kept,
            ));
        }
        self.last_submitted = Some(Instant::now());
        // Before the poll, so the frame it returns carries the newest
        // finished sample.
        crate::amf::dynamic::sample(
            &mut self.dynamic,
            self.stats.as_mut().map(HdrStatsBox::as_dyn_mut),
            &self.warnings,
        );
        if !self
            .dynamic
            .as_deref()
            .is_some_and(crate::amf::dynamic::Dynamic::is_measuring)
        {
            self.stats = None;
        }
        if self.dynamic.is_none() {
            self.session.dynamic_headroom = static_hdr_headroom(&self.session.stream);
        }
        self.finish_poll(self.session.pending.len() > 1)
    }
}

#[cfg(test)]
mod repeat_dynamic_tests {
    use super::HdrStatsBox;
    use crate::amf::dynamic::{Dynamic, Stats, Wanted};
    use crate::compute::HdrStatsReadout;
    use crate::nvenc::{Encoder, Runtime};
    use butterpollo_config::config::Config;
    use butterpollo_media_policy::nvenc::ApiVersion;
    use butterpollo_media_policy::{RecordedWarnings, hdr_dynamic::Codec, rtsp::Negotiated};
    use std::sync::{Arc, Mutex};
    use windows::core::Interface;

    struct SharedStatsState {
        ready: Option<HdrStatsReadout>,
        submits: u32,
    }
    struct DelayedStats(Arc<Mutex<SharedStatsState>>);
    impl Stats for DelayedStats {
        fn enable(&mut self) -> anyhow::Result<()> {
            Ok(())
        }
        fn submit(&mut self) -> anyhow::Result<()> {
            self.0.lock().unwrap().submits += 1;
            Ok(())
        }
        fn latest(&self, newer_than: u64) -> anyhow::Result<Option<HdrStatsReadout>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .ready
                .clone()
                .filter(|r| r.conversion > newer_than))
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn an_output_event_arming_failure_warns_once_until_arming_succeeds_again() {
        let warned = std::cell::Cell::new(false);
        let failed: anyhow::Result<bool> = Err(anyhow::anyhow!("no event"));
        assert!(super::output_event_should_warn(&warned, &failed));
        assert!(
            !super::output_event_should_warn(&warned, &failed),
            "latched: no warning per frame"
        );
        // Nothing pending neither warns nor clears the latch.
        assert!(!super::output_event_should_warn(&warned, &Ok(false)));
        assert!(!super::output_event_should_warn(&warned, &failed));
        // A successful arm clears it, so a later failure warns again.
        assert!(!super::output_event_should_warn(&warned, &Ok(true)));
        assert!(super::output_event_should_warn(&warned, &failed));
    }

    #[test]
    fn repeat_frame_sampling_harvests_completed_hdr_histogram_from_last_fresh_frame() {
        let Ok(_com) = crate::capture::ComGuard::new() else {
            return;
        };
        let Ok(gpu) = crate::capture::Device::new("") else {
            return;
        };
        let config = Negotiated {
            width: 64,
            height: 64,
            codec: 1, // HEVC
            hdr: true,
            ..Negotiated::default()
        };
        let warnings: Arc<dyn butterpollo_media_policy::WarningSink> =
            Arc::new(RecordedWarnings::default());
        let runtime = Arc::new(Runtime {
            _library: None,
            create: crate::nvenc::tests::fake_driver::create,
            maximum: ApiVersion(13, 0),
        });
        let mut encoder = Encoder::new_with_runtime(
            &config,
            gpu.clone(),
            &Config::default(),
            &warnings,
            None,
            runtime,
        )
        .expect("fake NVENC encoder");
        let state = Arc::new(Mutex::new(SharedStatsState {
            ready: None,
            submits: 0,
        }));
        encoder.dynamic = Some(Box::new(Dynamic::with(
            Wanted {
                codec: Codec::Hevc,
                t35: true,
                dolby_vision: false,
                hlg: false,
                full_range: false,
            },
            true,
        )));
        encoder.stats = Some(HdrStatsBox::Mock(Box::new(DelayedStats(state.clone()))));
        let image = crate::capture::GpuImage::upload_settled(
            &gpu,
            &crate::capture::Image {
                width: 64,
                height: 64,
                stride: 64 * 4,
                bytes: vec![128; 64 * 64 * 4],
                captured: std::time::Instant::now(),
                pixel: crate::capture::Pixel::Bgra8,
            },
        )
        .expect("upload test image");

        // Frame 1 (fresh): submits frame 1 into the 1-frame pipeline (`pending.len() == 1`).
        let fresh = encoder
            .encode_gpu(&image, true, config.bitrate_kbps)
            .unwrap();
        assert!(fresh.is_empty());
        assert_eq!(encoder.dynamic.as_deref().unwrap().sampled(), 0);
        assert_eq!(state.lock().unwrap().submits, 1);

        // GPU finishes histogram before frame 2 (cached repeat hit inside Encoder::encode_gpu).
        let mut histogram = vec![0u32; crate::compute::HDR_STATS_BINS];
        histogram[256] = 100;
        histogram[512] = 200;
        state.lock().unwrap().ready = Some(HdrStatsReadout {
            conversion: 1,
            histogram,
            min_pq: 0.25,
            max_pq: 0.5,
        });

        // Frame 2 (cached repeat hit): takes cached_hit path and harvests conversion 1.
        encoder.set_repeat(true);
        let repeat = encoder
            .encode_gpu(&image, false, config.bitrate_kbps)
            .unwrap();
        assert_eq!(repeat.len(), 1);
        assert_eq!(encoder.dynamic.as_deref().unwrap().sampled(), 1);
        assert_eq!(state.lock().unwrap().submits, 2);
    }

    #[test]
    fn non_shared_capture_with_shared_enhancer_output_on_same_device_does_not_rebuild() {
        let Ok(_com) = crate::capture::ComGuard::new() else {
            return;
        };
        let Ok(gpu) = crate::capture::Device::new("") else {
            return;
        };
        let Ok(compute) = crate::compute::Compute::for_device(&gpu.device) else {
            return;
        };
        let config = Negotiated {
            width: 64,
            height: 64,
            codec: 1, // HEVC
            hdr: false,
            ..Negotiated::default()
        };
        let warnings: Arc<dyn butterpollo_media_policy::WarningSink> =
            Arc::new(RecordedWarnings::default());
        let runtime = Arc::new(Runtime {
            _library: None,
            create: crate::nvenc::tests::fake_driver::create,
            maximum: ApiVersion(13, 0),
        });
        let nvenc = Encoder::new_with_runtime(
            &config,
            gpu.clone(),
            &Config::default(),
            &warnings,
            Some(compute),
            runtime,
        )
        .expect("fake D3D12-compute NVENC encoder");
        assert!(nvenc.converts_on_compute());
        let encoder = crate::encoder::Encoder::Nvenc(Box::new(nvenc));

        // Raw capture texture on `gpu` without NT-handle sharing (e.g. wgc_compute_copy = false).
        let base_image = crate::capture::GpuImage::upload_settled(
            &gpu,
            &crate::capture::Image {
                width: 64,
                height: 64,
                stride: 64 * 4,
                bytes: vec![64; 64 * 64 * 4],
                captured: std::time::Instant::now(),
                pixel: crate::capture::Pixel::Bgra8,
            },
        )
        .expect("upload base image");
        let mut non_shared_pool = crate::capture::GpuPool::default();
        let non_shared_tex = non_shared_pool
            .acquire_texture(
                &gpu,
                64,
                64,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            .expect("allocate non-shared capture texture")
            .expect("pool slot available");
        let mut raw_image = base_image.clone();
        raw_image.texture = non_shared_tex;
        assert!(!crate::compute::shareable(&raw_image.texture));

        // Enhanced output texture on the same `gpu` with NT-handle sharing (RTX Video / RTX HDR).
        let mut shared_pool = crate::capture::GpuPool::shared();
        let shared_tex = shared_pool
            .acquire_texture(
                &gpu,
                64,
                64,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            .expect("allocate shared enhancer output texture")
            .expect("pool slot available");
        let mut enhanced_image = base_image;
        enhanced_image.texture = shared_tex;
        assert!(crate::compute::shareable(&enhanced_image.texture));

        // Pre-enhancement check (device identity only) accepts the non-shared capture on `gpu`
        // so an enhancer does not trigger an infinite per-frame NVENC rebuild loop.
        assert!(encoder.matches_capture_device(&raw_image));
        // Post-enhancement check validates shareability on the enhanced output texture.
        assert!(encoder.accepts_gpu_device(&enhanced_image));
        // Without an enhancer, a non-shared texture still fails `accepts_gpu_device` so the
        // compute encoder rebuilds onto the graphics queue.
        assert!(!encoder.accepts_gpu_device(&raw_image));

        // A recreated capture D3D11 device fails the pre-enhancement device-identity check.
        if let Ok(other_gpu) = crate::capture::Device::new("")
            && other_gpu.device.as_raw() != gpu.device.as_raw()
        {
            let other_image = crate::capture::GpuImage::upload_settled(
                &other_gpu,
                &crate::capture::Image {
                    width: 64,
                    height: 64,
                    stride: 64 * 4,
                    bytes: vec![32; 64 * 64 * 4],
                    captured: std::time::Instant::now(),
                    pixel: crate::capture::Pixel::Bgra8,
                },
            )
            .expect("upload image on second device");
            assert!(!encoder.matches_capture_device(&other_image));
        }
    }

    #[test]
    fn av1_dolby_vision_omits_redundant_hdr10_plus_t35_obu() {
        use crate::encoder::{Encoded, Unit};
        let options = Config::default(); // hdr_dynamic_metadata = true by default
        let av1_tu = || {
            // Temporal delimiter (0x12, 0x00), sequence header (0x0A, 0x01, 0x00), frame OBU.
            vec![0x12, 0x00, 0x0A, 0x01, 0x00, 0x32, 0x01, 0x42]
        };

        let make_frame = |bytes| Encoded {
            bytes,
            framing: None,
            unit: Unit::Whole,
            idr: true,
            after_invalidation: false,
            ltr_marked: false,
            frame_cap_bytes: Some(5000),
            reencoded: false,
            frame_cap_target: None,
            latency: None,
            ready_at: None,
            presentation: None,
        };

        // 1. AV1 Dolby Vision Profile 10.1 (`hdr_format = 16`): keeps Dolby Vision T.35
        // OBU (0x003B) and omits redundant HDR10+ T.35 OBU (0x003C).
        let dv_config = Negotiated {
            width: 1920,
            height: 1080,
            codec: 2, // AV1
            hdr: true,
            hdr_format: rubylight_protocol::hdr::DV_101,
            ..Negotiated::default()
        };
        let dv_wanted = crate::amf::dynamic::wanted(&dv_config, &options)
            .expect("AV1 Dolby Vision enables dynamic metadata");
        assert!(dv_wanted.dolby_vision);
        assert!(!dv_wanted.t35);
        let mut dv_dynamic = Dynamic::with(dv_wanted, true);
        let mut dv_frame = make_frame(av1_tu());
        super::splice(Some(&mut dv_dynamic), &mut dv_frame);
        assert!(
            dv_frame.bytes.windows(3).any(|w| w == [0xB5, 0x00, 0x3B]),
            "AV1 DV frame must carry Dolby Vision RPU T.35 OBU (0x003B)"
        );
        assert!(
            !dv_frame.bytes.windows(3).any(|w| w == [0xB5, 0x00, 0x3C]),
            "AV1 DV frame must not carry redundant HDR10+ T.35 OBU (0x003C)"
        );

        // 2. Non-DV AV1 HDR10 (`hdr_format = 1`): preserves HDR10+ T.35 OBU (0x003C).
        let hdr10_config = Negotiated {
            width: 1920,
            height: 1080,
            codec: 2, // AV1
            hdr: true,
            hdr_format: rubylight_protocol::hdr::PQ,
            ..Negotiated::default()
        };
        let hdr10_wanted = crate::amf::dynamic::wanted(&hdr10_config, &options)
            .expect("AV1 HDR10 enables HDR10+ dynamic metadata");
        assert!(!hdr10_wanted.dolby_vision);
        assert!(hdr10_wanted.t35);
        let mut hdr10_dynamic = Dynamic::with(hdr10_wanted, true);
        let mut hdr10_frame = make_frame(av1_tu());
        super::splice(Some(&mut hdr10_dynamic), &mut hdr10_frame);
        assert!(
            hdr10_frame
                .bytes
                .windows(3)
                .any(|w| w == [0xB5, 0x00, 0x3C]),
            "non-DV AV1 HDR frame must keep HDR10+ T.35 OBU (0x003C)"
        );
        assert!(
            !hdr10_frame
                .bytes
                .windows(3)
                .any(|w| w == [0xB5, 0x00, 0x3B]),
            "non-DV AV1 HDR frame must not carry Dolby Vision T.35 OBU (0x003B)"
        );
    }
}
