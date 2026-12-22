//! Direct DRM/KMS HDR10 (PQ) calibration presenter for Linux tty/KMS (`nightjar#313`).
//!
//! When Nightjar runs straight to the display over SDL's KMSDRM OpenGL launcher, rebuilding
//! OpenGL into Vulkan `"gpu"` cannot yield an HDR swapchain on DRM master / Mesa KMS. Instead,
//! this module drives the display's KMS planes directly over SDL's DRM fd — reusing `kms::drm`,
//! `kms::plan`, and `kms_overlay` — to scan out bit-exact 10-bit ST 2084 PQ grayscale patterns
//! (`XRGB2101010` / `XBGR2101010`, with linear 2-plane `P010` fallback) underneath an
//! `ARGB8888` overlay plane carrying the egui HUD tone-mapped via a 256-entry premultiplied
//! `sRGB -> PQ (~150 nits)` LUT.
//!
//! Pure planning, pattern packing/rasterization, HDR connector property selection, and the HUD
//! PQ LUT compile and unit-test on every desktop OS; live DRM/SDL plane management runs on Linux.

use nightjar_core::control::HdrMetadata;
use nightjar_policy::hdr_calibration::{PatternLevels, nits_to_pq};

use super::kms_overlay::DirtyRect;
use crate::kms::plan::{self, Layout, Object, Plane, Set, Value};

/// Neutral 10-bit chroma sample (`512 << 6 = 0x8000`) for linear `P010` grayscale patterns.
pub const P010_NEUTRAL_CHROMA_U16: u16 = 0x8000;

/// Reference white luminance in nits for the calibration HUD on the `ARGB8888` overlay plane.
/// Keeps controls comfortably legible without washing out dark-adapted Step 1 black-floor checks.
pub const HUD_WHITE_NITS: f64 = 150.0;

/// Pixel formats supported for the KMS HDR10 calibration pattern plane, in preference order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationFormat {
    /// 32-bpp linear `DRM_FORMAT_XRGB2101010` (`XR30`).
    Xrgb2101010,
    /// 32-bpp linear `DRM_FORMAT_XBGR2101010` (`XB30`).
    Xbgr2101010,
    /// 2-plane linear 10-bit 4:2:0 `DRM_FORMAT_P010` (`Y = pq10 << 6`, `UV = 0x8000`).
    P010,
}

impl CalibrationFormat {
    /// Formats tried in preference order when choosing a KMS calibration pattern plane.
    pub const PREFERENCE: [Self; 3] = [Self::Xrgb2101010, Self::Xbgr2101010, Self::P010];

    /// DRM fourcc for this format.
    #[must_use]
    pub const fn fourcc(self) -> u32 {
        match self {
            Self::Xrgb2101010 => plan::XRGB2101010,
            Self::Xbgr2101010 => plan::XBGR2101010,
            Self::P010 => plan::P010,
        }
    }

    /// Whether this format is YCbCr and requires plane `COLOR_ENCODING` / `COLOR_RANGE` setup.
    #[must_use]
    pub const fn is_ycbcr(self) -> bool {
        matches!(self, Self::P010)
    }
}

/// One candidate `(format, layout)` for KMS HDR calibration, guaranteed to include an overlay plane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationCandidate {
    pub format: CalibrationFormat,
    pub layout: Layout,
}

/// Lists KMS plane layouts for HDR calibration in preference order (`XR30` -> `XB30` -> `P010`).
///
/// Every returned candidate has an `ARGB8888` overlay plane above the pattern plane so the
/// calibration HUD remains visible; `P010` candidates additionally require `COLOR_ENCODING` and
/// `COLOR_RANGE` on the pattern plane so full-range BT.2020 grayscale is preserved bit-exact.
#[must_use]
pub fn calibration_candidates(planes: &[Plane], crtc_index: u32) -> Vec<CalibrationCandidate> {
    let mut found = Vec::new();
    for format in CalibrationFormat::PREFERENCE {
        for layout in plan::candidates(planes, crtc_index, format.fourcc(), plan::MOD_LINEAR) {
            if layout.overlay.is_none() {
                continue;
            }
            if format.is_ycbcr() && !planes.iter().any(|p| p.id == layout.video && p.color_props) {
                continue;
            }
            found.push(CalibrationCandidate { format, layout });
        }
    }
    found
}

/// Packs a 10-bit grayscale ST 2084 PQ code (`0..=1023`) into 32-bpp `XR30` / `XB30`:
/// `(0x3 << 30) | (pq10 << 20) | (pq10 << 10) | pq10`.
/// Since R = G = B = `pq10`, the packed word is bit-identical for both `XRGB2101010` and `XBGR2101010`.
#[must_use]
pub const fn pack_pq10_xrgb2101010(pq10: u16) -> u32 {
    let v = (pq10 & 0x3FF) as u32;
    (0x3 << 30) | (v << 20) | (v << 10) | v
}

/// Packs a 10-bit grayscale ST 2084 PQ code (`0..=1023`) into a `P010` 16-bit luma sample (`pq10 << 6`).
#[must_use]
pub const fn pack_pq10_p010_y(pq10: u16) -> u16 {
    (pq10 & 0x3FF) << 6
}

/// Integer pixel bounds `[x0..x1, y0..y1]` clamped to `(width, height)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Outer comparison patch and centered inner clip target rects inside `(width, height)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibrationRects {
    pub outer: PatternRect,
    pub inner: PatternRect,
}

/// Computes integer calibration pattern geometry matching `hdr_calibration_render::pattern_rects`.
#[must_use]
pub fn calibration_rects(width: u32, height: u32, full_frame: bool) -> CalibrationRects {
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let cx = w * 0.5;
    let cy = h * 0.44;
    let make_rect = |x: f32, y: f32, rw: f32, rh: f32| -> PatternRect {
        let x0 = (x.round().max(0.0) as u32).min(width);
        let y0 = (y.round().max(0.0) as u32).min(height);
        let x1 = ((x + rw).round().max(0.0) as u32).clamp(x0, width);
        let y1 = ((y + rh).round().max(0.0) as u32).clamp(y0, height);
        PatternRect { x0, y0, x1, y1 }
    };
    if full_frame {
        let inner_side = (w.min(h) * 0.18).clamp(48.0, 260.0).min(w.min(h));
        let inner = make_rect(
            cx - inner_side * 0.5,
            cy - inner_side * 0.5,
            inner_side,
            inner_side,
        );
        CalibrationRects {
            outer: PatternRect {
                x0: 0,
                y0: 0,
                x1: width,
                y1: height,
            },
            inner,
        }
    } else {
        let max_side = (h * 0.54).min(w * 0.65).max(80.0).min(w.min(h));
        let outer_side = (0.10 * w * h).sqrt().clamp(80.0, max_side).min(w.min(h));
        let inner_side = (outer_side * 0.44).max(32.0).min(outer_side);
        let outer = make_rect(
            cx - outer_side * 0.5,
            cy - outer_side * 0.5,
            outer_side,
            outer_side,
        );
        let inner = make_rect(
            cx - inner_side * 0.5,
            cy - inner_side * 0.5,
            inner_side,
            inner_side,
        );
        CalibrationRects { outer, inner }
    }
}

/// Dirty key for avoiding redundant pattern re-rasterization across idle frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternKey {
    pub width: u32,
    pub height: u32,
    pub full_frame: bool,
    pub surround_pq10: u16,
    pub outer_pq10: u16,
    pub inner_pq10: u16,
}

impl PatternKey {
    #[must_use]
    pub const fn of(width: u32, height: u32, pattern: &PatternLevels) -> Self {
        Self {
            width,
            height,
            full_frame: pattern.full_frame,
            surround_pq10: pattern.surround.pq10,
            outer_pq10: pattern.outer_patch.pq10,
            inner_pq10: pattern.inner_target.pq10,
        }
    }
}

fn fill_u32_span(row: &mut [u8], x0: u32, x1: u32, bytes: [u8; 4]) {
    if x0 >= x1 {
        return;
    }
    let start = (x0 as usize).saturating_mul(4);
    let end = (x1 as usize).saturating_mul(4).min(row.len());
    if start >= end {
        return;
    }
    for px in row[start..end].as_chunks_mut::<4>().0 {
        *px = bytes;
    }
}

fn fill_u16_span(row: &mut [u8], x0: u32, x1: u32, bytes: [u8; 2]) {
    if x0 >= x1 {
        return;
    }
    let start = (x0 as usize).saturating_mul(2);
    let end = (x1 as usize).saturating_mul(2).min(row.len());
    if start >= end {
        return;
    }
    for sample in row[start..end].as_chunks_mut::<2>().0 {
        *sample = bytes;
    }
}

/// Rasterizes `pattern` sequentially into a 32-bpp linear `XR30` or `XB30` buffer of stride `pitch`.
pub fn rasterize_xr30_pattern(
    buf: &mut [u8],
    pitch: usize,
    width: u32,
    height: u32,
    pattern: &PatternLevels,
) {
    let row_bytes = (width as usize).saturating_mul(4);
    if pitch < row_bytes || width == 0 || height == 0 {
        return;
    }
    let s_px = pack_pq10_xrgb2101010(pattern.surround.pq10).to_le_bytes();
    let o_px = pack_pq10_xrgb2101010(pattern.outer_patch.pq10).to_le_bytes();
    let i_px = pack_pq10_xrgb2101010(pattern.inner_target.pq10).to_le_bytes();
    let rects = calibration_rects(width, height, pattern.full_frame);

    for y in 0..height {
        let start = (y as usize).saturating_mul(pitch);
        let Some(row) = buf.get_mut(start..start + row_bytes) else {
            break;
        };
        if pattern.full_frame {
            if y >= rects.inner.y0 && y < rects.inner.y1 {
                fill_u32_span(row, 0, rects.inner.x0, s_px);
                fill_u32_span(row, rects.inner.x0, rects.inner.x1, i_px);
                fill_u32_span(row, rects.inner.x1, width, s_px);
            } else {
                fill_u32_span(row, 0, width, s_px);
            }
        } else if y < rects.outer.y0 || y >= rects.outer.y1 {
            fill_u32_span(row, 0, width, s_px);
        } else if y >= rects.inner.y0 && y < rects.inner.y1 {
            fill_u32_span(row, 0, rects.outer.x0, s_px);
            fill_u32_span(row, rects.outer.x0, rects.inner.x0, o_px);
            fill_u32_span(row, rects.inner.x0, rects.inner.x1, i_px);
            fill_u32_span(row, rects.inner.x1, rects.outer.x1, o_px);
            fill_u32_span(row, rects.outer.x1, width, s_px);
        } else {
            fill_u32_span(row, 0, rects.outer.x0, s_px);
            fill_u32_span(row, rects.outer.x0, rects.outer.x1, o_px);
            fill_u32_span(row, rects.outer.x1, width, s_px);
        }
    }
}

/// Rasterizes `pattern` sequentially into a linear 2-plane `P010` buffer (`Y = pq10 << 6`,
/// `UV = 0x8000` at offset `pitch * height`).
pub fn rasterize_p010_pattern(
    buf: &mut [u8],
    pitch: usize,
    width: u32,
    height: u32,
    pattern: &PatternLevels,
) {
    let row_bytes = (width as usize).saturating_mul(2);
    if pitch < row_bytes || width < 2 || height < 2 {
        return;
    }
    let s_y = pack_pq10_p010_y(pattern.surround.pq10).to_le_bytes();
    let o_y = pack_pq10_p010_y(pattern.outer_patch.pq10).to_le_bytes();
    let i_y = pack_pq10_p010_y(pattern.inner_target.pq10).to_le_bytes();
    let rects = calibration_rects(width, height, pattern.full_frame);

    for y in 0..height {
        let start = (y as usize).saturating_mul(pitch);
        let Some(row) = buf.get_mut(start..start + row_bytes) else {
            break;
        };
        if pattern.full_frame {
            if y >= rects.inner.y0 && y < rects.inner.y1 {
                fill_u16_span(row, 0, rects.inner.x0, s_y);
                fill_u16_span(row, rects.inner.x0, rects.inner.x1, i_y);
                fill_u16_span(row, rects.inner.x1, width, s_y);
            } else {
                fill_u16_span(row, 0, width, s_y);
            }
        } else if y < rects.outer.y0 || y >= rects.outer.y1 {
            fill_u16_span(row, 0, width, s_y);
        } else if y >= rects.inner.y0 && y < rects.inner.y1 {
            fill_u16_span(row, 0, rects.outer.x0, s_y);
            fill_u16_span(row, rects.outer.x0, rects.inner.x0, o_y);
            fill_u16_span(row, rects.inner.x0, rects.inner.x1, i_y);
            fill_u16_span(row, rects.inner.x1, rects.outer.x1, o_y);
            fill_u16_span(row, rects.outer.x1, width, s_y);
        } else {
            fill_u16_span(row, 0, rects.outer.x0, s_y);
            fill_u16_span(row, rects.outer.x0, rects.outer.x1, o_y);
            fill_u16_span(row, rects.outer.x1, width, s_y);
        }
    }

    let uv_base = (height as usize).saturating_mul(pitch);
    let neutral = P010_NEUTRAL_CHROMA_U16.to_le_bytes();
    for y in 0..(height / 2) {
        let start = uv_base.saturating_add((y as usize).saturating_mul(pitch));
        let Some(row) = buf.get_mut(start..start + row_bytes) else {
            break;
        };
        fill_u16_span(row, 0, width, neutral);
    }
}

/// Neutral Rec.2020 HDR10 static metadata for calibration: EOTF = SMPTE ST 2084 (set by
/// `plan::hdr_output_metadata`), `max_display_luminance = 10000`, `min = 0`, `MaxCLL = 0`,
/// `MaxFALL = 0`, so displays reveal their true hardware clip points unclipped by metadata hints.
#[must_use]
pub const fn calibration_hdr_metadata() -> HdrMetadata {
    HdrMetadata {
        // Rec.2020 primaries (0.708, 0.292), (0.170, 0.797), (0.131, 0.046) in 0.00002 units.
        display_primaries: [(35_400, 14_600), (8_500, 39_850), (6_550, 2_300)],
        // D65 white point (0.3127, 0.3290) in 0.00002 units.
        white_point: (15_635, 16_450),
        max_display_luminance: 10_000,
        min_display_luminance: 0,
        max_content_light_level: 0,
        max_frame_average_light_level: 0,
        max_full_frame_luminance: 0,
    }
}

/// Connector capabilities relevant to KMS HDR10 calibration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CalibrationCaps {
    pub content_type: bool,
    pub hdr_metadata: bool,
    pub colorspace_bt2020_rgb: bool,
    pub colorspace_bt2020_ycc: bool,
    /// `max bpc`: `(range_max, current_value)`.
    pub max_bpc: Option<(u64, u64)>,
}

impl CalibrationCaps {
    /// Preferred connector `Colorspace` enum name for `format`, or `None` when unsupported.
    #[must_use]
    pub const fn colorspace_for(&self, format: CalibrationFormat) -> Option<&'static str> {
        match format {
            CalibrationFormat::Xrgb2101010 | CalibrationFormat::Xbgr2101010 => {
                if self.colorspace_bt2020_rgb {
                    Some("BT2020_RGB")
                } else {
                    None
                }
            }
            CalibrationFormat::P010 => {
                // The CRTC converts the P010 plane to RGB via plane COLOR_ENCODING/COLOR_RANGE
                // and blends the ARGB8888 overlay on top; prefer BT2020_RGB on the wire to match
                // `kms::plan`, falling back to BT2020_YCC only if RGB is not advertised.
                if self.colorspace_bt2020_rgb {
                    Some("BT2020_RGB")
                } else if self.colorspace_bt2020_ycc {
                    Some("BT2020_YCC")
                } else {
                    None
                }
            }
        }
    }

    /// Whether the connector can signal HDR10 (PQ + BT.2020) for `format`.
    #[must_use]
    pub const fn hdr_for(&self, format: CalibrationFormat) -> bool {
        self.hdr_metadata && self.colorspace_for(format).is_some()
    }
}

/// Connector and pattern-plane DRM property assignments for an HDR10 calibration session.
#[must_use]
pub fn calibration_properties(
    caps: &CalibrationCaps,
    format: CalibrationFormat,
    video_plane: u32,
    color_props: bool,
) -> Vec<Set> {
    let mut sets = Vec::new();
    let mut set = |object, name, value| {
        sets.push(Set {
            object,
            name,
            value,
        })
    };
    if caps.content_type {
        set(Object::Connector, "content type", Value::Enum("Game"));
    }
    if let Some((top, now)) = caps.max_bpc
        && now < 10
    {
        set(Object::Connector, "max bpc", Value::Number(10.min(top)));
    }
    if let Some(colorspace) = caps.colorspace_for(format)
        && caps.hdr_metadata
    {
        let blob = plan::hdr_output_metadata(&calibration_hdr_metadata());
        set(
            Object::Connector,
            "HDR_OUTPUT_METADATA",
            Value::HdrBlob(Some(blob)),
        );
        set(Object::Connector, "Colorspace", Value::Enum(colorspace));
    }
    if format.is_ycbcr() && color_props {
        set(
            Object::Plane(video_plane),
            "COLOR_ENCODING",
            Value::Enum("ITU-R BT.2020 YCbCr"),
        );
        set(
            Object::Plane(video_plane),
            "COLOR_RANGE",
            Value::Enum("YCbCr full range"),
        );
    }
    sets
}

/// Builds a 256-entry 8-bit LUT mapping straight sRGB channel values (`0..=255`) into 8-bit ST
/// 2084 PQ codes scaled to [`HUD_WHITE_NITS`] (~150 nits).
#[must_use]
pub fn build_hud_srgb_to_pq_lut() -> [u8; 256] {
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let s = i as f64 / 255.0;
        let linear = if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
        let pq = nits_to_pq(linear * HUD_WHITE_NITS);
        *slot = (pq * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut
}

/// Maps one premultiplied `ARGB8888` pixel (`0xAARRGGBB` in native endian) from sRGB into PQ
/// (~150 nits) using `lut`, preserving the premultiplied DRM blending invariant (`R, G, B <= A`).
#[must_use]
pub fn encode_premultiplied_argb8888_pixel(pixel: u32, lut: &[u8; 256]) -> u32 {
    let a = ((pixel >> 24) & 0xff) as u8;
    if a == 0 {
        return 0;
    }
    let r = ((pixel >> 16) & 0xff) as u8;
    let g = ((pixel >> 8) & 0xff) as u8;
    let b = (pixel & 0xff) as u8;
    let map = |c: u8| -> u8 {
        if a == 255 {
            lut[usize::from(c)]
        } else {
            let a16 = u16::from(a);
            let straight = ((u16::from(c) * 255 + a16 / 2) / a16).min(255) as usize;
            let pq = u16::from(lut[straight]);
            (((pq * a16 + 127) / 255) as u8).min(a)
        }
    };
    (u32::from(a) << 24) | (u32::from(map(r)) << 16) | (u32::from(map(g)) << 8) | u32::from(map(b))
}

/// Applies `lut` in-place to premultiplied `ARGB8888` pixels inside `rect` on the cached
/// software canvas before syncing into the write-combined KMS overlay dumb buffer.
///
/// # Safety
/// `pixels` must be valid for `height` rows of `width * 4` bytes at stride `pitch`.
pub unsafe fn apply_hud_pq_lut_rect(
    pixels: *mut u8,
    pitch: usize,
    width: u32,
    height: u32,
    rect: DirtyRect,
    lut: &[u8; 256],
) {
    let x0 = rect.x0.min(width) as usize;
    let x1 = rect.x1.min(width) as usize;
    let y0 = rect.y0.min(height) as usize;
    let y1 = rect.y1.min(height) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for row in y0..y1 {
        // SAFETY: caller guarantees `pixels` covers `height` rows of `width * 4` bytes at `pitch`.
        let row_slice = unsafe {
            std::slice::from_raw_parts_mut(pixels.add(row * pitch + x0 * 4), (x1 - x0) * 4)
        };
        for px in row_slice.as_chunks_mut::<4>().0 {
            let raw = u32::from_ne_bytes(*px);
            let mapped = encode_premultiplied_argb8888_pixel(raw, lut);
            *px = mapped.to_ne_bytes();
        }
    }
}

#[cfg(target_os = "linux")]
mod live {
    use nightjar_policy::hdr_calibration::PatternLevels;
    use sdl3_sys::everything::*;

    use super::{
        CalibrationCandidate, CalibrationCaps, CalibrationFormat, PatternKey,
        apply_hud_pq_lut_rect, build_hud_srgb_to_pq_lut, calibration_candidates,
        calibration_properties, rasterize_p010_pattern, rasterize_xr30_pattern,
    };
    use crate::kms::drm::{self, Card, DumbBuffer, Props};
    use crate::kms::plan::{self, Layout, Object, Plane, PlaneRect, Value};
    use crate::stream::kms_overlay::{
        DirtyRect, OverlayBuffers, OverlayCommit, clear_rect_bytes, overlay_commit_mode,
        sync_overlay_rect,
    };
    use crate::stream::kms_scanout;

    struct CalibrationBuffers {
        pattern: [DumbBuffer; 2],
        overlay: [DumbBuffer; 2],
        background: Option<DumbBuffer>,
    }

    struct Snapshot {
        planes: Vec<(Plane, Props)>,
        connector: Props,
    }

    struct CommitTarget<'a> {
        output: &'a plan::Output,
        snapshot: &'a Snapshot,
        restore: Option<&'a mut Vec<(u32, u32, u64)>>,
        sets: &'a mut Vec<(u32, u32, u64)>,
    }

    impl CommitTarget<'_> {
        fn props_of(&self, object: Object) -> Option<&Props> {
            match object {
                Object::Connector => Some(&self.snapshot.connector),
                Object::Crtc => None,
                Object::Plane(id) => self
                    .snapshot
                    .planes
                    .iter()
                    .find(|(p, _)| p.id == id)
                    .map(|(_, props)| props),
            }
        }

        fn object_id(&self, object: Object) -> u32 {
            match object {
                Object::Connector => self.output.connector_id,
                Object::Crtc => self.output.crtc_id,
                Object::Plane(id) => id,
            }
        }

        fn put(&mut self, object: Object, name: &str, value: u64) {
            let Some((prop_id, before)) = self
                .props_of(object)
                .and_then(|p| p.get(name))
                .map(|(info, v)| (info.id, *v))
            else {
                return;
            };
            let id = self.object_id(object);
            if let Some(restore) = self.restore.as_deref_mut()
                && !restore.iter().any(|(o, p, _)| *o == id && *p == prop_id)
            {
                restore.push((id, prop_id, before));
            }
            self.sets.retain(|(o, p, _)| !(*o == id && *p == prop_id));
            self.sets.push((id, prop_id, value));
        }

        fn put_plane(&mut self, plane: u32, fb: u32, rect: Option<PlaneRect>) {
            let object = Object::Plane(plane);
            match rect {
                Some(r) => {
                    self.put(object, "FB_ID", u64::from(fb));
                    self.put(object, "CRTC_ID", u64::from(self.output.crtc_id));
                    self.put(object, "SRC_X", u64::from(r.src_x) << 16);
                    self.put(object, "SRC_Y", u64::from(r.src_y) << 16);
                    self.put(object, "SRC_W", u64::from(r.src_w) << 16);
                    self.put(object, "SRC_H", u64::from(r.src_h) << 16);
                    self.put(object, "CRTC_X", i64::from(r.crtc_x) as u64);
                    self.put(object, "CRTC_Y", i64::from(r.crtc_y) as u64);
                    self.put(object, "CRTC_W", u64::from(r.crtc_w));
                    self.put(object, "CRTC_H", u64::from(r.crtc_h));
                }
                None => {
                    self.put(object, "FB_ID", 0);
                    self.put(object, "CRTC_ID", 0);
                }
            }
        }
    }

    fn caps_of(connector: &Props) -> CalibrationCaps {
        CalibrationCaps {
            content_type: connector.enum_value("content type", "Game").is_some(),
            hdr_metadata: connector.has("HDR_OUTPUT_METADATA"),
            colorspace_bt2020_rgb: connector.enum_value("Colorspace", "BT2020_RGB").is_some(),
            colorspace_bt2020_ycc: connector.enum_value("Colorspace", "BT2020_YCC").is_some(),
            max_bpc: connector
                .get("max bpc")
                .and_then(|(info, value)| info.range.map(|(_, top)| (top, *value))),
        }
    }

    fn alloc_pair(
        card: &Card,
        w: u32,
        h: u32,
        format: CalibrationFormat,
    ) -> std::io::Result<[DumbBuffer; 2]> {
        let make = || match format {
            CalibrationFormat::Xrgb2101010 => card.dumb_buffer(w, h, plan::XRGB2101010),
            CalibrationFormat::Xbgr2101010 => card.dumb_buffer(w, h, plan::XBGR2101010),
            CalibrationFormat::P010 => card.dumb_buffer_p010(w, h),
        };
        let first = make()?;
        match make() {
            Ok(second) => Ok([first, second]),
            Err(err) => {
                card.destroy_dumb(first);
                Err(err)
            }
        }
    }

    fn alloc_overlay_pair(card: &Card, w: u32, h: u32) -> std::io::Result<[DumbBuffer; 2]> {
        let first = card.dumb_buffer(w, h, plan::ARGB8888)?;
        match card.dumb_buffer(w, h, plan::ARGB8888) {
            Ok(second) => Ok([first, second]),
            Err(err) => {
                card.destroy_dumb(first);
                Err(err)
            }
        }
    }

    fn rasterize_buffer(buffer: &DumbBuffer, format: CalibrationFormat, pattern: &PatternLevels) {
        // SAFETY: `buffer.map` is a live mmap of `buffer.byte_len()` bytes owned by `self`.
        let bytes = unsafe { std::slice::from_raw_parts_mut(buffer.map, buffer.byte_len()) };
        match format {
            CalibrationFormat::Xrgb2101010 | CalibrationFormat::Xbgr2101010 => {
                rasterize_xr30_pattern(
                    bytes,
                    buffer.pitch as usize,
                    buffer.width,
                    buffer.height,
                    pattern,
                );
            }
            CalibrationFormat::P010 => {
                rasterize_p010_pattern(
                    bytes,
                    buffer.pitch as usize,
                    buffer.width,
                    buffer.height,
                    pattern,
                );
            }
        }
    }

    fn full_rect(w: u32, h: u32) -> PlaneRect {
        PlaneRect {
            src_x: 0,
            src_y: 0,
            src_w: w,
            src_h: h,
            crtc_x: 0,
            crtc_y: 0,
            crtc_w: w,
            crtc_h: h,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_engage_sets(
        card: &Card,
        target: &mut CommitTarget<'_>,
        caps: &CalibrationCaps,
        candidate: &CalibrationCandidate,
        pattern_fb: u32,
        background_fb: Option<u32>,
        overlay_fb: u32,
        overlay_up: bool,
        size: (u32, u32),
    ) -> Result<Option<u32>, String> {
        let color_props = target
            .snapshot
            .planes
            .iter()
            .any(|(p, _)| p.id == candidate.layout.video && p.color_props);
        if candidate.format.is_ycbcr() && !color_props {
            return Err("HDR calibration P010 plane lacks COLOR_ENCODING/COLOR_RANGE".to_owned());
        }
        let mut hdr_blob = None;
        for set in
            calibration_properties(caps, candidate.format, candidate.layout.video, color_props)
        {
            let value = match &set.value {
                Value::Number(n) => *n,
                Value::Enum(name) => match target
                    .props_of(set.object)
                    .and_then(|p| p.enum_value(set.name, name))
                {
                    Some(v) => v,
                    None if candidate.format.is_ycbcr()
                        && matches!(set.name, "COLOR_ENCODING" | "COLOR_RANGE") =>
                    {
                        if let Some(prev) = hdr_blob.take() {
                            card.destroy_blob(prev);
                        }
                        return Err(format!(
                            "HDR calibration P010 plane missing {} = {name}",
                            set.name
                        ));
                    }
                    None => continue,
                },
                Value::HdrBlob(None) => 0,
                Value::HdrBlob(Some(bytes)) => {
                    let blob = card.create_blob(bytes).map_err(|e| {
                        if let Some(prev) = hdr_blob.take() {
                            card.destroy_blob(prev);
                        }
                        format!("HDR calibration metadata blob failed: {e}")
                    })?;
                    if let Some(prev) = hdr_blob.replace(blob) {
                        card.destroy_blob(prev);
                    }
                    u64::from(blob)
                }
            };
            target.put(set.object, set.name, value);
        }
        for &(plane, z) in &candidate.layout.zpos {
            target.put(Object::Plane(plane), "zpos", z);
        }
        let full = full_rect(size.0, size.1);
        target.put_plane(candidate.layout.video, pattern_fb, Some(full));
        if let (Some(plane), Some(fb)) = (candidate.layout.background, background_fb) {
            target.put_plane(plane, fb, Some(full));
        }
        let overlay_plane = candidate
            .layout
            .overlay
            .ok_or("calibration layout lacks overlay plane")?;
        target.put_plane(overlay_plane, overlay_fb, overlay_up.then_some(full));
        let ours = [
            Some(candidate.layout.video),
            candidate.layout.background,
            Some(overlay_plane),
        ];
        let others: Vec<u32> = target
            .snapshot
            .planes
            .iter()
            .filter(|(p, _)| {
                p.crtc_id == target.output.crtc_id
                    && p.kind != plan::PlaneKind::Cursor
                    && !ours.contains(&Some(p.id))
            })
            .map(|(p, _)| p.id)
            .collect();
        for plane in others {
            target.put_plane(plane, 0, None);
        }
        Ok(hdr_blob)
    }

    /// Active Linux tty/KMS HDR10 calibration session owning pattern + overlay DRM planes.
    pub struct KmsHdrCalibration {
        card: Card,
        output: plan::Output,
        snapshot: Snapshot,
        format: CalibrationFormat,
        layout: Layout,
        overlay_plane: u32,
        width: u32,
        height: u32,
        buffers: Option<CalibrationBuffers>,
        pattern_front: usize,
        pattern_key: Option<PatternKey>,
        pattern_pending: bool,
        overlay_front: usize,
        overlay_shown: bool,
        overlay_change: Option<bool>,
        overlay_buffer_dirty: [Option<DirtyRect>; 2],
        canvas: *mut SDL_Surface,
        overlay_renderer: *mut SDL_Renderer,
        canvas_dirty: Option<DirtyRect>,
        hud_lut: [u8; 256],
        hdr_blob: Option<u32>,
        restore_blobs: Vec<u32>,
        restore: Vec<(u32, u32, u64)>,
        commit_sets: Vec<(u32, u32, u64)>,
        commit_buffers: plan::AtomicBuffers,
    }

    impl KmsHdrCalibration {
        /// Opens direct KMS HDR10 planes on SDL's DRM descriptor, rasterizes `initial_pattern`,
        /// and performs the engaging atomic commit with `DRM_MODE_ATOMIC_ALLOW_MODESET`.
        pub fn open(
            window: *mut SDL_Window,
            initial_pattern: &PatternLevels,
        ) -> Result<Self, String> {
            let (card, output, mode, _) = kms_scanout::open_card(window)?;
            let connector = card
                .props(output.connector_id, drm::OBJECT_CONNECTOR)
                .map_err(|e| format!("the connector cannot be read: {e}"))?;
            let edid = connector
                .value("EDID")
                .filter(|&id| id != 0)
                .and_then(|id| card.blob(id as u32).ok())
                .unwrap_or_default();
            if !plan::edid_supports_pq(&edid) {
                return Err(format!(
                    "the display on {} does not advertise HDR10 (PQ)",
                    output.name
                ));
            }
            let caps = caps_of(&connector);
            if !caps.hdr_metadata || (!caps.colorspace_bt2020_rgb && !caps.colorspace_bt2020_ycc) {
                return Err(format!(
                    "{} lacks HDR_OUTPUT_METADATA or BT.2020 colorimetry",
                    output.name
                ));
            }
            let planes = card
                .planes()
                .map_err(|e| format!("the planes cannot be read: {e}"))?;
            let plain: Vec<Plane> = planes.iter().map(|(p, _)| p.clone()).collect();
            let candidates: Vec<CalibrationCandidate> =
                calibration_candidates(&plain, output.crtc_index)
                    .into_iter()
                    .filter(|c| caps.hdr_for(c.format))
                    .collect();
            if candidates.is_empty() {
                return Err(format!(
                    "no 10-bit plane + ARGB8888 overlay plane on {} supports HDR10 calibration",
                    output.name
                ));
            }
            let (w, h) = (u32::from(mode.hdisplay), u32::from(mode.vdisplay));
            let overlay_buffers =
                alloc_overlay_pair(&card, w, h).map_err(|e| format!("no overlay buffers: {e}"))?;
            let snapshot = Snapshot { planes, connector };

            let mut tried = Vec::new();
            let mut chosen: Option<(CalibrationCandidate, [DumbBuffer; 2], Option<DumbBuffer>)> =
                None;
            for candidate in candidates {
                let pattern_buffers = match alloc_pair(&card, w, h, candidate.format) {
                    Ok(pair) => pair,
                    Err(e) => {
                        tried.push(format!(
                            "{} on plane {} ({e})",
                            plan::fourcc_name(candidate.format.fourcc()),
                            candidate.layout.video
                        ));
                        continue;
                    }
                };
                let background = if candidate.layout.background.is_some() {
                    match card.dumb_buffer(w, h, plan::XRGB8888) {
                        Ok(bg) => Some(bg),
                        Err(e) => {
                            for b in pattern_buffers {
                                card.destroy_dumb(b);
                            }
                            tried.push(format!(
                                "{} on plane {} (no black background: {e})",
                                plan::fourcc_name(candidate.format.fourcc()),
                                candidate.layout.video
                            ));
                            continue;
                        }
                    }
                } else {
                    None
                };

                let mut test_sets = Vec::new();
                let mut target = CommitTarget {
                    output: &output,
                    snapshot: &snapshot,
                    restore: None,
                    sets: &mut test_sets,
                };
                let probe = match build_engage_sets(
                    &card,
                    &mut target,
                    &caps,
                    &candidate,
                    pattern_buffers[0].fb,
                    background.as_ref().map(|b| b.fb),
                    overlay_buffers[0].fb,
                    true,
                    (w, h),
                ) {
                    Ok(probe_blob) => {
                        let res = card
                            .commit(
                                &test_sets,
                                drm::ATOMIC_TEST_ONLY | drm::ATOMIC_ALLOW_MODESET,
                            )
                            .map_err(|e| e.to_string());
                        if let Some(blob) = probe_blob {
                            card.destroy_blob(blob);
                        }
                        res
                    }
                    Err(e) => Err(e),
                };
                match probe {
                    Ok(()) => {
                        chosen = Some((candidate, pattern_buffers, background));
                        break;
                    }
                    Err(e) => {
                        tried.push(format!(
                            "{} on plane {} ({e})",
                            plan::fourcc_name(candidate.format.fourcc()),
                            candidate.layout.video
                        ));
                        for b in pattern_buffers {
                            card.destroy_dumb(b);
                        }
                        if let Some(bg) = background {
                            card.destroy_dumb(bg);
                        }
                    }
                }
            }
            let Some((candidate, pattern_buffers, background)) = chosen else {
                for b in overlay_buffers {
                    card.destroy_dumb(b);
                }
                return Err(format!(
                    "the card refused every HDR calibration layout: {}",
                    tried.join(", ")
                ));
            };

            // SAFETY: creates a private software surface & renderer freed in Drop (or on error below).
            let (canvas, overlay_renderer) = unsafe {
                let canvas = SDL_CreateSurface(w as i32, h as i32, SDL_PIXELFORMAT_ARGB8888);
                if canvas.is_null() {
                    for b in pattern_buffers {
                        card.destroy_dumb(b);
                    }
                    for b in overlay_buffers {
                        card.destroy_dumb(b);
                    }
                    if let Some(bg) = background {
                        card.destroy_dumb(bg);
                    }
                    return Err(format!("no overlay canvas: {}", crate::sdl::error()));
                }
                let renderer = SDL_CreateSoftwareRenderer(canvas);
                if renderer.is_null() {
                    SDL_DestroySurface(canvas);
                    for b in pattern_buffers {
                        card.destroy_dumb(b);
                    }
                    for b in overlay_buffers {
                        card.destroy_dumb(b);
                    }
                    if let Some(bg) = background {
                        card.destroy_dumb(bg);
                    }
                    return Err(format!("no overlay renderer: {}", crate::sdl::error()));
                }
                SDL_SetRenderDrawBlendMode(renderer, SDL_BLENDMODE_NONE);
                SDL_SetRenderDrawColor(renderer, 0, 0, 0, 0);
                SDL_RenderClear(renderer);
                SDL_FlushRenderer(renderer);
                (canvas, renderer)
            };

            rasterize_buffer(&pattern_buffers[0], candidate.format, initial_pattern);
            let mut restore = Vec::new();
            let mut engage_sets = Vec::new();
            let engage_result = {
                let mut target = CommitTarget {
                    output: &output,
                    snapshot: &snapshot,
                    restore: Some(&mut restore),
                    sets: &mut engage_sets,
                };
                build_engage_sets(
                    &card,
                    &mut target,
                    &caps,
                    &candidate,
                    pattern_buffers[0].fb,
                    background.as_ref().map(|b| b.fb),
                    overlay_buffers[0].fb,
                    false,
                    (w, h),
                )
            };
            let mut restore_blobs = Vec::new();
            let hdr_blob = match engage_result {
                Ok(blob) => {
                    let _ = crate::stream::kms_scanout::Scanout::clone_hdr_restore_blob(
                        &card,
                        output.connector_id,
                        &snapshot.connector,
                        &mut restore,
                        &mut restore_blobs,
                    );
                    match card.commit(&engage_sets, drm::ATOMIC_ALLOW_MODESET) {
                        Ok(()) => blob,
                        Err(e) => {
                            if let Some(b) = blob {
                                card.destroy_blob(b);
                            }
                            for b in restore_blobs {
                                card.destroy_blob(b);
                            }
                            // SAFETY: newly created surface and software renderer, no textures bound yet.
                            unsafe {
                                SDL_DestroyRenderer(overlay_renderer);
                                SDL_DestroySurface(canvas);
                            }
                            for b in pattern_buffers {
                                card.destroy_dumb(b);
                            }
                            for b in overlay_buffers {
                                card.destroy_dumb(b);
                            }
                            if let Some(bg) = background {
                                card.destroy_dumb(bg);
                            }
                            return Err(format!(
                                "the card refused the HDR calibration commit: {e}"
                            ));
                        }
                    }
                }
                Err(why) => {
                    // SAFETY: newly created surface and software renderer, no textures bound yet.
                    unsafe {
                        SDL_DestroyRenderer(overlay_renderer);
                        SDL_DestroySurface(canvas);
                    }
                    for b in pattern_buffers {
                        card.destroy_dumb(b);
                    }
                    for b in overlay_buffers {
                        card.destroy_dumb(b);
                    }
                    if let Some(bg) = background {
                        card.destroy_dumb(bg);
                    }
                    return Err(why);
                }
            };

            let overlay_plane = candidate.layout.overlay.expect("overlay plane verified");
            eprintln!(
                "nightjar: kms: HDR10 calibration engaged on {} ({w}x{h}), pattern plane {} ({}), overlay plane {}",
                output.name,
                candidate.layout.video,
                plan::fourcc_name(candidate.format.fourcc()),
                overlay_plane,
            );
            Ok(Self {
                card,
                output,
                snapshot,
                format: candidate.format,
                layout: candidate.layout,
                overlay_plane,
                width: w,
                height: h,
                buffers: Some(CalibrationBuffers {
                    pattern: pattern_buffers,
                    overlay: overlay_buffers,
                    background,
                }),
                pattern_front: 0,
                pattern_key: Some(PatternKey::of(w, h, initial_pattern)),
                pattern_pending: false,
                overlay_front: 0,
                overlay_shown: false,
                overlay_change: None,
                overlay_buffer_dirty: [None, None],
                canvas,
                overlay_renderer,
                canvas_dirty: None,
                hud_lut: build_hud_srgb_to_pq_lut(),
                hdr_blob,
                restore_blobs,
                restore,
                commit_sets: Vec::new(),
                commit_buffers: plan::AtomicBuffers::default(),
            })
        }

        /// Software `SDL_Renderer` targeting the `ARGB8888` HUD canvas.
        pub fn overlay_renderer(&self) -> *mut SDL_Renderer {
            self.overlay_renderer
        }

        /// Rasterizes `pattern` into the back dumb buffer only when step, slider, or size changed.
        pub fn update_pattern(&mut self, pattern: &PatternLevels) {
            let key = PatternKey::of(self.width, self.height, pattern);
            if self.pattern_key == Some(key) {
                return;
            }
            let Some(buffers) = self.buffers.as_ref() else {
                return;
            };
            let back = 1 - self.pattern_front;
            rasterize_buffer(&buffers.pattern[back], self.format, pattern);
            self.pattern_key = Some(key);
            self.pattern_pending = true;
        }

        /// Clears only the rectangle the previous HUD pass painted on the software canvas.
        pub fn clear_overlay_canvas(&mut self) {
            let Some(dirty) = self.canvas_dirty.take() else {
                return;
            };
            // SAFETY: our own live software renderer and ARGB8888 surface.
            unsafe {
                SDL_FlushRenderer(self.overlay_renderer);
                let canvas = &*self.canvas;
                let width = canvas.w.max(0) as u32;
                let height = canvas.h.max(0) as u32;
                clear_rect_bytes(
                    canvas.pixels.cast::<u8>(),
                    canvas.pitch.max(0) as usize,
                    width,
                    height,
                    dirty,
                );
            }
        }

        /// Applies the premultiplied `sRGB -> PQ (~150 nits)` LUT over the painted HUD rect on
        /// the cached canvas and syncs into the back `ARGB8888` overlay dumb buffer.
        pub fn overlay_drawn(&mut self, bounds: Option<[i32; 4]>) {
            let Some(buffers) = self.buffers.as_ref() else {
                return;
            };
            let back = 1 - self.overlay_front;
            let buffer = &buffers.overlay[back];
            // SAFETY: `self.overlay_renderer` and `self.canvas` are live; `DirtyRect::clamped`
            // bounds both LUT mapping and copy to the shared `width x height`.
            let next = unsafe {
                SDL_FlushRenderer(self.overlay_renderer);
                let canvas = &*self.canvas;
                let width = (canvas.w.max(0) as u32).min(buffer.width);
                let height = (canvas.h.max(0) as u32).min(buffer.height);
                let next = bounds.and_then(|b| DirtyRect::clamped(b, width, height));
                if let Some(rect) = next {
                    let src_pixels = canvas.pixels.cast::<u8>();
                    let src_pitch = canvas.pitch.max(0) as usize;
                    apply_hud_pq_lut_rect(
                        src_pixels,
                        src_pitch,
                        width,
                        height,
                        rect,
                        &self.hud_lut,
                    );
                    sync_overlay_rect(
                        OverlayBuffers {
                            src: src_pixels,
                            src_pitch,
                            dst: buffer.map,
                            dst_pitch: buffer.pitch as usize,
                            width,
                            height,
                        },
                        self.overlay_buffer_dirty[back],
                        Some(rect),
                    );
                }
                next
            };
            self.canvas_dirty = next;
            match next {
                Some(_) => {
                    self.overlay_buffer_dirty[back] = next;
                    self.overlay_change = Some(true);
                }
                None => {
                    self.overlay_change = self.overlay_shown.then_some(false);
                }
            }
        }

        /// Commits any pending pattern and/or HUD overlay buffer flips atomically.
        pub fn commit(&mut self) -> Result<(), String> {
            let Some(buffers) = self.buffers.as_ref() else {
                return Ok(());
            };
            self.commit_sets.clear();
            let mut allow_modeset = false;
            let mut target = CommitTarget {
                output: &self.output,
                snapshot: &self.snapshot,
                restore: Some(&mut self.restore),
                sets: &mut self.commit_sets,
            };
            if self.pattern_pending {
                let fb = buffers.pattern[1 - self.pattern_front].fb;
                target.put(Object::Plane(self.layout.video), "FB_ID", u64::from(fb));
            }
            match overlay_commit_mode(self.overlay_shown, self.overlay_change) {
                OverlayCommit::None => {}
                OverlayCommit::FlipFb => {
                    let fb = buffers.overlay[1 - self.overlay_front].fb;
                    target.put(Object::Plane(self.overlay_plane), "FB_ID", u64::from(fb));
                }
                OverlayCommit::FullPlane { show } => {
                    let fb = buffers.overlay[1 - self.overlay_front].fb;
                    let full = full_rect(self.width, self.height);
                    target.put_plane(self.overlay_plane, fb, show.then_some(full));
                    allow_modeset = true;
                }
            }
            if self.commit_sets.is_empty() {
                return Ok(());
            }
            let flags = if allow_modeset {
                drm::ATOMIC_ALLOW_MODESET
            } else {
                0
            };
            self.card
                .commit_with(&mut self.commit_buffers, &self.commit_sets, flags)
                .map_err(|e| format!("the card refused a calibration commit: {e}"))?;
            if self.pattern_pending {
                self.pattern_front = 1 - self.pattern_front;
                self.pattern_pending = false;
            }
            if let Some(show) = self.overlay_change.take() {
                if show {
                    self.overlay_front = 1 - self.overlay_front;
                }
                self.overlay_shown = show;
            }
            Ok(())
        }

        /// Restores the connector and planes to their pre-calibration SDR state atomically.
        pub fn restore(&mut self) {
            let sets = std::mem::take(&mut self.restore);
            if !sets.is_empty()
                && let Err(e) = self.card.commit(&sets, drm::ATOMIC_ALLOW_MODESET)
            {
                eprintln!(
                    "nightjar: kms: display state before HDR calibration could not be restored: {e}"
                );
            }
            if let Some(blob) = self.hdr_blob.take() {
                self.card.destroy_blob(blob);
            }
            for blob in self.restore_blobs.drain(..) {
                self.card.destroy_blob(blob);
            }
        }
    }

    impl Drop for KmsHdrCalibration {
        fn drop(&mut self) {
            self.restore();
            if let Some(buffers) = self.buffers.take() {
                for b in buffers.pattern {
                    self.card.destroy_dumb(b);
                }
                for b in buffers.overlay {
                    self.card.destroy_dumb(b);
                }
                if let Some(bg) = buffers.background {
                    self.card.destroy_dumb(bg);
                }
            }
            // SAFETY: caller detached GUI textures via `overlay_back_to_main` before dropping.
            unsafe {
                SDL_DestroyRenderer(self.overlay_renderer);
                SDL_DestroySurface(self.canvas);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use live::KmsHdrCalibration;

#[cfg(test)]
mod tests {
    use nightjar_policy::hdr_calibration::{CalibrationSession, CalibrationStep, pq_to_nits};

    use super::*;
    use crate::kms::plan::{ARGB8888, MOD_LINEAR, P010, PlaneKind, XBGR2101010, XRGB2101010, Zpos};

    fn make_plane(
        id: u32,
        kind: PlaneKind,
        formats: &[(u32, &[u64])],
        zpos: Option<Zpos>,
        color_props: bool,
    ) -> Plane {
        Plane {
            id,
            kind,
            possible_crtcs: 1,
            formats: formats.iter().map(|(f, m)| (*f, m.to_vec())).collect(),
            zpos,
            crtc_id: 0,
            color_props,
        }
    }

    fn z(min: u64, max: u64, value: u64) -> Option<Zpos> {
        Some(Zpos {
            min,
            max,
            value,
            immutable: false,
        })
    }

    #[test]
    fn pq10_packing_is_bit_exact_for_xr30_xb30_and_p010() {
        assert_eq!(pack_pq10_xrgb2101010(0), 0xC000_0000);
        assert_eq!(pack_pq10_xrgb2101010(1023), 0xFFFF_FFFF);
        assert_eq!(
            pack_pq10_xrgb2101010(512),
            (0x3 << 30) | (512 << 20) | (512 << 10) | 512
        );
        // Out-of-range bits above 10-bit are masked cleanly.
        assert_eq!(pack_pq10_xrgb2101010(0xFFFF), 0xFFFF_FFFF);

        assert_eq!(pack_pq10_p010_y(0), 0x0000);
        assert_eq!(pack_pq10_p010_y(512), 0x8000);
        assert_eq!(pack_pq10_p010_y(1023), 0xFFC0);
        assert_eq!(P010_NEUTRAL_CHROMA_U16, 0x8000);
    }

    #[test]
    fn xr30_and_p010_rasterizers_write_three_regions_and_neutral_chroma() {
        let mut session = CalibrationSession::new(None);
        session.step = CalibrationStep::PeakLuminance;
        let pattern = session.pattern();

        let (w, h) = (320u32, 240u32);
        let rects = calibration_rects(w, h, pattern.full_frame);
        let outer_sample = (rects.outer.x0 + 2, rects.outer.y0 + 2);
        let inner_sample = (
            (rects.inner.x0 + rects.inner.x1) / 2,
            (rects.inner.y0 + rects.inner.y1) / 2,
        );

        // XR30 / XB30 rasterization with padded stride.
        let xr_pitch = (w as usize) * 4 + 64;
        let mut xr_buf = vec![0u8; xr_pitch * h as usize];
        rasterize_xr30_pattern(&mut xr_buf, xr_pitch, w, h, &pattern);
        let px_at = |x: u32, y: u32| -> u32 {
            let off = y as usize * xr_pitch + x as usize * 4;
            u32::from_le_bytes(xr_buf[off..off + 4].try_into().unwrap())
        };
        assert_eq!(px_at(0, 0), pack_pq10_xrgb2101010(pattern.surround.pq10));
        assert_eq!(
            px_at(outer_sample.0, outer_sample.1),
            pack_pq10_xrgb2101010(pattern.outer_patch.pq10)
        );
        assert_eq!(
            px_at(inner_sample.0, inner_sample.1),
            pack_pq10_xrgb2101010(pattern.inner_target.pq10)
        );

        // P010 rasterization (full-frame Step 3) + neutral chroma UV = 0x8000.
        session.step = CalibrationStep::MaxFullFrame;
        let full_pattern = session.pattern();
        let full_rects = calibration_rects(w, h, full_pattern.full_frame);
        let full_inner = (
            (full_rects.inner.x0 + full_rects.inner.x1) / 2,
            (full_rects.inner.y0 + full_rects.inner.y1) / 2,
        );
        let p010_pitch = (w as usize) * 2 + 32;
        let mut p010_buf = vec![0u8; p010_pitch * (h + h / 2) as usize];
        rasterize_p010_pattern(&mut p010_buf, p010_pitch, w, h, &full_pattern);
        let y_at = |x: u32, y: u32| -> u16 {
            let off = y as usize * p010_pitch + x as usize * 2;
            u16::from_le_bytes(p010_buf[off..off + 2].try_into().unwrap())
        };
        assert_eq!(y_at(0, 0), pack_pq10_p010_y(full_pattern.surround.pq10));
        assert_eq!(
            y_at(full_inner.0, full_inner.1),
            pack_pq10_p010_y(full_pattern.inner_target.pq10)
        );
        // Every active sample in the UV plane must equal neutral 0x8000.
        let uv_base = h as usize * p010_pitch;
        for row in 0..(h / 2) as usize {
            for col in 0..w as usize {
                let off = uv_base + row * p010_pitch + col * 2;
                let sample = u16::from_le_bytes(p010_buf[off..off + 2].try_into().unwrap());
                assert_eq!(sample, P010_NEUTRAL_CHROMA_U16);
            }
        }
    }

    #[test]
    fn hud_srgb_to_pq_lut_maps_150_nits_monotonically_and_preserves_premultiplied_alpha() {
        let lut = build_hud_srgb_to_pq_lut();
        assert_eq!(lut[0], 0);
        // Top of LUT should encode ~150 nits in PQ (within +-5 nits due to 8-bit quantization).
        let white_nits = pq_to_nits(f64::from(lut[255]) / 255.0);
        assert!(
            (white_nits - HUD_WHITE_NITS).abs() < 6.0,
            "expected ~{HUD_WHITE_NITS} nits, got {white_nits:.2} (code {})",
            lut[255]
        );
        for w in lut.windows(2) {
            assert!(w[0] <= w[1], "LUT must be monotonic: {} > {}", w[0], w[1]);
        }

        // Transparent pixel stays zero.
        assert_eq!(encode_premultiplied_argb8888_pixel(0x00FF_FFFF, &lut), 0);
        // Opaque white maps directly to LUT[255].
        let opaque_white = encode_premultiplied_argb8888_pixel(0xFFFF_FFFF, &lut);
        let q = u32::from(lut[255]);
        assert_eq!(opaque_white, (0xFF << 24) | (q << 16) | (q << 8) | q);

        // Premultiplied invariant (R, G, B <= A) holds across every (alpha, channel) pair.
        for a in 1u8..=255 {
            for c in [0u8, 1, a / 2, a] {
                let raw = (u32::from(a) << 24)
                    | (u32::from(c) << 16)
                    | (u32::from(c) << 8)
                    | u32::from(c);
                let out = encode_premultiplied_argb8888_pixel(raw, &lut);
                let out_a = ((out >> 24) & 0xff) as u8;
                let out_r = ((out >> 16) & 0xff) as u8;
                let out_g = ((out >> 8) & 0xff) as u8;
                let out_b = (out & 0xff) as u8;
                assert_eq!(out_a, a);
                assert!(out_r <= out_a && out_g <= out_a && out_b <= out_a);
            }
        }

        // Dirty-rect LUT pass modifies only pixels inside the rect.
        let (w, h) = (4u32, 4u32);
        let pitch = (w as usize) * 4;
        let mut buf = vec![0xFFu8; pitch * h as usize];
        let rect = DirtyRect::clamped([1, 1, 3, 3], w, h).unwrap();
        // SAFETY: `buf` holds `4 * 4 * 4` bytes at stride `pitch`.
        unsafe { apply_hud_pq_lut_rect(buf.as_mut_ptr(), pitch, w, h, rect, &lut) };
        let at = |x: usize, y: usize| -> u32 {
            let off = y * pitch + x * 4;
            u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap())
        };
        assert_eq!(at(0, 0), 0xFFFF_FFFF, "outside rect untouched");
        assert_eq!(at(1, 1), opaque_white, "inside rect mapped to PQ");
        assert_eq!(at(2, 2), opaque_white, "inside rect mapped to PQ");
        assert_eq!(at(3, 3), 0xFFFF_FFFF, "outside rect untouched");
    }

    #[test]
    fn calibration_plane_selection_prefers_xr30_then_xb30_then_p010_and_requires_overlay() {
        let planes = [
            make_plane(
                10,
                PlaneKind::Primary,
                &[
                    (XRGB2101010, &[MOD_LINEAR]),
                    (XBGR2101010, &[MOD_LINEAR]),
                    (P010, &[MOD_LINEAR]),
                ],
                z(0, 2, 0),
                true,
            ),
            make_plane(
                20,
                PlaneKind::Overlay,
                &[(ARGB8888, &[MOD_LINEAR])],
                z(0, 2, 1),
                false,
            ),
        ];
        let cands = calibration_candidates(&planes, 0);
        assert_eq!(cands.len(), 3);
        assert_eq!(cands[0].format, CalibrationFormat::Xrgb2101010);
        assert_eq!(cands[0].layout.video, 10);
        assert_eq!(cands[0].layout.overlay, Some(20));
        assert_eq!(cands[1].format, CalibrationFormat::Xbgr2101010);
        assert_eq!(cands[2].format, CalibrationFormat::P010);

        // Without an overlay plane, no candidates are returned (HUD would be invisible).
        assert!(calibration_candidates(&planes[..1], 0).is_empty());

        // P010 without YCbCr color_props is skipped; XB30 is still chosen.
        let p010_no_color = [
            make_plane(
                10,
                PlaneKind::Primary,
                &[(XBGR2101010, &[MOD_LINEAR]), (P010, &[MOD_LINEAR])],
                z(0, 2, 0),
                false,
            ),
            make_plane(
                20,
                PlaneKind::Overlay,
                &[(ARGB8888, &[MOD_LINEAR])],
                z(0, 2, 1),
                false,
            ),
        ];
        let cands = calibration_candidates(&p010_no_color, 0);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].format, CalibrationFormat::Xbgr2101010);
    }

    #[test]
    fn calibration_connector_properties_match_hdr_streams_for_rgb_and_p010() {
        let caps = CalibrationCaps {
            content_type: true,
            hdr_metadata: true,
            colorspace_bt2020_rgb: true,
            colorspace_bt2020_ycc: true,
            max_bpc: Some((16, 8)),
        };
        let meta = calibration_hdr_metadata();
        assert_eq!(meta.max_display_luminance, 10_000);
        assert_eq!(meta.min_display_luminance, 0);
        assert_eq!(meta.max_content_light_level, 0);
        assert_eq!(meta.max_frame_average_light_level, 0);
        let expected_blob = plan::hdr_output_metadata(&meta);
        assert_eq!(expected_blob[4], 2, "EOTF = SMPTE ST 2084");

        let rgb_sets = calibration_properties(&caps, CalibrationFormat::Xrgb2101010, 10, false);
        fn find<'a>(sets: &'a [Set], object: Object, name: &str) -> Option<&'a Value> {
            sets.iter()
                .find(|s| s.object == object && s.name == name)
                .map(|s| &s.value)
        }
        assert_eq!(
            find(&rgb_sets, Object::Connector, "HDR_OUTPUT_METADATA"),
            Some(&Value::HdrBlob(Some(expected_blob)))
        );
        assert_eq!(
            find(&rgb_sets, Object::Connector, "Colorspace"),
            Some(&Value::Enum("BT2020_RGB"))
        );
        assert_eq!(
            find(&rgb_sets, Object::Connector, "max bpc"),
            Some(&Value::Number(10))
        );
        assert_eq!(
            find(&rgb_sets, Object::Connector, "content type"),
            Some(&Value::Enum("Game"))
        );
        assert_eq!(find(&rgb_sets, Object::Plane(10), "COLOR_ENCODING"), None);

        let p010_sets = calibration_properties(&caps, CalibrationFormat::P010, 10, true);
        assert_eq!(
            find(&p010_sets, Object::Connector, "Colorspace"),
            Some(&Value::Enum("BT2020_RGB"))
        );
        assert_eq!(
            find(&p010_sets, Object::Plane(10), "COLOR_ENCODING"),
            Some(&Value::Enum("ITU-R BT.2020 YCbCr"))
        );
        assert_eq!(
            find(&p010_sets, Object::Plane(10), "COLOR_RANGE"),
            Some(&Value::Enum("YCbCr full range"))
        );

        // P010 falls back to BT2020_YCC only when connector lacks BT2020_RGB.
        let ycc_only_caps = CalibrationCaps {
            colorspace_bt2020_rgb: false,
            ..caps
        };
        assert_eq!(
            ycc_only_caps.colorspace_for(CalibrationFormat::P010),
            Some("BT2020_YCC")
        );
    }
}
