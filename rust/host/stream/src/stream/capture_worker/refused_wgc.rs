//! One later attempt at Windows Graphics Capture after Windows refused it for a display (#247).

use std::time::{Duration, Instant};

/// How long a stream stays on the Desktop Duplication that opened in place of
/// Windows Graphics Capture before it asks once more. Opening already waits
/// half a second for a display that is still changing; a slower change is over
/// by then.
pub(super) const REFUSED_WGC_RETRY: Duration = Duration::from_secs(3);

/// Whether a capture `kind` opens with Windows Graphics Capture, itself or
/// when the display driver cannot push its frames.
pub(super) fn opens_with_wgc(kind: &str) -> bool {
    matches!(kind, "wgc" | "idd-push")
}

/// The one attempt. A PC where Windows Graphics Capture never works pays for a
/// single reopen per stream; a display it did open for earns another attempt
/// after a later refusal.
#[derive(Debug, Default)]
pub(super) struct RefusedWgc {
    since: Option<Instant>,
    tried: bool,
}

impl RefusedWgc {
    /// Whether to reopen on Windows Graphics Capture now, asked while capture
    /// runs. Only a Desktop Duplication that nobody `chose_duplication` for
    /// counts: not the setting, the fullscreen fallback or the stall fallback.
    /// `ready` is false while a UAC prompt or the lock screen hides the desktop,
    /// whose end has its own return, and while the primary display stands in
    /// for the stream's.
    pub(super) fn retry_now(
        &mut self,
        now: Instant,
        kind: &str,
        backend: &str,
        chose_duplication: bool,
        ready: bool,
    ) -> bool {
        if !opens_with_wgc(kind) || backend != "ddx" || chose_duplication {
            *self = Self::default();
            return false;
        }
        if !ready {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if self.tried || now.saturating_duration_since(since) < REFUSED_WGC_RETRY {
            return false;
        }
        self.tried = true;
        true
    }
}
