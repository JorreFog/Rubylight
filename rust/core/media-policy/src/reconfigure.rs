//! Mid-stream resolution and frame-rate changes requested by the client.
//!
//! A client whose display changes during a stream (a foldable opening its inner
//! screen, a resized window) sends a [`Request`] (control message 0x5532). The
//! control thread records it in [`Reconfiguration`]; the session loop takes the
//! latest request once the client has stopped sending for [`Reconfiguration::SETTLE`],
//! rebuilds the encoder at the new size and rate and starts the new size with a
//! keyframe. A client that never sends 0x5532 keeps the mode it negotiated.
use crate::rtsp::Negotiated;
use std::time::{Duration, Instant};

pub use rubylight_protocol::control::{RECONFIGURE_MESSAGE_TYPE, Reconfigure as Request};

/// The stream's video mode: the size the client asks for (which the display
/// keeps) and the stream rate. The coded picture may be smaller under the
/// host's `max_stream_resolution` cap; [`Mode::applied`] is that size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps_millihz: u32,
}
impl Mode {
    /// The mode the client asked for: the display's size and the stream rate.
    pub fn of(stream: &Negotiated) -> Self {
        let (width, height) = stream.display_size();
        Self {
            width,
            height,
            fps_millihz: stream.fps_millihz(),
        }
    }
    /// The mode the encoder runs at: the capped picture size and the rate.
    pub fn applied(stream: &Negotiated) -> Self {
        Self {
            width: stream.width,
            height: stream.height,
            fps_millihz: stream.fps_millihz(),
        }
    }
    pub fn from_request(request: &Request) -> Self {
        Self {
            width: u32::from(request.width),
            height: u32::from(request.height),
            fps_millihz: request.fps_millihz,
        }
    }
    /// Time between two frames at this mode's rate.
    pub fn period(&self) -> Duration {
        crate::framegen::Rate(self.fps_millihz).period()
    }
    /// The stream configuration at this mode: the display keeps this size,
    /// and the picture is coded no larger than the host's `cap`. Everything
    /// else stays as negotiated.
    pub fn apply_to(&self, stream: &mut Negotiated, cap: Option<(u32, u32)>) {
        stream.set_display_size((self.width, self.height), cap);
        stream.rate_millihz = self.fps_millihz;
        stream.fps = self.fps_millihz.saturating_add(500) / 1000;
    }
}
impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{}@{}",
            self.width,
            self.height,
            crate::framegen::Rate(self.fps_millihz)
        )
    }
}

/// Why a session does not switch modes, or `None` when it can.
pub fn refusal(stream: &Negotiated, enabled: bool) -> Option<&'static str> {
    if !enabled {
        Some("stream_reconfigure is off for this stream")
    } else if stream.chroma_packing != 0 {
        Some("packed full-chroma geometry is negotiated at connection; reconnect to change it")
    } else if stream.codec == 3 {
        // Its sender, error correction and bitrate floor are sized at connect.
        Some("PyroWave streams keep the mode they connected with")
    } else {
        None
    }
}

/// What became of a 0x5532 payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Malformed, an unknown version, or a size or rate outside the protocol's limits.
    Invalid,
    /// The stream already runs at this mode; a pending request is withdrawn.
    Unchanged,
    /// Applied once the client has stopped sending for [`Reconfiguration::SETTLE`].
    Queued(Mode),
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    mode: Mode,
    since: Instant,
}

/// A session's requested and current mode. The control thread records requests;
/// the session loop takes them at a frame boundary. `current` is the size the
/// client asked for, which its display keeps; `applied` is the picture the
/// encoder codes under the host's `max_stream_resolution` cap.
#[derive(Debug)]
pub struct Reconfiguration {
    current: Mode,
    applied: Mode,
    pending: Option<Pending>,
    switched_at: Option<Instant>,
}
impl Reconfiguration {
    /// A burst of requests (a window being resized, a hinge moving) is applied
    /// once, with the latest request, after this long without another.
    pub const SETTLE: Duration = Duration::from_millis(200);
    /// Each switch rebuilds the encoder and costs a keyframe: at most one a second.
    pub const MIN_INTERVAL: Duration = Duration::from_secs(1);

    /// A stream with no host cap: the client's size is the coded one.
    pub fn new(current: Mode) -> Self {
        Self {
            current,
            applied: current,
            pending: None,
            switched_at: None,
        }
    }
    /// The stream as negotiated: the size its client asked for, and the coded
    /// size the host's cap left it.
    pub fn of(stream: &Negotiated) -> Self {
        Self {
            current: Mode::of(stream),
            applied: Mode::applied(stream),
            pending: None,
            switched_at: None,
        }
    }
    /// The mode the stream is set to, as the client asked for it.
    pub fn current(&self) -> Mode {
        self.current
    }
    /// The size and rate the encoder runs at: [`Self::current`] under the cap.
    pub fn applied(&self) -> Mode {
        self.applied
    }
    /// The session loop switched the encoder to `applied` for the current mode.
    pub fn applied_now(&mut self, applied: Mode) {
        self.applied = applied;
    }
    /// The mode the stream switches to next: the pending request's, else the current one.
    pub fn requested(&self) -> Mode {
        self.pending.map_or(self.current, |pending| pending.mode)
    }
    /// Records a 0x5532 payload.
    pub fn on_payload(&mut self, now: Instant, payload: &[u8]) -> Outcome {
        match Request::decode(payload) {
            Some(request) => self.on_request(now, Mode::from_request(&request)),
            None => Outcome::Invalid,
        }
    }
    pub fn on_request(&mut self, now: Instant, mode: Mode) -> Outcome {
        if mode == self.current {
            self.pending = None;
            return Outcome::Unchanged;
        }
        // The same request again does not restart the wait, so a client repeating
        // it cannot hold the switch off.
        if self.pending.is_none_or(|pending| pending.mode != mode) {
            self.pending = Some(Pending { mode, since: now });
        }
        Outcome::Queued(mode)
    }
    /// The request to apply now: the latest one, once none has come for
    /// [`Self::SETTLE`] and the last switch is [`Self::MIN_INTERVAL`] ago. It becomes
    /// the current mode; call [`Self::refused`] if the session does not switch.
    pub fn take_due(&mut self, now: Instant) -> Option<Mode> {
        let pending = self.pending?;
        let settled = now.saturating_duration_since(pending.since) >= Self::SETTLE;
        let spaced = self
            .switched_at
            .is_none_or(|at| now.saturating_duration_since(at) >= Self::MIN_INTERVAL);
        if !settled || !spaced {
            return None;
        }
        self.pending = None;
        self.switched_at = Some(now);
        self.current = pending.mode;
        Some(pending.mode)
    }
    /// The session did not switch and stays at `current`, coding `applied`.
    pub fn refused(&mut self, current: Mode, applied: Mode) {
        self.current = current;
        self.applied = applied;
        if self.pending.is_some_and(|pending| pending.mode == current) {
            self.pending = None;
        }
    }
}

/// How the session loop paces frames at a stream rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    /// Time between two frames at the stream rate.
    pub period: Duration,
    /// Delay before repeating a recent picture, including between game frames.
    pub static_period: Duration,
    /// Resend interval once a picture has stayed still for a quarter second.
    idle_period: Duration,
    /// Resend interval once nothing at all has changed for [`Rates::STILL_AFTER`].
    still_period: Duration,
    /// An unchanged picture is resent below the stream rate.
    pub limit_static_rate: bool,
}

/// Since when a Desktop session has shown the same thing. A game has none.
#[derive(Clone, Copy, Debug)]
pub struct StillDesktop {
    /// The last change to the desktop itself.
    desktop: Instant,
    /// The last change to the picture the device gets, a pointer drawn into it included.
    picture: Instant,
}
impl StillDesktop {
    pub fn new(now: Instant) -> Self {
        Self {
            desktop: now,
            picture: now,
        }
    }
    /// A new capture was encoded. Without `desktop_updated` only the pointer changed, which is
    /// in the picture unless the device draws it. A capture from before the last change, which a
    /// new encoder takes again, changes nothing.
    pub fn submitted(
        &mut self,
        captured: Instant,
        desktop_updated: bool,
        pointer_in_picture: bool,
    ) {
        if desktop_updated {
            self.desktop = self.desktop.max(captured);
        }
        if desktop_updated || pointer_in_picture {
            self.picture = self.picture.max(captured);
        }
    }
}

/// How an unchanged picture is resent now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resend {
    /// Time from one resend to the next.
    pub period: Duration,
    /// Below the stream rate, so off the stream's own grid.
    pub limited: bool,
}

impl Rates {
    /// How long nothing may change before a fixed-refresh Desktop is resent more slowly.
    pub const STILL_AFTER: Duration = Duration::from_secs(5);
    /// Aimed-at resends a second then. Not lower: a phone's Wi-Fi can doze after 100 ms without a
    /// packet, and the first new picture would wait for it to wake. Nightjar's display checks
    /// also need 15 pictures a second to judge anything.
    const STILL_FPS: f64 = 30.;

    /// `minimum_fps_target` as configured. On fixed-refresh streams, an unset,
    /// zero or unreadable value matches the client's stream rate so a still
    /// screen stays in step with the display. Automatic VRR waits 50 ms between
    /// game frames to avoid inserting repeats into 24 or 30 fps content. Once
    /// still, a Desktop session refreshes at up to 48 fps. On fixed refresh, a Desktop where
    /// nothing changes for five seconds is resent about 30 times a second, so an idle stream
    /// does not encode at the full rate (#180). Explicit rates apply throughout.
    pub fn new(stream: &Negotiated, minimum_fps_target: &str) -> Self {
        let fps = f64::from(stream.fps_millihz()) / 1000.;
        let period = crate::framegen::Rate(stream.fps_millihz()).period();
        let explicit = butterpollo_config::config::number_text(minimum_fps_target)
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.)
            .map(|value| value.clamp(1., fps.max(1.)));
        let minimum = explicit.or_else(|| {
            stream
                .vrr_low_latency
                .then(|| 20_f64.clamp(1., fps.max(1.)))
        });
        let (static_period, limit_static_rate) = match minimum {
            Some(minimum) if minimum < fps => (Duration::from_secs_f64(1. / minimum), true),
            Some(_) if fps < 1. => (Duration::from_secs(1), false),
            _ => (period, false),
        };
        let idle_period = if stream.vrr_low_latency && explicit.is_none() {
            period.max(Duration::from_secs(1) / 48)
        } else {
            static_period
        };
        let still_period = if stream.vrr_low_latency || explicit.is_some() {
            idle_period
        } else {
            // A whole number of stream periods, so resends stay on the client's refresh.
            period * (fps / Self::STILL_FPS).round().max(1.) as u32
        };
        Self {
            period,
            static_period,
            idle_period,
            still_period,
            limit_static_rate,
        }
    }

    /// How to resend the picture at `now`.
    pub fn resend(&self, still: Option<StillDesktop>, now: Instant) -> Resend {
        let since = |at: Instant| now.saturating_duration_since(at);
        let period = match still {
            Some(still) if since(still.picture) >= Self::STILL_AFTER => self.still_period,
            Some(still) if since(still.desktop) >= Duration::from_millis(250) => self.idle_period,
            _ => self.static_period,
        };
        Resend {
            period,
            limited: self.limit_static_rate || period > self.period,
        }
    }
}

#[cfg(test)]
mod tests;
