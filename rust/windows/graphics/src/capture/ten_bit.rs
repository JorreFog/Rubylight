//! Recognises 10-bit colours that arrive in a picture labelled 8-bit (#196).
//!
//! With **10-Bit Pixel Format** on in AMD Software, the Radeon driver can fill
//! a virtual display's `B8G8R8A8_UNORM` surface with `R10G10B10A2_UNORM`
//! pixels. The label does not change, so every conversion reads the wrong bits
//! and the stream shows rainbow bands. No documented driver call is known to
//! report that switch, but the pixels themselves show it:
//!
//! - The top byte, a desktop's constant opaque alpha, holds two alpha bits and
//!   the upper six bits of blue. Its two highest bits stay the same while the
//!   rest changes with the picture.
//! - Windows composes an SDR desktop from 8-bit colours, so each 10-bit field
//!   is the 10-bit form of an 8-bit value.
//!
//! [`TenBitCheck`] copies a thousand pixels of a picture after it went to the
//! streams, and maps the copy with a later picture without waiting. Two readings
//! that agree, a second apart, settle it and the check stops. A driver frame
//! that compute reads in place goes back only behind the copy, on the graphics
//! queue a game keeps busy, so pictures too plain to tell are tried ever more
//! rarely.

use super::{GpuImage, Pixel};
use anyhow::{Context, Result};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};

/// One sample: `ROWS` short runs spread over the picture.
const COLUMNS: u32 = 16;
const ROWS: u32 = 64;
/// Between two readings; doubled after each one that says nothing.
const SAMPLE_EVERY: Duration = Duration::from_secs(1);
const MOST_DOUBLINGS: u32 = 10;
/// Different colours a sample needs before it says anything.
const COLOURS: usize = 24;
/// What the stream card says when the check finds them.
pub const TEN_BIT_WARNING: &str = "The picture's colours are wrong: the Radeon driver puts 10-bit colours into an 8-bit picture. Open AMD Software > Gaming > Graphics > Advanced, turn 10-Bit Pixel Format off and restart Windows. Until then, set Capture method to Desktop Duplication.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    /// Too few colours, or 10-bit content no 8-bit desktop explains.
    Unclear,
    EightBit,
    TenBit,
}

/// Whether a 10-bit field is the 10-bit form of some 8-bit value, rounded or
/// with its upper bits repeated.
fn from_eight_bits(field: u32) -> bool {
    let value = (field * 255 + 511) / 1023;
    field == (value * 1023 + 127) / 255 || field == (value << 2 | value >> 6)
}

/// Read a sample of `B8G8R8A8` words.
fn read(mut pixels: Vec<u32>) -> Reading {
    pixels.sort_unstable();
    pixels.dedup();
    if pixels.len() < COLOURS {
        return Reading::Unclear;
    }
    // Sorted, so the first and last pixel hold the lowest and highest top byte.
    // A desktop has one alpha, opaque or unset; 10-bit pixels would need the
    // same extreme blue everywhere for that.
    let (lowest, highest) = (pixels[0] >> 24, pixels[pixels.len() - 1] >> 24);
    if lowest >> 6 != highest >> 6 || (lowest == highest && matches!(lowest, 0 | 0xFF)) {
        return Reading::EightBit;
    }
    // Greys read as 10-bit fields can fit by chance; 10-bit pixels rarely look grey.
    pixels.retain(|p| {
        let channels = [p & 0xFF, p >> 8 & 0xFF, p >> 16 & 0xFF];
        channels.iter().max().unwrap() - channels.iter().min().unwrap() >= 32
    });
    let mut tops: Vec<_> = pixels.iter().map(|p| p >> 24).collect();
    tops.dedup();
    let fits = pixels
        .iter()
        .filter(|p| {
            [0, 10, 20]
                .iter()
                .all(|shift| from_eight_bits(*p >> shift & 1023))
        })
        .count();
    if pixels.len() >= COLOURS && tops.len() >= 8 && fits * 4 >= pixels.len() * 3 {
        Reading::TenBit
    } else {
        Reading::Unclear
    }
}

/// The check of one opened capture; see the module description.
#[derive(Default)]
pub struct TenBitCheck {
    /// The copy's texture and the device it is on.
    staging: Option<(ID3D11Texture2D, usize)>,
    /// A copy was submitted and not read yet.
    pending: bool,
    next: Option<Instant>,
    /// Readings in a row that said nothing.
    plain: u32,
    last: Option<Reading>,
    settled: bool,
}

impl TenBitCheck {
    /// Whether to hand `image` to [`Self::picture`] now. Only a Radeon GPU's
    /// 8-bit pictures of a display that `backend` takes as Windows composed
    /// them can carry the fault.
    pub fn wants(&self, image: &GpuImage, backend: &str, now: Instant) -> bool {
        !self.settled
            && image.desktop_updated
            && image.pixel == Pixel::Bgra8
            && matches!(backend, "idd-push" | "wgc")
            && butterpollo_media_policy::encoder_gpu::is_amd(image.gpu.vendor)
            && image.width >= COLUMNS
            && image.height >= ROWS
            && (self.pending || self.next.is_none_or(|next| now >= next))
    }

    /// Read the last sample once the GPU has finished it, else take the next.
    /// The answer comes once: whether the pictures carry 10-bit colours.
    pub fn picture(&mut self, image: &GpuImage, now: Instant) -> Result<Option<bool>> {
        let checked = self.check(image, now);
        if checked.is_err() {
            self.settled = true;
            self.staging = None;
        }
        checked
    }

    fn check(&mut self, image: &GpuImage, now: Instant) -> Result<Option<bool>> {
        if self
            .staging
            .as_ref()
            .is_some_and(|(_, device)| *device != image.gpu.key())
        {
            self.staging = None;
            self.pending = false;
        }
        if !self.pending {
            self.copy(image)?;
            self.pending = true;
            return Ok(None);
        }
        let Some(pixels) = self.finished(image)? else {
            return Ok(None);
        };
        self.pending = false;
        let reading = read(pixels);
        if reading == Reading::Unclear {
            self.plain = (self.plain + 1).min(MOST_DOUBLINGS);
            self.next = Some(now + SAMPLE_EVERY * 2u32.pow(self.plain));
            return Ok(None);
        }
        self.plain = 0;
        self.next = Some(now + SAMPLE_EVERY);
        if self.last.replace(reading) != Some(reading) {
            return Ok(None);
        }
        self.settled = true;
        self.staging = None;
        Ok(Some(reading == Reading::TenBit))
    }

    fn copy(&mut self, image: &GpuImage) -> Result<()> {
        if self.staging.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: COLUMNS,
                Height: ROWS,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut created = None;
            // SAFETY: a plain staging texture; the output pointer is a live local.
            unsafe {
                image
                    .gpu
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut created))?;
            }
            self.staging = created.map(|created| (created, image.gpu.key()));
        }
        let (staging, _) = self.staging.as_ref().context("no colour check texture")?;
        image.order_d3d11()?;
        // SAFETY: both textures are on `image.gpu`, whose context is
        // multithread-protected, and share a format. Every box lies inside the
        // picture, which `wants` checked to be at least one sample in size.
        unsafe {
            for row in 0..ROWS {
                let top = (2 * row + 1) * image.height / (2 * ROWS);
                let left = row * 37 % ROWS * (image.width - COLUMNS) / (ROWS - 1);
                let run = D3D11_BOX {
                    left,
                    top,
                    front: 0,
                    right: left + COLUMNS,
                    bottom: top + 1,
                    back: 1,
                };
                image.gpu.context.CopySubresourceRegion(
                    staging,
                    0,
                    0,
                    row,
                    0,
                    &*image.texture,
                    0,
                    Some(&run),
                );
            }
            image.gpu.context.Flush();
        }
        Ok(())
    }

    /// The submitted sample, or `None` while the GPU still works on it.
    fn finished(&self, image: &GpuImage) -> Result<Option<Vec<u32>>> {
        let (staging, _) = self.staging.as_ref().context("no colour check sample")?;
        let context = &image.gpu.context;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is this context's `COLUMNS` x `ROWS` texture of 4-byte
        // pixels. Each row is copied out inside its pitch before the unmap.
        unsafe {
            match context.Map(
                staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            ) {
                Ok(()) => {}
                Err(error)
                    if error.code()
                        == windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error).context("read the colour check sample"),
            }
            let mut pixels = Vec::with_capacity((COLUMNS * ROWS) as usize);
            for row in 0..ROWS as usize {
                let start = mapped
                    .pData
                    .cast::<u8>()
                    .add(row * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(
                    start.cast::<u32>(),
                    COLUMNS as usize,
                ));
            }
            context.Unmap(staging, 0);
            Ok(Some(pixels))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::Device;

    const AMD: u32 = 0x1002;

    fn eight(r: u32, g: u32, b: u32) -> u32 {
        0xFF << 24 | r << 16 | g << 8 | b
    }
    /// The same colour as the driver stores it with 10-Bit Pixel Format on.
    fn ten(r: u32, g: u32, b: u32) -> u32 {
        let wide = |v: u32| (v * 1023 + 127) / 255;
        3 << 30 | wide(b) << 20 | wide(g) << 10 | wide(r)
    }
    /// A wallpaper, a grey ramp, a dark game and a bright, nearly white scene.
    fn scenes() -> [(&'static str, Vec<[u32; 3]>); 4] {
        let noise = |i: u32| i.wrapping_mul(2_654_435_761) >> 16;
        [
            (
                "wallpaper",
                (0..1024)
                    .map(|i| {
                        [
                            20 + i * 200 / 1024,
                            60 + i * 90 / 1024,
                            255 - i * 160 / 1024,
                        ]
                    })
                    .collect(),
            ),
            ("grey", (0..1024).map(|i| [i / 4; 3]).collect()),
            (
                "dark",
                (0..1024)
                    .map(|i| [noise(i) % 40, noise(i + 7) % 30, noise(i + 13) % 35])
                    .collect(),
            ),
            (
                "bright",
                (0..1024)
                    .map(|i| {
                        let v = 192 + noise(i) % 64;
                        [v, v, (v + 6).min(255)]
                    })
                    .collect(),
            ),
        ]
    }

    #[test]
    fn ten_bit_colours_are_told_from_eight_bit_ones() {
        for (name, scene) in scenes() {
            let as_eight = scene.iter().map(|c| eight(c[0], c[1], c[2])).collect();
            assert_eq!(read(as_eight), Reading::EightBit, "{name}");
            let as_ten = scene.iter().map(|c| ten(c[0], c[1], c[2])).collect();
            assert_eq!(read(as_ten), Reading::TenBit, "{name}");
            // Alpha the driver left unset.
            let unset = scene.iter().map(|c| ten(c[0], c[1], c[2]) & !(3 << 30));
            assert_eq!(read(unset.collect()), Reading::TenBit, "{name}");
        }
    }

    #[test]
    fn a_games_own_alpha_is_no_ten_bit_picture() {
        // Brightness in alpha, as some games leave it, noise that looks opaque, and none.
        let alphas: [fn(&[u32; 3], u32) -> u32; 3] = [
            |c, _| (c[0] * 3 + c[1] * 6 + c[2]) / 10,
            |_, i| 192 + i * 31 % 64,
            |_, _| 0,
        ];
        for (name, scene) in scenes() {
            // Brightness in alpha, as some games leave it, and opaque-looking noise.
            for alpha in alphas {
                let pixels = scene
                    .iter()
                    .zip(0..)
                    .map(|(c, i)| eight(c[0], c[1], c[2]) & 0xFF_FFFF | alpha(c, i) << 24)
                    .collect();
                assert_ne!(read(pixels), Reading::TenBit, "{name}");
            }
        }
    }

    #[test]
    fn a_blank_or_plain_picture_says_nothing() {
        assert_eq!(read(vec![ten(0, 0, 0); 1024]), Reading::Unclear);
        assert_eq!(read(vec![eight(255, 255, 255); 1024]), Reading::Unclear);
        let few = (0..1024).map(|i| ten(i % 5 * 50, 30, 200)).collect();
        assert_eq!(read(few), Reading::Unclear);
    }

    /// A capture's texture; WARP cannot be relied on for the shared ones of `GpuImage::upload`.
    fn picture(gpu: &Device, colour: impl Fn(u32, u32) -> u32) -> Result<GpuImage> {
        let (width, height) = (320, 180);
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push(colour(x, y));
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        // SAFETY: `pixels` holds `height` rows of `SysMemPitch` bytes and outlives the call,
        // which copies them; the output pointer is a live local.
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, Some(&data), Some(&mut texture))?;
        }
        Ok(GpuImage::from_texture(
            gpu.clone(),
            std::sync::Arc::new(texture.context("no test picture")?),
            width,
            height,
            Pixel::Bgra8,
            None,
        ))
    }

    /// Feed `image` as pictures a second apart until the check answers.
    fn answer(check: &mut TenBitCheck, image: &GpuImage, backend: &str) -> Result<Option<bool>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut now = Instant::now();
        while Instant::now() < deadline {
            now += SAMPLE_EVERY;
            if !check.wants(image, backend, now) {
                return Ok(None);
            }
            if let Some(answer) = check.picture(image, now)? {
                return Ok(Some(answer));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        anyhow::bail!("the check never answered")
    }

    #[test]
    fn the_check_reads_a_captured_picture_and_then_stops() -> Result<()> {
        let mut gpu = Device::warp_for_test()?;
        gpu.vendor = AMD;
        let gradient = |x: u32, y: u32| (x * 255 / 319, y * 255 / 179, 255 - x * 255 / 319);
        let wrong = picture(&gpu, |x, y| {
            let (r, g, b) = gradient(x, y);
            ten(r, g, b)
        })?;
        let right = picture(&gpu, |x, y| {
            let (r, g, b) = gradient(x, y);
            eight(r, g, b)
        })?;
        for (image, expected) in [(&wrong, true), (&right, false)] {
            let mut check = TenBitCheck::default();
            assert_eq!(answer(&mut check, image, "idd-push")?, Some(expected));
            let later = Instant::now() + Duration::from_secs(3600);
            assert!(!check.wants(image, "idd-push", later), "it answers once");
        }
        Ok(())
    }

    #[test]
    fn only_a_radeon_display_picture_is_checked() -> Result<()> {
        let mut gpu = Device::warp_for_test()?;
        let now = Instant::now();
        let other = picture(&gpu, |x, y| ten(x % 256, y, 90))?;
        assert!(!TenBitCheck::default().wants(&other, "idd-push", now));
        gpu.vendor = AMD;
        let mut image = picture(&gpu, |x, y| ten(x % 256, y, 90))?;
        for (backend, wanted) in [
            ("idd-push", true),
            ("wgc", true),
            ("ddx", false),
            ("amd", false),
        ] {
            assert_eq!(
                TenBitCheck::default().wants(&image, backend, now),
                wanted,
                "{backend}"
            );
        }
        // A pointer that moved over a still desktop brings no new colours.
        image.desktop_updated = false;
        assert!(!TenBitCheck::default().wants(&image, "idd-push", now));
        Ok(())
    }

    #[test]
    fn a_plain_picture_is_tried_ever_more_rarely() -> Result<()> {
        let mut gpu = Device::warp_for_test()?;
        gpu.vendor = AMD;
        let plain = picture(&gpu, |_, _| ten(0, 0, 0))?;
        let mut check = TenBitCheck::default();
        let mut now = Instant::now();
        for seconds in [2, 4, 8, 16] {
            assert!(check.wants(&plain, "idd-push", now));
            assert_eq!(check.picture(&plain, now)?, None);
            // The copy is read with a later picture, whatever the time.
            let deadline = Instant::now() + Duration::from_secs(20);
            while check.pending {
                assert!(Instant::now() < deadline, "the copy never finished");
                assert!(check.wants(&plain, "idd-push", now));
                assert_eq!(check.picture(&plain, now)?, None);
            }
            let next = now + SAMPLE_EVERY * seconds;
            assert!(!check.wants(&plain, "idd-push", next - Duration::from_millis(1)));
            now = next;
        }
        assert!(check.wants(&plain, "idd-push", now));
        Ok(())
    }
}
