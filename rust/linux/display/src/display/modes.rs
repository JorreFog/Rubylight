//! Modes, scales and HDR of one display.
#![allow(non_snake_case)] // The host reads a mode by the names Windows gives its fields.
use super::{Monitor, Timing, Topology};
use anyhow::{Context, Result, ensure};
use butterpollo_media_policy::{
    display_policy::{DISPLAY_SCALES, refresh_matches, refresh_matches_exact},
    framegen::Rate,
};
use rubylight_linux_desktop::{Change, Head, Mode, apply};

/// A display's mode as its picture is shown, that is after rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub dmPelsWidth: u32,
    pub dmPelsHeight: u32,
    /// Whole hertz.
    pub dmDisplayFrequency: u32,
    pub refresh_mhz: u32,
}
pub(super) fn of(head: &Head) -> Option<DisplayMode> {
    let mode = head
        .mode
        .filter(|mode| head.enabled && mode.width > 0 && mode.height > 0)?;
    let turned = head.transform & 1 == 1;
    Some(DisplayMode {
        dmPelsWidth: if turned { mode.height } else { mode.width },
        dmPelsHeight: if turned { mode.width } else { mode.height },
        dmDisplayFrequency: (mode.refresh_mhz + 500) / 1000,
        refresh_mhz: mode.refresh_mhz,
    })
}
pub(super) fn percent(scale: f64) -> u32 {
    (scale * 100.).round().clamp(1., 1000.) as u32
}
pub(super) fn find(output: &str) -> Result<Monitor> {
    Topology::query()?
        .monitors()
        .into_iter()
        .find(|monitor| monitor.matches(output))
        .with_context(|| format!("the display {output} is not on"))
}
pub fn mode(name: &str) -> Result<DisplayMode> {
    let monitor = find(name)?;
    of(&monitor.head).with_context(|| format!("the display {name} has no mode"))
}
/// Sets a mode by the size the display shows now, that is after rotation.
pub(super) fn set_timing(monitor: &Monitor, timing: Timing) -> Result<()> {
    let (width, height) = if monitor.head.transform & 1 == 1 {
        (timing.1, timing.0)
    } else {
        (timing.0, timing.1)
    };
    apply(&[Change {
        mode: Some(Mode {
            width,
            height,
            refresh_mhz: timing.2,
        }),
        ..Change::of(&monitor.display_name)
    }])
}
pub fn set_mode(name: &str, width: u32, height: u32, fps: u32) -> Result<()> {
    set_timing(&find(name)?, (width, height, fps.saturating_mul(1000)))
}
/// Strict, symmetric timing check.
pub fn timing_matches_exact(expected: Timing, actual: Timing) -> bool {
    (expected.0, expected.1) == (actual.0, actual.1) && refresh_matches_exact(expected.2, actual.2)
}
/// Whether a display shows a mode: same size, the exact refresh for explicit fractional
/// requests and the nominal one for whole ones.
pub fn timing_matches(requested: Timing, actual: Timing) -> bool {
    (requested.0, requested.1) == (actual.0, actual.1) && refresh_matches(requested.2, actual.2)
}
pub fn highest_refresh(output: &str, resolution: Option<(u32, u32)>) -> Result<Rate> {
    let monitor = find(output)?;
    let current = of(&monitor.head).context("the display has no mode")?;
    let size = resolution.unwrap_or((current.dmPelsWidth, current.dmPelsHeight));
    let turned = monitor.head.transform & 1 == 1;
    let size = if turned { (size.1, size.0) } else { size };
    Ok(Rate(
        monitor
            .head
            .modes
            .iter()
            .filter(|mode| (mode.width, mode.height) == size)
            .map(|mode| mode.refresh_mhz)
            .max()
            .unwrap_or(current.refresh_mhz),
    ))
}
/// The display's scale in percent.
pub fn dpi_scale(monitor: &Monitor) -> Result<u32> {
    Ok(percent(find(&monitor.display_name)?.head.scale))
}
pub fn set_dpi_scale(monitor: &Monitor, percent: u32) -> Result<()> {
    ensure!((50..=500).contains(&percent), "unsupported display scale");
    apply(&[Change {
        scale: Some(f64::from(percent) / 100.),
        ..Change::of(&monitor.display_name)
    }])
}
/// The largest scale, in percent, that leaves the display a desktop of at least 640 by 360.
pub fn largest_scale(output: &str) -> Result<u32> {
    let mode = mode(output)?;
    let most = (mode.dmPelsWidth * 100 / 640).min(mode.dmPelsHeight * 100 / 360);
    let fitting = DISPLAY_SCALES.iter().rfind(|scale| **scale <= most);
    Ok(fitting.copied().unwrap_or(100))
}
pub fn output_scale(output: &str) -> Result<u32> {
    Ok(percent(find(output)?.head.scale))
}
pub fn virtual_scale(output: &str, configured: i64, width: u32, height: u32) -> Result<()> {
    if configured == 0 {
        return Ok(());
    }
    let percent = scale_percent(configured, width, height)?;
    set_dpi_scale(&find(output)?, percent)
}
/// The percent `dd_virtual_display_scale` asks of a display of this size: the value itself, or
/// for a negative one the scale nearest to what Windows recommends for it.
pub fn scale_percent(configured: i64, width: u32, height: u32) -> Result<u32> {
    if configured >= 0 {
        return Ok(u32::try_from(configured)?);
    }
    let ideal = f64::from(width.min(height)) * 100. / 864.;
    let distance = |scale: u32| (f64::from(scale) - ideal).abs();
    Ok(DISPLAY_SCALES
        .into_iter()
        .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
        .unwrap_or(100))
}
pub fn set_hdr(monitor: &Monitor, enabled: bool) -> Result<()> {
    let monitor = find(&monitor.display_name)?;
    ensure!(
        monitor.hdr_supported || !enabled,
        "this desktop offers no HDR for {}",
        monitor.display_name
    );
    if monitor.hdr_enabled == enabled {
        return Ok(());
    }
    apply(&[Change {
        hdr: Some(enabled),
        ..Change::of(&monitor.display_name)
    }])
}
/// SDR white on an HDR display. KWin and Mutter place it at 203 nits (BT.2408) by default and
/// tell no client of another setting.
pub fn sdr_white_nits(output: &str) -> Option<f32> {
    let monitors = super::monitors().ok()?;
    monitors
        .iter()
        .find(|m| m.matches(output) || output.is_empty() && m.primary)
        .filter(|m| m.hdr_enabled)
        .map(|_| 203.)
}
