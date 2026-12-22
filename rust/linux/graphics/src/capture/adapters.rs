//! The displays that are on and the GPUs of the PC, and which GPU a stream encodes on.
use super::device;
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::encoder_gpu;
use serde::Serialize;
use std::{
    fs,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Debug, Default, Serialize)]
pub struct Display {
    pub device_id: String,
    /// The connector, such as `DP-1`.
    pub display_name: String,
    pub friendly_name: String,
    /// In pixels.
    pub width: u32,
    pub height: u32,
    /// Its place on the desktop, in logical coordinates.
    pub x: i32,
    pub y: i32,
    pub primary: bool,
    pub adapter: String,
    #[serde(skip)]
    pub adapter_index: u32,
    #[serde(skip)]
    pub output_index: u32,
    #[serde(skip)]
    pub(super) refresh_mhz: u32,
}
pub fn displays() -> Result<Vec<Display>> {
    let outputs = rubylight_linux_desktop::outputs()?;
    let gpus = gpus().unwrap_or_default();
    let primary = outputs
        .iter()
        .position(|output| output.primary)
        .or_else(|| {
            outputs
                .iter()
                .position(|output| (output.rect.left, output.rect.top) == (0, 0))
        })
        .unwrap_or(0);
    Ok(outputs
        .into_iter()
        .enumerate()
        .map(|(index, output)| {
            let (width, height) = output.pixels();
            let gpu = gpu_of(&output.name, &gpus);
            Display {
                device_id: output.name.clone(),
                friendly_name: if output.model.is_empty() {
                    output.description
                } else {
                    output.model
                },
                display_name: output.name,
                width,
                height,
                x: output.rect.left,
                y: output.rect.top,
                primary: index == primary,
                adapter: gpu.map_or_else(String::new, |gpu| gpus[gpu].name.clone()),
                adapter_index: gpu.unwrap_or(usize::MAX) as u32,
                output_index: index as u32,
                refresh_mhz: output.refresh_mhz,
            }
        })
        .collect())
}
/// The GPU whose connector is `name`, by its place in `gpus`.
fn gpu_of(name: &str, gpus: &[Gpu]) -> Option<usize> {
    gpus.iter().position(|gpu| {
        gpu.card
            .as_ref()
            .is_some_and(|card| Path::new(&format!("/sys/class/drm/{card}-{name}")).exists())
    })
}
pub(super) fn select_display<'a>(
    choices: &'a [Display],
    name: &str,
) -> Result<Option<&'a Display>> {
    if name.is_empty() {
        return Ok(choices.iter().find(|d| d.primary).or(choices.first()));
    }
    // A display that is gone is waited for, never replaced by another.
    choices
        .iter()
        .find(|d| d.display_name == name || d.device_id == name)
        .map(Some)
        .with_context(|| format!("selected capture display is unavailable: {name}"))
}
/// Whether capture can open this display now. A window target counts as there: what is wrong
/// with it is the capture's to say.
pub fn display_present(name: &str) -> bool {
    name.starts_with(butterpollo_media_policy::app_window::WINDOW_TARGET_PREFIX)
        || displays().is_ok_and(|choices| select_display(&choices, name).is_ok_and(|d| d.is_some()))
}
/// The display's rectangle on the desktop as left, top, right, bottom, in logical coordinates.
pub(crate) fn display_rect(name: &str) -> Option<[i32; 4]> {
    let outputs = rubylight_linux_desktop::outputs().ok()?;
    let name = if name.is_empty() {
        primary_display()?
    } else {
        name.to_owned()
    };
    let rect = outputs.iter().find(|output| output.name == name)?.rect;
    Some([rect.left, rect.top, rect.right, rect.bottom])
}
pub fn primary_display() -> Option<String> {
    let choices = displays().ok()?;
    let display = select_display(&choices, "").ok()??;
    Some(display.display_name.clone())
}
pub fn published_refresh_hz(name: &str) -> Option<u32> {
    device::published_refresh_hz(name)
}

#[derive(Clone, Debug, Serialize)]
pub struct Gpu {
    pub name: String,
    pub vendor: u32,
    pub dedicated_memory: u64,
    #[serde(skip)]
    pub device: u32,
    /// Its place on the PCI bus, which stays the same as long as the card stays put.
    pub luid: (u32, i32),
    pub pnp_id: Option<String>,
    #[serde(skip)]
    pub preference: Option<(u32, u32)>,
    /// `card0` and `/dev/dri/renderD128`, where the GPU has them.
    #[serde(skip)]
    pub(crate) card: Option<String>,
    #[serde(skip)]
    pub(crate) node: Option<PathBuf>,
}
impl Gpu {
    fn ranked(&self) -> encoder_gpu::Ranked {
        encoder_gpu::Ranked {
            vendor: self.vendor,
            dedicated_memory: self.dedicated_memory,
            preference: self.preference,
        }
    }
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}
fn hex(path: impl AsRef<Path>) -> Option<u32> {
    u32::from_str_radix(read(path)?.trim_start_matches("0x"), 16).ok()
}
/// The bytes of the largest memory window of a PCI device: a discrete GPU's video memory, or
/// 256 MB of it.
fn window(device: &Path) -> u64 {
    let text = read(device.join("resource")).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mut next = || u64::from_str_radix(fields.next()?.trim_start_matches("0x"), 16).ok();
            let (start, end) = (next()?, next()?);
            (end > start).then(|| end - start + 1)
        })
        .max()
        .unwrap_or(0)
}
/// `01:00.0` of the domain 0 as one number and the domain.
fn place(slot: &str) -> Option<(u32, i32)> {
    let (rest, function) = slot.split_once('.')?;
    let mut parts = rest.split(':');
    let mut next = || u32::from_str_radix(parts.next()?, 16).ok();
    let (domain, bus, device) = (next()?, next()?, next()?);
    let function = u32::from_str_radix(function, 16).ok()?;
    Some((bus << 8 | device << 3 | function, domain as i32))
}
/// The product's name from the PCI ID list, such as `Radeon RX 7900 XT`.
fn product(vendor: u32, device: u32) -> Option<String> {
    let list = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"]
        .iter()
        .find_map(|path| fs::read(path).ok())?;
    let list = String::from_utf8_lossy(&list);
    let maker = format!("{vendor:04x}  ");
    let model = format!("\t{device:04x}  ");
    let name = list
        .lines()
        .skip_while(|line| !line.starts_with(&maker))
        .skip(1)
        .take_while(|line| line.starts_with(['\t', '#']))
        .find_map(|line| line.strip_prefix(&model))?;
    // `Navi 31 [Radeon RX 7900 XT/7900 XTX]`: the marketing name is in the brackets.
    Some(
        name.rsplit_once('[')
            .and_then(|(_, name)| name.strip_suffix(']'))
            .unwrap_or(name)
            .to_owned(),
    )
}
fn maker(vendor: u32) -> &'static str {
    match vendor {
        encoder_gpu::AMD_VENDOR => "AMD",
        encoder_gpu::NVIDIA_VENDOR => "NVIDIA",
        encoder_gpu::INTEL_VENDOR => "Intel",
        _ => "",
    }
}
/// Whether an AMD GPU is part of the processor, by its driver's word. The video memory does not
/// tell: the firmware may set more aside for one than a graphics card without Resizable BAR
/// shows. Asked once for each GPU, for opening one that sleeps wakes it.
fn amd_integrated(slot: &str, node: &Path) -> Option<bool> {
    #[repr(C)]
    struct Info {
        answer: u64,
        size: u32,
        query: u32,
        rest: [u64; 2],
    }
    const DRM_IOCTL_AMDGPU_INFO: libc::c_ulong = 0x4020_6445;
    const AMDGPU_INFO_DEV_INFO: u32 = 0x16;
    /// `drm_amdgpu_info_device.ids_flags`, in 32-bit words
    const IDS_FLAGS: usize = 34;
    const AMDGPU_IDS_FLAGS_FUSION: u32 = 1;
    static KNOWN: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, integrated)) = known.iter().find(|(name, _)| name == slot) {
        return Some(*integrated);
    }
    let file = fs::File::open(node).ok()?;
    let mut answer = [0u32; IDS_FLAGS + 2];
    let info = Info {
        answer: answer.as_mut_ptr() as u64,
        size: size_of_val(&answer) as u32,
        query: AMDGPU_INFO_DEV_INFO,
        rest: [0; 2],
    };
    // SAFETY: the driver reads `info` and writes at most `size` bytes into `answer`, both live.
    if unsafe { libc::ioctl(file.as_raw_fd(), DRM_IOCTL_AMDGPU_INFO, &info) } != 0 {
        return None;
    }
    let integrated = answer[IDS_FLAGS] & AMDGPU_IDS_FLAGS_FUSION != 0;
    known.push((slot.to_owned(), integrated));
    Some(integrated)
}
/// The places among a PC's GPUs by speed and by thrift, as Windows ranks them: a graphics card
/// comes before the processor's own GPU whatever memory each reports.
fn preference(integrated: Option<bool>) -> Option<(u32, u32)> {
    integrated.map(|integrated| if integrated { (1, 0) } else { (0, 1) })
}
fn gpu(device: &Path, card: Option<String>) -> Option<Gpu> {
    let slot = device.file_name()?.to_str()?.to_owned();
    let (vendor, id) = (hex(device.join("vendor"))?, hex(device.join("device"))?);
    let model = read(format!("/proc/driver/nvidia/gpus/{slot}/information"))
        .and_then(|text| {
            let line = text.lines().find_map(|line| line.strip_prefix("Model:"))?;
            Some(line.trim().to_owned())
        })
        .or_else(|| product(vendor, id))
        .unwrap_or_else(|| format!("GPU {vendor:04x}:{id:04x}"));
    let maker = maker(vendor);
    let node = fs::read_dir(device.join("drm")).ok().and_then(|entries| {
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .find(|name| name.starts_with("renderD"))
    });
    let node = node.map(|name| Path::new("/dev/dri").join(name));
    let luid = place(&slot)?;
    let integrated = match vendor {
        encoder_gpu::AMD_VENDOR => node.as_deref().and_then(|node| amd_integrated(&slot, node)),
        // Their processors' GPU is on the first bus, their cards never are.
        encoder_gpu::INTEL_VENDOR => Some(luid.0 >> 8 == 0),
        _ => Some(false),
    };
    Some(Gpu {
        name: if maker.is_empty() || model.starts_with(maker) {
            model
        } else {
            format!("{maker} {model}")
        },
        vendor,
        dedicated_memory: read(device.join("mem_info_vram_total"))
            .and_then(|bytes| bytes.parse().ok())
            .unwrap_or_else(|| {
                if vendor == encoder_gpu::INTEL_VENDOR {
                    0
                } else {
                    window(device)
                }
            }),
        device: id,
        luid,
        pnp_id: Some(format!("PCI\\{slot}")),
        preference: preference(integrated),
        card,
        node,
    })
}
/// The PCI GPUs with a kernel driver, the one the firmware started on first.
pub fn gpus() -> Result<Vec<Gpu>> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Ok(Vec::new());
    };
    let mut found: Vec<(bool, u32, Gpu)> = entries
        .flatten()
        .filter_map(|entry| {
            let card = entry.file_name().into_string().ok()?;
            let number = card.strip_prefix("card")?.parse().ok()?;
            let device = fs::canonicalize(entry.path().join("device")).ok()?;
            let first = read(device.join("boot_vga")).as_deref() == Some("1");
            Some((!first, number, gpu(&device, Some(card))?))
        })
        .collect();
    found.sort_by_key(|(later, number, _)| (*later, *number));
    Ok(found.into_iter().map(|(_, _, gpu)| gpu).collect())
}
pub fn gpu_adapters(gpus: &[Gpu]) -> Vec<encoder_gpu::Adapter> {
    gpus.iter()
        .map(|gpu| encoder_gpu::Adapter {
            name: gpu.name.clone(),
            vendor: gpu.vendor,
        })
        .collect()
}
/// The GPU the Graphics card setting names; `None` on Automatic.
pub fn select_gpu<'a>(
    gpus: &'a [Gpu],
    adapter_name: &str,
    pnp_id: &str,
) -> Result<Option<&'a Gpu>> {
    if adapter_name.is_empty() && pnp_id.is_empty() {
        return Ok(None);
    }
    let mut matches = gpus.iter().filter(|gpu| {
        if pnp_id.is_empty() {
            gpu.name == adapter_name
        } else {
            gpu.pnp_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(pnp_id))
        }
    });
    let gpu = matches.next();
    if gpu.is_none() || (!pnp_id.is_empty() && matches.next().is_some()) {
        bail!("configured GPU adapter was not resolved uniquely: {adapter_name} {pnp_id}");
    }
    Ok(gpu)
}
/// The GPU Automatic pins streams to although the PC started on another one.
static AUTOMATIC_SWITCH: Mutex<Option<String>> = Mutex::new(None);
pub fn automatic_switch() -> Option<String> {
    AUTOMATIC_SWITCH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}
/// The chosen GPU, else the one [`encoder_gpu::pinned`] ranks first. A compositor's pictures can
/// be read by every GPU, so the one that drives the display does not bind the choice.
fn choice<'a>(gpus: &'a [Gpu], adapter_name: &str, pnp_id: &str) -> Result<Option<&'a Gpu>> {
    if let Some(gpu) = select_gpu(gpus, adapter_name, pnp_id)? {
        *AUTOMATIC_SWITCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Ok(Some(gpu));
    }
    let ranked: Vec<_> = gpus.iter().map(Gpu::ranked).collect();
    let pinned = encoder_gpu::pinned(&ranked, None);
    *AUTOMATIC_SWITCH.lock().unwrap_or_else(|e| e.into_inner()) = pinned
        .filter(|index| *index > 0)
        .map(|index| gpus[index].name.clone());
    Ok(pinned
        .map(|index| &gpus[index])
        .or_else(|| gpus.iter().find(|gpu| encoder_gpu::encodes(gpu.vendor)))
        .or(gpus.first()))
}
pub(super) fn stream_choice(adapter_name: &str, pnp_id: &str) -> Result<Option<Gpu>> {
    let gpus = gpus()?;
    Ok(choice(&gpus, adapter_name, pnp_id)
        .map_err(|_| anyhow::anyhow!(missing_gpu_text(adapter_name, pnp_id)))?
        .cloned())
}
pub fn stream_adapter(
    _display: Option<&str>,
    adapter_name: &str,
    pnp_id: &str,
) -> (String, String) {
    let configured = || (adapter_name.to_owned(), pnp_id.to_owned());
    if !adapter_name.is_empty() || !pnp_id.is_empty() {
        return configured();
    }
    let gpus = gpus().unwrap_or_default();
    match choice(&gpus, "", "") {
        Ok(Some(gpu)) if gpus.len() > 1 => {
            (gpu.name.clone(), gpu.pnp_id.clone().unwrap_or_default())
        }
        _ => configured(),
    }
}
pub fn stream_gpu(
    _display: &str,
    adapter_name: &str,
    pnp_id: &str,
) -> Result<(String, (u32, i32))> {
    stream_choice(adapter_name, pnp_id)?
        .map(|gpu| (gpu.name, gpu.luid))
        .context("this PC has no GPU with a kernel driver")
}
pub fn stream_gpu_vendor(config: &Config) -> Option<u32> {
    stream_choice(
        config.get("adapter_name", ""),
        config.get("adapter_pnp_id", ""),
    )
    .ok()?
    .map(|gpu| gpu.vendor)
}
pub fn panel_driver(config: &Config) -> crate::radeon::Driver {
    let vendors: Vec<u32> = gpus()
        .map(|gpus| gpus.iter().map(|gpu| gpu.vendor).collect())
        .unwrap_or_default();
    crate::radeon::Driver::for_stream(stream_gpu_vendor(config), &vendors)
}
pub fn missing_gpu_text(adapter_name: &str, pnp_id: &str) -> String {
    let named = if adapter_name.is_empty() {
        pnp_id
    } else {
        adapter_name
    };
    format!(
        "The GPU chosen under Graphics card ({named}) is not available: no such GPU has a driver loaded now. Rubylight does not switch to another GPU on its own: reconnect it, or choose another GPU or Automatic under Graphics card, then reconnect."
    )
}
/// The GPU a virtual display should be drawn on; the compositor decides when it is `None`.
pub fn render_gpu<'a>(
    gpus: &'a [Gpu],
    adapter_name: &str,
    pnp_id: &str,
) -> Result<Option<&'a Gpu>> {
    select_gpu(gpus, adapter_name, pnp_id)
        .map_err(|_| anyhow::anyhow!(missing_gpu_text(adapter_name, pnp_id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(name: &str, vendor: u32, memory: u64) -> Gpu {
        Gpu {
            name: name.into(),
            vendor,
            dedicated_memory: memory,
            device: 0,
            luid: (memory as u32, 0),
            pnp_id: Some(format!("PCI\\{name}")),
            preference: None,
            card: None,
            node: None,
        }
    }
    #[test]
    fn a_place_on_the_bus_is_one_number() {
        assert_eq!(place("0000:03:00.1"), Some((0x301, 0)));
        assert_eq!(place("0001:00:02.0"), Some((0x10, 1)));
        assert_eq!(place("platform-gpu"), None);
    }
    #[test]
    fn the_chosen_gpu_is_never_replaced() {
        let gpus = [
            gpu("iris", encoder_gpu::INTEL_VENDOR, 0),
            gpu("radeon", encoder_gpu::AMD_VENDOR, 8),
        ];
        let name = |found: Result<Option<&Gpu>>| found.unwrap().unwrap().name.clone();
        assert_eq!(name(choice(&gpus, "iris", "")), "iris");
        assert_eq!(name(choice(&gpus, "", "pci\\radeon")), "radeon");
        assert_eq!(name(choice(&gpus, "", "")), "radeon");
        assert!(choice(&gpus, "geforce", "").is_err());
        assert!(render_gpu(&gpus, "", "").unwrap().is_none());
        assert!(choice(&[], "", "").unwrap().is_none());
    }
    /// A Ryzen's GPU with 512 MB set aside beside a GeForce that shows 256 MB of its 16 GB, with
    /// the monitor on either.
    #[test]
    fn a_graphics_card_comes_before_the_processors_gpu() {
        let mut igpu = gpu("igpu", encoder_gpu::AMD_VENDOR, 512 << 20);
        let mut card = gpu("geforce", encoder_gpu::NVIDIA_VENDOR, 256 << 20);
        igpu.preference = preference(Some(true));
        card.preference = preference(Some(false));
        for gpus in [[igpu.clone(), card.clone()], [card, igpu]] {
            assert_eq!(choice(&gpus, "", "").unwrap().unwrap().name, "geforce");
            assert_eq!(choice(&gpus, "igpu", "").unwrap().unwrap().name, "igpu");
        }
    }
    #[test]
    fn a_missing_display_is_not_replaced() {
        let displays = [Display {
            display_name: "DP-1".into(),
            ..Display::default()
        }];
        assert!(select_display(&displays, "DP-2").is_err());
        assert!(select_display(&displays, "").unwrap().is_some());
        assert!(select_display(&[], "").unwrap().is_none());
    }
}
