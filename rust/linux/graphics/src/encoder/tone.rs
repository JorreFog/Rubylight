//! Between the curves of SDR and HDR, for pictures that are not what the stream carries: an SDR
//! desktop in an HDR stream and the other way round. On the CPU, for the software encoders.
use crate::capture::Pixel;
use butterpollo_media_policy::rtsp::Negotiated;
use rayon::prelude::*;
use rubylight_linux_convert as convert;

/// Entries of the tables that go from light to a curve, spaced by the square root of the light.
const STEPS: usize = 4096;
const TO_2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];
const TO_709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_9, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_73],
];

/// Nits for a PQ value, both from 0 to 1 (SMPTE ST 2084, 1 being 10,000 nits).
fn pq_light(value: f32) -> f32 {
    let power = value.max(0.).powf(1. / 78.84375);
    ((power - 0.835_937_5).max(0.) / (18.851_563 - 18.6875 * power)).powf(1. / 0.159_301_76)
}
fn pq_value(light: f32) -> f32 {
    let power = light.clamp(0., 1.).powf(0.159_301_76);
    ((0.835_937_5 + 18.851_563 * power) / (1. + 18.6875 * power)).powf(78.84375)
}
fn srgb_light(value: f32) -> f32 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}
fn srgb_value(light: f32) -> f32 {
    let light = light.clamp(0., 1.);
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1. / 2.4) - 0.055
    }
}
/// Keeps light up to three quarters of white and folds what is brighter into the rest.
fn fold(light: f32) -> f32 {
    const KNEE: f32 = 0.75;
    if light <= KNEE {
        light
    } else {
        let over = (light - KNEE) / (1. - KNEE);
        KNEE + (1. - KNEE) * (1. - (-over).exp())
    }
}

struct Tables {
    from: Pixel,
    white: f32,
    /// Light by the source's value; 1 is SDR white, or 10,000 nits for PQ.
    light: Vec<f32>,
    /// The target's value by the square root of the light.
    value: Vec<u16>,
}
pub(super) struct Tone {
    hdr: bool,
    compress: bool,
    tables: Option<Tables>,
}
impl Tone {
    pub fn new(stream: &Negotiated) -> Self {
        Self {
            // HLG is only negotiated with encoders that have it.
            hdr: stream.hdr,
            compress: stream.sdr_tone_map,
            tables: None,
        }
    }
    pub fn needed(&self, pixel: Pixel) -> bool {
        self.hdr != (pixel == Pixel::Rgba10Pq)
    }
    /// Changes the picture in place and returns its new layout.
    pub fn run(
        &mut self,
        bytes: &mut [u8],
        stride: usize,
        fourcc: u32,
        from: Pixel,
        white: f32,
    ) -> u32 {
        let kept = self
            .tables
            .take()
            .filter(|tables| tables.from == from && tables.white == white);
        let tables = self
            .tables
            .insert(kept.unwrap_or_else(|| Tables::new(from, white, self.compress)));
        let to_hdr = from != Pixel::Rgba10Pq;
        let matrix = if to_hdr { &TO_2020 } else { &TO_709 };
        let ten = matches!(
            fourcc,
            convert::XRGB2101010
                | convert::ARGB2101010
                | convert::XBGR2101010
                | convert::ABGR2101010
        );
        let (bits, mask) = if ten { (10, 0x3ff) } else { (8, 0xff) };
        let red_low = matches!(
            fourcc,
            convert::XBGR8888 | convert::ABGR8888 | convert::XBGR2101010 | convert::ABGR2101010
        );
        // The table has ten bits a value.
        let widen = |value: u32| if ten { value } else { value << 2 | value >> 6 };
        let out_bits = if to_hdr { 10 } else { 8 };
        bytes.par_chunks_mut(stride).for_each(|row| {
            // Desktops repeat the same colour a lot.
            let mut last = (0u32, tables.pixel([0; 3], matrix, out_bits));
            for pixel in row.as_chunks_mut::<4>().0 {
                let value = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]])
                    & ((1 << (3 * bits)) - 1);
                if value != last.0 {
                    let (low, high) = (value & mask, value >> (2 * bits) & mask);
                    let (red, blue) = if red_low { (low, high) } else { (high, low) };
                    let colour = [red, value >> bits & mask, blue].map(widen);
                    last = (value, tables.pixel(colour, matrix, out_bits));
                }
                pixel.copy_from_slice(&last.1.to_le_bytes());
            }
        });
        if to_hdr {
            convert::XRGB2101010
        } else {
            convert::XRGB8888
        }
    }
}
impl Tables {
    fn new(from: Pixel, white: f32, compress: bool) -> Self {
        let to_hdr = from != Pixel::Rgba10Pq;
        let level = |index: usize| index as f32 / 1023.;
        let root = |index: usize| (index as f32 / (STEPS - 1) as f32).powi(2);
        Self {
            from,
            white,
            light: (0..1024)
                .map(|index| {
                    if to_hdr {
                        srgb_light(level(index)) * white / 10_000.
                    } else {
                        pq_light(level(index))
                    }
                })
                .collect(),
            value: (0..STEPS)
                .map(|index| {
                    let light = root(index);
                    if to_hdr {
                        (pq_value(light) * 1023.).round() as u16
                    } else {
                        let light = light * 10_000. / white;
                        let light = if compress { fold(light) } else { light };
                        (srgb_value(light) * 255.).round() as u16
                    }
                })
                .collect(),
        }
    }
    fn pixel(&self, colour: [u32; 3], matrix: &[[f32; 3]; 3], bits: u32) -> u32 {
        let light = colour.map(|value| self.light[value as usize]);
        let value = matrix.map(|row| {
            let light = row[0] * light[0] + row[1] * light[1] + row[2] * light[2];
            let index = light.clamp(0., 1.).sqrt() * (STEPS - 1) as f32;
            u32::from(self.value[(index + 0.5) as usize])
        });
        value[0] << (2 * bits) | value[1] << bits | value[2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn through(hdr: bool, from: Pixel, fourcc: u32, value: u32, white: f32) -> u32 {
        let stream = Negotiated {
            hdr,
            ..Negotiated::default()
        };
        let mut bytes = value.to_le_bytes().repeat(4);
        Tone::new(&stream).run(&mut bytes, 8, fourcc, from, white);
        u32::from_le_bytes(bytes[12..16].try_into().unwrap())
    }
    #[test]
    fn sdr_white_lands_on_its_nits() {
        let out = through(true, Pixel::Bgra8, convert::XRGB8888, 0x00ff_ffff, 203.);
        // 203 nits are 58 % of PQ.
        for channel in [out >> 20 & 0x3ff, out >> 10 & 0x3ff, out & 0x3ff] {
            assert!((592..=596).contains(&channel), "{channel}");
        }
    }
    #[test]
    fn hdr_comes_back_as_sdr() {
        let hdr = through(true, Pixel::Bgra8, convert::XRGB8888, 0x0080_4020, 203.);
        let sdr = through(false, Pixel::Rgba10Pq, convert::XRGB2101010, hdr, 203.);
        for shift in [16, 8, 0] {
            let (was, is) = (0x0080_4020u32 >> shift & 0xff, sdr >> shift & 0xff);
            assert!(was.abs_diff(is) <= 3, "{was} {is}");
        }
    }
    #[test]
    fn only_other_curves_are_changed() {
        let tone = Tone::new(&Negotiated::default());
        assert!(!tone.needed(Pixel::Bgra8));
        assert!(tone.needed(Pixel::Rgba10Pq));
    }
}
