//! The video encoder of a stream.
//!
//! The setting `amf` is VA-API on an AMD GPU, `nvenc` is NVENC and `qsv` is VA-API on an Intel
//! GPU; Automatic takes the one of the stream's GPU. `software` encodes on the CPU, and only
//! when the setting names it: a GPU encoder that cannot start is the error the stream reports.
//!
//! Each encoder has its own thread, which converts, encodes and hands over every slice as soon
//! as it is done. The stream sees it as it sees the asynchronous encoders on Windows: pictures
//! go in, an event tells of output, and the backlog says when the next picture is welcome.

mod picture;
mod tone;
mod types;
mod worker;

use crate::{
    capture::{
        Device, GpuImage, Image,
        route::{self, Import},
    },
    overlay::Overlay,
};
use anyhow::{Context, Result, bail, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{
    WarningSink, encoder_focus, encoder_policy, hdr, nvenc, recorded_warnings, rtsp::Negotiated,
};
use rubylight_linux_encode as native;
use std::{sync::Arc, time::Instant};
pub use types::{Encoded, SizeTooLarge, Unit, focus_cursor, scale_cursor_hotspot};
use worker::{Job, Worker};

/// Whether the settings ask for the encoder on the CPU, whose pictures it must be able to read.
pub(crate) fn software(config: &Config) -> bool {
    encoder_policy::canonical_name(config.get("encoder", "auto")) == "software"
}

/// One picture is encoded at a time, and the next claim waits for it: it is then the newest.
const BACKLOG: usize = 1;
/// More than any stream asks for; a sick encoder must not collect pictures.
const REFUSE: usize = 3;

pub struct Encoder {
    worker: Worker,
    backend: &'static str,
    adapter: String,
    /// The GPU its pictures come from.
    device: usize,
    codec: u8,
    /// The number of the next picture, which is the stream's frame number.
    next: u64,
    bitrate_kbps: u32,
    rate_millihz: u32,
    vbv_increase: u32,
    /// The host's cap on one picture, in bytes.
    cap: Option<u64>,
    /// The next picture has a lower rate than the stream, for a moment.
    eased: bool,
    slice_blocks: u8,
    references: u32,
    last_submitted: Option<Instant>,
    luminance: [f32; 2],
    overlay: Option<Overlay>,
    metadata: hdr::Metadata,
}

/// Whether the encoder gets the picture's GPU buffer: not after its GPU refused such ones.
fn takes_buffer(image: &GpuImage) -> bool {
    image
        .texture
        .maker()
        .is_some_and(|maker| route::import(image.gpu.key(), maker) != Import::Refused)
}
/// Opens what the encoder of a stream needs from the GPU while the client still connects, so that
/// the first picture does not wait for it. The encoder does it itself when this fails.
pub fn prepare(config: &Config) {
    let name = config.get("adapter_name", "").to_owned();
    let pnp_id = config.get("adapter_pnp_id", "").to_owned();
    let setting = config.get("encoder", "auto").to_owned();
    if software(config) {
        return;
    }
    let work = move || {
        let started = Instant::now();
        let result = Device::for_probe("", &name, &pnp_id).and_then(|device| {
            let backend =
                encoder_policy::backend(&setting, device.vendor, &device.display.adapter)?;
            if backend == "nvenc" {
                let node = device.node.as_ref().map(|node| node.display().to_string());
                native::prepare_nvenc(node.as_deref()).map_err(anyhow::Error::new)?;
            }
            Ok(())
        });
        let ms = started.elapsed().as_secs_f64() * 1000.;
        match result {
            Ok(()) => tracing::info!(ms, "GPU ready for the encoder"),
            Err(error) => tracing::debug!(ms, error = %format!("{error:#}"), "GPU not prepared"),
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("encoder-prepare".into())
        .spawn(work)
    {
        tracing::debug!(%error, "GPU not prepared");
    }
}
/// Encodes one picture's GPU buffer to see whether the GPU of its stream can read it.
pub(crate) fn imports(image: &GpuImage) -> Result<()> {
    let buffer = image
        .texture
        .dmabuf()?
        .context("the picture is in memory")?;
    let settings = native::Settings {
        backend: match encoder_policy::backend(
            "auto",
            image.gpu.vendor,
            &image.gpu.display.adapter,
        )? {
            "nvenc" => native::Backend::Nvenc,
            _ => native::Backend::Vaapi,
        },
        codec: native::Codec::H264,
        device: image
            .gpu
            .node
            .as_ref()
            .map(|node| node.display().to_string()),
        // As small as every encoder takes, and even.
        width: 320,
        height: 240,
        fps: (60, 1),
        bitrate_kbps: 2000,
        vbv_kbits: 2000,
        slices: 1,
        threads: 1,
        references: 1,
        ten_bit: false,
        yuv444: false,
        whole_frames: true,
        colour: native::Colour::BT709,
        hdr: None,
        preset: None,
        nvenc: native::Nvenc::default(),
        options: None,
    };
    let mut bytes = 0;
    let mut encoder = native::Encoder::open(&settings).map_err(anyhow::Error::new)?;
    encoder
        .encode_dmabuf(&buffer, 0, true, &mut |packet| bytes += packet.data.len())
        .map_err(anyhow::Error::new)?;
    ensure!(bytes > 0, "the encoder gave no picture");
    Ok(())
}

fn open(
    stream: &Negotiated,
    device: &Device,
    image: Option<&GpuImage>,
    tuning: &Config,
) -> Result<Encoder> {
    if stream.codec == 3 {
        bail!("PyroWave is not available in this build; choose H.264, HEVC or AV1 on the device");
    }
    let setting = tuning.get("encoder", "auto");
    let in_software = software(tuning);
    if !in_software {
        types::require_encoding_gpu(device)?;
    }
    let backend = encoder_policy::backend(setting, device.vendor, &device.display.adapter)?;
    encoder_policy::check_hdr(backend, stream)?;
    ensure!(
        stream.chroma_packing == 0,
        "4:4:4 packed into 4:2:0 needs PyroWave or a Windows host; turn it off on the device"
    );
    let vbv_increase = match tuning.integer("nvenc_vbv_increase", 0).clamp(0, 400) as u32 {
        // Held to exactly one picture's share, x264 codes rows again and again to fit it, which
        // takes three times as long as the picture itself. Half a share more ends that.
        increase if in_software && stream.codec == 0 => increase.max(SOFTWARE_VBV_INCREASE),
        increase => increase,
    };
    let rate = stream.fps_millihz().max(1000);
    let slice_blocks = if in_software && stream.codec == 0 {
        encoder_policy::slice_delivery(stream)
    } else {
        0
    };
    let threads = std::thread::available_parallelism().map_or(1, usize::from) as u32;
    // One thread per physical core, taking two logical ones each: x264 gains nothing from the
    // second, which the game and the compositor can use.
    let threads = (threads / 2).clamp(1, 8);
    let mut slices = stream.slices.max(u32::from(slice_blocks)).max(1);
    if in_software {
        // Slices are what the threads share, and a picture on one core takes too long. Each
        // keeps eight rows of blocks, so that prediction across their edges is hardly missed.
        slices = slices.max(threads.min(stream.height.div_ceil(128)));
    }
    // libx264's own names, for a PC whose CPU has more or less to spare than usual.
    let chosen = |key: &str| {
        let value = tuning.get(key, "").trim();
        (in_software && stream.codec == 0 && !value.is_empty()).then(|| value.to_owned())
    };
    let (nvenc_preset, nvenc) = nvenc_choices(backend, tuning, stream)?;
    let settings = native::Settings {
        backend: match backend {
            "software" => native::Backend::Software,
            "nvenc" => native::Backend::Nvenc,
            _ => native::Backend::Vaapi,
        },
        codec: match stream.codec {
            0 => native::Codec::H264,
            1 => native::Codec::Hevc,
            2 => native::Codec::Av1,
            other => bail!("unknown video codec {other}"),
        },
        device: (!in_software)
            .then_some(device.node.as_ref())
            .flatten()
            .map(|node| node.display().to_string()),
        width: stream.width,
        height: stream.height,
        fps: (rate, 1000),
        bitrate_kbps: stream.bitrate_kbps.max(1),
        vbv_kbits: vbv(stream.bitrate_kbps, rate, vbv_increase),
        slices,
        threads,
        references: stream.references.max(1),
        ten_bit: stream.ten_bit(),
        yuv444: stream.yuv444,
        whole_frames: slice_blocks == 0,
        colour: colour(stream),
        hdr: (stream.hdr && !stream.hlg()).then(|| static_metadata(device.hdr_metadata())),
        preset: nvenc_preset.or_else(|| chosen("sw_preset")),
        nvenc,
        options: chosen("sw_options"),
    };
    let started = Instant::now();
    let on_gpu = !in_software && image.is_some_and(takes_buffer);
    // Here, as the stream takes a first picture that lasts this long for a stalled encoder.
    let ready = if on_gpu && backend == "nvenc" {
        native::prepare_nvenc(settings.device.as_deref())
    } else {
        Ok(())
    };
    let encoder = ready.and_then(|()| native::Encoder::open(&settings));
    let encoder = encoder.map_err(|error| {
        let error = anyhow::Error::new(error);
        match backend {
            "software" => error.context(format!(
                "the software encoder could not start with {}",
                settings.encoder_name()
            )),
            "nvenc" => types::nvenc_failed(error, &device.display.adapter),
            "qsv" => types::qsv_failed(error, &device.display.adapter),
            _ => types::amf_failed(error, &device.display.adapter),
        }
    })?;
    tracing::info!(
        encoder = settings.encoder_name(),
        width = settings.width,
        height = settings.height,
        slices = settings.slices,
        threads = if in_software { settings.threads } else { 0 },
        preset = settings.preset.as_deref().unwrap_or("default"),
        multipass = settings.nvenc.multipass,
        split = settings.nvenc.split,
        gpu_buffers = on_gpu,
        open_ms = started.elapsed().as_secs_f64() * 1000.,
        "video encoder opened"
    );
    Ok(Encoder {
        backend,
        adapter: device.display.adapter.clone(),
        device: device.key(),
        codec: stream.codec,
        next: 1,
        bitrate_kbps: settings.bitrate_kbps,
        rate_millihz: rate,
        vbv_increase,
        cap: None,
        eased: false,
        slice_blocks,
        references: settings.references,
        last_submitted: None,
        luminance: [device.sdr_white_nits(), 1.],
        overlay: None,
        metadata: device.hdr_metadata(),
        worker: Worker::start(encoder, settings, stream.clone(), on_gpu)?,
    })
}
/// The preset, passes and split-frame encoding that the settings, or the stream preset, name for
/// NVENC, read as on Windows.
fn nvenc_choices(
    backend: &str,
    tuning: &Config,
    stream: &Negotiated,
) -> Result<(Option<String>, native::Nvenc)> {
    if backend != "nvenc" {
        return Ok((None, native::Nvenc::default()));
    }
    let tuning = nvenc::Tuning::new(tuning, stream)?;
    Ok((
        Some(format!("p{}", tuning.preset)),
        native::Nvenc {
            multipass: tuning.multipass,
            split: tuning.split,
        },
    ))
}
const SOFTWARE_VBV_INCREASE: u32 = 50;
/// The bits one picture may take beyond the steady rate: its own share, and what the setting
/// adds.
fn vbv(kbps: u32, rate_millihz: u32, increase: u32) -> u32 {
    let share =
        u64::from(kbps) * 1000 * u64::from(100 + increase) / (100 * u64::from(rate_millihz.max(1)));
    share.clamp(1, u64::from(u32::MAX)) as u32
}
fn colour(stream: &Negotiated) -> native::Colour {
    let mut colour = match stream.color_matrix() {
        0 => native::Colour::BT601,
        2 if stream.hlg() => native::Colour::BT2020_HLG,
        2 if stream.hdr => native::Colour::BT2020_PQ,
        2 => native::Colour {
            // SDR in wide gamut keeps BT.709's curve, as BT.2020 defines it for 10 bits.
            transfer: 14,
            ..native::Colour::BT2020_PQ
        },
        _ => native::Colour::BT709,
    };
    colour.full_range = stream.full_range();
    colour
}
fn static_metadata(metadata: hdr::Metadata) -> native::Hdr {
    native::Hdr {
        primaries: metadata.primaries,
        white_point: metadata.white,
        max_luminance: u32::from(metadata.maximum_nits) * 10_000,
        min_luminance: metadata.minimum.into(),
        max_cll: metadata.max_cll,
        max_fall: metadata.max_fall,
    }
}

impl Encoder {
    /// Holds pictures to `bytes` where the encoder can change its buffer without starting over.
    pub fn set_frame_cap(&mut self, bytes: u64, _floor: u64) -> Option<u64> {
        if bytes > 0 && self.adjusts() {
            self.cap = Some(bytes);
        }
        self.frame_cap()
    }
    /// Not NVENC: libavcodec starts it over, with a keyframe, for any change of these limits.
    fn adjusts(&self) -> bool {
        self.backend == "software" && self.codec == 0
    }
    /// Whether the host holds pictures below their share of the rate, as on a link that lost some.
    fn capped(&self) -> bool {
        let share = u64::from(vbv(self.bitrate_kbps, self.rate_millihz, 0)) * 1000 / 8;
        self.cap.is_some_and(|cap| cap < share * 95 / 100)
    }
    fn vbv_kbits(&self) -> u32 {
        let ceiling = vbv(self.bitrate_kbps, self.rate_millihz, self.vbv_increase);
        match self.cap {
            // The host's cap is one picture's share where nothing went wrong.
            Some(_) if self.backend == "software" && self.codec == 0 && !self.capped() => ceiling,
            Some(cap) => ceiling.min((cap * 8 / 1000).clamp(1, u64::from(u32::MAX)) as u32),
            None => ceiling,
        }
    }
    pub fn frame_cap(&self) -> Option<u64> {
        self.adjusts()
            .then(|| u64::from(self.vbv_kbits()) * 1000 / 8)
    }
    /// Scene cuts are left to the encoder's own rate control.
    /// The highest bitrate for pictures that get more than the stream's own: none, as what a
    /// change for single pictures costs here is not measured.
    pub fn raise_limit(&mut self) -> Option<u32> {
        None
    }
    pub fn set_raised(&mut self, _raised: bool) {}
    /// Whether the rate can go down for some pictures and up again without a keyframe.
    pub fn eases(&mut self) -> bool {
        self.worker.follows()
    }
    /// Whether the next picture's bitrate is such a lower one.
    pub fn set_eased(&mut self, eased: bool) {
        self.eased = eased;
    }
    /// How long the colour conversion took to set up: not told apart here.
    pub fn conversion_setup(&self) -> Option<std::time::Duration> {
        None
    }
    pub fn set_cut_limit(&mut self, _bytes: u64) {}
    pub fn reencoded_cuts(&self) -> u64 {
        0
    }
    pub fn keyframes_over_cap(&self) -> u64 {
        0
    }
    pub fn keyframe_cap_scale(&self) -> f64 {
        1.
    }
    pub fn set_hdr_metadata(&mut self, metadata: hdr::Metadata) {
        self.metadata = metadata;
    }
    pub fn set_hdr_target(&mut self, _nits: u16) {}
    /// The nits of SDR white, for pictures whose curve differs from the stream's.
    pub fn set_luminance(&mut self, white_nits: f32, linear_scale: f32) {
        let limit = |value: f32, low, high, other| {
            if value.is_finite() {
                value.clamp(low, high)
            } else {
                other
            }
        };
        self.luminance = [
            limit(white_nits, 80., 1000., 100.),
            limit(linear_scale, 1., 2., 1.),
        ];
    }
    pub fn set_repeat(&mut self, _repeat: bool) {}
    pub fn new_gpu(config: &Negotiated, image: &GpuImage) -> Result<Self> {
        Self::new_gpu_options(config, image, &Config::default())
    }
    pub fn new_gpu_options(config: &Negotiated, image: &GpuImage, tuning: &Config) -> Result<Self> {
        Self::new_gpu_reported(config, image, tuning, &recorded_warnings())
    }
    pub fn new_gpu_reported(
        config: &Negotiated,
        image: &GpuImage,
        tuning: &Config,
        warnings: &Arc<dyn WarningSink>,
    ) -> Result<Self> {
        Self::new_gpu_reported_with_compute(config, image, tuning, warnings, true)
    }
    pub fn new_gpu_reported_with_compute(
        config: &Negotiated,
        image: &GpuImage,
        tuning: &Config,
        warnings: &Arc<dyn WarningSink>,
        _allow_compute: bool,
    ) -> Result<Self> {
        for code in [
            "encoder_conversion",
            "encoder_frame_size",
            "encoder_intra_refresh",
            "hdr_dynamic_metadata",
        ] {
            warnings.clear(code);
        }
        let mut stream = config.clone();
        stream.sdr_tone_map = tuning.hdr_sdr_tone_map();
        open(&stream, &image.gpu, Some(image), tuning)
    }
    /// Gives the picture to the encoder's thread and returns what is done already.
    pub fn encode_gpu(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        if bitrate > 0 {
            self.bitrate_kbps = bitrate;
        }
        if self.worker.backlog() < REFUSE {
            let now = Instant::now();
            self.worker.submit(Job {
                image: image.clone(),
                number: self.next,
                idr,
                kbps: self.bitrate_kbps,
                vbv_kbits: self.vbv_kbits(),
                eased: self.eased,
                cap: self.frame_cap(),
                target: self.cap,
                white_nits: self.luminance[0],
                overlay: self.overlay.clone(),
                submitted: now,
            });
            self.next += 1;
            self.last_submitted = Some(now);
        }
        self.poll()
    }
    /// The encoder's thread converts, away from the stream's.
    pub fn converts_on_compute(&self) -> bool {
        true
    }
    pub fn compute_fell_back(&self) -> bool {
        false
    }
    pub fn accepts_gpu_device(&self, image: &GpuImage) -> bool {
        self.matches_capture_device(image)
            && if self.backend == "software" {
                image.texture.readable()
            } else {
                self.worker.on_gpu() == takes_buffer(image)
                    && (self.worker.on_gpu() || image.texture.readable())
            }
    }
    pub fn matches_capture_device(&self, image: &GpuImage) -> bool {
        self.device == image.gpu.key()
    }
    pub fn pending(&self) -> bool {
        self.worker.pending()
    }
    pub fn output_event(&self) -> Option<&crate::timing::Signal> {
        self.worker.arm();
        Some(self.worker.signal())
    }
    pub fn output_held(&self) -> bool {
        false
    }
    pub fn poll_blocks(&self) -> bool {
        false
    }
    pub fn last_submitted(&self) -> Option<Instant> {
        self.last_submitted
    }
    pub fn take_dropped(&mut self) -> bool {
        false
    }
    pub fn backlog(&self) -> usize {
        self.worker.backlog()
    }
    pub fn backlog_limit(&self) -> usize {
        BACKLOG
    }
    pub fn recovery_backlog_limit(&self) -> usize {
        BACKLOG
    }
    pub fn recovery_lead(&self) -> Option<std::time::Duration> {
        None
    }
    /// Whether the oldest picture is still on its way through the encoder's own work, not lost in
    /// a driver. The CPU is only slow with it: a new encoder would start the same picture over.
    pub fn input_pending(&self) -> bool {
        self.backend == "software" && self.worker.backlog() > 0
    }
    pub fn log_stall(&self) {
        tracing::warn!(
            backend = self.backend,
            in_flight = self.worker.backlog(),
            next_frame = self.next,
            last_submitted_ms = ?self.last_submitted.map(|at| at.elapsed().as_millis()),
            "the encoder does not answer"
        );
    }
    pub fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        None
    }
    pub fn adapter(&self) -> Option<&str> {
        Some(if self.backend == "software" {
            "the CPU"
        } else {
            &self.adapter
        })
    }
    pub fn capability(&self, _name: &str) -> Option<i64> {
        None
    }
    pub fn backend(&self) -> &'static str {
        self.backend
    }
    pub fn supports_invalidation(&self) -> bool {
        self.backend == "software" && self.codec == 0 && self.references > 1
    }
    /// Goes on without the pictures from `first`, if one before it can still be referred to.
    pub fn invalidate_ref_frames(&mut self, first: u64, _last: u64) -> bool {
        let applies = self.supports_invalidation()
            && first > 0
            && first < self.next
            && self.next - first < u64::from(self.references);
        if applies {
            self.worker.invalidate(first);
        }
        applies
    }
    pub fn acknowledge_references(&mut self, _repair: &butterpollo_media_policy::ltr::Repair) {}
    pub fn needs_recovery_confirmation(&self) -> bool {
        false
    }
    pub fn poll(&mut self) -> Result<Vec<Encoded>> {
        self.worker.take()
    }
    /// Waits for the pictures still on their way.
    pub fn finish(&mut self) -> Result<Vec<Encoded>> {
        self.worker.finish()
    }
    pub fn slice_delivery(&self) -> u8 {
        if self.worker.joined() {
            0
        } else {
            self.slice_blocks
        }
    }
    pub fn join_slices(&mut self) {
        self.worker.join_slices();
    }
    pub fn set_next_frame(&mut self, frame: u64) {
        self.next = frame.max(1);
    }
    pub fn new(config: &Negotiated, display: &str) -> Result<Self> {
        Self::new_options(config, display, &Config::default())
    }
    /// For pictures on the CPU, such as the codec probe's, which [`Self::encode`] waits for.
    pub fn new_options(config: &Negotiated, display: &str, tuning: &Config) -> Result<Self> {
        let device = Device::for_probe(
            display,
            tuning.get("adapter_name", ""),
            tuning.get("adapter_pnp_id", ""),
        )
        .context("the encoder could not open the configured GPU. Check the Graphics card setting and that this service runs in the desktop session")?;
        open(config, &device, None, tuning)
    }
    pub fn encode(&mut self, image: &Image, idr: bool, bitrate: u32) -> Result<Vec<Encoded>> {
        ensure!(
            self.overlay.is_none(),
            "the couch menu is only drawn into captured pictures"
        );
        let device = Device::for_probe("", "", "")?;
        let picture = GpuImage::upload(&device, image)?;
        let mut done = self.encode_gpu(&picture, idr, bitrate)?;
        // Probes count the pictures they give, not the time an encoder takes for one.
        done.extend(self.finish()?);
        Ok(done)
    }
}
impl Encoder {
    /// Draws the couch menu's panel into the next pictures, or stops.
    pub fn set_overlay(&mut self, overlay: Option<Overlay>) {
        self.overlay = overlay;
    }
    pub fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }
}
// Encoder focus needs a map per picture, which these encoders are not given.
impl Encoder {
    pub fn set_focus(&mut self, settings: Option<crate::compute::FocusSettings>) -> Result<()> {
        if settings.is_some() {
            bail!(
                "encoder focus: {}",
                encoder_focus::Reason::CodecUnsupported.message()
            );
        }
        Ok(())
    }
    pub fn set_focus_verify(&mut self, _every: Option<u32>) {}
    pub fn focus_stats(&self) -> std::result::Result<encoder_focus::Stats, encoder_focus::Reason> {
        Err(encoder_focus::Reason::CodecUnsupported)
    }
    pub fn take_focus_failure(&mut self) -> Option<anyhow::Error> {
        None
    }
    pub fn probe_focus(&mut self) -> Result<encoder_focus::Support> {
        let reason = encoder_focus::Reason::CodecUnsupported;
        Ok(encoder_focus::Support::Unsupported {
            reason,
            message: reason.message().into(),
        })
    }
}

#[cfg(test)]
mod tests;
