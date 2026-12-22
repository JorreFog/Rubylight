//! The pointer beside a picture, and drawing it where nobody else does.
use crate::capture::PointerShape;
use rubylight_linux_convert as convert;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Cursor {
    pub width: u32,
    pub height: u32,
    /// Its top left on the picture.
    pub position: [i32; 2],
    pub hotspot: [i32; 2],
    pub sdr_white_nits: Option<f32>,
    /// RGBA with straight alpha.
    pub pixels: Arc<[u8]>,
}
impl Cursor {
    /// From DRM's premultiplied ARGB8888.
    pub fn from_premultiplied(
        (width, height, stride): (u32, u32, u32),
        bytes: &[u8],
        position: [i32; 2],
        hotspot: [i32; 2],
    ) -> Self {
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for row in bytes.chunks(stride.max(1) as usize).take(height as usize) {
            for pixel in row.as_chunks::<4>().0.iter().take(width as usize) {
                let alpha = u32::from(pixel[3]);
                let straight = |value: u8| match alpha {
                    0 => 0,
                    _ => ((u32::from(value) * 255 + alpha / 2) / alpha).min(255) as u8,
                };
                pixels.extend([
                    straight(pixel[2]),
                    straight(pixel[1]),
                    straight(pixel[0]),
                    pixel[3],
                ]);
            }
        }
        pixels.resize(width as usize * height as usize * 4, 0);
        Self {
            width,
            height,
            position,
            hotspot,
            sdr_white_nits: None,
            pixels: pixels.into(),
        }
    }
    pub fn shape(&self) -> PointerShape<'_> {
        PointerShape {
            width: self.width,
            height: self.height,
            position: self.position,
            hotspot: self.hotspot,
            logic: false,
            sdr_white_nits: self.sdr_white_nits,
            pixels: &self.pixels,
        }
    }
    /// The part of a `size` picture it covers, as left, top, right, bottom.
    pub fn covers(&self, size: (u32, u32)) -> Option<[u32; 4]> {
        let clip = |at: i32, extent: u32, limit: u32| {
            let start = at.clamp(0, limit as i32) as u32;
            let end = (i64::from(at) + i64::from(extent)).clamp(0, i64::from(limit)) as u32;
            (start, end)
        };
        let (left, right) = clip(self.position[0], self.width, size.0);
        let (top, bottom) = clip(self.position[1], self.height, size.1);
        (left < right && top < bottom).then_some([left, top, right, bottom])
    }
    /// Draws it over `bytes`, a part of the picture that starts at `origin`.
    pub fn draw(
        &self,
        bytes: &mut [u8],
        stride: usize,
        (width, height): (u32, u32),
        origin: [u32; 2],
        fourcc: u32,
    ) {
        let Some(shifts) = shifts(fourcc) else {
            return;
        };
        for y in 0..self.height {
            let row = i64::from(self.position[1]) + i64::from(y) - i64::from(origin[1]);
            if !(0..i64::from(height)).contains(&row) {
                continue;
            }
            for x in 0..self.width {
                let column = i64::from(self.position[0]) + i64::from(x) - i64::from(origin[0]);
                if !(0..i64::from(width)).contains(&column) {
                    continue;
                }
                let from = (y as usize * self.width as usize + x as usize) * 4;
                let source = &self.pixels[from..from + 4];
                if source[3] == 0 {
                    continue;
                }
                let to = row as usize * stride + column as usize * 4;
                let Some(target) = bytes.get_mut(to..to + 4) else {
                    continue;
                };
                shifts.blend(target, source);
            }
        }
    }
}

/// Where a packed pixel has its colours, and how many bits each.
struct Shifts {
    rgb: [u32; 3],
    bits: u32,
}
fn shifts(fourcc: u32) -> Option<Shifts> {
    let (rgb, bits) = match fourcc {
        convert::XRGB8888 | convert::ARGB8888 => ([16, 8, 0], 8),
        convert::XBGR8888 | convert::ABGR8888 => ([0, 8, 16], 8),
        convert::XRGB2101010 | convert::ARGB2101010 => ([20, 10, 0], 10),
        convert::XBGR2101010 | convert::ABGR2101010 => ([0, 10, 20], 10),
        _ => return None,
    };
    Some(Shifts { rgb, bits })
}
impl Shifts {
    fn blend(&self, target: &mut [u8], source: &[u8]) {
        let mut pixel = u32::from_le_bytes([target[0], target[1], target[2], target[3]]);
        let alpha = u32::from(source[3]);
        let full = (1 << self.bits) - 1;
        for (shift, value) in self.rgb.iter().zip(source) {
            let value = u32::from(*value) * full / 255;
            let below = pixel >> shift & full;
            let mixed = (value * alpha + below * (255 - alpha) + 127) / 255;
            pixel = pixel & !(full << shift) | mixed << shift;
        }
        target.copy_from_slice(&pixel.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(position: [i32; 2]) -> Cursor {
        // Premultiplied half red, then a transparent pixel.
        Cursor::from_premultiplied((2, 1, 8), &[0, 0, 128, 128, 0, 0, 0, 0], position, [0, 0])
    }
    #[test]
    fn alpha_is_straightened() {
        assert_eq!(&cursor([0, 0]).pixels[..], &[255, 0, 0, 128, 0, 0, 0, 0]);
    }
    #[test]
    fn draws_inside_the_part_only() {
        let mut picture = vec![0u8; 4 * 4 * 2];
        cursor([3, 1]).draw(&mut picture, 16, (4, 2), [0, 0], convert::XRGB8888);
        assert_eq!(&picture[28..32], &[0, 0, 128, 0]);
        assert!(picture[..28].iter().all(|b| *b == 0));
        assert_eq!(cursor([-1, 0]).covers((4, 2)), Some([0, 0, 1, 1]));
        assert_eq!(cursor([4, 0]).covers((4, 2)), None);
    }
}
