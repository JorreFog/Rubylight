//! Virtual displays: KWin's own on KDE, else the kernel driver's, else the compositor's own.
//!
//! KWin copies every picture for the driver's display through the processor whenever the PC has
//! a real graphics card, and draws its own virtual displays on that card. The other desktops
//! hand the driver their finished pictures without a copy.
//!
//! One display serves every stream that names the same id. It appears on the compositor's event
//! and goes the moment its last lease ends; nothing here waits a fixed time.
use super::{Monitor, Timing, Topology, modes, timing_matches_exact};
use crate::{
    compositor::{self, Headless},
    lock_unpoisoned,
};
use anyhow::{Context, Result, bail, ensure};
use butterpollo_media_policy::{display_policy::virtual_identity, hdr_calibration};
use rubylight_linux_desktop::{self as desktop, Change, Mode};
use rubylight_linux_screencast::VirtualOutput;
use rubylight_linux_vdisplay as driver;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

/// Linux has no build that lacks what the driver needs, so there is no number to compare.
pub fn windows_build() -> Option<u32> {
    None
}
/// Whether this system can have virtual displays at all.
pub fn virtual_display_os() -> bool {
    true
}
/// Whether KWin gives this program displays of its own. Asked again until it does: the host may
/// start before the desktop.
fn kwin_makes_displays() -> bool {
    static YES: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if YES.get().is_some() {
        return true;
    }
    let yes = desktop::desktop_names().iter().any(|name| name == "kde")
        && desktop::connect().is_ok_and(|connection| VirtualOutput::available(&connection));
    if yes {
        let _ = YES.set(());
    }
    yes
}
fn desktop_makes_displays() -> bool {
    kwin_makes_displays() || compositor::makes_displays()
}
pub fn virtual_display_available() -> bool {
    desktop_makes_displays() || driver::Driver::open().is_ok()
}
pub fn virtual_display_installed() -> bool {
    std::path::Path::new(driver::CONTROL_NODE).exists() || desktop_makes_displays()
}
pub fn ensure_virtual_display_available() -> bool {
    virtual_display_available()
}
pub fn virtual_display_status() -> serde_json::Value {
    let version = |version: &str| {
        serde_json::json!({"capable":true,"ready":true,"reason":"","protocol":"rubylight",
            "driver_version":version})
    };
    if kwin_makes_displays() {
        return version("KWin");
    }
    match driver::Driver::open() {
        Ok(driver) => version(&driver.info().version),
        Err(_) if compositor::makes_displays() => version("compositor"),
        Err(error) => {
            serde_json::json!({"capable":false,"ready":false,"reason":error.to_string(),"protocol":"rubylight"})
        }
    }
}

#[derive(Clone, Debug)]
pub struct VirtualOptions {
    pub peak_nits: u32,
    pub hdr_volume: Option<hdr_calibration::HdrCalibrationVolume>,
    pub render_adapter: Option<RenderAdapter>,
    pub render_resolver: Option<RenderResolver>,
    /// Take a live display as it is.
    pub joins: bool,
    pub mode_list_mhz: u32,
    /// Windows' settle time after a hotplug; Linux compositors say when they are done.
    pub skip_hotplug_settle: bool,
    /// A Windows driver option.
    pub d3d12_swap_chain: bool,
}
impl Default for VirtualOptions {
    fn default() -> Self {
        Self {
            peak_nits: 1000,
            hdr_volume: None,
            render_adapter: None,
            render_resolver: None,
            joins: false,
            mode_list_mhz: 0,
            skip_hotplug_settle: false,
            d3d12_swap_chain: false,
        }
    }
}
/// The GPU a display is rendered on. The compositor chooses it on Linux; the encoder's is
/// chosen by the same setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderAdapter {
    pub name: String,
    pub luid: (u32, i32),
}
pub fn configured_render_adapter_with(
    config: &butterpollo_config::config::Config,
    select: impl FnOnce(&str, &str) -> Result<Option<RenderAdapter>>,
) -> Option<RenderAdapter> {
    select(
        config.get("adapter_name", ""),
        config.get("adapter_pnp_id", ""),
    )
    .inspect_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), "the selected GPU was not found");
    })
    .ok()
    .flatten()
}
type Resolve = dyn Fn() -> Result<Option<RenderAdapter>> + Send + Sync;
#[derive(Clone)]
pub struct RenderResolver(#[allow(dead_code)] Arc<Resolve>);
impl RenderResolver {
    pub fn new(
        resolve: impl Fn() -> Result<Option<RenderAdapter>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(resolve))
    }
}
impl std::fmt::Debug for RenderResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenderResolver")
    }
}

enum Source {
    Driver(driver::Display),
    Kwin(VirtualOutput),
    /// Held: dropping it removes the display.
    Compositor(#[allow(dead_code)] Headless),
}
impl Source {
    fn driver(&self) -> Option<&driver::Display> {
        match self {
            Self::Driver(display) => Some(display),
            _ => None,
        }
    }
}
pub struct VirtualDisplay {
    pub name: String,
    source: Source,
    identity: [u8; 16],
    options: VirtualOptions,
    mode: Timing,
    /// Raised whenever the display is another one than before.
    pub(super) generation: u64,
}
/// The names of this process' virtual displays, with the driver's handle for capture.
static LIVE: Mutex<BTreeMap<String, Option<driver::Display>>> = Mutex::new(BTreeMap::new());
pub(super) fn is_own(name: &str) -> bool {
    lock_unpoisoned(&LIVE).contains_key(name)
}
/// The driver's display behind the connector `name`, to capture its frames directly.
pub fn virtual_source(name: &str) -> Option<driver::Display> {
    lock_unpoisoned(&LIVE).get(name).cloned().flatten()
}

/// How long a compositor may take to light a display it was told of.
const APPEAR: Duration = Duration::from_secs(5);
/// How long it may leave the display off before it is asked to switch it on.
const LEFT_OFF: Duration = Duration::from_millis(250);

fn config(
    identity: [u8; 16],
    mode: Timing,
    options: &VirtualOptions,
    hdr: bool,
) -> driver::DisplayConfig {
    let mode = driver::Mode::new(mode.0, mode.1, mode.2);
    let mut config = driver::DisplayConfig::for_client(identity, "Rubylight", mode);
    if hdr {
        let caps = driver::edid::HdrCaps {
            max_nits: options.peak_nits,
            ..Default::default()
        };
        config.edid = driver::edid::Edid::for_client(identity, "Rubylight", mode)
            .with_hdr(caps)
            .build();
        config.properties |= driver::Properties::HDR;
    }
    config
}
impl VirtualDisplay {
    pub fn create(stable_id: &str, width: u32, height: u32, fps: u32) -> Result<Self> {
        let rate = fps.checked_mul(1000).context("refresh overflow")?;
        Self::create_rate(stable_id, width, height, rate)
    }
    pub fn create_rate(stable_id: &str, width: u32, height: u32, fps: u32) -> Result<Self> {
        Self::create_options(stable_id, width, height, fps, VirtualOptions::default())
    }
    /// `fps` in millihertz.
    pub fn create_options(
        stable_id: &str,
        width: u32,
        height: u32,
        fps: u32,
        options: VirtualOptions,
    ) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && fps > 0,
            "invalid virtual display mode"
        );
        let started = Instant::now();
        let identity = virtual_identity(stable_id);
        let mode = (width, height, fps);
        let (source, name) = plug(identity, mode, &options)?;
        let plugged = started.elapsed();
        let handle = source.driver().cloned();
        lock_unpoisoned(&LIVE).insert(name.clone(), handle);
        let mut display = Self {
            name,
            source,
            identity,
            options,
            mode,
            generation: 0,
        };
        display.light()?;
        let output = display.name.as_str();
        tracing::info!(
            output,
            width,
            height,
            refresh_mhz = fps,
            plugged_ms = plugged.as_secs_f64() * 1000.,
            ready_ms = started.elapsed().as_secs_f64() * 1000.,
            "virtual display is on"
        );
        Ok(display)
    }
    /// Waits until the compositor shows the display, in its mode.
    fn light(&mut self) -> Result<()> {
        let name = self.name.clone();
        let on = |timeout| {
            desktop::wait_outputs(timeout, |all| all.iter().any(|output| output.name == name))
        };
        let size = Mode {
            width: self.mode.0,
            height: self.mode.1,
            refresh_mhz: self.mode.2,
        };
        if on(LEFT_OFF)?.is_none() {
            desktop::unretire(&name);
            // Some desktops remember a display as off.
            let head = desktop::heads()?.into_iter().find(|h| h.name == name);
            if head.is_some_and(|head| !head.enabled) {
                desktop::apply(&[Change {
                    enabled: Some(true),
                    mode: Some(size),
                    ..Change::of(&name)
                }])?;
            }
            on(APPEAR)?.with_context(|| {
                format!("the desktop did not switch the virtual display {name} on")
            })?;
        }
        if !self.shows(self.mode) {
            self.list(size)?;
            desktop::apply(&[Change {
                mode: Some(size),
                ..Change::of(&name)
            }])?;
            self.wait_size(self.mode)?;
        }
        Ok(())
    }
    /// Makes the desktop list `mode`. The driver's displays say their modes themselves.
    fn list(&self, mode: Mode) -> Result<()> {
        let head = desktop::heads()?.into_iter().find(|h| h.name == self.name);
        let listed = head.is_some_and(|head| head.modes.contains(&mode));
        if matches!(self.source, Source::Kwin(_)) && !listed {
            desktop::add_mode(&self.name, mode)?;
        }
        Ok(())
    }
    /// Waits until every reader of the desktop's outputs sees the display in this size.
    fn wait_size(&self, mode: Timing) -> Result<()> {
        desktop::wait_outputs(APPEAR, |all| {
            all.iter()
                .any(|output| output.name == self.name && output.mode == (mode.0, mode.1))
        })?
        .context("the desktop did not take the virtual display's new mode")?;
        Ok(())
    }
    fn shows(&self, mode: Timing) -> bool {
        modes::mode(&self.name).is_ok_and(|now| {
            timing_matches_exact(mode, (now.dmPelsWidth, now.dmPelsHeight, now.refresh_mhz))
        })
    }
    /// Checks that the display is still there and makes it again when it is not. True when it
    /// is a new one.
    pub fn feed(&mut self) -> Result<()> {
        let gone = match &self.source {
            Source::Driver(display) => match display.state() {
                Err(driver::Error::Gone) => true,
                state => {
                    state?;
                    false
                }
            },
            _ => !desktop::heads()?.iter().any(|h| h.name == self.name),
        };
        if !gone {
            return Ok(());
        }
        tracing::warn!(output = %self.name, "the virtual display is gone; making it again");
        lock_unpoisoned(&LIVE).remove(&self.name);
        let (source, name) = plug(self.identity, self.mode, &self.options)?;
        let handle = source.driver().cloned();
        lock_unpoisoned(&LIVE).insert(name.clone(), handle);
        self.source = source;
        self.name = name;
        self.generation = self.generation.wrapping_add(1);
        self.light()
    }
    pub(super) fn modes(&self) -> Timing {
        self.mode
    }
    /// Gives the live display another mode.
    pub(super) fn retime(&mut self, mode: Timing) -> Result<()> {
        if self.mode == mode && self.shows(mode) {
            return Ok(());
        }
        if let Source::Driver(display) = &self.source {
            let wanted = driver::Mode::new(mode.0, mode.1, mode.2);
            // wlroots reads a mode list only when a monitor is plugged in, but takes a mode of
            // its own making; the others read it again when told.
            let wlroots = compositor::makes_displays();
            if !wlroots {
                display.set_mode(wanted, false)?;
            }
        }
        self.list(Mode {
            width: mode.0,
            height: mode.1,
            refresh_mhz: mode.2,
        })?;
        let change = |refresh_mhz| {
            desktop::apply(&[Change {
                mode: Some(Mode {
                    width: mode.0,
                    height: mode.1,
                    refresh_mhz,
                }),
                ..Change::of(&self.name)
            }])
        };
        if let Err(refused) = change(mode.2) {
            let Source::Driver(display) = &self.source else {
                return Err(refused);
            };
            display.set_mode(driver::Mode::new(mode.0, mode.1, mode.2), true)?;
        }
        self.wait_size(mode)?;
        self.mode = mode;
        Ok(())
    }
    pub(super) fn driver(&self) -> Option<&driver::Display> {
        self.source.driver()
    }
    /// Whether the desktop shows the display.
    pub fn active(&self) -> Result<bool> {
        Ok(self.monitor()?.is_some())
    }
    pub(super) fn monitor(&self) -> Result<Option<Monitor>> {
        Ok(Topology::query()?
            .monitors()
            .into_iter()
            .find(|monitor| monitor.display_name == self.name))
    }
    /// The driver keeps no log of its own: the kernel's has its messages.
    pub fn drain_log(&self) {}
}
impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        lock_unpoisoned(&LIVE).remove(&self.name);
        let started = Instant::now();
        // Capture may hold its handle a moment longer; the monitor goes now.
        let result = match &self.source {
            Source::Driver(display) => display.clone().remove(),
            Source::Kwin(output) => {
                output.close();
                Ok(())
            }
            Source::Compositor(_) => Ok(()),
        };
        if !matches!(self.source, Source::Compositor(_)) {
            desktop::retire(&self.name);
            tracing::info!(output = %self.name, took_ms = started.elapsed().as_secs_f64() * 1000., ?result, "virtual display is off");
        } else {
            tracing::info!(output = %self.name, "virtual display is off");
        }
    }
}
/// Makes the display where its pictures reach the encoder fastest.
fn plug(identity: [u8; 16], mode: Timing, options: &VirtualOptions) -> Result<(Source, String)> {
    if kwin_makes_displays() {
        match kwin(identity, mode) {
            Ok(output) => {
                let name = output.name().to_owned();
                tracing::info!(output = %name, reason = "KWin draws its own on the graphics card and copies the driver's through the processor", "the virtual display is KWin's; it shows 8 bits per colour and no HDR");
                return Ok((Source::Kwin(output), name));
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "KWin made no virtual display; using the driver's");
            }
        }
    }
    let refused = match driver::Driver::open() {
        Ok(opened) => {
            let hdr = opened.info().features.contains(driver::Features::HDR);
            match opened.create(&config(identity, mode, options, hdr)) {
                Ok(display) => {
                    let name = display.id().connector.clone();
                    return Ok((Source::Driver(display), name));
                }
                Err(error) => error,
            }
        }
        Err(error) => error,
    };
    if !matches!(refused, driver::Error::NotInstalled) || !compositor::makes_displays() {
        bail!("the virtual display could not be made: {refused}");
    }
    let headless = Headless::create()?;
    let name = headless.name.clone();
    Ok((Source::Compositor(headless), name))
}
/// A client keeps its display's name, by which KWin remembers its place.
fn kwin(identity: [u8; 16], mode: Timing) -> Result<VirtualOutput> {
    let id: String = identity[..4].iter().map(|b| format!("{b:02x}")).collect();
    let name = format!("rubylight-{id}");
    let size = (mode.0, mode.1);
    Ok(VirtualOutput::create(
        &desktop::connect()?,
        &name,
        "Rubylight",
        size,
    )?)
}

pub(super) type DisplayLease = Arc<Mutex<VirtualDisplay>>;
type Slot = Arc<Mutex<Weak<Mutex<VirtualDisplay>>>>;
/// The displays streams lease, by id. A slot is locked while its display is made, so another
/// id's stream never waits for it.
static LEASES: Mutex<BTreeMap<String, Slot>> = Mutex::new(BTreeMap::new());

/// The display `id` for a stream at this mode, and whether it was there already.
pub(super) fn lease(
    id: &str,
    mode: Timing,
    options: &VirtualOptions,
) -> Result<(DisplayLease, bool)> {
    let slot = lock_unpoisoned(&LEASES)
        .entry(id.to_owned())
        .or_default()
        .clone();
    let mut slot = lock_unpoisoned(&slot);
    if let Some(display) = slot.upgrade() {
        if !options.joins {
            let mut shared = lock_unpoisoned(&display);
            let now = shared.modes();
            ensure!(
                (now.0, now.1) == (mode.0, mode.1),
                "another stream uses this virtual display at {}x{}",
                now.0,
                now.1
            );
            // A faster refresh serves the streams on it too.
            if mode.2 > now.2
                && let Err(error) = shared.retime(mode)
            {
                tracing::warn!(error = %format!("{error:#}"), "the shared virtual display keeps its refresh");
            }
        }
        return Ok((display, true));
    }
    let made = VirtualDisplay::create_options(id, mode.0, mode.1, mode.2, options.clone())?;
    let display = Arc::new(Mutex::new(made));
    *slot = Arc::downgrade(&display);
    Ok((display, false))
}
/// The mode the live display `id` runs at, for a stream that joins it.
pub fn joinable_mode(id: &str) -> Option<Timing> {
    let slot = lock_unpoisoned(&LEASES).get(id)?.clone();
    let display = lock_unpoisoned(&slot).upgrade()?;
    let mode = lock_unpoisoned(&display).modes();
    Some(mode)
}
