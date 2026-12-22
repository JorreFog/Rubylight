//! Recovery after this PC's own network adapter refused packets.
//!
//! The picture it refused is answered with a keyframe, which is up to eight ordinary pictures
//! large. Sent at the route's pace it goes straight into the queue that was full a moment ago, and
//! an adapter that is still slow refuses the keyframe too.
use super::{overhead, paced_send_buffer, two_frames};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// How long after a refusal recovery pictures are held back.
pub const REFUSAL_CARE: Duration = Duration::from_secs(1);

/// When the adapter last refused part of a picture. Written by the sender, read by the encoder.
pub struct SendRefusal {
    base: Instant,
    /// Microseconds after `base` until which to be careful; zero for none.
    until_us: AtomicU64,
}

impl Default for SendRefusal {
    fn default() -> Self {
        Self {
            base: Instant::now(),
            until_us: AtomicU64::new(0),
        }
    }
}

impl SendRefusal {
    pub fn refused(&self, now: Instant) {
        self.until_us
            .fetch_max(self.us(now + REFUSAL_CARE), Ordering::AcqRel);
    }

    pub fn recent(&self, now: Instant) -> bool {
        self.us(now) < self.until_us.load(Ordering::Acquire)
    }

    fn us(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.base).as_micros() as u64
    }
}

/// The pace of a recovery picture right after a refusal: half of `pace_bps`, but not below
/// `safe_bps`, the Wi-Fi rate of this stream. With [`recovery_cap_after_refusal`] the largest
/// picture takes no longer than the largest one at the full pace.
pub fn recovery_pace_after_refusal(pace_bps: u64, safe_bps: u64) -> u64 {
    pace_bps.min((pace_bps / 2).max(safe_bps))
}

/// `cap`, the payload limit of a recovery picture, held to half of [`paced_send_buffer`] with
/// parity and headers: 512 KiB up to 840 Mbps, which is five milliseconds at 800 Mbps. Never
/// below two ordinary pictures, as [`super::recovery_frame_cap`].
pub fn recovery_cap_after_refusal(
    cap: u64,
    pace_bps: u64,
    bitrate_kbps: u32,
    period: Duration,
    fec_percent: usize,
    packet_size: usize,
    ipv6: bool,
) -> u64 {
    let half = (paced_send_buffer(pace_bps) / 2) as f64;
    let payload = packet_size.saturating_sub(16).max(1) as f64;
    let wire = packet_size.saturating_add(48 + overhead(ipv6)) as f64;
    let expansion = wire / payload * (1. + fec_percent.min(100) as f64 / 100.);
    cap.min(((half / expansion) as u64).max(two_frames(bitrate_kbps, period)))
}
