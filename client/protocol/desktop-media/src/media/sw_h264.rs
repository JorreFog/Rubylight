//! OpenH264 software H.264 decoding: the last-resort floor when FFmpeg has no H.264 software
//! decoder to open, behind the same `send`/`receive` seam as the FFmpeg `VideoDecoder` and
//! mirroring the rav1d AV1 floor (`media::sw_av1`) and the libde265 HEVC floor
//! (`media::sw_hevc`).
//!
//! The `openh264` crate (0.9.10, its default `source` feature) compiles the bundled Cisco
//! OpenH264 C++ from source — `cc`, plus nasm-rs assembly when `nasm` is on PATH (about twice
//! as fast with it, plain C++ without; the crate's `libloading` prebuilt-binary feature is
//! never used, so no MPEG-LA binary terms attach) — behind a safe Rust API:
//! `Decoder::decode` takes NAL units and hands back a borrowed planar 8-bit 4:2:0 picture
//! (`DecodedYUV`) when one is ready. An Annex B access unit — the same bytes the FFmpeg H.264
//! decoder is fed, `media::VideoDecoder::send_packet` passes H.264 data through untrimmed —
//! is split with the crate's `nal_units` and its NALs (parameter sets included, as the unit
//! carries them) are fed one by one. Because a picture borrows the decoder, it is copied into
//! a pooled `AVFrame` (`FRAME_YUV420P`, the kind the presenter uploads) inside `send`, before
//! the next NAL goes in; the seam's outward shape is the siblings': send a unit with its pts,
//! then receive pictures until `Received::None`.
//!
//! Only opened by `VideoDecoder::open_for` for the software rung (`Hardware::None`, H.264) when
//! FFmpeg cannot open its H.264 decoder at all: FFmpeg-first behaviour is unchanged wherever
//! FFmpeg's H.264 decoder opens. OpenH264 decodes 8-bit 4:2:0 only: a 10-bit (Hi10P) or other
//! shape it cannot decode comes back as a decode error (visible at `receive`, after the ready
//! pictures), never as a picture in a wrong kind — FFmpeg remains the decoder for those
//! streams until/unless it is removed later. The crate exposes no colour description (nothing
//! from the SPS VUI), and carries no per-frame timestamp the library would honour, so pictures
//! keep the pooled frame's unspecified colour fields and take the pts of the unit they came out
//! with: the crate flushes OpenH264 after every NAL, so a unit's picture is always its own. A
//! queue of sent pts was wrong here, since a unit without its last slice makes neither a picture
//! nor an error, and its pts went to the next picture. The crate's thread-count setter is its
//! own unsafe, segfault-warned option, so this floor runs OpenH264's default decode whatever
//! `threads` the plumbing asks for.

use std::collections::VecDeque;
use std::ffi::c_int;
use std::ptr;
use std::sync::Arc;

use openh264::decoder::{DecodedYUV, Decoder};
use openh264::formats::YUVSource;

use super::decoder::Received;
use super::ffi::*;
use super::frame::{Frame, FramePool, PlanarFrames};

/// An OpenH264 H.264 decoder with the FFmpeg decoder's seam: [`Self::send`] an access unit with
/// its pts, then [`Self::receive`] pictures until `Received::None`. Synchronous, single
/// threaded (see the module doc): a sent unit's picture is copied out inside the send, so the
/// seam never applies backpressure (`AGAIN` is never returned).
pub(crate) struct SwH264 {
    /// The `openh264` decoder; `None` once a `flush` could not remake it.
    decoder: Option<Decoder>,
    /// Reusable frame headers and planar pixel storage.
    frames: PlanarFrames,
    /// Pictures copied out of the decoder during `send`, waiting for `receive`.
    ready: VecDeque<Frame>,
    /// A NAL OpenH264 refused, or a picture shape with no kind here: surfaced once the ready
    /// pictures are out, as `Received::Error` (the crate's advice is to keep decoding past an
    /// isolated bad NAL and let the decoder recover, so the error waits its turn).
    failed: bool,
}

impl SwH264 {
    /// Opens a decoder, making pictures from `frames` (the uniting `VideoDecoder`'s pool, so
    /// pictures recycle the same structures an FFmpeg decoder's do; a standalone decoder passes
    /// a pool of its own). `threads` is accepted for the plumbing's sake and not used: the
    /// crate's thread setter is unsafe and segfault-warned, so the floor decodes with
    /// OpenH264's default (module doc).
    pub(super) fn with_pool(_threads: c_int, frames: Arc<FramePool>) -> Result<Self, String> {
        let decoder =
            Decoder::new().map_err(|why| format!("openh264 did not open (no decoder: {why})"))?;
        Ok(Self {
            decoder: Some(decoder),
            frames: PlanarFrames::new(frames),
            ready: VecDeque::new(),
            failed: false,
        })
    }

    /// Whether pictures come out on their own time, not the frame they were sent with: never,
    /// as for the FFmpeg software decoders. (A stream's picture reordering is carried inside
    /// OpenH264; its pictures come out in display order.)
    pub(crate) fn asynchronous(&self) -> bool {
        false
    }

    /// Sends one access unit (Annex B, as the FFmpeg H.264 decoder receives it) with `pts`, in
    /// the FFmpeg seam's codes: 0 when OpenH264 took it, -1 when the decoder is gone. An empty
    /// unit takes nothing. The unit's NALs are fed in order (parameter sets first, as the unit
    /// carries them); a picture any of them completes is copied into a pooled frame on the spot,
    /// for `receive`. A refused NAL does not fail the send — decoding continues past it, and the
    /// refusal surfaces at `receive` after the ready pictures (see the field doc). OpenH264 holds
    /// no picture afterwards, so none comes out with a later unit's pts.
    pub(crate) fn send(&mut self, data: &[u8], pts: i64) -> i32 {
        if data.is_empty() {
            return 0;
        }
        let Some(decoder) = self.decoder.as_mut() else {
            return -1;
        };
        for nal in openh264::nal_units(data) {
            match decoder.decode(nal) {
                Ok(Some(picture)) => match picture_frame(&mut self.frames, pts, &picture) {
                    Some(frame) => self.ready.push_back(frame),
                    None => self.failed = true,
                },
                Ok(None) => {}
                Err(_) => self.failed = true,
            }
        }
        // The crate returns a refusal before it flushes. What a refused NAL left behind would
        // otherwise come out with the next unit, and every picture after it one unit late.
        match decoder.flush_remaining() {
            Ok(pictures) => {
                for picture in &pictures {
                    match picture_frame(&mut self.frames, pts, picture) {
                        Some(frame) => self.ready.push_back(frame),
                        None => self.failed = true,
                    }
                }
            }
            Err(_) => self.failed = true,
        }
        0
    }

    /// The next picture OpenH264 has made, copied into a pooled `Frame` at send time:
    /// `Received::None` when none is ready (more input is wanted, or everything queued has come
    /// out), `Received::Error` once a refused NAL's turn comes, or when the decoder is gone.
    pub(crate) fn receive(&mut self) -> Received {
        if let Some(frame) = self.ready.pop_front() {
            return Received::Frame(frame);
        }
        if self.failed {
            self.failed = false;
            return Received::Error;
        }
        if self.decoder.is_none() {
            return Received::Error;
        }
        Received::None
    }

    /// Marks the end of the input. Nothing is left to come out: [`Self::send`] takes every
    /// picture OpenH264 holds. The seam's restart path is [`Self::flush`].
    pub(crate) fn finish(&mut self) {}

    /// Drops everything OpenH264 still holds (queued pictures and decoder state), for a stream
    /// that starts over or a decoder reopened after a failure: the crate exposes no reset, so
    /// the decoder is remade (a failed remake leaves the floor closed until the next open).
    pub(crate) fn flush(&mut self) {
        self.ready.clear();
        self.frames.clear();
        self.failed = false;
        self.decoder = Decoder::new().ok();
    }
}

/// `picture` as a pooled `Frame`: its planes copied into an `AVFrame` buffer of
/// `AV_PIX_FMT_YUV420P`, so `Frame::info` names the `FRAME_YUV420P` kind the presenter uploads
/// (OpenH264's output is 8-bit 4:2:0 by construction; a shape it cannot make never arrives as
/// a picture). `None` when the pool gives no frame or a plane is shorter than its size and
/// stride promise (the crate slices odd-sized chroma short, which no copy here can honour).
/// The colour fields stay at the pooled frame's defaults (unspecified): the crate exposes no
/// SPS VUI colour description, and unspecified chroma location reads as left-sited, as H.264's
/// default (chroma_sample_loc_type 0) is.
fn picture_frame(frames: &mut PlanarFrames, pts: i64, picture: &DecodedYUV<'_>) -> Option<Frame> {
    let (width, height) = picture.dimensions();
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let (stride_y, stride_u, stride_v) = picture.strides();
    frames.picture(
        width.try_into().ok()?,
        height.try_into().ok()?,
        AV_PIX_FMT_YUV420P,
        |target| {
            // Chroma is half-size, rounded up (as FFmpeg's), for 4:2:0.
            let chroma_width = width.div_ceil(2) as usize;
            let chroma_height = height.div_ceil(2) as usize;
            let (width, height) = (width as usize, height as usize);
            copy_plane(
                picture.y(),
                stride_y,
                target.data[0],
                target.linesize[0],
                height,
                width,
            )?;
            copy_plane(
                picture.u(),
                stride_u,
                target.data[1],
                target.linesize[1],
                chroma_height,
                chroma_width,
            )?;
            copy_plane(
                picture.v(),
                stride_v,
                target.data[2],
                target.linesize[2],
                chroma_height,
                chroma_width,
            )?;
            target.pts = pts;
            Some(())
        },
    )
}

/// Copies `rows` rows of `cols` bytes from an OpenH264 plane (byte stride `stride`, possibly
/// wider than a row) into an `AVFrame` plane. `None` when either stride cannot hold a row, or
/// the source plane is shorter than the rows it promises.
fn copy_plane(
    source: &[u8],
    stride: usize,
    target: *mut u8,
    target_stride: c_int,
    rows: usize,
    cols: usize,
) -> Option<()> {
    let target_stride = usize::try_from(target_stride)
        .ok()
        .filter(|&width| width >= cols)?;
    if stride < cols || target.is_null() {
        return None;
    }
    let needed = stride
        .checked_mul(rows.checked_sub(1)?)?
        .checked_add(cols)?;
    if source.len() < needed {
        return None;
    }
    // SAFETY: The checks above hold: the source plane holds `rows` rows of `cols` bytes at this
    // stride (within its length) and the target is an `AVFrame` plane of at least that row
    // size, so every copy stays inside both planes.
    unsafe {
        for row in 0..rows {
            ptr::copy_nonoverlapping(
                source.as_ptr().add(row * stride),
                target.add(row * target_stride),
                cols,
            );
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::AGAIN;
    use super::*;

    /// The bundled 1080p60 H.264 clip's samples (access units, as a stream's frames).
    fn clip() -> crate::mp4::Clip {
        crate::mp4::read(crate::latency_bench::H264_CLIP).expect("the bundled H.264 clip")
    }

    /// Sends one sample and takes the picture it makes ready (a reordered stream may hold
    /// it — or an earlier frame's — for a later sample), as the pipeline's `feed` does:
    /// `AGAIN` reads the ready pictures first, then the frame goes again.
    fn decode_step(decoder: &mut SwH264, sample: &[u8], pts: i64) -> Option<Frame> {
        let mut status = decoder.send(sample, pts);
        if status == AGAIN {
            while matches!(decoder.receive(), Received::Frame(_)) {}
            status = decoder.send(sample, pts);
        }
        assert_eq!(status, 0, "openh264 refused frame {pts} ({status})");
        let mut picture = None;
        loop {
            match decoder.receive() {
                Received::Frame(frame) => picture = Some(frame),
                Received::None => return picture,
                Received::Error => panic!("openh264 failed frame {pts}"),
            }
        }
    }

    /// The pts of the pictures one unit makes, and whether an error came after them.
    fn outcome(decoder: &mut SwH264, unit: &[u8], pts: i64) -> (Vec<i64>, bool) {
        assert_eq!(decoder.send(unit, pts), 0);
        let mut pictures = Vec::new();
        let mut failed = false;
        loop {
            match decoder.receive() {
                Received::Frame(frame) => pictures.push(frame.info().pts),
                Received::Error => failed = true,
                Received::None => return (pictures, failed),
            }
        }
    }

    /// Drains every picture still held (the end of the input), as a stream's last frames do.
    fn drain(decoder: &mut SwH264) -> Vec<Frame> {
        decoder.finish();
        let mut pictures = Vec::new();
        loop {
            match decoder.receive() {
                Received::Frame(frame) => pictures.push(frame),
                Received::None => return pictures,
                Received::Error => panic!("openh264 failed while draining"),
            }
        }
    }

    #[test]
    fn decodes_the_bundled_h264_clip_into_presentable_pictures() {
        let clip = clip();
        assert_eq!(
            (clip.codec, clip.width, clip.height),
            (crate::mp4::Codec::H264, 1920, 1080),
            "the 24-frame 1080p60 clip"
        );
        assert_eq!(clip.samples.len(), 24);
        let mut decoder = SwH264::with_pool(0, Arc::new(FramePool::new())).expect("openh264 opens");
        assert!(!decoder.asynchronous());
        let mut pictures: Vec<Frame> = Vec::new();
        for (index, sample) in clip.samples.iter().enumerate() {
            if let Some(picture) = decode_step(&mut decoder, sample, index as i64) {
                assert_eq!(picture.info().pts, index as i64, "its own unit's pts");
                pictures.push(picture);
            }
        }
        pictures.extend(drain(&mut decoder));
        assert_eq!(
            pictures.len(),
            clip.samples.len(),
            "every sample made exactly one picture"
        );
        // Each frame's pts exactly once, every picture the clip's size and the 8-bit 4:2:0 kind
        // the presenter uploads.
        let mut seen_pts = vec![false; clip.samples.len()];
        for picture in &pictures {
            let info = picture.info();
            assert_eq!((info.width, info.height), (1920, 1080));
            assert_eq!(info.kind, super::super::FRAME_YUV420P);
            assert_eq!(info.ten_bit, 0);
            let pts = usize::try_from(info.pts).expect("a pts of the clip's own");
            assert!(!seen_pts[pts], "pts {pts} made two pictures");
            seen_pts[pts] = true;
        }
        assert!(
            seen_pts.iter().all(|&seen| seen),
            "no sample's picture is missing"
        );
        // The first picture really decoded (not a black plane): its luma varies and checksums
        // non-zero. It stays held while its planes are read (dropping it would unref the
        // buffers the pool structure recycles).
        let info = pictures[0].info();
        let mut seen = [false; 256];
        let mut checksum: u64 = 0;
        // SAFETY: The picture is held by `pictures`, a live 1920-wide plane of the clip's size.
        unsafe {
            for row in 0..4 {
                let line = info.data[0].add(row * info.linesize[0] as usize);
                for &byte in std::slice::from_raw_parts(line, 256) {
                    seen[byte as usize] = true;
                    checksum = checksum.wrapping_add(u64::from(byte));
                }
            }
        }
        assert!(
            checksum != 0,
            "the first frame's sampled luma checksums non-zero"
        );
        assert!(
            seen.iter().filter(|&&v| v).count() > 1,
            "the first frame's luma is not one flat colour"
        );
    }

    #[test]
    fn corrupt_or_empty_nal_units_do_not_shift_subsequent_frame_pts() {
        let clip = clip();
        let mut decoder = SwH264::with_pool(0, Arc::new(FramePool::new())).expect("openh264 opens");

        // Frame 0 decodes with pts = 100.
        let frame0 = decode_step(&mut decoder, &clip.samples[0], 100).expect("frame 0 decodes");
        assert_eq!(frame0.info().pts, 100);

        // Non-Annex-B bytes (0 NAL units) make nothing.
        assert_eq!(outcome(&mut decoder, &[1, 2, 3], 200), (vec![], false));

        // Malformed Annex-B slice triggers an error without leaving stale pts = 300 queued.
        assert_eq!(decoder.send(&[0, 0, 0, 1, 0x61, 0xFF, 0xFF], 300), 0);
        let mut saw_error = false;
        loop {
            match decoder.receive() {
                Received::Error => saw_error = true,
                Received::None => break,
                Received::Frame(_) => {}
            }
        }
        assert!(saw_error, "corrupt slice should report Received::Error");

        // Subsequent valid IDR + P samples retain their own exact PTS (never 200 or 300).
        let recovered =
            decode_step(&mut decoder, &clip.samples[0], 400).expect("valid IDR decodes");
        assert_eq!(recovered.info().pts, 400);
        let next = decode_step(&mut decoder, &clip.samples[1], 500).expect("valid P frame decodes");
        assert_eq!(next.info().pts, 500);
    }

    /// OpenH264 waits for the rest of a unit whose last slice is missing: no picture, and no
    /// error either. Its pts once went to the next picture, and each later one was a frame off.
    #[test]
    fn a_unit_without_its_last_slice_does_not_shift_later_frames_pts() {
        let clip = clip();
        let whole = &clip.samples[1];
        let last_slice = openh264::nal_units(whole).last().expect("a slice");
        assert!(openh264::nal_units(whole).count() > 1, "several slices");
        let cut = &whole[..whole.len() - last_slice.len()];

        for key_frame_follows in [true, false] {
            let mut decoder =
                SwH264::with_pool(0, Arc::new(FramePool::new())).expect("openh264 opens");
            assert_eq!(
                outcome(&mut decoder, &clip.samples[0], 100),
                (vec![100], false)
            );
            assert_eq!(
                outcome(&mut decoder, cut, 200),
                (vec![], false),
                "neither a picture nor an error"
            );
            if !key_frame_follows {
                // It refers to the picture that never came.
                assert_eq!(outcome(&mut decoder, &clip.samples[2], 300), (vec![], true));
            }
            // OpenH264 reports the unfinished picture now. The key frame decodes all the same.
            assert_eq!(outcome(&mut decoder, &clip.samples[0], 400).0, [400]);
            for (index, sample) in clip.samples[1..5].iter().enumerate() {
                let pts = 500 + index as i64;
                assert_eq!(outcome(&mut decoder, sample, pts), (vec![pts], false));
            }
        }
    }

    /// The `gpu_bench` pattern, for the CPU floor: decode the bundled 1080p60 H.264 clip in
    /// passes and report the median frame time (warmup pass excluded, key frames excluded),
    /// which is the 60 fps capability of the software rung. Release build.
    #[test]
    #[ignore = "cpu bench: run in release with --ignored --nocapture"]
    fn bench_sw_h264_decode_latency() {
        let clip = clip();
        let mut decoder = SwH264::with_pool(0, Arc::new(FramePool::new())).expect("openh264 opens");
        let mut times: Vec<u128> = Vec::new();
        let mut pictures = 0;
        for pass in 0..5 {
            // Each pass starts again at the key frame, as a stream's IDR would.
            decoder.flush();
            for (index, sample) in clip.samples.iter().enumerate() {
                let started = Instant::now();
                if decode_step(&mut decoder, sample, index as i64).is_some() {
                    pictures += 1;
                    if pass > 0 && index > 0 {
                        times.push(started.elapsed().as_nanos());
                    }
                }
            }
            pictures += drain(&mut decoder).len();
        }
        assert!(
            pictures >= 5 * clip.samples.len(),
            "every pass decoded the clip ({pictures} pictures)"
        );
        times.sort_unstable();
        let median_ns = times[times.len() / 2];
        let median_ms = median_ns as f64 / 1_000_000.0;
        eprintln!(
            "BENCH bench_sw_h264_decode_latency codec=h264 api=openh264 threads=1 {}x{} median_us={} median_ms={median_ms:.3} fps_equiv={:.1}",
            clip.width,
            clip.height,
            median_ns / 1000,
            1000.0 / median_ms,
        );
        assert!(
            median_ns < 16_666_667,
            "openh264 must decode 1080p60 (median {median_ms:.3} ms/frame); run in release"
        );
    }
}
