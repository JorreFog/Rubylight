//! Draws captured pictures into the encoder's own input, with the pointer and the couch menu
//! where they belong.
use super::{tone::Tone, worker::Job};
use crate::capture::Pixel;
use anyhow::{Context, Result, anyhow};
use butterpollo_media_policy::rtsp::Negotiated;
use rubylight_linux_convert::{self as convert, Converter, Format, Matrix, Source, Target};
use rubylight_linux_encode as native;

pub(super) struct Writer {
    target: Target,
    threads: usize,
    main: Option<Converter>,
    /// For the parts drawn over the picture.
    patch: Option<Converter>,
    tone: Tone,
    /// The part of the picture under the pointer, or a changed copy of all of it.
    scratch: Vec<u8>,
    said: bool,
}
type Planes<'a> = Vec<native::Plane<'a>>;

impl Writer {
    pub fn new(settings: &native::Settings, stream: &Negotiated) -> Self {
        let on_gpu = settings.backend != native::Backend::Software;
        let format = match (settings.yuv444, settings.ten_bit) {
            (true, false) => Format::I444,
            (true, true) => Format::I410,
            (false, false) if settings.interleaved_chroma() => Format::Nv12,
            (false, false) => Format::I420,
            (false, true) if on_gpu => Format::P010,
            (false, true) => Format::I010,
        };
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            target: Target {
                format,
                width: settings.width as usize,
                height: settings.height as usize,
                matrix: match stream.color_matrix() {
                    0 => Matrix::Bt601,
                    2 => Matrix::Bt2020,
                    _ => Matrix::Bt709,
                },
                full_range: stream.full_range(),
            },
            threads: cores.div_ceil(2).min(4),
            main: None,
            patch: None,
            tone: Tone::new(stream),
            scratch: Vec::new(),
            said: false,
        }
    }
    /// The GPU converts what it can read itself; it has no pass for things drawn over it yet.
    pub fn check_gpu(&mut self, job: &Job) {
        if (job.overlay.is_some() || job.image.cursor.is_some()) && !self.said {
            self.said = true;
            tracing::warn!(
                "the couch menu and a separate pointer are not drawn into GPU-encoded pictures yet"
            );
        }
    }
    /// Draws the job's picture into the encoder's planes.
    pub fn write(&mut self, job: &Job, encoder: &mut native::Encoder) -> Result<()> {
        let mut planes = encoder.planes()?;
        let image = &job.image;
        let picture = &image.texture;
        let fourcc = picture.fourcc();
        let size = (image.width, image.height);
        let same_size = (self.target.width, self.target.height)
            == (image.width as usize, image.height as usize);
        let toned = self.tone.needed(image.pixel);
        // A pointer on a picture that is changed or resized goes into a copy first. Otherwise
        // only the blocks under it are done twice.
        let copied = toned || (image.cursor.is_some() && !same_size);
        let done = picture.with_bytes(|bytes, stride| {
            if !copied {
                self.convert(fourcc, size, bytes, stride, &mut planes)?;
                return match &image.cursor {
                    Some(cursor) => self.pointer(cursor, bytes, stride, fourcc, size, &mut planes),
                    None => Ok(()),
                };
            }
            let row = size.0 as usize * 4;
            let mut scratch = std::mem::take(&mut self.scratch);
            scratch.resize(row * size.1 as usize, 0);
            for (to, from) in scratch.chunks_exact_mut(row).zip(bytes.chunks(stride)) {
                to.copy_from_slice(&from[..row]);
            }
            if let Some(cursor) = &image.cursor {
                cursor.draw(&mut scratch, row, size, [0, 0], fourcc);
            }
            let fourcc = if toned {
                self.tone
                    .run(&mut scratch, row, fourcc, image.pixel, job.white_nits)
            } else {
                fourcc
            };
            let result = self.convert(fourcc, size, &scratch, row, &mut planes);
            self.scratch = scratch;
            result
        })?;
        done.context("the capture gives GPU buffers, which this encoder cannot read")??;
        if let Some(overlay) = &job.overlay {
            self.menu(overlay, job.white_nits, &mut planes)?;
        }
        Ok(())
    }
    fn convert(
        &mut self,
        fourcc: u32,
        size: (u32, u32),
        bytes: &[u8],
        stride: usize,
        planes: &mut Planes<'_>,
    ) -> Result<()> {
        let source = Source {
            fourcc,
            width: size.0 as usize,
            height: size.1 as usize,
        };
        let converter = cached(&mut self.main, source, self.target, self.threads)?;
        let mut planes: Vec<_> = planes
            .iter_mut()
            .map(|plane| convert::Plane {
                data: &mut *plane.data,
                stride: plane.stride,
            })
            .collect();
        converter
            .run(bytes, stride, &mut planes)
            .map_err(|error| anyhow!("the picture could not be converted: {error}"))
    }
    /// Converts a packed picture into the part of the planes that starts at `at`, which is even.
    fn draw(
        &mut self,
        fourcc: u32,
        at: [u32; 2],
        size: [u32; 2],
        bytes: &[u8],
        planes: &mut Planes<'_>,
    ) -> Result<()> {
        let source = Source {
            fourcc,
            width: size[0] as usize,
            height: size[1] as usize,
        };
        let target = Target {
            width: source.width,
            height: source.height,
            ..self.target
        };
        let format = target.format;
        let converter = cached(&mut self.patch, source, target, 1)?;
        let mut parts = Vec::with_capacity(planes.len());
        for (index, plane) in planes.iter_mut().enumerate() {
            // The bytes and rows before the part are those of a picture that ends where it
            // starts.
            let (left, above) = format.plane_size(index, at[0] as usize, at[1] as usize);
            let from = above * plane.stride + left;
            parts.push(convert::Plane {
                data: plane
                    .data
                    .get_mut(from..)
                    .context("a part drawn over the picture lies outside it")?,
                stride: plane.stride,
            });
        }
        converter
            .run(bytes, source.width * 4, &mut parts)
            .map_err(|error| anyhow!("a part of the picture could not be converted: {error}"))
    }
    fn pointer(
        &mut self,
        cursor: &crate::cursor::Cursor,
        bytes: &[u8],
        stride: usize,
        fourcc: u32,
        size: (u32, u32),
        planes: &mut Planes<'_>,
    ) -> Result<()> {
        let Some([left, top, right, bottom]) = cursor.covers(size) else {
            return Ok(());
        };
        // Whole blocks of chroma; the stream's size is even.
        let (left, top) = (left & !1, top & !1);
        let (right, bottom) = (
            right.next_multiple_of(2).min(size.0),
            bottom.next_multiple_of(2).min(size.1),
        );
        let part = [right - left, bottom - top];
        let row = part[0] as usize * 4;
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        for y in top..bottom {
            let from = y as usize * stride + left as usize * 4;
            scratch.extend_from_slice(&bytes[from..from + row]);
        }
        cursor.draw(&mut scratch, row, (part[0], part[1]), [left, top], fourcc);
        let result = self.draw(fourcc, [left, top], part, &scratch, planes);
        self.scratch = scratch;
        result
    }
    /// The couch menu's panel, in the stream's own pixels.
    fn menu(
        &mut self,
        overlay: &crate::overlay::Overlay,
        white_nits: f32,
        planes: &mut Planes<'_>,
    ) -> Result<()> {
        overlay.validate([self.target.width as u32, self.target.height as u32])?;
        let (scale, [width, height]) = (overlay.scale as usize, overlay.size);
        let across = width as usize / scale * 4;
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        for line in overlay.rgba.chunks_exact(across.max(4)) {
            let start = scratch.len();
            for pixel in line.as_chunks::<4>().0 {
                for _ in 0..scale {
                    scratch.extend_from_slice(pixel);
                }
            }
            let end = scratch.len();
            for _ in 1..scale {
                scratch.extend_from_within(start..end);
            }
        }
        scratch.resize(width as usize * height as usize * 4, 0);
        let mut fourcc = convert::XBGR8888;
        if self.tone.needed(Pixel::Bgra8) {
            let row = width as usize * 4;
            fourcc = self
                .tone
                .run(&mut scratch, row, fourcc, Pixel::Bgra8, white_nits);
        }
        let result = self.draw(fourcc, overlay.origin, overlay.size, &scratch, planes);
        self.scratch = scratch;
        result
    }
}
fn cached(
    kept: &mut Option<Converter>,
    source: Source,
    target: Target,
    threads: usize,
) -> Result<&mut Converter> {
    if kept
        .as_ref()
        .is_none_or(|old| old.source() != source || old.target() != target)
    {
        *kept = None;
        let made = Converter::new(source, target, threads)
            .map_err(|error| anyhow!("the picture's format cannot be converted: {error}"))?;
        *kept = Some(made);
    }
    kept.as_mut().context("no converter")
}
