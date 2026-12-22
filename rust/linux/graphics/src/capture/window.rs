//! Streaming a single window. Wayland gives programs no list of other programs' windows, so
//! window targets are refused in words and never replaced by the display they are on.
use super::GpuImage;
use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::app_window::Candidate;
pub use butterpollo_media_policy::app_window::WindowTarget;
use rubylight_linux_desktop::RECT;
use std::{sync::Arc, time::Duration};

const REFUSAL: &str = "a single window cannot be captured on Linux: capture the display, or run the game on its own virtual display";

pub(super) fn refuse(name: &str) -> Result<()> {
    if WindowTarget::parse(name)?.is_some() {
        bail!(REFUSAL);
    }
    Ok(())
}
pub fn check_window(_target: &WindowTarget) -> Result<()> {
    bail!(REFUSAL)
}
pub fn app_windows() -> Result<Vec<Candidate>> {
    bail!(REFUSAL)
}
pub fn foreground_window() -> Option<u64> {
    None
}
pub fn app_window_target(_id: u64, _pid: u32, _client: bool) -> Result<String> {
    bail!(REFUSAL)
}
pub fn window_target_rect(_name: &str) -> Option<RECT> {
    None
}

/// The capture of one of Workstation's windows, a feature of Windows hosts.
pub struct ExactWindow<'a> {
    never: std::convert::Infallible,
    _recheck: std::marker::PhantomData<&'a ()>,
}
impl<'a> ExactWindow<'a> {
    pub const MAX_CAPTURE_LEAD: Duration = Duration::from_millis(500);
    pub fn open(
        _window: usize,
        _process: u32,
        _size: (u32, u32),
        _hdr: bool,
        _config: &Config,
        _recheck: impl Fn() -> Result<()> + 'a,
    ) -> Result<Self> {
        bail!(REFUSAL)
    }
    pub fn open_child_monitor(
        _device: &str,
        _monitor: usize,
        _size: (u32, u32),
        _hdr: bool,
        _config: &Config,
        _recheck: impl Fn() -> Result<()> + 'a,
    ) -> Result<Self> {
        bail!(REFUSAL)
    }
    pub fn recheck(&self) -> Result<()> {
        match self.never {}
    }
    pub fn refresh(&mut self) -> Result<()> {
        match self.never {}
    }
    pub fn next_gpu(&mut self, _origin: u64) -> Result<Option<Arc<GpuImage>>> {
        match self.never {}
    }
}
