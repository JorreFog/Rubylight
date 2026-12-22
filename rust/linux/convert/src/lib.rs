//! Converts captured 32-bit RGB pictures to the YUV layouts video encoders take, on the CPU.
//!
//! One portable kernel does the arithmetic. It is compiled again for AVX2 and AVX-512 and the
//! best one is picked at run time, so every CPU gives the same bytes. A picture is split into
//! bands that a few persistent threads share.
//!
//! Chroma of the 4:2:0 layouts sits between two rows and on the even columns ("left", what
//! H.264, HEVC and AV1 assume without a hint). A source of another size is scaled with its
//! shape kept, and the rest of the picture is black.
mod kernel;
mod pool;
mod scale;

use kernel::{Coefficients, Rows};
use scale::Scaler;

/// `fourcc_code` of `drm_fourcc.h`.
const fn fourcc(name: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    /// A DRM fourcc: X or A, RGB or BGR, 8888 or 2101010. `wl_shm`'s codes 0 and 1 are not
    /// DRM's; translate them first.
    pub fourcc: u32,
    pub width: usize,
    pub height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 8 bits: Y, then interleaved U and V at half size.
    Nv12,
    /// 8 bits: Y, U and V, the last two at half size.
    I420,
    /// 10 bits in the high bits of 16: Y, then interleaved U and V at half size.
    P010,
    /// 10 bits in the low bits of 16: Y, U and V, the last two at half size.
    I010,
    /// 8 bits: Y, U and V at full size.
    I444,
    /// 10 bits in the low bits of 16: Y, U and V at full size.
    I410,
}
impl Format {
    pub fn planes(self) -> usize {
        match self {
            Self::Nv12 | Self::P010 => 2,
            _ => 3,
        }
    }
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::Nv12 | Self::I420 | Self::I444 => 1,
            _ => 2,
        }
    }
    fn subsampled(self) -> bool {
        !matches!(self, Self::I444 | Self::I410)
    }
    fn interleaved(self) -> bool {
        self.planes() == 2
    }
    /// The bytes of a row and the number of rows of `plane`.
    pub fn plane_size(self, plane: usize, width: usize, height: usize) -> (usize, usize) {
        let bytes = self.bytes_per_sample();
        if plane == 0 || !self.subsampled() {
            return (width * bytes, height);
        }
        let samples = width.div_ceil(2) * if self.interleaved() { 2 } else { 1 };
        (samples * bytes, height.div_ceil(2))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub format: Format,
    pub width: usize,
    pub height: usize,
    pub matrix: Matrix,
    pub full_range: bool,
}

pub struct Plane<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The source's pixel format is not one this crate reads.
    Format(u32),
    /// A width or height is 0 or above 16384.
    Size,
    /// The source's bytes end before its last row.
    SourceTooSmall,
    /// The number of planes is not the format's.
    PlaneCount,
    /// A plane's bytes end before its last row, or its stride is shorter than a row.
    PlaneTooSmall(usize),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Format(code) => write!(
                f,
                "pixel format {:?} cannot be converted",
                String::from_utf8_lossy(&code.to_le_bytes())
            ),
            Self::Size => f.write_str("the picture's size is out of range"),
            Self::SourceTooSmall => f.write_str("the captured picture is incomplete"),
            Self::PlaneCount => f.write_str("wrong number of planes"),
            Self::PlaneTooSmall(plane) => write!(f, "plane {plane} is too small"),
        }
    }
}
impl std::error::Error for Error {}

/// Where the red, green and blue bits of a pixel are.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    pub red: u32,
    pub green: u32,
    pub blue: u32,
    pub bits: u32,
}
impl Layout {
    fn of(code: u32) -> Option<Self> {
        let (red, blue, bits) = match &code.to_le_bytes() {
            b"XR24" | b"AR24" => (16, 0, 8),
            b"XB24" | b"AB24" => (0, 16, 8),
            b"XR30" | b"AR30" => (20, 0, 10),
            b"XB30" | b"AB30" => (0, 20, 10),
            _ => return None,
        };
        Some(Self {
            red,
            green: bits,
            blue,
            bits,
        })
    }
}

/// Whether [`Converter::new`] takes sources of this DRM format.
pub fn reads(code: u32) -> bool {
    Layout::of(code).is_some()
}

/// Bytes shared between bands. Every band writes rows of its own.
#[derive(Clone, Copy)]
struct Shared {
    start: *mut u8,
    stride: usize,
}
// SAFETY: `Converter::run` hands disjoint rows of the planes to the threads and waits for all.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

pub struct Converter {
    source: Source,
    layout: Layout,
    target: Target,
    coefficients: Coefficients,
    kernel: kernel::Kernel,
    /// The part of the target the source covers: x, y, width, height.
    inner: [usize; 4],
    scaler: Option<Scaler>,
    pool: pool::Pool,
}

impl Converter {
    /// `threads` counts the calling one, so 1 starts none.
    pub fn new(source: Source, target: Target, threads: usize) -> Result<Self, Error> {
        let layout = Layout::of(source.fourcc).ok_or(Error::Format(source.fourcc))?;
        for side in [source.width, source.height, target.width, target.height] {
            if side == 0 || side > 16384 {
                return Err(Error::Size);
            }
        }
        let inner = fit(&source, &target);
        let scaler = (inner[2] != source.width || inner[3] != source.height)
            .then(|| Scaler::new(source.width, source.height, inner[2], inner[3]));
        Ok(Self {
            source,
            layout,
            target,
            coefficients: Coefficients::new(&target, layout.bits),
            kernel: kernel::best(),
            inner,
            scaler,
            pool: pool::Pool::new(threads.clamp(1, 16)),
        })
    }
    pub fn source(&self) -> Source {
        self.source
    }
    pub fn target(&self) -> Target {
        self.target
    }

    /// Converts one picture. `planes` are in the order [`Format`] documents.
    pub fn run(
        &mut self,
        bytes: &[u8],
        stride: usize,
        planes: &mut [Plane<'_>],
    ) -> Result<(), Error> {
        let Source { width, height, .. } = self.source;
        if stride < width * 4 || bytes.len() < stride * (height - 1) + width * 4 {
            return Err(Error::SourceTooSmall);
        }
        let format = self.target.format;
        if planes.len() != format.planes() {
            return Err(Error::PlaneCount);
        }
        for (at, plane) in planes.iter().enumerate() {
            let (row, rows) = format.plane_size(at, self.target.width, self.target.height);
            if plane.stride < row || plane.data.len() < plane.stride * (rows - 1) + row {
                return Err(Error::PlaneTooSmall(at));
            }
        }
        let shared: Vec<Shared> = planes
            .iter_mut()
            .map(|plane| Shared {
                start: plane.data.as_mut_ptr(),
                stride: plane.stride,
            })
            .collect();

        // Bands hold an even number of rows, so that no two share a row of chroma. More bands
        // than threads: a thread that lost its CPU for a moment then holds up less.
        let threads = self.pool.threads();
        let bands = if threads == 1 { 1 } else { threads * 4 };
        let rows = self.target.height.div_ceil(2).div_ceil(bands).max(8) * 2;
        let bands = self.target.height.div_ceil(rows);
        let this = &*self;
        let shared = &shared[..];
        this.pool.run(bands, &|band| {
            let first = band * rows;
            // SAFETY: the bands are disjoint row ranges of planes checked above to be large
            // enough, and `run` returns only after every band is done.
            unsafe {
                this.band(
                    bytes,
                    stride,
                    shared,
                    first,
                    (first + rows).min(this.target.height),
                )
            }
        });
        Ok(())
    }

    /// # Safety
    /// The planes are as large as the target needs, and no one else uses the rows `first..end`
    /// of the picture meanwhile.
    unsafe fn band(
        &self,
        bytes: &[u8],
        stride: usize,
        planes: &[Shared],
        first: usize,
        end: usize,
    ) {
        let Target {
            format,
            width,
            height,
            ..
        } = self.target;
        let [left, top, inner_width, inner_height] = self.inner;
        let mut rows = Rows::new(width);
        let mut cache = self.scaler.as_ref().map(|scaler| scaler.cache());
        let row_of = |plane: usize, y: usize| {
            let (length, _) = format.plane_size(plane, width, height);
            // SAFETY: `y` is a row of the plane and in this band.
            unsafe {
                std::slice::from_raw_parts_mut(
                    planes[plane].start.add(planes[plane].stride * y),
                    length,
                )
            }
        };
        let mut y = first;
        while y < end {
            for line in 0..2 {
                // The last row of an odd height stands in for the one below it.
                let y = (y + line).min(height - 1);
                let rgb = rows.line(line);
                if y < top || y >= top + inner_height {
                    rgb.clear(0, width);
                    continue;
                }
                rgb.clear(0, left);
                rgb.clear(left + inner_width, width);
                let from = y - top;
                match (&self.scaler, &mut cache) {
                    (Some(scaler), Some(cache)) => (self.kernel.scale)(
                        scaler,
                        cache,
                        bytes,
                        stride,
                        self.layout,
                        from,
                        rgb,
                        left,
                    ),
                    _ => (self.kernel.unpack)(
                        &bytes[stride * from..][..inner_width * 4],
                        self.layout,
                        rgb,
                        left,
                    ),
                }
            }
            for line in 0..2usize.min(end - y) {
                (self.kernel.luma)(
                    rows.line(line),
                    &self.coefficients,
                    format,
                    row_of(0, y + line),
                );
                if !format.subsampled() {
                    for plane in 1..3 {
                        (self.kernel.full_chroma)(
                            rows.line(line),
                            &self.coefficients,
                            format,
                            plane - 1,
                            row_of(plane, y + line),
                        );
                    }
                }
            }
            if format.subsampled() {
                rows.halve(self.kernel);
                if format.interleaved() {
                    (self.kernel.pair)(&rows, &self.coefficients, format, row_of(1, y / 2));
                } else {
                    for plane in 1..3 {
                        (self.kernel.half_chroma)(
                            &rows,
                            &self.coefficients,
                            format,
                            plane - 1,
                            row_of(plane, y / 2),
                        );
                    }
                }
            }
            y += 2;
        }
    }
}

/// The largest centred part of the target with the source's shape, on even pixels.
fn fit(source: &Source, target: &Target) -> [usize; 4] {
    let (sw, sh, tw, th) = (source.width, source.height, target.width, target.height);
    if sw == tw && sh == th {
        return [0, 0, tw, th];
    }
    let even = |value: usize, limit: usize| {
        // Within a pixel or two of the edge the bars would only be a seam.
        if limit - value <= 2 {
            limit
        } else {
            (value & !1).max(2)
        }
    };
    let (w, h) = if sw * th >= tw * sh {
        (tw, even((tw * sh).div_ceil(sw).min(th), th))
    } else {
        (even((th * sw).div_ceil(sh).min(tw), tw), th)
    };
    [((tw - w) / 2) & !1, ((th - h) / 2) & !1, w, h]
}

pub const XRGB8888: u32 = fourcc(b"XR24");
pub const ARGB8888: u32 = fourcc(b"AR24");
pub const XBGR8888: u32 = fourcc(b"XB24");
pub const ABGR8888: u32 = fourcc(b"AB24");
pub const XRGB2101010: u32 = fourcc(b"XR30");
pub const ARGB2101010: u32 = fourcc(b"AR30");
pub const XBGR2101010: u32 = fourcc(b"XB30");
pub const ABGR2101010: u32 = fourcc(b"AB30");

#[cfg(test)]
mod tests;
