//! What encoders put out, and the words for those that cannot start.
//!
//! The output types and the pointer's place are those of the Windows encoders.

use crate::capture::GpuImage;
use anyhow::Result;
use butterpollo_media_policy::encoder_gpu;

/// How `Encoded::bytes` relates to a picture. Only slice delivery
/// (`video_slice_delivery`: AMF's slice output mode, NVENC's subframe
/// readback) returns anything but `Whole`: a P-frame then comes as `Slice`
/// units in order, ending with `Last`, all of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Whole,
    Slice { index: u32 },
    Last { index: u32 },
}

pub struct Encoded {
    pub bytes: Vec<u8>,
    /// How `bytes` go on the wire. `None` sends them as they are. PyroWave
    /// sets its record framing or older clients' container here, as pieces of
    /// `bytes`, which the packetizer copies straight into packets
    /// ([`Self::payload`]): `bytes` then holds the codec's own output.
    pub framing: Option<butterpollo_media_policy::pyrowave::Framing>,
    pub unit: Unit,
    pub idr: bool,
    pub after_invalidation: bool,
    /// AMF marked this frame into a long-term reference slot (`ltr::Plan::mark.is_some()`),
    /// eligible for `EXTRA_FLAG_LTR_FRAME` (`0x01`) when `rlLtrAck=1` is negotiated.
    pub ltr_marked: bool,
    /// Driver-read AMF frame limit, or NVENC's VBV bound, at submission. None
    /// means unavailable or unsupported; Some(0) means AMF's
    /// unrestricted/default setting.
    pub frame_cap_bytes: Option<u64>,
    /// The encoder made this keyframe again in place of an oversize scene cut.
    pub reencoded: bool,
    /// The pace-based budget the host asked the encoder to hold this frame to
    /// (the last `set_frame_cap`), against which a keyframe's size is judged.
    pub frame_cap_target: Option<u64>,
    /// Submission through completed codec output, including asynchronous work.
    pub latency: Option<std::time::Duration>,
    /// When the hardware first reported the frame complete (the NVENC
    /// fence/event, AMF's output-thread push, or PyroWave's settle), before
    /// this thread collected it. `None` for an encoder that does not say:
    /// the collect stage is then zero and the whole span stays `latency`.
    pub ready_at: Option<std::time::Instant>,
    pub presentation: Option<std::time::Instant>,
}
impl Encoded {
    /// The picture as the packetizer reads it: `bytes`, or `bytes` framed.
    pub fn payload(&self) -> Result<butterpollo_media_policy::pyrowave::Payload<'_>> {
        Ok(match &self.framing {
            None => butterpollo_media_policy::pyrowave::Payload::Bytes(&self.bytes),
            Some(framing) => framing.view(&self.bytes)?.into(),
        })
    }
    /// Bytes the picture takes on the wire, before packet headers.
    pub fn wire_len(&self) -> usize {
        self.framing.as_ref().map_or(
            self.bytes.len(),
            butterpollo_media_policy::pyrowave::Framing::len,
        )
    }
}
/// A large frame's buffer goes back to the encoders' pool
/// ([`crate::frame_pool`]) when the sender is done with it.
impl Drop for Encoded {
    fn drop(&mut self) {
        crate::frame_pool::give(std::mem::take(&mut self.bytes));
    }
}

/// A stream size the encoder cannot take: no driver update or sign in helps,
/// a lower resolution on the device does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeTooLarge {
    pub encoder: &'static str,
    pub width: u32,
    pub height: u32,
    /// The largest width and height, where the driver says them.
    pub max: Option<(u32, u32)>,
}
impl std::fmt::Display for SizeTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} is larger than {} on this GPU can encode",
            self.width, self.height, self.encoder
        )?;
        if let Some((width, height)) = self.max {
            write!(f, " (at most {width}x{height})")?;
        }
        f.write_str("; choose a lower resolution on the device")
    }
}
impl std::error::Error for SizeTooLarge {}

/// What a stream reports when VA-API does not start on an AMD GPU.
pub(super) fn amf_failed(error: anyhow::Error, adapter: &str) -> anyhow::Error {
    error.context(format!(
        "the VA-API encoder could not start on {adapter}. Check that libva-mesa-driver is installed and that this user may open the GPU's render node, or select another codec on the device"
    ))
}
/// What a stream reports when NVENC does not start on `adapter`.
pub(super) fn nvenc_failed(error: anyhow::Error, adapter: &str) -> anyhow::Error {
    error.context(format!(
        "NVENC could not start on {adapter}. Check that the NVIDIA driver and nvidia-utils are installed and match, close apps that record or stream with it, or select another codec on the device"
    ))
}
/// What a stream reports when VA-API does not start on an Intel GPU.
pub(super) fn qsv_failed(error: anyhow::Error, adapter: &str) -> anyhow::Error {
    error.context(format!(
        "the VA-API encoder could not start on {adapter}. Check that intel-media-driver is installed and that this user may open the GPU's render node, or select another codec on the device"
    ))
}

/// Rubylight encodes only on an AMD, NVIDIA or Intel GPU. A device on another
/// vendor's GPU is refused in words, naming the GPU to use when the PC has
/// one, and never handed to an encoder to fail obscurely.
pub(super) fn require_encoding_gpu(device: &crate::capture::Device) -> Result<()> {
    if encoder_gpu::encodes(device.vendor) {
        return Ok(());
    }
    require_encoding_among(
        &device.display.adapter,
        device.vendor,
        &crate::capture::gpus().unwrap_or_default(),
    )
}
pub(super) fn require_encoding_among(
    name: &str,
    vendor: u32,
    gpus: &[crate::capture::Gpu],
) -> Result<()> {
    let all = crate::capture::gpu_adapters(gpus);
    let adapter = encoder_gpu::Adapter {
        name: name.into(),
        vendor,
    };
    Ok(encoder_gpu::check_adapter(&adapter, &all)?)
}
/// The visible cursor's hotspot in `target` pixels, for `centre` focus. Centering on the
/// hotspot (clamped inside the cursor bitmap) keeps the 128 px ROI ring locked on what the
/// user is actually pointing at, rather than biased down-right for top-left arrow sprites.
pub fn focus_cursor(image: &GpuImage, (width, height): (u32, u32)) -> Option<(i32, i32)> {
    let cursor = image.cursor.as_ref()?;
    Some(scale_cursor_hotspot(
        cursor.position,
        cursor.hotspot,
        (cursor.width, cursor.height),
        (image.width, image.height),
        (width, height),
    ))
}

/// Maps a cursor hotspot from `source` capture coordinates into `target` encoded picture
/// pixels, matching the aspect-preserving letterbox placement used by `color.hlsl`
/// (`butterpollo_media_policy::display_policy::letterbox`). The hotspot offset is clamped
/// inside `size` and the resulting source pixel is clamped inside `source`.
pub fn scale_cursor_hotspot(
    position: [i32; 2],
    hotspot: [i32; 2],
    size: (u32, u32),
    source: (u32, u32),
    target: (u32, u32),
) -> (i32, i32) {
    if source.0 == 0 || source.1 == 0 || target.0 == 0 || target.1 == 0 {
        return (0, 0);
    }
    let (ox, oy, pw, ph) = butterpollo_media_policy::display_policy::letterbox(source, target);
    let scale = |pos: i32, hot: i32, extent: u32, src: u32, offset: u32, active: u32| -> i32 {
        if active == 0 {
            return offset as i32;
        }
        let hot_offset = if extent > 0 {
            hot.clamp(0, extent.saturating_sub(1) as i32)
        } else {
            0
        };
        let src_coord = (i64::from(pos) + i64::from(hot_offset)).clamp(0, i64::from(src) - 1);
        let scaled = ((src_coord * i64::from(active) + i64::from(src) / 2) / i64::from(src))
            .min(i64::from(active - 1));
        (i64::from(offset) + scaled) as i32
    };
    (
        scale(position[0], hotspot[0], size.0, source.0, ox, pw),
        scale(position[1], hotspot[1], size.1, source.1, oy, ph),
    )
}

#[cfg(test)]
mod tests {
    use super::scale_cursor_hotspot;

    #[test]
    fn focus_cursor_scales_clamped_hotspot_into_target_pixels() {
        // Top-left arrow (hotspot 0,0) on a 3840x2160 desktop scaled to 1920x1080.
        assert_eq!(
            scale_cursor_hotspot([1000, 500], [0, 0], (64, 64), (3840, 2160), (1920, 1080)),
            (500, 250)
        );
        // Centered crosshair cursor (hotspot 16,16) at 1:1.
        assert_eq!(
            scale_cursor_hotspot([400, 300], [16, 16], (32, 32), (1920, 1080), (1920, 1080)),
            (416, 316)
        );
        // Out-of-bounds hotspot clamps inside the bitmap.
        assert_eq!(
            scale_cursor_hotspot([100, 200], [99, -5], (32, 32), (1920, 1080), (1920, 1080)),
            (131, 200)
        );
        // Zero-sized source or target returns (0, 0) safely.
        assert_eq!(
            scale_cursor_hotspot([100, 200], [4, 4], (32, 32), (0, 1080), (1920, 1080)),
            (0, 0)
        );
        assert_eq!(
            scale_cursor_hotspot([100, 200], [4, 4], (32, 32), (1920, 1080), (1920, 0)),
            (0, 0)
        );
    }

    #[test]
    fn scale_cursor_hotspot_respects_letterboxing_and_pillarboxing() {
        // 21:9 (2560x1080) -> 16:9 (1920x1080): letterbox places active rect at (0, 134, 1920, 810).
        assert_eq!(
            scale_cursor_hotspot([0, 0], [0, 0], (32, 32), (2560, 1080), (1920, 1080)),
            (0, 134)
        );
        assert_eq!(
            scale_cursor_hotspot([1280, 540], [0, 0], (32, 32), (2560, 1080), (1920, 1080)),
            (960, 539)
        );
        assert_eq!(
            scale_cursor_hotspot([2559, 1079], [0, 0], (32, 32), (2560, 1080), (1920, 1080)),
            (1919, 943)
        );
        // Off-screen cursor coordinates clamp inside the active picture, never into black bars.
        assert_eq!(
            scale_cursor_hotspot([-20, -20], [0, 0], (32, 32), (2560, 1080), (1920, 1080)),
            (0, 134)
        );
        assert_eq!(
            scale_cursor_hotspot([2600, 1200], [31, 31], (32, 32), (2560, 1080), (1920, 1080)),
            (1919, 943)
        );

        // 4:3 (1440x1080) -> 16:9 (1920x1080): pillarbox places active rect at (240, 0, 1440, 1080).
        assert_eq!(
            scale_cursor_hotspot([0, 0], [0, 0], (32, 32), (1440, 1080), (1920, 1080)),
            (240, 0)
        );
        assert_eq!(
            scale_cursor_hotspot([720, 540], [0, 0], (32, 32), (1440, 1080), (1920, 1080)),
            (960, 540)
        );
        assert_eq!(
            scale_cursor_hotspot([1439, 1079], [0, 0], (32, 32), (1440, 1080), (1920, 1080)),
            (1679, 1079)
        );
    }
}
