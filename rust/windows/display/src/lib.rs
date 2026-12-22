//! Windows physical/virtual display topology, arrangement, recovery, and HDR calibration profiles.
//!
//! On Linux this crate re-exports `rubylight-linux-display`, which offers the same API over the
//! Linux system services, so the host crates name one path on both platforms.
#![warn(clippy::undocumented_unsafe_blocks)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

#[cfg(target_os = "linux")]
pub use rubylight_linux_display::*;

#[cfg(windows)]
pub(crate) mod desktop;
#[cfg(windows)]
pub mod display;
#[cfg(windows)]
pub mod display_arrangement;
#[cfg(windows)]
pub mod display_recovery;
#[cfg(windows)]
pub mod hdr_profile;
#[cfg(windows)]
pub mod privacy_curtain;
#[cfg(windows)]
pub(crate) mod text;

/// Acquire a global display mutex, recovering its inner guard if a previous holder panicked
/// so one fault does not poison every later stream.
#[cfg(windows)]
pub(crate) fn lock_unpoisoned<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
