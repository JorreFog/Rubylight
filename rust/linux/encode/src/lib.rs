//! Video encoders for a low-latency stream on Linux.
//!
//! H.264 on the CPU uses libx264 directly: it hands over each slice as soon as it is done,
//! changes its bitrate in place and leaves lost pictures out as references. Everything else
//! goes through FFmpeg's libavcodec: VA-API (AMD, Intel), NVENC, Vulkan and Quick Sync, and
//! x265 and libaom on the CPU.
//!
//! One picture goes in and its bitstream comes out before the call returns; no encoder here
//! may hold pictures back. Which encoder a stream uses is the caller's decision: a failure to
//! open is an error, never a switch to another one.
#![cfg(target_os = "linux")]

pub mod audio;
mod ffi;
#[cfg(test)]
mod tests;

use std::{
    ffi::{CStr, CString, c_char, c_void},
    fmt, ptr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// libx264, x265 or libaom.
    Software,
    Vaapi,
    Nvenc,
    Vulkan,
    Qsv,
}
/// Colour as ITU-T H.273 numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}
impl Colour {
    pub const BT709: Self = Self::limited(1, 1, 1);
    pub const BT601: Self = Self::limited(6, 6, 6);
    pub const BT2020_PQ: Self = Self::limited(9, 16, 9);
    pub const BT2020_HLG: Self = Self::limited(9, 18, 9);
    const fn limited(primaries: u8, transfer: u8, matrix: u8) -> Self {
        Self {
            primaries,
            transfer,
            matrix,
            full_range: false,
        }
    }
}
/// HDR10 static metadata in the units the bitstream has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hdr {
    /// Red, green, blue, in 0.00002.
    pub primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    /// In 0.0001 nits.
    pub max_luminance: u32,
    pub min_luminance: u32,
    pub max_cll: u16,
    pub max_fall: u16,
}
/// NVENC's choices between time and quality, as the numbers of its interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nvenc {
    /// 0: one pass, 1: a first one at a quarter of the size, 2: at the full size. Not for AV1.
    pub multipass: u32,
    /// 0: the driver decides, 1: split over the GPU's encoders, 2 to 4: into so many strips,
    /// 15: never.
    pub split: u32,
}
impl Default for Nvenc {
    fn default() -> Self {
        Self {
            multipass: 1,
            split: 0,
        }
    }
}
#[derive(Clone, Debug)]
pub struct Settings {
    pub backend: Backend,
    pub codec: Codec,
    /// The GPU's render node, such as `/dev/dri/renderD128`.
    pub device: Option<String>,
    pub width: u32,
    pub height: u32,
    /// The rate as a fraction.
    pub fps: (u32, u32),
    pub bitrate_kbps: u32,
    /// How much one burst may take: about one frame's share for low latency.
    pub vbv_kbits: u32,
    /// The fewest slices the client asked for.
    pub slices: u32,
    /// For the encoders on the CPU.
    pub threads: u32,
    /// How many pictures the client keeps.
    pub references: u32,
    pub ten_bit: bool,
    pub yuv444: bool,
    /// One packet per picture, even where slices could go out earlier.
    pub whole_frames: bool,
    pub colour: Colour,
    pub hdr: Option<Hdr>,
    pub preset: Option<String>,
    pub nvenc: Nvenc,
    /// `key=value:key=value`, set last.
    pub options: Option<String>,
}
impl Settings {
    /// What the encoder takes from memory: luma plus one plane of pairs, or three planes.
    /// Samples of 10 bits are in the low bits, except on the GPU's P010.
    pub fn interleaved_chroma(&self) -> bool {
        !self.yuv444 && !(self.backend == Backend::Software && self.codec != Codec::H264)
    }
    /// FFmpeg's name of the encoder.
    pub fn encoder_name(&self) -> &'static str {
        match (self.backend, self.codec) {
            (Backend::Software, Codec::H264) => "libx264",
            (Backend::Software, Codec::Hevc) => "libx265",
            (Backend::Software, Codec::Av1) => "libaom-av1",
            (Backend::Vaapi, Codec::H264) => "h264_vaapi",
            (Backend::Vaapi, Codec::Hevc) => "hevc_vaapi",
            (Backend::Vaapi, Codec::Av1) => "av1_vaapi",
            (Backend::Nvenc, Codec::H264) => "h264_nvenc",
            (Backend::Nvenc, Codec::Hevc) => "hevc_nvenc",
            (Backend::Nvenc, Codec::Av1) => "av1_nvenc",
            (Backend::Vulkan, Codec::H264) => "h264_vulkan",
            (Backend::Vulkan, Codec::Hevc) => "hevc_vulkan",
            (Backend::Vulkan, Codec::Av1) => "av1_vulkan",
            (Backend::Qsv, Codec::H264) => "h264_qsv",
            (Backend::Qsv, Codec::Hevc) => "hevc_qsv",
            (Backend::Qsv, Codec::Av1) => "av1_qsv",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

/// A plane of the encoder's own input picture.
pub struct Plane<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
}
/// A picture in GPU memory. The descriptors stay the caller's.
#[derive(Clone, Debug)]
pub struct DmaBuf {
    pub planes: Vec<DmaBufPlane>,
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub modifier: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct DmaBufPlane {
    pub fd: std::os::fd::RawFd,
    pub offset: u32,
    pub stride: u32,
}
/// A piece of a picture's bitstream: slices in order, or all of it.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub data: &'a [u8],
    pub last: bool,
    pub keyframe: bool,
}

enum Inner {
    X264(ptr::NonNull<ffi::X264>),
    Av(ptr::NonNull<ffi::Av>),
}
pub struct Encoder {
    inner: Inner,
    height: usize,
    yuv444: bool,
    /// The next picture must be a keyframe.
    restart: bool,
    refused: bool,
}
// SAFETY: neither library ties an encoder to a thread, and `&mut self` keeps calls apart.
unsafe impl Send for Encoder {}

const ROOM: usize = 512;
fn text(error: &[c_char; ROOM]) -> Error {
    // SAFETY: snprintf ends the text, and it is all zeros before.
    let text = unsafe { CStr::from_ptr(error.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Error(if text.is_empty() {
        "out of memory".into()
    } else {
        text
    })
}

/// Calls a Rust closure from the encoder's threads, one at a time.
struct Sink<'a> {
    emit: &'a mut (dyn FnMut(Packet<'_>) + Send),
    panic: Option<Box<dyn std::any::Any + Send>>,
}
unsafe extern "C" fn emit(context: *mut c_void, piece: *const ffi::Piece) {
    // SAFETY: `encode` passes its sink and waits; the C side calls under a lock.
    let (sink, piece) = unsafe { (&mut *context.cast::<Sink<'_>>(), &*piece) };
    if sink.panic.is_some() {
        return;
    }
    let packet = Packet {
        // SAFETY: valid for the length of the call.
        data: unsafe { std::slice::from_raw_parts(piece.data, piece.size) },
        last: piece.last != 0,
        keyframe: piece.keyframe != 0,
    };
    let call = std::panic::AssertUnwindSafe(|| (sink.emit)(packet));
    if let Err(panic) = std::panic::catch_unwind(call) {
        sink.panic = Some(panic);
    }
}

/// Opens what NVENC needs to take GPU buffers from the render node `device`, and keeps it for the
/// process. The first time takes about 0.3 s, which the first picture would take otherwise.
pub fn prepare_nvenc(device: Option<&str>) -> Result<(), Error> {
    let device = device
        .map(CString::new)
        .transpose()
        .map_err(|_| Error("a setting contains a zero byte".into()))?;
    let mut error = [0; ROOM];
    let pointer = device.as_ref().map_or(ptr::null(), |t| t.as_ptr());
    // SAFETY: the string lives through the call, which copies what it keeps.
    match unsafe { ffi::rl_av_prepare(pointer, error.as_mut_ptr(), ROOM) } {
        0.. => Ok(()),
        _ => Err(text(&error)),
    }
}

impl Encoder {
    /// Starts the encoder, or on a GPU its device: with GPU buffers the encoder itself starts
    /// with the first one.
    pub fn open(settings: &Settings) -> Result<Self, Error> {
        let s = settings;
        let odd = !s.yuv444 && !(s.width.is_multiple_of(2) && s.height.is_multiple_of(2));
        if s.width == 0 || s.height == 0 || s.width > 16384 || s.height > 16384 || odd {
            return Err(Error(format!("{}x{} cannot be encoded", s.width, s.height)));
        }
        if s.fps.0 == 0 || s.fps.1 == 0 || s.bitrate_kbps == 0 || s.vbv_kbits == 0 {
            return Err(Error("the rate and the bitrate must not be 0".into()));
        }
        let c = |value: Option<&str>| {
            value
                .map(CString::new)
                .transpose()
                .map_err(|_| Error("a setting contains a zero byte".into()))
        };
        let codec = c(Some(s.encoder_name()))?;
        let device = c(s.device.as_deref())?;
        let software_h264 = s.backend == Backend::Software && s.codec == Codec::H264;
        let preset = c(s.preset.as_deref().or(software_h264.then_some("superfast")))?;
        let options = c(s.options.as_deref())?;
        let pointer = |text: &Option<CString>| text.as_ref().map_or(ptr::null(), |t| t.as_ptr());
        let int = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        let hdr = s.hdr.unwrap_or(Hdr {
            primaries: [[0; 2]; 3],
            white_point: [0; 2],
            max_luminance: 0,
            min_luminance: 0,
            max_cll: 0,
            max_fall: 0,
        });
        let raw = ffi::Settings {
            codec: pointer(&codec),
            device: pointer(&device),
            preset: pointer(&preset),
            options: pointer(&options),
            width: int(s.width),
            height: int(s.height),
            fps_num: int(s.fps.0),
            fps_den: int(s.fps.1),
            // Both are multiplied by 1000 into 32 bits on the way.
            bitrate_kbps: int(s.bitrate_kbps.min(2_000_000)),
            vbv_kbits: int(s.vbv_kbits.min(2_000_000)),
            slices: int(s.slices.clamp(1, 32)),
            threads: int(s.threads.clamp(1, 32)),
            references: int(s.references.clamp(1, 16)),
            ten_bit: s.ten_bit.into(),
            yuv444: s.yuv444.into(),
            whole_frames: s.whole_frames.into(),
            multipass: int(s.nvenc.multipass),
            split: int(s.nvenc.split),
            primaries: s.colour.primaries.into(),
            transfer: s.colour.transfer.into(),
            matrix: s.colour.matrix.into(),
            full_range: s.colour.full_range.into(),
            hdr: s.hdr.is_some().into(),
            display_primaries: hdr.primaries,
            white_point: hdr.white_point,
            max_luminance: hdr.max_luminance,
            min_luminance: hdr.min_luminance,
            max_cll: hdr.max_cll,
            max_fall: hdr.max_fall,
        };
        let mut error = [0; ROOM];
        // SAFETY: the strings live through the call, and the C side copies what it keeps.
        let inner = unsafe {
            if software_h264 {
                ptr::NonNull::new(ffi::rl_x264_open(&raw, error.as_mut_ptr(), ROOM))
                    .map(Inner::X264)
            } else {
                ptr::NonNull::new(ffi::rl_av_open(&raw, error.as_mut_ptr(), ROOM)).map(Inner::Av)
            }
        };
        Ok(Self {
            inner: inner.ok_or_else(|| text(&error))?,
            height: s.height as usize,
            yuv444: s.yuv444,
            restart: true,
            refused: false,
        })
    }

    /// The input picture to draw into before [`Self::encode`]. Its content is undefined.
    pub fn planes(&mut self) -> Result<Vec<Plane<'_>>, Error> {
        let mut raw = [ffi::Plane {
            data: ptr::null_mut(),
            stride: 0,
        }; 3];
        let mut error = [0; ROOM];
        // SAFETY: room for three planes.
        let count = unsafe {
            match &self.inner {
                Inner::X264(e) => ffi::rl_x264_planes(e.as_ptr(), raw.as_mut_ptr()),
                Inner::Av(e) => {
                    ffi::rl_av_planes(e.as_ptr(), raw.as_mut_ptr(), error.as_mut_ptr(), ROOM)
                }
            }
        };
        let Ok(count) = usize::try_from(count) else {
            return Err(text(&error));
        };
        let (height, yuv444) = (self.height, self.yuv444);
        Ok(raw[..count]
            .iter()
            .enumerate()
            .map(|(i, plane)| {
                let rows = if i == 0 || yuv444 { height } else { height / 2 };
                let stride = plane.stride as usize;
                Plane {
                    // SAFETY: the plane has these rows, apart from the others, until the next
                    // call, which the borrow of `self` holds off.
                    data: unsafe { std::slice::from_raw_parts_mut(plane.data, stride * rows) },
                    stride,
                }
            })
            .collect())
    }

    /// Encodes what was drawn into [`Self::planes`]. `number` grows with every picture.
    /// `emit` may run on the encoder's threads, but never twice at once and not after this
    /// returns. Returns whether the picture became a keyframe.
    pub fn encode(
        &mut self,
        number: i64,
        keyframe: bool,
        emit: &mut (dyn FnMut(Packet<'_>) + Send),
    ) -> Result<bool, Error> {
        self.run(None, number, keyframe, emit)
    }
    /// Encodes a GPU buffer, scaled and converted on the GPU.
    pub fn encode_dmabuf(
        &mut self,
        image: &DmaBuf,
        number: i64,
        keyframe: bool,
        emit: &mut (dyn FnMut(Packet<'_>) + Send),
    ) -> Result<bool, Error> {
        if image.planes.is_empty() || image.planes.len() > 4 {
            return Err(Error("a GPU buffer has 1 to 4 planes".into()));
        }
        let mut raw = ffi::DmaBuf {
            planes: image.planes.len() as i32,
            fds: [-1; 4],
            offsets: [0; 4],
            strides: [0; 4],
            fourcc: image.fourcc,
            width: image.width,
            height: image.height,
            modifier: image.modifier,
        };
        for (i, plane) in image.planes.iter().enumerate() {
            raw.fds[i] = plane.fd;
            raw.offsets[i] = plane.offset;
            raw.strides[i] = plane.stride;
        }
        self.run(Some(&raw), number, keyframe, emit)
    }

    fn run(
        &mut self,
        image: Option<&ffi::DmaBuf>,
        number: i64,
        keyframe: bool,
        output: &mut (dyn FnMut(Packet<'_>) + Send),
    ) -> Result<bool, Error> {
        let keyframe = i32::from(keyframe || self.restart);
        let mut sink = Sink {
            emit: output,
            panic: None,
        };
        let context = ptr::from_mut(&mut sink).cast();
        let mut error = [0; ROOM];
        // SAFETY: the sink outlives the call, and the C side keeps nothing of it.
        let result = unsafe {
            match (&self.inner, image) {
                (Inner::X264(_), Some(_)) => {
                    return Err(Error("libx264 takes pictures from memory".into()));
                }
                (Inner::X264(e), None) => {
                    ffi::rl_x264_encode(e.as_ptr(), number, keyframe, emit, context)
                }
                (Inner::Av(e), image) => ffi::rl_av_encode(
                    e.as_ptr(),
                    image.map_or(ptr::null(), ptr::from_ref),
                    number,
                    keyframe,
                    emit,
                    context,
                    error.as_mut_ptr(),
                    ROOM,
                ),
            }
        };
        if let Some(panic) = sink.panic {
            std::panic::resume_unwind(panic);
        }
        // After an error nobody knows what the client got.
        self.restart = result < 0;
        self.refused = result == ffi::REFUSED;
        match (&self.inner, result) {
            (Inner::X264(_), ..0) => Err(Error("libx264 failed to encode a picture".into())),
            (Inner::Av(_), ..0) => Err(text(&error)),
            _ => Ok(result != 0),
        }
    }

    /// Whether the last picture failed because this GPU cannot read its buffer, and not for a
    /// reason that may pass.
    pub fn refused_buffer(&self) -> bool {
        self.refused
    }

    /// From the next picture on. Encoders that cannot change it start again, with a keyframe.
    pub fn set_bitrate(&mut self, kbps: u32, vbv_kbits: u32) -> Result<(), Error> {
        self.change_bitrate(kbps, vbv_kbits, false)
    }

    /// Whether [`Self::follow_bitrate`] needs no keyframe. With pictures from the GPU it is
    /// known after the first one.
    pub fn follows_bitrate(&self) -> bool {
        match &self.inner {
            Inner::X264(_) => true,
            // SAFETY: a plain call on a live encoder.
            Inner::Av(e) => unsafe { ffi::rl_av_follows(e.as_ptr()) != 0 },
        }
    }

    /// As [`Self::set_bitrate`], and without a keyframe where [`Self::follows_bitrate`].
    pub fn follow_bitrate(&mut self, kbps: u32, vbv_kbits: u32) -> Result<(), Error> {
        self.change_bitrate(kbps, vbv_kbits, true)
    }

    fn change_bitrate(&mut self, kbps: u32, vbv_kbits: u32, follow: bool) -> Result<(), Error> {
        let [kbps, vbv] = [kbps, vbv_kbits].map(|v| v.clamp(1, 2_000_000) as i32);
        let mut error = [0; ROOM];
        // SAFETY: plain calls on a live encoder.
        unsafe {
            match &self.inner {
                Inner::X264(e) if ffi::rl_x264_bitrate(e.as_ptr(), kbps, vbv) < 0 => {
                    Err(Error("libx264 refused the bitrate".into()))
                }
                Inner::X264(_) => Ok(()),
                Inner::Av(e) => {
                    match ffi::rl_av_bitrate(
                        e.as_ptr(),
                        kbps,
                        vbv,
                        follow.into(),
                        error.as_mut_ptr(),
                        ROOM,
                    ) {
                        ..0 => Err(text(&error)),
                        started => {
                            self.restart |= started != 0;
                            Ok(())
                        }
                    }
                }
            }
        }
    }

    /// Whether the encoder can go on without the pictures from number `from` to the newest one.
    /// False: ask for a keyframe instead.
    pub fn invalidate(&mut self, from: i64) -> bool {
        match &self.inner {
            // SAFETY: not during an encode, as `&mut self` shows.
            Inner::X264(e) => unsafe { ffi::rl_x264_invalidate(e.as_ptr(), from) >= 0 },
            Inner::Av(_) => false,
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once.
        unsafe {
            match &self.inner {
                Inner::X264(e) => ffi::rl_x264_close(e.as_ptr()),
                Inner::Av(e) => ffi::rl_av_close(e.as_ptr()),
            }
        }
    }
}
