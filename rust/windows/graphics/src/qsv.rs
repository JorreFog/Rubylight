//! Native Intel Quick Sync encoder for H.264, HEVC and AV1.
//!
//! Uses Intel oneVPL's C ABI, loaded directly from trusted Windows driver
//! locations (`libmfx64-gen.dll` or Media SDK 1.13+ `libmfxhw64.dll`).
//! The session binds to the capture D3D11 device. Captured GPU textures are
//! converted with [`crate::gpu_color::Converter`] to NV12/P010, copied through
//! a single D3D11 staging texture into bounded system-memory oneVPL surfaces,
//! and submitted synchronously with bounded waits. Only hardware encoding is
//! accepted: software or partial acceleration is refused.

mod adapter;
mod config;
mod runtime;
mod session;
mod surface;

use crate::capture::{Device, GpuImage, Image, Pixel};
use crate::encoder::{Encoded, Unit};
use anyhow::{Context, Result, bail, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{
    hdr::Metadata,
    rtsp::{MAX_BITRATE_KBPS, Negotiated},
};
use session::{RawFrame, Session};
use std::{
    sync::{Arc, Weak},
    time::Instant,
};
use surface::{Shape, SurfaceSlot};
use windows::{
    Win32::Graphics::{
        Direct3D11::{ID3D11Multithread, ID3D11Texture2D},
        Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_P010},
    },
    core::Interface,
};

/// Bound on the application's reusable input surfaces. Synchronous encoding
/// normally uses one slot. Drivers can lock extra reference surfaces.
const MAX_SURFACES: usize = 8;
/// Headroom for static HDR10 SEI/OBU insertion on a keyframe.
const STATIC_HDR_HEADROOM: usize = 64;

/// Cursor identity for repeat-frame staging reuse. Holds only a weak reference
/// to the pixel buffer so the cache never retains old cursor shapes.
struct CachedCursor {
    pixels: Weak<[u8]>,
    width: u32,
    height: u32,
    logic: bool,
    position: [i32; 2],
    sdr_white_nits: u16,
}

impl CachedCursor {
    fn from_cursor(cursor: &crate::cursor::Cursor) -> Self {
        Self {
            pixels: Arc::downgrade(&cursor.pixels),
            width: cursor.width,
            height: cursor.height,
            logic: cursor.logic,
            position: cursor.position,
            sdr_white_nits: crate::cursor::quantize_sdr_white_nits(cursor.sdr_white_nits),
        }
    }

    fn matches(&self, cursor: &crate::cursor::Cursor) -> bool {
        self.matches_parts(
            &cursor.pixels,
            cursor.width,
            cursor.height,
            cursor.logic,
            cursor.position,
            cursor.sdr_white_nits,
        )
    }

    fn matches_parts(
        &self,
        pixels: &Arc<[u8]>,
        width: u32,
        height: u32,
        logic: bool,
        position: [i32; 2],
        sdr_white_nits: Option<f32>,
    ) -> bool {
        self.width == width
            && self.height == height
            && self.logic == logic
            && self.position == position
            && self.sdr_white_nits == crate::cursor::quantize_sdr_white_nits(sdr_white_nits)
            && self
                .pixels
                .upgrade()
                .is_some_and(|cached| Arc::ptr_eq(&cached, pixels))
    }
}

/// Conversion and encoder-surface inputs that determine the contents of the
/// populated CPU staging surface for static desktop repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RepeatKey {
    source: (u32, u32, Pixel),
    acquired: Instant,
    origin: u64,
    luminance: [u32; 2],
    display_in_hdr: Option<bool>,
    hdr_max_nits: u16,
    surface_width: u32,
    surface_height: u32,
    surface_format: u32,
    hdr: bool,
    tone_map: bool,
}

impl RepeatKey {
    fn from_frame(
        image: &GpuImage,
        luminance: [f32; 2],
        config: &Negotiated,
        coded: &Negotiated,
        surface_format: u32,
    ) -> Self {
        let tone_mapped = config.sdr_tone_map && !config.hdr;
        Self {
            source: (image.width, image.height, image.pixel),
            acquired: image.acquired,
            origin: image.origin,
            luminance: [luminance[0].to_bits(), luminance[1].to_bits()],
            display_in_hdr: image.gpu.display_in_hdr(),
            hdr_max_nits: crate::gpu_color::source_max_nits(tone_mapped, image),
            surface_width: coded.width,
            surface_height: coded.height,
            surface_format,
            hdr: config.hdr,
            tone_map: config.sdr_tone_map,
        }
    }

    fn matches(&self, cached: &Self, desktop_updated: bool) -> bool {
        self.source == cached.source
            && (cached.acquired == self.acquired
                || (!desktop_updated && cached.origin != 0 && cached.origin == self.origin))
            && self.luminance == cached.luminance
            && self.display_in_hdr == cached.display_in_hdr
            && self.hdr_max_nits == cached.hdr_max_nits
            && self.surface_width == cached.surface_width
            && self.surface_height == cached.surface_height
            && self.surface_format == cached.surface_format
            && self.hdr == cached.hdr
            && self.tone_map == cached.tone_map
    }
}

/// Last converted and read-back CPU staging slot for unchanged repeat frames.
/// Holds only weak references to capture and cursor buffers so pool slots are
/// never pinned.
struct CachedRepeat {
    source_texture: Weak<ID3D11Texture2D>,
    cursor: Option<CachedCursor>,
    key: RepeatKey,
    slot_index: usize,
}

impl CachedRepeat {
    fn new(image: &GpuImage, key: RepeatKey, slot_index: usize) -> Self {
        Self {
            source_texture: Arc::downgrade(&image.texture),
            cursor: image.cursor.as_ref().map(CachedCursor::from_cursor),
            key,
            slot_index,
        }
    }

    fn matches(&self, image: &GpuImage, key: &RepeatKey, repeat: bool) -> bool {
        let same_texture = self
            .source_texture
            .upgrade()
            .is_some_and(|texture| Arc::ptr_eq(&texture, &image.texture));
        let same_cursor = match (&self.cursor, &image.cursor) {
            (None, None) => true,
            (Some(cached), Some(cursor)) => cached.matches(cursor),
            _ => false,
        };
        repeat_entry_matches(
            repeat,
            same_texture,
            &self.key,
            key,
            image.desktop_updated,
            same_cursor,
        )
    }
}

fn repeat_entry_matches(
    repeat: bool,
    same_texture: bool,
    cached: &RepeatKey,
    next: &RepeatKey,
    desktop_updated: bool,
    same_cursor: bool,
) -> bool {
    repeat && same_texture && same_cursor && next.matches(cached, desktop_updated)
}

pub struct Encoder {
    // Declared before the device so Drop closes the oneVPL session while the
    // D3D11 device and input surfaces still exist.
    session: Session,
    surfaces: Vec<SurfaceSlot>,
    staging: Option<surface::StagingTexture>,
    converter: Option<crate::gpu_color::Converter>,
    lock: ID3D11Multithread,
    gpu: Device,
    config: Negotiated,
    coded: Negotiated,
    shape: Shape,
    source: Option<(u32, u32, Pixel)>,
    luminance: [f32; 2],
    hdr_metadata: Metadata,
    pending_hdr_idr: bool,
    repeat: bool,
    repeat_cache: Option<CachedRepeat>,
    /// The couch menu's panel, drawn into GPU frames by the conversion.
    pub(crate) overlay: Option<crate::overlay::Overlay>,
}

impl Encoder {
    pub fn new_device_options(
        config: &Negotiated,
        device: Device,
        tuning: &Config,
    ) -> Result<Self> {
        let adapter = device.display.adapter.clone();
        if !butterpollo_media_policy::encoder_gpu::is_intel(device.vendor) {
            bail!("{adapter} is not an Intel graphics adapter; Intel Quick Sync requires one");
        }
        let mut config = config.clone();
        config.sdr_tone_map |= tuning.hdr_sdr_tone_map();
        let coded = config::coded_config(&config)?;
        let shape = Shape::new(&coded)?;
        let bitrate = config.bitrate_kbps.clamp(1, MAX_BITRATE_KBPS);
        let stream_preset = butterpollo_media_policy::stream_preset::selected(tuning)
            .id
            .as_str();
        let session = Session::open(&coded, bitrate, &device, stream_preset)?;
        let lock: ID3D11Multithread = device
            .context
            .cast()
            .context("locking the Quick Sync D3D11 device context")?;
        let hdr_metadata = device.hdr_metadata();
        Ok(Self {
            session,
            surfaces: Vec::new(),
            staging: None,
            converter: None,
            lock,
            gpu: device,
            config,
            coded,
            shape,
            source: None,
            luminance: [100., 1.],
            hdr_metadata,
            pending_hdr_idr: false,
            repeat: false,
            repeat_cache: None,
            overlay: None,
        })
    }

    pub fn log_stall(&self) {
        self.session.log_stall();
    }

    pub fn set_hdr_metadata(&mut self, metadata: Metadata) {
        if should_request_hdr_idr(&self.config, &self.hdr_metadata, &metadata) {
            self.pending_hdr_idr = true;
        }
        self.hdr_metadata = metadata;
    }

    pub fn set_luminance(&mut self, luminance: [f32; 2]) {
        if [self.luminance[0].to_bits(), self.luminance[1].to_bits()]
            != [luminance[0].to_bits(), luminance[1].to_bits()]
        {
            self.repeat_cache = None;
        }
        self.luminance = luminance;
        if let Some(converter) = self.converter.as_mut() {
            converter.set_luminance(luminance);
        }
    }

    pub fn set_repeat(&mut self, repeat: bool) {
        self.repeat = repeat;
    }

    /// Whether `image` lives on the same D3D11 device as this encoder.
    pub fn matches_capture_device(&self, image: &GpuImage) -> bool {
        self.gpu.device.as_raw() == image.gpu.device.as_raw()
    }

    /// When the encoder consumed the input of the last encode call.
    pub fn last_submitted(&self) -> Option<Instant> {
        self.session.last_submitted()
    }

    pub fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        self.session
            .lost()
            .or_else(|| crate::device_loss::DeviceLost::d3d11(&self.gpu.device))
    }

    /// The GPU this encoder opened on.
    pub fn adapter(&self) -> &str {
        &self.gpu.display.adapter
    }

    fn acquire_surface(&mut self) -> Result<usize> {
        if let Some(index) = self.surfaces.iter().position(|slot| slot.unlocked()) {
            return Ok(index);
        }
        ensure!(
            self.surfaces.len() < MAX_SURFACES,
            "Intel Quick Sync input surfaces are all locked; the driver is not returning frames"
        );
        let slot = SurfaceSlot::new(
            self.session.frame_info(),
            self.shape,
            self.session.uses_vpl(),
            self.session.supports_mem_type(),
        )?;
        self.surfaces.push(slot);
        Ok(self.surfaces.len() - 1)
    }

    /// See [`crate::encoder::Encoder::raise_limit`].
    pub fn raise_limit(&mut self) -> Option<u32> {
        self.session.changes_in_place().then_some(MAX_BITRATE_KBPS)
    }

    fn apply_bitrate(&mut self, bitrate: u32) -> Result<()> {
        let requested = bitrate.clamp(1, MAX_BITRATE_KBPS);
        let applied = self.session.applied_bitrate();
        if self.session.at_bitrate(requested) {
            return Ok(());
        }
        let since = self.session.bitrate_changed_at().elapsed();
        let due = if self.session.frame_index() == 0 {
            true
        } else if requested > applied {
            butterpollo_media_policy::encoder_backlog::bitrate_increase_due(
                applied, requested, since,
            )
        } else {
            let reset = !self.session.changes_in_place();
            butterpollo_media_policy::encoder_backlog::bitrate_decrease_due(
                applied, requested, since, reset,
            )
        };
        if !due {
            return Ok(());
        }
        self.session
            .change_bitrate(requested)
            .with_context(|| format!("changing Quick Sync bitrate to {requested} Kbps"))
    }

    fn convert_frame(&mut self, image: &GpuImage) -> Result<usize> {
        let source = (image.width, image.height, image.pixel);
        let format = if self.coded.ten_bit() {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        let key = RepeatKey::from_frame(
            image,
            self.luminance,
            &self.config,
            &self.coded,
            format.0 as u32,
        );
        if self.overlay.is_none()
            && self.source == Some(source)
            && let Some(cached) = &self.repeat_cache
            && cached.matches(image, &key, self.repeat)
            && self
                .surfaces
                .get(cached.slot_index)
                .is_some_and(SurfaceSlot::unlocked)
        {
            return Ok(cached.slot_index);
        }
        // Clear any stale repeat entry before modifying conversion or staging state.
        self.repeat_cache = None;
        if self.converter.is_none() || self.source != Some(source) {
            let converter = crate::gpu_color::Converter::new(&self.gpu, &self.config, source)?;
            self.converter = Some(converter);
            self.source = Some(source);
        }
        image.order_d3d11()?;
        let converter = self.converter.as_mut().context("Quick Sync converter")?;
        converter.set_luminance(self.luminance);
        converter.set_overlay(self.overlay.as_ref());
        let converted = converter.convert(image)?;
        let slot_index = self.acquire_surface()?;
        let slot = self
            .surfaces
            .get_mut(slot_index)
            .context("Quick Sync input surface slot")?;
        surface::readback(
            &self.gpu,
            &self.lock,
            &mut self.staging,
            &converted,
            slot,
            self.shape,
            format,
        )?;
        if self.overlay.is_none() {
            self.repeat_cache = Some(CachedRepeat::new(image, key, slot_index));
        }
        Ok(slot_index)
    }

    pub fn encode_gpu(
        &mut self,
        image: &GpuImage,
        idr: bool,
        bitrate: u32,
    ) -> Result<Vec<Encoded>> {
        if let Some(lost) = self.device_removed() {
            return Err(anyhow::Error::new(lost).context("Intel Quick Sync device lost"));
        }
        if self.gpu.device.as_raw() != image.gpu.device.as_raw() {
            bail!("Intel Quick Sync capture device changed; recreate the encoder");
        }
        ensure!(
            image.width > 0 && image.height > 0,
            "Intel Quick Sync received an empty capture image"
        );
        let started = Instant::now();
        self.session.ready()?;
        self.apply_bitrate(bitrate)?;
        let slot_index = self.convert_frame(image)?;
        let headroom = static_hdr_headroom(&self.config);
        let force_idr = consume_idr_request(idr, &mut self.pending_hdr_idr);
        let raw = self.session.submit(
            &mut self.surfaces[slot_index],
            force_idr,
            image.captured,
            started,
            headroom,
        )?;
        let mut encoded = encoded_from(raw);
        if encoded.idr {
            ensure_static_hdr_frame(&self.config, &self.hdr_metadata, &mut encoded);
        }
        Ok(vec![encoded])
    }

    /// A CPU image, such as the codec probe's, goes through the same GPU
    /// conversion and readback as a captured frame.
    pub fn encode(&mut self, image: &Image, idr: bool, bitrate: u32) -> Result<Vec<Encoded>> {
        ensure!(
            self.overlay.is_none(),
            "couch menu: needs wgc_direct_encoder_input"
        );
        let gpu = GpuImage::upload(&self.gpu, image)?;
        self.encode_gpu(&gpu, idr, bitrate)
    }
}

fn encoded_from(raw: RawFrame) -> Encoded {
    Encoded {
        bytes: raw.bytes,
        framing: None,
        unit: Unit::Whole,
        idr: raw.idr,
        after_invalidation: false,
        ltr_marked: false,
        frame_cap_bytes: None,
        reencoded: false,
        frame_cap_target: None,
        latency: Some(raw.ready_at.saturating_duration_since(raw.started)),
        ready_at: Some(raw.ready_at),
        presentation: Some(raw.presentation),
    }
}

fn static_hdr_headroom(stream: &Negotiated) -> usize {
    if stream.hdr
        && !stream.sdr_10bit
        && !stream.hlg()
        && stream.codec != 0
        && stream.chroma_packing == 0
    {
        STATIC_HDR_HEADROOM
    } else {
        0
    }
}

/// Whether changing static HDR10 metadata requires forcing an IDR frame so
/// `ensure_static_hdr_frame` delivers the updated SEI/OBU promptly.
fn should_request_hdr_idr(stream: &Negotiated, previous: &Metadata, next: &Metadata) -> bool {
    previous != next && static_hdr_headroom(stream) > 0
}

/// Consumes any pending HDR-metadata IDR request unconditionally before combining with
/// `idr` so an already-requested IDR does not short-circuit and force a duplicate IDR on
/// the next frame.
fn consume_idr_request(idr: bool, pending_hdr_idr: &mut bool) -> bool {
    let hdr_idr = std::mem::take(pending_hdr_idr);
    idr || hdr_idr
}

/// Ensures HDR10 PQ keyframes carry static mastering-display and content-light
/// metadata even if the driver omits it, matching the NVENC fallback.
fn ensure_static_hdr_frame(stream: &Negotiated, metadata: &Metadata, frame: &mut Encoded) {
    if !frame.idr || !stream.hdr || stream.sdr_10bit || stream.hlg() || stream.chroma_packing != 0 {
        return;
    }
    let Some(codec) = butterpollo_media_policy::hdr_dynamic::Codec::from_video_format(stream.codec)
    else {
        return;
    };
    let _ = butterpollo_media_policy::hdr_static_sei::ensure_static_hdr_metadata(
        codec,
        &mut frame.bytes,
        metadata,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_key(now: Instant) -> RepeatKey {
        RepeatKey {
            source: (1920, 1080, Pixel::RgbaF16),
            acquired: now,
            origin: 42,
            luminance: [100.0f32.to_bits(), 1.0f32.to_bits()],
            display_in_hdr: Some(true),
            hdr_max_nits: 1000,
            surface_width: 1920,
            surface_height: 1080,
            surface_format: DXGI_FORMAT_P010.0 as u32,
            hdr: true,
            tone_map: false,
        }
    }

    #[test]
    fn repeat_cache_key_matches_only_identical_repeat_inputs() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(16);
        let base = sample_key(t0);

        // Exact repeat matches.
        assert!(repeat_entry_matches(true, true, &base, &base, true, true));

        // Cursor-only static-desktop update with unchanged nonzero origin matches.
        let mut cursor_only = base;
        cursor_only.acquired = t1;
        assert!(repeat_entry_matches(
            true,
            true,
            &base,
            &cursor_only,
            false,
            true
        ));

        // Flags and texture identity must match.
        assert!(!repeat_entry_matches(false, true, &base, &base, true, true));
        assert!(!repeat_entry_matches(true, false, &base, &base, true, true));
        assert!(!repeat_entry_matches(true, true, &base, &base, true, false));

        // Acquired mismatch with desktop_updated or zero/different origin invalidates.
        assert!(!repeat_entry_matches(
            true,
            true,
            &base,
            &cursor_only,
            true,
            true
        ));
        let mut zero_origin = base;
        zero_origin.origin = 0;
        let mut zero_origin_later = zero_origin;
        zero_origin_later.acquired = t1;
        assert!(!repeat_entry_matches(
            true,
            true,
            &zero_origin,
            &zero_origin_later,
            false,
            true
        ));
        let mut different_origin = cursor_only;
        different_origin.origin = 43;
        assert!(!repeat_entry_matches(
            true,
            true,
            &base,
            &different_origin,
            false,
            true
        ));

        // Every remaining RepeatKey field invalidates the cache.
        let mut changed = base;
        changed.source = (1280, 720, Pixel::RgbaF16);
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.source = (1920, 1080, Pixel::Bgra8);
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.luminance[0] = 200.0f32.to_bits();
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.luminance[1] = 1.5f32.to_bits();
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.display_in_hdr = Some(false);
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.hdr_max_nits = 600;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.surface_width = 1280;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.surface_height = 720;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.surface_format = DXGI_FORMAT_NV12.0 as u32;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.hdr = false;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));

        changed = base;
        changed.tone_map = true;
        assert!(!repeat_entry_matches(
            true, true, &base, &changed, true, true
        ));
    }

    #[test]
    fn repeat_cache_cursor_invalidates_on_any_cursor_change() {
        let pixels_a: Arc<[u8]> = vec![1u8; 16 * 16 * 4].into();
        let pixels_b: Arc<[u8]> = vec![1u8; 16 * 16 * 4].into();
        let cached = CachedCursor {
            pixels: Arc::downgrade(&pixels_a),
            width: 16,
            height: 16,
            logic: false,
            position: [10, 20],
            sdr_white_nits: crate::cursor::quantize_sdr_white_nits(Some(120.0)),
        };

        assert!(cached.matches_parts(&pixels_a, 16, 16, false, [10, 20], Some(120.0)));
        assert!(!cached.matches_parts(&pixels_a, 16, 16, false, [11, 20], Some(120.0)));
        assert!(!cached.matches_parts(&pixels_a, 16, 16, false, [10, 20], Some(200.0)));
        assert!(!cached.matches_parts(&pixels_a, 16, 16, false, [10, 20], None));
        assert!(!cached.matches_parts(&pixels_a, 16, 16, true, [10, 20], Some(120.0)));
        assert!(!cached.matches_parts(&pixels_a, 32, 16, false, [10, 20], Some(120.0)));
        assert!(!cached.matches_parts(&pixels_a, 16, 32, false, [10, 20], Some(120.0)));
        assert!(!cached.matches_parts(&pixels_b, 16, 16, false, [10, 20], Some(120.0)));
    }

    #[test]
    fn hdr_metadata_change_requests_idr_only_when_static_hdr_headroom_applies() {
        let initial = Metadata::default();
        let updated = Metadata {
            maximum_nits: 1000,
            max_cll: 800,
            ..initial
        };
        let hevc_hdr = Negotiated {
            hdr: true,
            codec: 1,
            ..Default::default()
        };
        let av1_hdr = Negotiated {
            hdr: true,
            codec: 2,
            ..Default::default()
        };
        assert!(should_request_hdr_idr(&hevc_hdr, &initial, &updated));
        assert!(should_request_hdr_idr(&av1_hdr, &initial, &updated));
        assert!(
            !should_request_hdr_idr(&hevc_hdr, &updated, &updated),
            "identical metadata must not force an IDR"
        );

        let sdr = Negotiated {
            hdr: false,
            codec: 1,
            ..Default::default()
        };
        let sdr_10bit = Negotiated {
            hdr: true,
            sdr_10bit: true,
            codec: 1,
            ..Default::default()
        };
        let h264_hdr = Negotiated {
            hdr: true,
            codec: 0,
            ..Default::default()
        };
        let packed_444 = Negotiated {
            hdr: true,
            codec: 1,
            chroma_packing: 1,
            ..Default::default()
        };
        let hlg = Negotiated {
            hdr: true,
            codec: 1,
            hdr_format: rubylight_protocol::hdr::HLG,
            ..Default::default()
        };
        for stream in [sdr, sdr_10bit, h264_hdr, packed_444, hlg] {
            assert!(
                !should_request_hdr_idr(&stream, &initial, &updated),
                "no static HDR headroom for {stream:?}"
            );
        }
    }

    #[test]
    fn consume_idr_request_clears_pending_hdr_idr_even_when_idr_already_requested() {
        let mut pending = true;
        assert!(consume_idr_request(true, &mut pending));
        assert!(
            !pending,
            "an explicit IDR already satisfies the pending HDR IDR and must clear it"
        );
        assert!(
            !consume_idr_request(false, &mut pending),
            "following frame must not force a duplicate IDR"
        );

        pending = true;
        assert!(consume_idr_request(false, &mut pending));
        assert!(!pending);

        assert!(consume_idr_request(true, &mut pending));
        assert!(!pending);
        assert!(!consume_idr_request(false, &mut pending));
    }
}
