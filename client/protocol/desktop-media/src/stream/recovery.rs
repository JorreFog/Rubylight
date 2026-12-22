//! Which failures reconnect automatically. The retry budget is nightjar-policy's [`Backoff`] on the
//! session clock: it outlives each stream, so a stream's own start cannot be its time base.

pub use nightjar_core::route::{RouteWaitOutcome, route_problem, stream_started, wait_for_route};
use nightjar_core::session::{self, Stage};
#[cfg(test)]
use nightjar_policy::recovery::PEER_TIMEOUT_MS;
pub use nightjar_policy::recovery::{Backoff, recovers_termination, transient_termination};

pub fn now_ms() -> u64 {
    session::now_us() / 1000
}

/// The start stages whose transport failures retry during a recovery. Android's table is
/// `StreamRecoveryPolicy.RETRYABLE_STAGES` (mirrored as nightjar-policy's
/// `recovery::RETRYABLE_STAGES`) and lists the same stages by name. Video and audio stages stay
/// out: a decoder or audio device that fails reports codes a transport failure uses too.
pub const RETRYABLE_START_STAGES: [Stage; 5] = [
    Stage::NameResolution,
    Stage::RtspHandshake,
    Stage::ControlStreamInit,
    Stage::ControlStreamStart,
    Stage::InputStreamStart,
];

pub fn transient_start(stage: Stage, code: i32) -> bool {
    // A PC that is restarting can close the handshake without an answer.
    RETRYABLE_START_STAGES.contains(&stage)
        && (transient_termination(code) || code == session::error::UNUSABLE_ANSWER)
}

pub fn transient_http(error: &nightjar_core::http::Error) -> bool {
    nightjar_core::connect::launch::is_retryable_http_error(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::route::route_missing;
    use nightjar_policy::recovery::{STABLE_MS, WINDOW_MS};

    #[test]
    fn both_apps_retry_the_same_start_stages() {
        let android = nightjar_policy::recovery::RETRYABLE_STAGES;
        assert_eq!(RETRYABLE_START_STAGES.len(), android.len());
        for (ours, theirs) in RETRYABLE_START_STAGES.iter().zip(android) {
            assert!(
                ours.name().eq_ignore_ascii_case(theirs),
                "{ours:?} / {theirs}"
            );
        }
        for stage in RETRYABLE_START_STAGES {
            assert!(transient_start(stage, 110), "{stage:?}");
            assert!(!transient_start(stage, 403), "{stage:?}");
            for code in [110, session::error::UNUSABLE_ANSWER] {
                assert!(transient_start(stage, code), "{stage:?} {code}");
                assert!(
                    nightjar_policy::recovery::transient_startup(Some(stage.name()), 0, code),
                    "{stage:?} {code}"
                );
            }
        }
        for stage in [
            Stage::VideoStreamInit,
            Stage::VideoStreamStart,
            Stage::AudioStreamInit,
            Stage::AudioStreamStart,
            Stage::PlatformInit,
        ] {
            assert!(!transient_start(stage, 110), "{stage:?}");
            assert!(
                !nightjar_policy::recovery::transient_startup(Some(stage.name()), 0, 110),
                "{stage:?}"
            );
        }
    }

    #[test]
    fn only_an_immediate_no_route_error_waits_for_the_route() {
        use std::io::{Error, ErrorKind};
        for kind in [
            ErrorKind::NetworkUnreachable,
            ErrorKind::HostUnreachable,
            ErrorKind::AddrNotAvailable,
        ] {
            assert!(route_missing(&Error::from(kind)), "{kind:?}");
        }
        for kind in [
            ErrorKind::TimedOut,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::Other,
        ] {
            assert!(!route_missing(&Error::from(kind)), "{kind:?}");
        }
        // The OS's own codes map the same way: Windows' WSAENETUNREACH, WSAEHOSTUNREACH,
        // WSAEADDRNOTAVAIL and WSAETIMEDOUT, Linux's errnos.
        #[cfg(windows)]
        let (unreachable, timed_out) = ([10051, 10065, 10049], 10060);
        #[cfg(not(windows))]
        let (unreachable, timed_out) = (
            [libc::ENETUNREACH, libc::EHOSTUNREACH, libc::EADDRNOTAVAIL],
            libc::ETIMEDOUT,
        );
        for code in unreachable {
            assert!(route_missing(&Error::from_raw_os_error(code)), "{code}");
        }
        assert!(!route_missing(&Error::from_raw_os_error(timed_out)));
    }

    // The reconnect decision assumes the engine's connection timeout (nightjar-policy cannot
    // depend on the engine; the desktop links both).
    #[test]
    fn the_peer_timeout_is_the_engines_connection_timeout() {
        assert_eq!(
            std::time::Duration::from_millis(PEER_TIMEOUT_MS.into()),
            nightjar_core::control::driver::CONTROL_PEER_TIMEOUT
        );
    }

    #[test]
    fn retries_are_bounded_across_short_connections() {
        let mut recovery = Backoff::default();
        let mut now = 5_000;
        for (attempt, seconds) in [0, 2, 4, 8, 13].into_iter().enumerate() {
            assert_eq!(recovery.next_delay(now), Some(seconds * 1000));
            assert_eq!(recovery.attempts() as usize, attempt + 1);
            now += (seconds + 1) * 1000;
            recovery.reset_after(1000);
        }
        assert_eq!(recovery.next_delay(now), None);
        recovery.reset_after(STABLE_MS);
        assert_eq!(recovery.next_delay(now), Some(0));
        assert_eq!(recovery.next_delay(now + WINDOW_MS), None);
        // The window starts at the drop, before the first attempt.
        let mut dropped = Backoff::default();
        dropped.begin(now);
        assert_eq!(dropped.remaining(now + WINDOW_MS), 0);
    }

    #[test]
    fn only_transport_failures_retry() {
        for code in [0, -103, -104, 401, 403, 500, -999] {
            assert!(!transient_termination(code));
        }
        assert!(transient_termination(-100));
        assert!(transient_start(Stage::ControlStreamStart, 10060));
        assert!(!transient_start(Stage::VideoStreamInit, -1));
        assert!(!transient_start(Stage::RtspHandshake, 403));
        assert!(transient_http(
            &std::io::Error::from(std::io::ErrorKind::TimedOut).into()
        ));
        assert!(!transient_http(
            &nightjar_core::http::Error::CertificateMismatch
        ));
        assert!(!transient_http(&nightjar_core::http::Error::NotPaired));
    }
}
