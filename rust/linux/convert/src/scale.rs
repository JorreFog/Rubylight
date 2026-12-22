//! Resizing with a triangle filter, which is bilinear when enlarging and averages all pixels
//! when shrinking.
use crate::kernel::Rgb;

const SHIFT: u32 = 14;

/// The source pixels one target pixel is made of: the first one, and their weights.
struct Axis {
    first: Vec<u32>,
    weights: Vec<i16>,
    taps: usize,
}
impl Axis {
    fn new(from: usize, to: usize) -> Self {
        let ratio = from as f64 / to as f64;
        let reach = ratio.max(1.0);
        let taps = ((2.0 * reach).ceil() as usize + 1).min(from);
        let (mut first, mut weights) = (Vec::with_capacity(to), Vec::with_capacity(to * taps));
        for at in 0..to {
            let centre = (at as f64 + 0.5) * ratio - 0.5;
            let start =
                ((centre - reach).floor() as isize + 1).clamp(0, (from - taps) as isize) as usize;
            let raw: Vec<f64> = (start..start + taps)
                .map(|x| {
                    let mut weight = (1.0 - (x as f64 - centre).abs() / reach).max(0.0);
                    // Pixels beyond the edge repeat the one at the edge.
                    if x == 0 {
                        weight += (1..=reach.ceil() as usize)
                            .map(|out| (1.0 - (-(out as f64) - centre).abs() / reach).max(0.0))
                            .sum::<f64>();
                    }
                    if x == from - 1 {
                        weight += (0..reach.ceil() as usize)
                            .map(|out| {
                                (1.0 - ((from + out) as f64 - centre).abs() / reach).max(0.0)
                            })
                            .sum::<f64>();
                    }
                    weight
                })
                .collect();
            let sum: f64 = raw.iter().sum();
            let mut fixed: Vec<i16> = raw
                .iter()
                .map(|weight| (weight / sum * f64::from(1 << SHIFT)).round() as i16)
                .collect();
            // The weights add up to exactly one, so a flat picture stays as it is.
            let rest = (1 << SHIFT) - fixed.iter().map(|w| i32::from(*w)).sum::<i32>();
            if let Some(largest) = fixed.iter_mut().max() {
                *largest += rest as i16;
            }
            first.push(start as u32);
            weights.extend(fixed);
        }
        Self {
            first,
            weights,
            taps,
        }
    }
    fn weights(&self, at: usize) -> &[i16] {
        &self.weights[at * self.taps..][..self.taps]
    }
}

pub(crate) struct Scaler {
    columns: Axis,
    rows: Axis,
    from_width: usize,
    width: usize,
}
/// Source rows that were already resized to the target's width. Neighbouring target rows need
/// mostly the same ones.
pub(crate) struct Cache {
    unpacked: Rgb,
    rows: Vec<(usize, Rgb)>,
}
impl Scaler {
    pub fn new(from_width: usize, from_height: usize, width: usize, height: usize) -> Self {
        Self {
            columns: Axis::new(from_width, width),
            rows: Axis::new(from_height, height),
            from_width,
            width,
        }
    }
    pub fn cache(&self) -> Cache {
        Cache {
            unpacked: Rgb::new(self.from_width),
            rows: (0..self.rows.taps)
                .map(|_| (usize::MAX, Rgb::new(self.width)))
                .collect(),
        }
    }
}

#[inline(always)]
fn columns<const TAPS: usize>(axis: &Axis, from: &[u16], out: &mut [u16]) {
    let weights = axis.weights.as_chunks::<TAPS>().0;
    let firsts = axis.first.as_chunks::<8>();
    let whole = firsts.0.len() * 8;
    let one = |first: u32, weights: &[i16; TAPS]| {
        let first = (first as usize).min(from.len() - TAPS);
        let pixels = &from[first..first + TAPS];
        let mut sum = 1 << (SHIFT - 1);
        for tap in 0..TAPS {
            sum += i32::from(pixels[tap]) * i32::from(weights[tap]);
        }
        (sum >> SHIFT) as u16
    };
    for ((out, first), weights) in out[..whole]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(firsts.0)
        .zip(weights.as_chunks::<8>().0)
    {
        for at in 0..8 {
            out[at] = one(first[at], &weights[at]);
        }
    }
    for ((out, first), weights) in out[whole..].iter_mut().zip(firsts.1).zip(&weights[whole..]) {
        *out = one(*first, weights);
    }
}
#[inline(always)]
fn any_columns(axis: &Axis, from: &[u16], out: &mut [u16]) {
    for ((out, first), weights) in out
        .iter_mut()
        .zip(&axis.first)
        .zip(axis.weights.chunks_exact(axis.taps))
    {
        let pixels = &from[*first as usize..][..axis.taps];
        let sum: i32 = pixels
            .iter()
            .zip(weights)
            .map(|(p, w)| i32::from(*p) * i32::from(*w))
            .sum();
        *out = ((sum + (1 << (SHIFT - 1))) >> SHIFT) as u16;
    }
}

/// Makes target row `at` in `out`, from column `left` on.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) fn row(
    scaler: &Scaler,
    cache: &mut Cache,
    bytes: &[u8],
    stride: usize,
    at: usize,
    out: &mut Rgb,
    left: usize,
    unpack: impl Fn(&[u8], &mut Rgb),
) {
    let first = scaler.rows.first[at] as usize;
    let taps = scaler.rows.taps;
    for y in first..first + taps {
        let slot = &mut cache.rows[y % taps];
        if slot.0 == y {
            continue;
        }
        slot.0 = y;
        unpack(
            &bytes[stride * y..][..scaler.from_width * 4],
            &mut cache.unpacked,
        );
        for colour in 0..3 {
            let from = &cache.unpacked.planes[colour][..scaler.from_width];
            let out = &mut slot.1.planes[colour][..];
            // With the number of taps known the compiler unrolls the filter.
            match scaler.columns.taps {
                2 => columns::<2>(&scaler.columns, from, out),
                3 => columns::<3>(&scaler.columns, from, out),
                4 => columns::<4>(&scaler.columns, from, out),
                5 => columns::<5>(&scaler.columns, from, out),
                6 => columns::<6>(&scaler.columns, from, out),
                7 => columns::<7>(&scaler.columns, from, out),
                _ => any_columns(&scaler.columns, from, out),
            }
        }
    }
    let weights = scaler.rows.weights(at);
    let mut sums = [0i32; 256];
    for colour in 0..3 {
        let out = &mut out.planes[colour][left..left + scaler.width];
        for (block, out) in out.chunks_mut(sums.len()).enumerate() {
            let sums = &mut sums[..out.len()];
            sums.fill(1 << (SHIFT - 1));
            for (y, weight) in (first..first + taps).zip(weights) {
                let row = &cache.rows[y % taps].1.planes[colour][block * 256..][..out.len()];
                for (sum, pixel) in sums.iter_mut().zip(row) {
                    *sum += i32::from(*pixel) * i32::from(*weight);
                }
            }
            for (out, sum) in out.iter_mut().zip(&*sums) {
                *out = (*sum >> SHIFT) as u16;
            }
        }
    }
}
