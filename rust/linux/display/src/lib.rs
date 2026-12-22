//! Linux display services behind the API of `butterpollo-win-display`.
//!
//! The compositor owns the displays: `rubylight-linux-desktop` reads and arranges them in one
//! transaction, and virtual displays come from the kernel driver (`rubylight-linux-vdisplay`) or,
//! on sway and Hyprland, from the compositor itself.
#![cfg(target_os = "linux")]
#![warn(clippy::undocumented_unsafe_blocks)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

mod compositor;
pub mod display;
pub mod display_arrangement;
pub mod display_recovery;
pub mod hdr_profile;
pub mod privacy_curtain;

/// Acquire a global display mutex, recovering its inner guard if a previous holder panicked
/// so one fault does not poison every later stream.
pub(crate) fn lock_unpoisoned<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
