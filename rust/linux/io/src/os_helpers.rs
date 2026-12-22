//! Clock, precise sleeps and thread priority for the I/O modules.
use anyhow::Result;
use std::time::{Duration, Instant};

/// CLOCK_MONOTONIC in milliseconds, the clock of every timing record on Linux.
pub(crate) fn qpc_ms() -> f64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the out-pointer is live.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as f64 * 1000. + now.tv_nsec as f64 / 1e6
}

/// Sleeps to a deadline with the kernel's high-resolution timer. The thread's timer slack
/// (50 us by default) is cut to the minimum when the timer is created.
pub(crate) struct Timer(());
impl Timer {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: PR_SET_TIMERSLACK only changes the calling thread's own slack.
        unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1usize) };
        Ok(Self(()))
    }
    pub(crate) fn until(&self, deadline: Instant) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining > Duration::ZERO {
            std::thread::sleep(remaining);
        }
    }
}

/// Raises the calling thread above ordinary work while it lives.
#[allow(dead_code)]
pub(crate) struct InputPriority(crate::sched::Raised);
#[allow(dead_code)]
impl InputPriority {
    pub(crate) fn enter() -> Self {
        Self(crate::sched::Raised::realtime(5))
    }
}
