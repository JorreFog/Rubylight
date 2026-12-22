//! What the session adds around [`LinkRate`](crate::link_rate::LinkRate): the
//! lock-free record of what the video sender sent, and the state the host
//! needs to apply the controller's answer.
//!
//! The sender thread must never wait for the controller's lock, so each frame
//! it sends is one store into [`SentLog`], and the control thread drains the
//! log into the controller before it reads a client report or ticks.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

use crate::link_rate::LinkRate;

/// Minimum interval between updates of the host's busy verdict.
pub(crate) const BUSY_WINDOW: Duration = Duration::from_millis(500);

/// The share of its bitrate in payload bytes that makes an H.26x stream busy.
pub const BYTE_SHARE: f64 = 0.6;
/// The same for PyroWave: its rate control holds each picture to one frame's
/// budget, and a moving game scene fills about 58 % of it (2026-10-29: 239 of
/// 414 KB at 200 Mbps), payload only. At 60 % such a stream never probed back
/// up. A static desktop is still idle by its frame count.
pub const PYROWAVE_BYTE_SHARE: f64 = 0.3;

/// Frames kept. The control thread drains every few milliseconds; a drain more
/// than this many frames late (17 s at 60 fps) loses the oldest frames.
const LOG: usize = 1024;

/// One slot per recent wire frame, written by the video sender only.
///
/// Each slot pairs an even/odd seq-lock sequence counter with two payload
/// words: `frame << 32 | packets` and `wire_bytes << 32 | ms` (milliseconds
/// since the log started). `head` counts the frames written and is stored last
/// with release ordering, so a reader that loads it sees whole slots below it.
struct SentSlot {
    seq: AtomicU64,
    words: [AtomicU64; 2],
}

pub struct SentLog {
    started: Instant,
    head: AtomicU64,
    live: AtomicBool,
    slots: Box<[SentSlot]>,
}

impl SentLog {
    pub fn new(started: Instant) -> Self {
        Self {
            started,
            head: AtomicU64::new(0),
            live: AtomicBool::new(false),
            slots: (0..LOG)
                .map(|_| SentSlot {
                    seq: AtomicU64::new(0),
                    words: [AtomicU64::new(0), AtomicU64::new(0)],
                })
                .collect(),
        }
    }

    /// Whether a controller reads the log. The sender and the control thread
    /// skip everything while it is off.
    pub fn live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }

    pub fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::Relaxed);
    }

    /// The frames written so far; a reader starting now sees only later ones.
    pub fn head(&self) -> u64 {
        self.head.load(Ordering::Acquire)
    }

    /// Record a frame the sender sent: its wire frame number, packets (data and
    /// parity) and wire bytes. One store per word, no lock, no allocation.
    /// Call from one thread at a time (the sender's, in frame order).
    pub fn record(&self, frame: u32, packets: u32, wire_bytes: u64, now: Instant) {
        if !self.live() {
            return;
        }
        let n = self.head.load(Ordering::Relaxed);
        let slot = &self.slots[n as usize % LOG];
        let ms = now.saturating_duration_since(self.started).as_millis() as u32;
        let seq = (n / LOG as u64) * 2;
        // Mark the slot odd (write in progress) and emit a release fence so
        // any reader observing either word below via an acquire load also
        // sees the odd sequence in the closing check.
        slot.seq.store(seq + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        slot.words[0].store(
            u64::from(frame) << 32 | u64::from(packets),
            Ordering::Relaxed,
        );
        slot.words[1].store(
            u64::from(wire_bytes.min(u64::from(u32::MAX)) as u32) << 32 | u64::from(ms),
            Ordering::Relaxed,
        );
        slot.seq.store(seq + 2, Ordering::Release);
        self.head.store(n + 1, Ordering::Release);
    }

    /// Frames recorded since `cursor`, oldest first, as `(frame, packets,
    /// wire_bytes, sent_at)`. Moves the cursor to the head. Frames the sender
    /// has already overwritten are skipped.
    pub fn drain(&self, cursor: &mut u64, mut each: impl FnMut(u32, u32, u32, Instant)) {
        let head = self.head.load(Ordering::Acquire);
        // The slot being written next is the oldest one in a full ring.
        let first = (*cursor).max(head.saturating_sub(LOG as u64 - 2));
        for n in first..head {
            let slot = &self.slots[n as usize % LOG];
            let expected = (n / LOG as u64) * 2 + 2;
            let s1 = slot.seq.load(Ordering::Acquire);
            if s1 != expected {
                continue;
            }
            // Acquire word loads pair with `fence(Ordering::Release)` in
            // `record` and prevent the closing `seq` check from hoisting.
            let a = slot.words[0].load(Ordering::Acquire);
            let b = slot.words[1].load(Ordering::Acquire);
            let s2 = slot.seq.load(Ordering::Relaxed);
            if s2 != s1 {
                continue;
            }
            each(
                (a >> 32) as u32,
                a as u32,
                (b >> 32) as u32,
                self.started + Duration::from_millis(b & 0xffff_ffff),
            );
        }
        *cursor = head;
    }
}

/// The controller with the session's bookkeeping around it, behind one mutex.
pub struct LinkControl {
    pub rate: LinkRate,
    /// Read position in the [`SentLog`].
    pub cursor: u64,
    /// The encoder bitrate before the controller lowered it, put back when the
    /// controller returns to the requested rate.
    pub restore: Option<u32>,
    /// The controller is below the requested rate.
    pub limited: bool,
    /// The loss share (0..1) behind the last step down, for the warning text.
    pub loss_share: f64,
    /// The lowest encoder bitrate (kbps) of this episode, for the warning text;
    /// the console's badge shows the current one.
    pub lowest_kbps: u32,
    /// When the last change was logged at INFO.
    pub logged: Option<Instant>,
    /// The no-room PyroWave floor (see [`LinkRate::pyrowave_no_room`]) was
    /// logged at WARN; later ones of this stream go to INFO.
    pub floor_warned: bool,
    sample: Option<(Instant, u64, u64)>,
    busy: bool,
}

impl Default for LinkControl {
    fn default() -> Self {
        Self::new(LinkRate::default(), 0)
    }
}

impl LinkControl {
    pub fn new(rate: LinkRate, cursor: u64) -> Self {
        Self {
            rate,
            cursor,
            restore: None,
            limited: false,
            loss_share: 0.,
            lowest_kbps: 0,
            logged: None,
            floor_warned: false,
            sample: None,
            busy: false,
        }
    }

    /// Feed what the sender recorded since the last drain to the controller.
    pub fn drain(&mut self, log: &SentLog) {
        let Self { rate, cursor, .. } = self;
        log.drain(cursor, |frame, packets, bytes, at| {
            rate.on_sent(frame, packets, bytes, at);
        });
    }

    /// Whether video is busy, as the legacy controller defines it: over the
    /// last sample (at least 500 ms, at most 2 s old) a running source whose
    /// frames carry `byte_share` of their bytes ([`BYTE_SHARE`],
    /// [`PYROWAVE_BYTE_SHARE`], [`crate::network_pacing::traffic_busy`]). A
    /// static desktop sends almost nothing, so a probe sent then proves nothing.
    pub fn busy(
        &mut self,
        now: Instant,
        frames: u64,
        bytes: u64,
        period: Duration,
        kbps: u32,
        byte_share: f64,
    ) -> bool {
        let Some((at, before_frames, before_bytes)) = self.sample else {
            self.sample = Some((now, frames, bytes));
            return false;
        };
        let elapsed = now.saturating_duration_since(at);
        if elapsed < BUSY_WINDOW {
            return self.busy;
        }
        self.sample = Some((now, frames, bytes));
        self.busy = elapsed <= Duration::from_secs(2)
            && crate::network_pacing::traffic_busy(
                elapsed,
                frames.saturating_sub(before_frames),
                bytes.saturating_sub(before_bytes),
                period,
                kbps,
                byte_share,
            );
        self.busy
    }

    /// The client set the bitrate itself: the controller stays off and the
    /// bitrate it lowered is no longer ours to put back.
    pub fn takeover(&mut self) {
        self.rate.client_takeover();
        self.restore = None;
        self.limited = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_hands_over_frames_in_order_and_only_once() {
        let started = Instant::now();
        let log = SentLog::new(started);
        log.record(1, 10, 1000, started);
        assert_eq!(
            log.head(),
            0,
            "nothing is recorded while no controller reads"
        );
        log.set_live(true);
        let mut cursor = 0;
        let mut seen = Vec::new();
        for frame in 1..=3u32 {
            log.record(
                frame,
                frame * 10,
                u64::from(frame) * 1000,
                started + Duration::from_millis(u64::from(frame) * 16),
            );
        }
        log.drain(&mut cursor, |f, p, b, at| {
            seen.push((f, p, b, at.duration_since(started).as_millis()))
        });
        assert_eq!(
            seen,
            [(1, 10, 1000, 16), (2, 20, 2000, 32), (3, 30, 3000, 48)]
        );
        log.drain(&mut cursor, |f, _, _, _| panic!("frame {f} seen twice"));
        log.record(4, 1, u64::MAX, started);
        log.drain(&mut cursor, |f, _, b, _| assert_eq!((f, b), (4, u32::MAX)));
    }

    #[test]
    fn a_reader_racing_the_sender_never_sees_a_torn_slot() {
        use std::sync::Arc;
        let started = Instant::now();
        let log = Arc::new(SentLog::new(started));
        log.set_live(true);
        let writer = {
            let log = log.clone();
            std::thread::spawn(move || {
                for frame in 0..200_000u32 {
                    // Every word of a slot says the same frame.
                    log.record(frame, frame, u64::from(frame), started);
                }
            })
        };
        let mut cursor = 0;
        let mut seen = 0usize;
        while !writer.is_finished() {
            log.drain(&mut cursor, |frame, packets, bytes, _| {
                assert_eq!((packets, bytes), (frame, frame), "torn slot");
                seen += 1;
            });
        }
        writer.join().unwrap();
        log.drain(&mut cursor, |frame, packets, bytes, _| {
            assert_eq!((packets, bytes), (frame, frame), "torn slot");
            seen += 1;
        });
        assert!(seen > 0);
    }

    #[test]
    fn a_reader_that_fell_behind_loses_the_oldest_frames_not_the_newest() {
        let started = Instant::now();
        let log = SentLog::new(started);
        log.set_live(true);
        for frame in 0..3000u32 {
            log.record(frame, 1, 1, started);
        }
        let mut cursor = 0;
        let mut frames = Vec::new();
        log.drain(&mut cursor, |f, _, _, _| frames.push(f));
        assert_eq!(frames.last(), Some(&2999));
        assert!(frames.len() < LOG);
        assert!(frames.windows(2).all(|w| w[1] == w[0] + 1));
    }

    #[test]
    fn video_is_busy_only_at_most_of_its_rate() {
        let t0 = Instant::now();
        let period = Duration::from_micros(16_667);
        let mut link = LinkControl::default();
        // 10 Mbps for one second is 1.25 MB.
        assert!(!link.busy(t0, 0, 0, period, 10_000, BYTE_SHARE));
        let t1 = t0 + Duration::from_secs(1);
        assert!(link.busy(t1, 60, 1_250_000, period, 10_000, BYTE_SHARE));
        let t2 = t1 + Duration::from_secs(1);
        assert!(
            !link.busy(t2, 62, 1_250_100, period, 10_000, BYTE_SHARE),
            "a static picture"
        );
        // Between samples the last verdict stands.
        assert!(!link.busy(
            t2 + Duration::from_millis(100),
            90,
            9_000_000,
            period,
            10_000,
            BYTE_SHARE
        ));
    }

    #[test]
    fn a_game_below_the_stream_rate_is_busy_when_its_frames_are_full() {
        // 60 fps on a 120 fps stream, 30 on 60, a film on either, 60 on 240.
        for (fps, stream) in [(60, 120), (30, 60), (24, 60), (24, 120), (60, 240)] {
            let t0 = Instant::now();
            let second = Duration::from_secs(1);
            let period = second / stream;
            // 10 Mbps is 1.25 MB a second at the full stream rate.
            let full = 1_250_000 * fps / u64::from(stream);
            let mut link = LinkControl::default();
            link.busy(t0, 0, 0, period, 10_000, BYTE_SHARE);
            let game = full * 9 / 10;
            assert!(
                link.busy(t0 + second, fps, game, period, 10_000, BYTE_SHARE),
                "{fps} on {stream}"
            );
            // A dark scene that needs a third of it proves nothing.
            let dark = game + full / 3;
            assert!(!link.busy(t0 + second * 2, fps * 2, dark, period, 10_000, BYTE_SHARE));
        }
    }

    /// Review 2026-10-29: a PyroWave game scene fills about 58 % of its frame
    /// budget, under the 60 % that makes H.26x busy, so a cut PyroWave stream
    /// never probed back up.
    #[test]
    fn a_pyrowave_game_scene_is_busy_and_its_static_desktop_is_not() {
        let t0 = Instant::now();
        let period = Duration::from_micros(16_667);
        // 200 Mbps for one second is 25 MB; the scene sends 58 % of it.
        let scene = 25_000_000 * 58 / 100;
        for (share, busy) in [(PYROWAVE_BYTE_SHARE, true), (BYTE_SHARE, false)] {
            let mut link = LinkControl::default();
            link.busy(t0, 0, 0, period, 200_000, share);
            let t1 = t0 + Duration::from_secs(1);
            assert_eq!(link.busy(t1, 60, scene, period, 200_000, share), busy);
        }
        // A still desktop sends full pictures at the rate set for it only.
        let mut link = LinkControl::default();
        link.busy(t0, 0, 0, period, 200_000, PYROWAVE_BYTE_SHARE);
        let t1 = t0 + Duration::from_secs(1);
        assert!(!link.busy(t1, 20, 25_000_000 / 3, period, 200_000, PYROWAVE_BYTE_SHARE));
    }

    #[test]
    fn sent_log_seqlock_skips_in_progress_and_overwritten_slots() {
        let started = Instant::now();
        let log = SentLog::new(started);
        log.set_live(true);
        for frame in 0..5u32 {
            log.record(frame, frame + 1, u64::from(frame + 10), started);
        }
        // Simulate an in-progress writer holding slot 2 at an odd seq-lock counter.
        log.slots[2].seq.store(1, Ordering::Release);
        // Simulate slot 3 having already been overwritten by a later lap.
        log.slots[3].seq.store(4, Ordering::Release);

        let mut cursor = 0;
        let mut seen = Vec::new();
        log.drain(&mut cursor, |f, p, b, _| seen.push((f, p, b)));
        assert_eq!(seen, [(0, 1, 10), (1, 2, 11), (4, 5, 14)]);
        assert_eq!(cursor, 5);
    }
}
