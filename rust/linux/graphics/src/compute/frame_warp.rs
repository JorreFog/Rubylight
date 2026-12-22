//! Frame Warp's look at each capture (docs/frame-warp.md): a luma thumbnail for the host's motion
//! measurement and, while the camera turns, which pixels stay the same within a small tolerance,
//! scored per cell of the HUD mask. Upstream runs `frame_warp_*_cs` in `shaders/color.hlsl` on the
//! capture GPU; these are the same steps on a CPU thread of their own, for captures it can read.
//! Nothing waits for them: [`FrameWarpGpu::poll`] hands back what is finished, usually a frame
//! later.
use crate::capture::{GpuImage, Pixel};
use anyhow::{Context, Result, anyhow, ensure};
use rayon::prelude::*;
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

#[path = "../../../../windows/graphics/src/compute_frame_warp_spec.rs"]
#[allow(dead_code, reason = "some parts are for the Direct3D pass")]
mod spec;
#[cfg(test)]
use spec::{CLEAR, Layout, SCORE, constants, layout};
pub use spec::{
    HUD_SCORE, Hud, MAX_GRID_EDGE, MaskReadout, Pass, THUMBNAIL_EDGE, ThumbnailReadout, hud_grid,
};

#[derive(Default)]
struct Finished {
    thumbnails: Vec<ThumbnailReadout>,
    mask: Option<MaskReadout>,
    error: Option<anyhow::Error>,
}
struct Work {
    image: GpuImage,
    pass: Pass,
    at: u64,
    /// The capture is the first since the camera stood still: only its codes are taken.
    first: bool,
}
pub struct FrameWarpGpu {
    device: usize,
    work: Option<mpsc::SyncSender<Work>>,
    busy: Arc<AtomicBool>,
    finished: Arc<Mutex<Finished>>,
    thread: Option<JoinHandle<()>>,
    /// The last pass was a HUD pass, or was held back for the next one.
    primed: bool,
    taken_at: u64,
    /// The size and grid of the scores.
    shape: Option<((u32, u32), (u32, u32))>,
}
impl FrameWarpGpu {
    /// The passes for the pictures of the GPU `image` was captured on.
    pub fn for_image(image: &GpuImage) -> Result<Self> {
        ensure!(
            readable(image),
            "the picture is in the GPU's memory, where Frame Warp has no pass on Linux yet"
        );
        let (work, jobs) = mpsc::sync_channel::<Work>(1);
        let busy = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(Mutex::new(Finished::default()));
        let (done, output) = (busy.clone(), finished.clone());
        let thread = std::thread::Builder::new()
            .name("frame-warp".into())
            .spawn(move || {
                let mut scan = Scan::default();
                while let Ok(work) = jobs.recv() {
                    let result = scan.run(work, || done.store(false, Ordering::Release));
                    let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
                    match result {
                        Ok((thumbnail, mask)) => {
                            output.thumbnails.push(thumbnail);
                            output.mask = mask.or(output.mask.take());
                        }
                        Err(error) => output.error = Some(error),
                    }
                    drop(output);
                    done.store(false, Ordering::Release);
                }
            })?;
        Ok(Self {
            device: image.gpu.key(),
            work: Some(work),
            busy,
            finished,
            thread: Some(thread),
            primed: false,
            taken_at: 0,
            shape: None,
        })
    }
    pub fn accepts(&self, image: &GpuImage) -> bool {
        self.device == image.gpu.key()
    }
    pub fn can_read(&self, image: &GpuImage) -> bool {
        readable(image)
    }
    /// Run `pass` over `image`; its thumbnail comes back from [`Self::poll`] with `at`. `Ok(None)`
    /// when the last capture is still being read. Otherwise whether a mask is being made.
    pub fn submit(&mut self, image: &GpuImage, pass: &Pass, at: u64) -> Result<Option<bool>> {
        pass.check()?;
        if !readable(image) || self.busy.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        // Too soon after the capture the codes are from: no HUD pass, and the next one still
        // compares with that capture.
        let held = self.primed
            && pass
                .hud
                .is_some_and(|hud| at < self.taken_at.saturating_add(hud.every_us));
        let hud = pass.hud.filter(|_| !held);
        let mut first = !self.primed;
        if let Some(hud) = hud {
            let shape = Some(((image.width, image.height), hud.grid));
            first |= std::mem::replace(&mut self.shape, shape) != shape;
            self.taken_at = at;
        }
        self.primed = hud.is_some() || held;
        self.work
            .as_ref()
            .context("Frame Warp has no thread")?
            .try_send(Work {
                image: image.clone(),
                pass: Pass { hud, ..*pass },
                at,
                first,
            })
            .map_err(|_| anyhow!("Frame Warp's thread ended"))?;
        Ok(Some(hud.is_some_and(|hud| hud.read)))
    }
    /// The thumbnails that are finished, oldest first, and a mask. Never waits for either.
    pub fn poll(&mut self) -> Result<(Vec<ThumbnailReadout>, Option<MaskReadout>)> {
        let mut finished = self.finished.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(error) = finished.error.take() {
            return Err(error);
        }
        Ok((
            std::mem::take(&mut finished.thumbnails),
            finished.mask.take(),
        ))
    }
}
impl Drop for FrameWarpGpu {
    fn drop(&mut self) {
        self.work = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn readable(image: &GpuImage) -> bool {
    image.pixel != Pixel::RgbaF16 && matches!(image.texture.dmabuf(), Ok(None))
}

/// Where red, green and blue are in a pixel's word, and how many bits each has.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Channels {
    shift: [u32; 3],
    bits: u32,
}
impl Channels {
    fn of(fourcc: u32) -> Result<Self> {
        use rubylight_linux_convert as convert;
        let (shift, bits) = match fourcc {
            convert::XRGB8888 | convert::ARGB8888 => ([16, 8, 0], 8),
            convert::XBGR8888 | convert::ABGR8888 => ([0, 8, 16], 8),
            convert::XRGB2101010 | convert::ARGB2101010 => ([20, 10, 0], 10),
            convert::XBGR2101010 | convert::ABGR2101010 => ([0, 10, 20], 10),
            other => anyhow::bail!("Frame Warp cannot read pictures of format {other:#x}"),
        };
        Ok(Self { shift, bits })
    }
    fn mask(self) -> u32 {
        (1 << self.bits) - 1
    }
}

/// A HUD cell's changed, textured, and textured and changed pixels of one comparison.
type Counts = [u32; 3];
/// How far a channel may move and still count as the same: 2 of 255.
const fn tolerance(bits: u32) -> i32 {
    if bits == 10 { 8 } else { 2 }
}
/// The pixels a thread of the shader compares neighbours within.
const TILE: usize = 16;

#[derive(Default)]
struct Scan {
    /// The pixels of this capture and of the one it is compared with, without padding.
    now: Vec<u32>,
    before: Vec<u32>,
    scores: Vec<u8>,
}
impl Scan {
    /// `released` is called once the capture itself is not read any more.
    fn run(
        &mut self,
        work: Work,
        released: impl FnOnce(),
    ) -> Result<(ThumbnailReadout, Option<MaskReadout>)> {
        let Work {
            image,
            pass,
            at,
            first,
        } = work;
        let (width, height) = (image.width as usize, image.height as usize);
        let channels = Channels::of(image.texture.fourcc())?;
        let pq = image.pixel == Pixel::Rgba10Pq;
        let now = &mut self.now;
        let luma = image
            .texture
            .with_bytes(|bytes, stride| {
                if pass.hud.is_some() {
                    now.resize(width * height, 0);
                    now.par_chunks_mut(width * TILE)
                        .enumerate()
                        .for_each(|(tile, rows)| {
                            for (y, row) in rows.chunks_exact_mut(width).enumerate() {
                                copy_row(row, &bytes[(tile * TILE + y) * stride..]);
                            }
                        });
                }
                thumbnail(bytes, stride, (width, height), pass.thumbnail, channels, pq)
            })?
            .context("the picture moved to the GPU")?;
        // The capture can use its buffer again while the rest goes on.
        drop(image);
        if pass.hud.is_none() {
            released();
        }
        let readout = ThumbnailReadout {
            at,
            width: pass.thumbnail.0 as usize,
            height: pass.thumbnail.1 as usize,
            luma,
        };
        let Some(hud) = pass.hud else {
            return Ok((readout, None));
        };
        let grid = (hud.grid.0 as usize, hud.grid.1 as usize);
        let cells = grid.0 * grid.1;
        if self.scores.len() != cells || self.before.len() != self.now.len() {
            self.scores = vec![0; cells];
        } else if !first {
            let counts = compare(&self.now, &self.before, (width, height), grid, channels);
            score(&mut self.scores, &counts, (width, height), grid);
        }
        std::mem::swap(&mut self.now, &mut self.before);
        let mask = hud.read.then(|| {
            let stride = grid.0.div_ceil(32);
            let mut words = vec![0u32; stride * grid.1];
            for (row, scores) in words
                .chunks_exact_mut(stride)
                .zip(self.scores.chunks_exact(grid.0))
            {
                for (x, score) in scores.iter().enumerate() {
                    row[x / 32] |= u32::from(u32::from(*score) >= HUD_SCORE) << (x % 32);
                }
            }
            MaskReadout {
                width: hud.grid.0,
                height: hud.grid.1,
                words,
            }
        });
        Ok((readout, mask))
    }
}
fn copy_row(row: &mut [u32], bytes: &[u8]) {
    for (pixel, bytes) in row.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *pixel = u32::from_le_bytes(*bytes);
    }
}
/// The mean of at most 8x8 samples spread over each thumbnail pixel's box of the picture.
fn thumbnail(
    bytes: &[u8],
    stride: usize,
    source: (usize, usize),
    size: (u32, u32),
    channels: Channels,
    pq: bool,
) -> Vec<u8> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    let samples = |index: usize, of: usize, from: usize| {
        let start = index * from / of;
        let span = ((index + 1) * from / of).max(start + 1) - start;
        let count = span.min(8);
        (0..count).map(move |n| start + (2 * n + 1) * span / (2 * count))
    };
    let columns: Vec<(Vec<usize>, usize)> = (0..width)
        .map(|x| {
            let at: Vec<usize> = samples(x, width, source.0).collect();
            let count = at.len();
            (at, count)
        })
        .collect();
    let weights = if pq {
        [0.2627, 0.6780, 0.0593f32]
    } else {
        [0.2126, 0.7152, 0.0722]
    };
    let mask = channels.mask();
    let mut luma = vec![0; width * height];
    luma.par_chunks_exact_mut(width)
        .enumerate()
        .for_each(|(y, out)| {
            let rows: Vec<&[[u8; 4]]> = samples(y, height, source.1)
                .map(|row| bytes[row * stride..].as_chunks::<4>().0)
                .collect();
            for (out, (columns, count)) in out.iter_mut().zip(&columns) {
                let mut sums = [0u32; 3];
                for row in &rows {
                    for &x in columns {
                        let pixel = u32::from_le_bytes(row[x]);
                        for (sum, shift) in sums.iter_mut().zip(channels.shift) {
                            *sum += pixel >> shift & mask;
                        }
                    }
                }
                let sum: f32 = sums.iter().zip(weights).map(|(s, w)| *s as f32 * w).sum();
                let mean = sum / (rows.len() * count) as f32 / mask as f32;
                *out = (mean.clamp(0., 1.) * 255. + 0.5) as u8;
            }
        });
    luma
}

/// One row's three channels apart, which the compiler turns into vector code.
#[derive(Default)]
struct Row([Vec<i16>; 3]);
impl Row {
    fn load(&mut self, pixels: &[u32], channels: Channels) {
        for (plane, shift) in self.0.iter_mut().zip(channels.shift) {
            plane.clear();
            plane.extend(pixels.iter().map(|p| (p >> shift & channels.mask()) as i16));
        }
    }
}
/// 1 where any channel of two rows of pixels differs by more than `limit`.
fn differ(out: &mut [u8], a: &Row, b: &Row, limit: i16) {
    out.fill(0);
    for (a, b) in a.0.iter().zip(&b.0) {
        for ((out, a), b) in out.iter_mut().zip(a).zip(b) {
            *out |= u8::from((a - b).abs() > limit);
        }
    }
}
/// 1 where the step from `a` to `b` is not the one from `c` to `d`: a channel's differs by more
/// than the tolerance and by more than half the step.
fn other_step(out: &mut [u8], [a, b, c, d]: [&Row; 4], limit: i16) {
    out.fill(0);
    for n in 0..3 {
        let (a, b, c, d) = (&a.0[n], &b.0[n], &c.0[n], &d.0[n]);
        for ((((out, a), b), c), d) in out.iter_mut().zip(a).zip(b).zip(c).zip(d) {
            let now = a - b;
            let off = 2 * (now - (c - d)).abs();
            *out |= u8::from(off > (2 * limit).max(now.abs()));
        }
    }
}
/// The row moved by one pixel, its last one repeated.
fn shifted(row: &Row) -> Row {
    Row(std::array::from_fn(|n| {
        let plane = &row.0[n];
        let mut moved = plane[1..].to_vec();
        moved.push(plane[plane.len() - 1]);
        moved
    }))
}
/// Counts per HUD cell the pixels that changed, the textured ones, and the textured ones that
/// changed. A pixel textured in both captures whose steps to its neighbours stayed the same counts
/// as unchanged: the edge of a translucent HUD keeps its step while its value follows the scene.
fn compare(
    now: &[u32],
    before: &[u32],
    (width, height): (usize, usize),
    grid: (usize, usize),
    channels: Channels,
) -> Vec<Counts> {
    let limit = tolerance(channels.bits) as i16;
    let columns: Vec<u32> = (0..width).map(|x| (x * grid.0 / width) as u32).collect();
    // A cell is no smaller than a pixel and rows of cells may cross tiles, so each tile row
    // counts for itself and the counts are added up.
    let tiles: Vec<(usize, Vec<Counts>)> = (0..height.div_ceil(TILE))
        .into_par_iter()
        .map(|tile| {
            let top = tile * TILE;
            let bottom = (top + TILE).min(height);
            let first = top * grid.1 / height;
            let last = (bottom - 1) * grid.1 / height;
            let mut counts = vec![[0u32; 3]; (last - first + 1) * grid.0];
            let load = |from: &[u32]| -> Vec<Row> {
                (top..bottom)
                    .map(|y| {
                        let mut row = Row::default();
                        row.load(&from[y * width..][..width], channels);
                        row
                    })
                    .collect()
            };
            let (current, old) = (load(now), load(before));
            let mut flags: [Vec<u8>; 7] = std::array::from_fn(|_| vec![0; width]);
            for y in 0..bottom - top {
                // The tile's last row looks up, the others down.
                let other = if top + y + 1 < bottom {
                    y + 1
                } else {
                    y.saturating_sub(1)
                };
                let (code, then) = (&current[y], &old[y]);
                let (beside, beside_then) = (shifted(code), shifted(then));
                let [
                    changed,
                    side,
                    under,
                    side_then,
                    under_then,
                    side_step,
                    under_step,
                ] = &mut flags;
                differ(changed, code, then, limit);
                differ(side, code, &beside, limit);
                differ(under, code, &current[other], limit);
                differ(side_then, then, &beside_then, limit);
                differ(under_then, then, &old[other], limit);
                other_step(side_step, [code, &beside, then, &beside_then], limit);
                other_step(
                    under_step,
                    [code, &current[other], then, &old[other]],
                    limit,
                );
                // The tile's last column looks left, where the step is the same one.
                for x in (TILE - 1..width).step_by(TILE).chain([width - 1]) {
                    if x > 0 && (x % TILE == TILE - 1 || x == width - 1) {
                        let left = if x % TILE == 0 { x } else { x - 1 };
                        // A lone last column of a tile has no neighbour in it.
                        let alone = left == x;
                        side[x] = if alone { 0 } else { side[left] };
                        side_then[x] = if alone { 0 } else { side_then[left] };
                        side_step[x] = if alone { 0 } else { side_step[left] };
                    }
                }
                let cells = &mut counts[((top + y) * grid.1 / height - first) * grid.0..][..grid.0];
                for x in 0..width {
                    let textured = side[x] | under[x];
                    let kept = textured
                        & (side_then[x] | under_then[x])
                        & (1 ^ (side_step[x] | under_step[x]));
                    let changed = changed[x] & (1 ^ kept);
                    let cell = &mut cells[columns[x] as usize];
                    cell[0] += u32::from(changed);
                    cell[1] += u32::from(textured);
                    cell[2] += u32::from(changed & textured);
                }
            }
            (first, counts)
        })
        .collect();
    let mut all = vec![[0u32; 3]; grid.0 * grid.1];
    for (first, counts) in tiles {
        for (sum, count) in all[first * grid.0..].iter_mut().zip(counts) {
            for (sum, count) in sum.iter_mut().zip(count) {
                *sum += count;
            }
        }
    }
    all
}
/// One where a quarter of the pixels changed loses half its score. A cell with little texture
/// keeps it: whether a smooth sky moved tells nothing. A textured cell gains a point when no more
/// than a quarter of its textured pixels changed, and loses half otherwise.
fn score(scores: &mut [u8], counts: &[Counts], source: (usize, usize), grid: (usize, usize)) {
    let edge = |cell: usize, source: usize, grid: usize| (cell * source).div_ceil(grid);
    for (index, (score, [changed, textured, moved])) in scores.iter_mut().zip(counts).enumerate() {
        let (x, y) = (index % grid.0, index / grid.0);
        let total = (edge(x + 1, source.0, grid.0) - edge(x, source.0, grid.0))
            * (edge(y + 1, source.1, grid.1) - edge(y, source.1, grid.1));
        if *changed as usize * 4 > total {
            *score /= 2;
        } else if *textured as usize * 8 >= total {
            *score = if moved * 4 <= *textured {
                score.saturating_add(1)
            } else {
                *score / 2
            };
        }
    }
}

#[cfg(test)]
#[path = "../../../../windows/graphics/src/compute_frame_warp_tests.rs"]
mod tests;
