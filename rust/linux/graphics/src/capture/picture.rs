//! Captured pictures: in the memory of the display driver or the compositor, or in ours.
use super::{Device, route::Maker, source::Frame};
use crate::cursor::Cursor;
use anyhow::{Context, Result, ensure};
use rubylight_linux_convert as convert;
use rubylight_linux_encode as encode;
use rubylight_linux_vdisplay as vdisplay;
use std::{os::fd::AsRawFd, sync::Arc, time::Instant};

/// What the numbers of a picture mean.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pixel {
    /// sRGB, in whatever layout the picture has.
    Bgra8,
    RgbaF16,
    /// BT.2020 with the PQ curve.
    Rgba10Pq,
}
/// A picture on the CPU: BGRA, or RGBA with 10 bits a colour for PQ.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bytes: Vec<u8>,
    pub captured: Instant,
    pub pixel: Pixel,
}

enum Memory {
    Compositor(Frame),
    Driver {
        frame: vdisplay::Frame,
        /// Rows and columns before the shown part.
        offset: (u32, u32),
    },
    Own {
        bytes: Vec<u8>,
        stride: usize,
        fourcc: u32,
    },
}
/// The memory of one picture. It goes back to where it came from when the last user drops it.
pub struct Picture {
    memory: Memory,
    width: u32,
    height: u32,
}
impl Picture {
    pub(super) fn compositor(frame: Frame) -> Self {
        Self {
            width: frame.width(),
            height: frame.height(),
            memory: Memory::Compositor(frame),
        }
    }
    pub(super) fn driver(frame: vdisplay::Frame) -> Self {
        let info = frame.info();
        // Whole pixels of 16.16 numbers.
        let [x, y, width, height] = info.source.map(|side| side >> 16);
        let inside = width > 0
            && height > 0
            && x.checked_add(width).is_some_and(|end| end <= info.width)
            && y.checked_add(height).is_some_and(|end| end <= info.height);
        let ((x, y), (width, height)) = if inside {
            ((x, y), (width, height))
        } else {
            ((0, 0), (info.width, info.height))
        };
        Self {
            memory: Memory::Driver {
                frame,
                offset: (x, y),
            },
            width,
            height,
        }
    }
    fn own(width: u32, height: u32, stride: usize, fourcc: u32, bytes: Vec<u8>) -> Self {
        Self {
            memory: Memory::Own {
                bytes,
                stride,
                fourcc,
            },
            width,
            height,
        }
    }
    pub fn fourcc(&self) -> u32 {
        match &self.memory {
            Memory::Compositor(frame) => frame.fourcc(),
            Memory::Driver { frame, .. } => frame.info().fourcc,
            Memory::Own { fourcc, .. } => *fourcc,
        }
    }
    /// Calls `read` with the picture's bytes and stride; `None` when only a GPU can read it.
    pub fn with_bytes<R>(&self, read: impl FnOnce(&[u8], usize) -> R) -> Result<Option<R>> {
        Ok(match &self.memory {
            Memory::Compositor(frame) => frame
                .bytes()
                .map(|bytes| read(bytes, frame.stride() as usize)),
            Memory::Driver { frame, offset } => {
                let image = frame
                    .map()
                    .context("the display's picture cannot be read")?;
                let start = offset.1 as usize * image.stride() + offset.0 as usize * 4;
                Some(read(&image.bytes()[start..], image.stride()))
            }
            Memory::Own { bytes, stride, .. } => Some(read(bytes, *stride)),
        })
    }
    /// Whose buffer it is, to tell whether a GPU imports such ones. `None`: memory.
    pub(crate) fn maker(&self) -> Option<Maker> {
        self.on_gpu().then_some(match self.memory {
            Memory::Driver { .. } => Maker::Display,
            _ => Maker::Capture,
        })
    }
    /// Whether an encoder on the GPU can take the picture's buffer: not when only a part of it
    /// is shown, since encoders read buffers from their first pixel.
    pub(crate) fn on_gpu(&self) -> bool {
        match &self.memory {
            Memory::Compositor(frame) => frame.on_gpu(),
            Memory::Driver { offset, .. } => *offset == (0, 0),
            Memory::Own { .. } => false,
        }
    }
    /// Whether the CPU can read the picture.
    pub(crate) fn readable(&self) -> bool {
        match &self.memory {
            Memory::Compositor(frame) => frame.bytes().is_some(),
            // Linear, or a driver that does not say.
            Memory::Driver { frame, .. } => frame.info().modifier.is_none_or(|kind| kind == 0),
            Memory::Own { .. } => true,
        }
    }
    /// The picture as a GPU buffer. The descriptors live as long as it does.
    pub(crate) fn dmabuf(&self) -> Result<Option<encode::DmaBuf>> {
        let plane = |fd: i32, offset: u32, stride: u32| encode::DmaBufPlane { fd, offset, stride };
        Ok(match &self.memory {
            Memory::Compositor(frame) => frame.dmabuf().map(|planes| encode::DmaBuf {
                planes: planes
                    .into_iter()
                    .map(|(fd, offset, stride)| plane(fd, offset, stride))
                    .collect(),
                fourcc: frame.fourcc(),
                width: frame.width(),
                height: frame.height(),
                modifier: frame.modifier(),
            }),
            Memory::Driver { frame, .. } => {
                if !self.on_gpu() {
                    return Ok(None);
                }
                let info = frame.info();
                frame.wait_rendered(Some(std::time::Duration::from_millis(100)))?;
                let fds = frame.dmabuf()?;
                Some(encode::DmaBuf {
                    planes: info
                        .planes
                        .iter()
                        .enumerate()
                        .filter_map(|(index, layout)| {
                            let fd = fds.get(index).or_else(|| fds.first())?;
                            Some(plane(fd.as_raw_fd(), layout.offset, layout.stride))
                        })
                        .collect(),
                    fourcc: info.fourcc,
                    width: self.width,
                    height: self.height,
                    modifier: info.modifier.unwrap_or(0),
                })
            }
            Memory::Own { .. } => None,
        })
    }
}

/// One captured picture, shared with every stream that shows it.
#[derive(Clone)]
pub struct GpuImage {
    pub(crate) cursor: Option<Cursor>,
    /// Whether the pointer is left out of the picture and given beside it.
    pub(crate) separated_cursor: bool,
    pub width: u32,
    pub height: u32,
    pub pixel: Pixel,
    /// When the display showed it.
    pub captured: Instant,
    /// When this process learned of it.
    pub detected: Instant,
    /// The source's own stamp, for diagnostics.
    pub wgc_stamp: Option<Instant>,
    pub acquired: Instant,
    /// When the capture gave it to the stream.
    pub published: Instant,
    pub gpu: Device,
    pub texture: Arc<Picture>,
    pub focus: Option<bool>,
    /// The publication that first showed this content; 0 when unset.
    pub origin: u64,
    /// False when only the pointer changed.
    pub desktop_updated: bool,
}
/// A shown pointer beside a picture.
pub struct PointerShape<'a> {
    pub width: u32,
    pub height: u32,
    pub position: [i32; 2],
    pub hotspot: [i32; 2],
    /// Alpha as Windows' masked shapes have it; never here.
    pub logic: bool,
    pub sdr_white_nits: Option<f32>,
    pub pixels: &'a Arc<[u8]>,
}
impl GpuImage {
    pub(super) fn new(gpu: Device, picture: Picture, pixel: Pixel) -> Self {
        let now = Instant::now();
        Self {
            cursor: None,
            separated_cursor: false,
            width: picture.width,
            height: picture.height,
            pixel,
            captured: now,
            detected: now,
            wgc_stamp: None,
            acquired: now,
            published: now,
            gpu,
            texture: Arc::new(picture),
            focus: None,
            origin: 0,
            desktop_updated: true,
        }
    }
    pub fn cursor_separated(&self) -> bool {
        self.separated_cursor
    }
    pub fn pointer(&self) -> Option<PointerShape<'_>> {
        self.cursor.as_ref().map(Cursor::shape)
    }
    /// Takes `source`'s times, pointer and identity, for a picture made from it.
    pub fn inherit(&mut self, source: &GpuImage) {
        let (gpu, texture) = (self.gpu.clone(), self.texture.clone());
        let (width, height, pixel) = (self.width, self.height, self.pixel);
        *self = Self {
            gpu,
            texture,
            width,
            height,
            pixel,
            ..source.clone()
        };
    }
    pub fn clear_cursor_sdr_white(&mut self) {
        if let Some(cursor) = &mut self.cursor {
            cursor.sdr_white_nits = None;
        }
    }
    /// For a device that draws the pointer itself.
    pub fn leave_pointer_out(&mut self) {
        self.cursor = None;
    }
    pub fn clone_for_encode(&self, captured: Option<Instant>, keep_pointer: bool) -> Self {
        let mut clone = self.clone();
        clone.captured = captured.unwrap_or(self.captured);
        if !keep_pointer {
            clone.cursor = None;
        }
        clone
    }
    /// A copy on the CPU with the pointer drawn in.
    pub fn readback(&self) -> Result<Image> {
        let fourcc = self.texture.fourcc();
        let (width, height) = (self.width as usize, self.height as usize);
        let stride = width * 4;
        let mut bytes = self
            .texture
            .with_bytes(|from, from_stride| {
                let mut bytes = Vec::with_capacity(stride * height);
                for row in from.chunks(from_stride).take(height) {
                    bytes.extend_from_slice(&row[..stride]);
                }
                bytes
            })?
            .context(
                "the picture is in GPU memory; capture with the software encoder to read it",
            )?;
        if let Some(cursor) = &self.cursor {
            cursor.draw(
                &mut bytes,
                stride,
                (self.width, self.height),
                [0, 0],
                fourcc,
            );
        }
        let ten_bit = self.pixel == Pixel::Rgba10Pq;
        for pixel in bytes.as_chunks_mut::<4>().0 {
            let value = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
            pixel.copy_from_slice(&repack(value, fourcc, ten_bit).to_le_bytes());
        }
        Ok(Image {
            width: self.width,
            height: self.height,
            stride,
            bytes,
            captured: self.captured,
            pixel: self.pixel,
        })
    }
    /// The picture `image` as a captured one.
    pub fn upload(gpu: &Device, image: &Image) -> Result<Self> {
        let (width, height) = (image.width as usize, image.height as usize);
        let fourcc = match image.pixel {
            Pixel::Bgra8 => convert::XRGB8888,
            Pixel::Rgba10Pq => convert::XBGR2101010,
            Pixel::RgbaF16 => anyhow::bail!("half-float pictures only exist on Windows"),
        };
        let needed = image.stride.checked_mul(height);
        ensure!(
            width > 0
                && height > 0
                && width.checked_mul(4).is_some_and(|row| image.stride >= row)
                && needed.is_some_and(|needed| image.bytes.len() >= needed),
            "invalid picture"
        );
        let picture = Picture::own(
            image.width,
            image.height,
            image.stride,
            fourcc,
            image.bytes.clone(),
        );
        let mut uploaded = Self::new(gpu.clone(), picture, image.pixel);
        uploaded.captured = image.captured;
        uploaded.detected = image.captured;
        Ok(uploaded)
    }
}

/// A pixel of the layout `fourcc` as opaque BGRA, or as RGBA with 10 bits a colour.
fn repack(value: u32, fourcc: u32, ten_bit: bool) -> u32 {
    let ten = matches!(
        fourcc,
        convert::XRGB2101010 | convert::ARGB2101010 | convert::XBGR2101010 | convert::ABGR2101010
    );
    let red_first = matches!(
        fourcc,
        convert::XBGR8888 | convert::ABGR8888 | convert::XBGR2101010 | convert::ABGR2101010
    );
    let (bits, mask) = if ten { (10, 0x3ff) } else { (8, 0xff) };
    let (low, middle, high) = (
        value & mask,
        value >> bits & mask,
        value >> (2 * bits) & mask,
    );
    let (red, blue) = if red_first { (low, high) } else { (high, low) };
    let depth = |value: u32| match (ten, ten_bit) {
        (true, false) => value >> 2,
        (false, true) => value << 2 | value >> 6,
        _ => value,
    };
    let (red, green, blue) = (depth(red), depth(middle), depth(blue));
    if ten_bit {
        3 << 30 | blue << 20 | green << 10 | red
    } else {
        0xff << 24 | red << 16 | green << 8 | blue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_become_bgra() {
        assert_eq!(repack(0x0012_3456, convert::XRGB8888, false), 0xff12_3456);
        assert_eq!(repack(0x0056_3412, convert::XBGR8888, false), 0xff12_3456);
        let ten = 0x3ff << 20 | 0x200 << 10;
        assert_eq!(repack(ten, convert::XRGB2101010, false), 0xffff_8000);
        assert_eq!(
            repack(ten, convert::XRGB2101010, true),
            3 << 30 | 0x200 << 10 | 0x3ff
        );
    }
}
