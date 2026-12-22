//! Screen capture on Linux: the Rubylight display driver's own frames, a Wayland compositor's
//! copies of an output, and the pictures, displays and GPUs both are described with.
//!
//! The `capture` setting keeps its values. `idd-push` is the driver's frame push, as on Windows;
//! `wgc` is the compositor's capture. `ddx` and `amd` name Windows interfaces, and streams set
//! to them use the compositor's capture and say so.

mod adapters;
mod compositor;
mod device;
mod driver;
mod picture;
mod priority;
pub(crate) mod route;
mod slot;
mod source;
mod window;

use crate::cursor;
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{WarningSink, capture_policy::event_driven_wait_interval};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) use adapters::display_rect;
pub use adapters::{
    Display, Gpu, automatic_switch, display_present, displays, gpu_adapters, gpus,
    missing_gpu_text, panel_driver, primary_display, published_refresh_hz, render_gpu, select_gpu,
    stream_adapter, stream_gpu, stream_gpu_vendor,
};
pub use device::Device;
pub use picture::{GpuImage, Image, Picture, Pixel, PointerShape};
pub(crate) use priority::EncoderPriority;
pub use priority::Priority;
pub use window::{
    ExactWindow, WindowTarget, app_window_target, app_windows, check_window, foreground_window,
    window_target_rect,
};

/// How long a capture may take to show its first picture.
pub const WGC_START_TIMEOUT: Duration = Duration::from_secs(8);

/// When the stream claims its pictures.
pub struct ClaimGrid {
    pub anchor: Instant,
    pub period: Duration,
}
/// COM has no counterpart here; the threads that capture still ask for it.
pub struct ComGuard;
impl ComGuard {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }
}
/// Coordinates here are the compositor's.
pub fn enable_dpi_awareness() {}

/// What the host lends to a capture. The helper launcher is for Windows' service only.
#[derive(Clone, Default)]
pub struct CaptureEnv {
    pub user_launcher: Option<Arc<dyn crate::user_helper::UserLauncher>>,
}

/// A surface AMD Direct Capture cannot take; that capture is Windows-only.
#[derive(Debug)]
pub struct UnsupportedSurfaceFormat(std::convert::Infallible);
impl std::fmt::Display for UnsupportedSurfaceFormat {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {}
    }
}
impl std::error::Error for UnsupportedSurfaceFormat {}
/// AMD Direct Capture's last present.
#[derive(Clone, Copy, Debug)]
pub struct Presented {
    pub index: u64,
    pub time: Instant,
}

pub fn wgc_captures_displays() -> bool {
    true
}
/// A fault of a Windows driver, which no picture here can have.
pub const TEN_BIT_WARNING: &str = "The picture's colours are wrong.";
#[derive(Default)]
pub struct TenBitCheck;
impl TenBitCheck {
    pub fn wants(&self, _image: &GpuImage, _backend: &str, _now: Instant) -> bool {
        false
    }
    pub fn picture(&mut self, _image: &GpuImage, _now: Instant) -> anyhow::Result<Option<bool>> {
        Ok(None)
    }
}
/// Whether the session shows a desktop that can be captured. There is no secure desktop.
pub fn wgc_desktop_available() -> bool {
    true
}
/// The capture helper process exists only beside Windows' service.
pub fn run_wgc_worker_with(
    _pipe: &str,
    _parent: u32,
    _launcher: &dyn crate::user_helper::UserLauncher,
) -> Result<()> {
    bail!("the capture helper process is only used on Windows")
}

/// Whether captures should come in memory the CPU reads.
fn for_cpu(config: &Config) -> bool {
    crate::encoder::software(config)
}

pub enum Capture {
    Driver(Box<driver::Session>),
    Compositor(Box<compositor::Session>),
    /// Holds nothing: the place of a lost capture while a new one is made.
    Closed,
}
/// The pointer a lost capture last saw, for the capture replacing it.
pub struct Pointer(cursor::Cursor);

impl Capture {
    pub fn pointer(&self) -> Option<Pointer> {
        match self {
            Self::Driver(session) => session.pointer().map(Pointer),
            _ => None,
        }
    }
    pub fn resume_pointer(&mut self, pointer: Pointer) -> Result<()> {
        if let Self::Driver(session) = self {
            session.resume_pointer(pointer.0);
        }
        Ok(())
    }
    /// Whether the compositor draws the pointer into the picture.
    pub fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
        if let Self::Compositor(session) = self {
            session.set_cursor(enabled);
        }
        Ok(())
    }
    /// Whether the driver's display gives its pointer apart from the picture.
    pub fn set_hardware_cursor(&mut self, enabled: bool) {
        if let Self::Driver(session) = self {
            session.set_hardware_cursor(enabled);
        }
    }
    pub fn amd_presented(&self) -> Option<(Option<Presented>, u64)> {
        None
    }
    pub fn backend(&self) -> &'static str {
        match self {
            Self::Driver(_) => "idd-push",
            Self::Compositor(_) => "wgc",
            Self::Closed => "closed",
        }
    }
    pub fn set_claim_grid(&mut self, grid: Arc<Mutex<ClaimGrid>>) {
        if let Self::Driver(session) = self {
            session.set_claim_grid(grid);
        }
    }
    pub fn publication_deadline(&self) -> Option<Instant> {
        None
    }
    /// Set when a picture is there.
    pub fn frame_signal(&self) -> Option<&crate::timing::Signal> {
        match self {
            Self::Driver(session) => Some(session.signal()),
            Self::Compositor(session) => Some(session.signal()),
            Self::Closed => None,
        }
    }
    /// Both captures announce every picture, so nothing is polled.
    pub fn wait_interval(&self, _idle: Duration, poll: Duration) -> Duration {
        event_driven_wait_interval(false, poll)
    }
    pub fn enable_frame_notifications(&mut self) -> Result<()> {
        Ok(())
    }
    pub fn wait_until(&self, timer: &crate::timing::Timer, deadline: Instant) -> Result<()> {
        match self.frame_signal() {
            Some(signal) => {
                timer.until_or_signal(deadline, signal)?;
            }
            None => timer.until(deadline),
        }
        Ok(())
    }
    pub fn open_for_stream_reported(
        name: &str,
        kind: &str,
        hdr: bool,
        config: &Config,
        warnings: Arc<dyn WarningSink>,
    ) -> Result<Self> {
        Self::open_for_stream_with_env(name, kind, hdr, config, warnings, &CaptureEnv::default())
    }
    pub fn open_for_stream_with_env(
        name: &str,
        kind: &str,
        hdr: bool,
        config: &Config,
        warnings: Arc<dyn WarningSink>,
        _env: &CaptureEnv,
    ) -> Result<Self> {
        for code in ["capture_compute", "capture_adapter", "capture_idd_push"] {
            warnings.clear(code);
        }
        window::refuse(name)?;
        // The host names an automatic capture "wgc" by the time it opens one, so the setting
        // tells whether the driver's own frames are wanted.
        if kind == "idd-push"
            || (kind == "wgc"
                && butterpollo_media_policy::capture_policy::automatic_capture(
                    config.get("capture", ""),
                ))
        {
            match driver::Session::open(name, hdr, config) {
                Ok(Some(session)) => {
                    warnings.clear("capture_backend");
                    return Ok(Self::Driver(Box::new(session)));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "the Rubylight display's own frames are unavailable; capturing through the compositor");
                    warnings.set("capture_idd_push", &format!("Capturing through the compositor: the Rubylight display driver's frame push is unavailable ({error:#})."));
                }
            }
        }
        let session = Self::through_compositor(name, config)?;
        match kind {
            "ddx" | "dxgi" | "dda" => warnings.set("capture_backend", "Capturing through the compositor: Desktop Duplication is a Windows interface. Choose Automatic under Capture method."),
            "amd" => warnings.set("capture_backend", "Capturing through the compositor: AMD Direct Capture is a Windows interface. Choose Automatic under Capture method."),
            _ => warnings.clear("capture_backend"),
        }
        Ok(session)
    }
    fn through_compositor(name: &str, config: &Config) -> Result<Self> {
        compositor::Session::open(name, config)
            .map(|session| Self::Compositor(Box::new(session)))
            .with_context(|| {
                if name.is_empty() {
                    "the desktop could not be captured".to_owned()
                } else {
                    format!("the display {name} could not be captured")
                }
            })
    }
    /// A window of the display opens as another capture here, so nothing switches in place.
    pub fn switch_on_device(
        &mut self,
        _name: &str,
        _kind: &str,
        _hdr: bool,
        _config: &Config,
        _warnings: Arc<dyn WarningSink>,
    ) -> Option<Result<Self>> {
        None
    }
    pub fn new(name: &str, kind: &str) -> Result<Self> {
        Self::new_format(name, kind, false)
    }
    pub fn new_format(name: &str, kind: &str, hdr: bool) -> Result<Self> {
        // A probe reads the picture back.
        let config = Config::parse("encoder = software")?;
        Self::new_options(name, kind, hdr, &config)
    }
    /// Exactly the capture that is asked for, or an error.
    pub fn new_options(name: &str, kind: &str, hdr: bool, config: &Config) -> Result<Self> {
        window::refuse(name)?;
        match kind {
            "ddx" | "dxgi" | "dda" | "amd" => {
                bail!("the capture {kind} is a Windows interface")
            }
            "idd-push" => driver::Session::open(name, hdr, config)?
                .map(|session| Self::Driver(Box::new(session)))
                .with_context(|| format!("{name:?} is not a display of the Rubylight driver")),
            _ => Self::through_compositor(name, config),
        }
    }
    /// The newest picture, on the CPU.
    pub fn next_frame(&mut self) -> Result<Option<Image>> {
        self.next_gpu(0)?
            .map(|picture| picture.readback())
            .transpose()
    }
    /// The newest picture, if there is one that was not taken yet. `origin` names what it
    /// shows, for callers that repeat pictures.
    pub fn next_gpu(&mut self, origin: u64) -> Result<Option<Arc<GpuImage>>> {
        let image = match self {
            Self::Driver(session) => session.take(origin),
            Self::Compositor(session) => session.take(origin),
            Self::Closed => bail!("capture is closed"),
        }?;
        Ok(image.map(|mut image| {
            image.published = Instant::now();
            Arc::new(image)
        }))
    }
    pub fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        None
    }
}

/// The moment `ns` of `CLOCK_MONOTONIC`, which is what `Instant` counts here. Stamps from the
/// future or long ago are not believed.
fn instant(ns: u64, now: Instant) -> Option<Instant> {
    let age = rubylight_linux_wlcapture::monotonic_ns().checked_sub(ns)?;
    (ns != 0 && age < 2_000_000_000).then(|| now.checked_sub(Duration::from_nanos(age)))?
}
