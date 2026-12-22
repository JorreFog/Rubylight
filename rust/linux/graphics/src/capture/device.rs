//! What a capture says of the display it shows and the GPU its stream encodes on.
use super::adapters::{self, Display};
use anyhow::Result;
use butterpollo_media_policy::hdr::Metadata;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// The display's colour and rate, kept current by its capture.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shown {
    pub hdr: Option<bool>,
    pub metadata: Metadata,
    pub white_nits: f32,
    pub refresh_mhz: u32,
}
impl Default for Shown {
    fn default() -> Self {
        Self {
            hdr: Some(false),
            metadata: Metadata::default(),
            white_nits: 203.,
            refresh_mhz: 0,
        }
    }
}
#[derive(Clone)]
pub struct Device {
    pub display: Arc<Display>,
    /// PCI vendor; 0 where there is no GPU.
    pub vendor: u32,
    /// The GPU, as [`adapters::Gpu::luid`] names it.
    pub(crate) luid: (u32, i32),
    /// `/dev/dri/renderD*` of the GPU.
    pub(crate) node: Option<std::path::PathBuf>,
    pub(super) shown: Arc<Mutex<Shown>>,
}
/// The live captures, by display.
static LIVE: Mutex<Vec<(String, Weak<Mutex<Shown>>)>> = Mutex::new(Vec::new());
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Device {
    /// The device for a stream of the display `name` with the GPU the settings choose. Without
    /// any GPU the software encoder still works.
    pub fn for_display(name: &str, adapter_name: &str, pnp_id: &str) -> Result<Self> {
        let displays = adapters::displays()?;
        let mut display = adapters::select_display(&displays, name)?
            .cloned()
            .unwrap_or_default();
        let gpu = adapters::stream_choice(adapter_name, pnp_id)?;
        if let Some(gpu) = &gpu {
            display.adapter.clone_from(&gpu.name);
        }
        let shown = Shown {
            refresh_mhz: display.refresh_mhz,
            ..Shown::default()
        };
        let device = Self {
            vendor: gpu.as_ref().map_or(0, |gpu| gpu.vendor),
            luid: gpu.as_ref().map_or((0, 0), |gpu| gpu.luid),
            node: gpu.and_then(|gpu| gpu.node),
            shown: Arc::new(Mutex::new(shown)),
            display: Arc::new(display),
        };
        let mut live = lock(&LIVE);
        live.retain(|(_, shown)| shown.strong_count() > 0);
        live.push((
            device.display.display_name.clone(),
            Arc::downgrade(&device.shown),
        ));
        Ok(device)
    }
    /// For a probe, which has no display when none is connected.
    pub(crate) fn for_probe(name: &str, adapter_name: &str, pnp_id: &str) -> Result<Self> {
        Self::for_display(name, adapter_name, pnp_id)
            .or_else(|_| Self::for_display("", adapter_name, pnp_id))
    }
    /// No GPU and no display, for tests of the software encoder.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self {
            display: Arc::default(),
            vendor: 0,
            luid: (0, 0),
            node: None,
            shown: Arc::default(),
        }
    }
    /// The same for every capture on one GPU.
    pub fn key(&self) -> usize {
        (self.luid.0 as usize) << 16 | self.luid.1 as u16 as usize
    }
    pub fn hdr_metadata(&self) -> Metadata {
        lock(&self.shown).metadata
    }
    pub fn sdr_white_nits(&self) -> f32 {
        lock(&self.shown).white_nits
    }
    pub fn refresh_hz(&self) -> Option<u32> {
        hertz(lock(&self.shown).refresh_mhz)
    }
    pub fn display_in_hdr(&self) -> Option<bool> {
        lock(&self.shown).hdr
    }
    pub(super) fn update(&self, change: impl FnOnce(&mut Shown)) {
        change(&mut lock(&self.shown));
    }
}
fn hertz(millihertz: u32) -> Option<u32> {
    (millihertz > 0).then(|| (millihertz + 500) / 1000)
}
pub(super) fn published_refresh_hz(name: &str) -> Option<u32> {
    let live = lock(&LIVE);
    let shown = live
        .iter()
        .rev()
        .filter(|(other, _)| other == name)
        .find_map(|(_, shown)| shown.upgrade())?;
    let refresh = lock(&shown).refresh_mhz;
    hertz(refresh)
}
