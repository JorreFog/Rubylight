//! WDDM scheduling applies to this process only; no system HAGS setting changes.

use anyhow::{Context, Result, bail};
use libloading::Library;
use windows::Win32::{Foundation::LUID, System::Threading::GetCurrentProcess};
use windows::{
    Win32::Graphics::{
        Direct3D11::ID3D11Device,
        Dxgi::{IDXGIDevice, IDXGIDevice1},
    },
    core::Interface,
};
#[repr(C)]
struct Open {
    luid: LUID,
    adapter: u32,
}
#[repr(C)]
struct Query {
    adapter: u32,
    kind: u32,
    data: *mut std::ffi::c_void,
    size: u32,
}
#[repr(C)]
struct Close {
    adapter: u32,
}
/// High GPU scheduling fallback when realtime is unavailable or disabled.
const HIGH: i32 = 4;
/// Realtime GPU scheduling, for NVIDIA (default) and opt-in AMD capture/encode pipelines.
const REALTIME: i32 = 5;
/// Config key enabling opt-in realtime WDDM/D3D12/Vulkan GPU priority on AMD adapters.
pub const AMD_REALTIME_KEY: &str = "amd_realtime_gpu_priority";
/// Config key for the highest D3D11 GPU thread priority on the capture's device, on by default.
pub const CAPTURE_PRIORITY_KEY: &str = "capture_gpu_priority";
/// The highest D3D11 GPU thread priority (`IDXGIDevice::SetGPUThreadPriority`, -7 to 7).
const HIGHEST_THREAD: i32 = 7;
/// What a D3D11 device has when nobody asks for more.
const NORMAL_THREAD: i32 = 0;
/// `KMTQAITYPE_WDDM_2_7_CAPS`, whose bit 1 says hardware-accelerated GPU
/// scheduling is on.
const WDDM_2_7_CAPS: u32 = 70;

/// Whether the user opted into realtime GPU scheduling (`REALTIME` WDDM class and
/// `GLOBAL_REALTIME` D3D12/Vulkan queues) on AMD adapters. Off by default because
/// realtime priority on RDNA 4 / Adrenalin 26.11.2 causes severe 4K HDR capture,
/// conversion, and encode slowdowns (#256).
pub fn amd_realtime(config: &butterpollo_config::config::Config) -> bool {
    config.boolean(AMD_REALTIME_KEY, false)
}

/// The process's GPU scheduling class. AMD adapters stay at high (class 4) by
/// default and request realtime (class 5) only when `amd_realtime` is enabled
/// (`amd_realtime_gpu_priority = true`, #256). NVIDIA adapters request realtime
/// by default (including under Windows Hardware-Accelerated GPU Scheduling,
/// where class 4 lets GPU-heavy games and frame generation stall NVENC on every
/// other frame, #255). Setting `nvenc_realtime_hags = false` lowers NVIDIA+HAGS
/// to high (class 4) for setups where realtime WDDM priority starves 3D game
/// contexts (e.g. virtualized GPUs, #249). Unelevated processes fall back
/// cleanly to high (4).
fn priority(vendor: u32, hags: bool, realtime_hags: bool, amd_realtime: bool) -> i32 {
    if (butterpollo_media_policy::encoder_gpu::is_amd(vendor) && amd_realtime)
        || (butterpollo_media_policy::encoder_gpu::is_nvidia(vendor) && (!hags || realtime_hags))
    {
        REALTIME
    } else {
        HIGH
    }
}

/// The GPU thread priority of a D3D11 device the host creates. This is the only place that
/// decides it.
///
/// `capture` is the `capture_gpu_priority` setting for the device a capture runs on, which also
/// does the D3D11 colour conversion and RTX Video. It is on by default, so that device has the
/// highest priority on every GPU make, NVIDIA included. Rubylight 8.0.0 said it had limited this
/// to AMD, but only [`raise_new_device`] did (#315). Whether the priority causes the idle load
/// and flicker reported there is not known, so the default stays and the setting turns it off.
///
/// Any other device (`None`) has the highest priority on AMD only, as in the virtual display
/// driver (`rubylight-vdisplay/driver/src/direct_3d_device.rs`, #263).
fn thread_priority(vendor: u32, capture: Option<bool>) -> i32 {
    if capture.unwrap_or_else(|| butterpollo_media_policy::encoder_gpu::is_amd(vendor)) {
        HIGHEST_THREAD
    } else {
        NORMAL_THREAD
    }
}

/// Best effort: a driver that refuses keeps the device's priority.
fn set_thread_priority(device: &ID3D11Device, priority: i32) {
    let result = device.cast::<IDXGIDevice>().and_then(|dxgi| {
        // SAFETY: `dxgi` is the live D3D11 device, and the call only affects how the GPU
        // schedules work submitted through it.
        unsafe { dxgi.SetGPUThreadPriority(priority) }
    });
    if let Err(error) = result {
        tracing::debug!(%error, priority, "the D3D11 device keeps its GPU thread priority");
    }
}

/// The priority of a device just created, before anything is known about its use. A capture's
/// device gets its own from [`configure`].
pub(crate) fn raise_new_device(device: &ID3D11Device, vendor: u32) {
    let priority = thread_priority(vendor, None);
    if priority != NORMAL_THREAD {
        set_thread_priority(device, priority);
    }
}

/// Default process GPU scheduling class for `vendor` and HAGS state.
#[cfg(test)]
fn default_priority(vendor: u32, hags: bool) -> i32 {
    priority(vendor, hags, true, false)
}
/// Whether hardware-accelerated GPU scheduling is on for the adapter `luid`.
///
/// # Safety
/// The symbols are gdi32's D3DKMT exports with these signatures.
unsafe fn hags(
    luid: LUID,
    open: unsafe extern "system" fn(*mut Open) -> i32,
    query: unsafe extern "system" fn(*mut Query) -> i32,
    close: unsafe extern "system" fn(*mut Close) -> i32,
) -> bool {
    let mut adapter = Open { luid, adapter: 0 };
    // SAFETY: Per the contract; every pointer is a live local, and the adapter handle is closed
    // once after the query.
    unsafe {
        if open(&mut adapter) < 0 {
            return false;
        }
        let mut caps = 0u32;
        let mut info = Query {
            adapter: adapter.adapter,
            kind: WDDM_2_7_CAPS,
            data: (&mut caps as *mut u32).cast(),
            size: 4,
        };
        let result = query(&mut info);
        close(&mut Close {
            adapter: adapter.adapter,
        });
        result >= 0 && caps & 2 != 0
    }
}
struct ProcessPriority {
    previous: Option<i32>,
    configured: Option<i32>,
    /// A denied realtime class has been warned about.
    realtime_warned: bool,
}
static PROCESS_PRIORITY: std::sync::Mutex<ProcessPriority> =
    std::sync::Mutex::new(ProcessPriority {
        previous: None,
        configured: None,
        realtime_warned: false,
    });
/// Set the scheduling class `wanted` through `set`, which returns an
/// NTSTATUS. Realtime needs administrator rights, which the capture helper in
/// the user's session lacks: a denied realtime falls back to high, the next
/// best rather than the default, and warns once per process (`warned`) with
/// the status. Returns the class set.
fn apply_priority(mut set: impl FnMut(i32) -> i32, wanted: i32, warned: &mut bool) -> Result<i32> {
    let code = set(wanted);
    if code >= 0 {
        return Ok(wanted);
    }
    if wanted <= HIGH {
        bail!("GPU process scheduling priority was denied ({code:#x})");
    }
    let fallback = set(HIGH);
    if fallback < 0 {
        bail!("GPU process scheduling priority was denied ({fallback:#x})");
    }
    if !std::mem::replace(warned, true) {
        tracing::warn!(
            status = format!("{code:#x}"),
            "realtime GPU scheduling was denied (it needs administrator rights), so the host runs at high, where encoding can fall behind a game that fills the GPU"
        );
    }
    Ok(HIGH)
}

pub(crate) fn resume() -> Result<()> {
    let mut state = PROCESS_PRIORITY.lock().unwrap();
    let Some(priority) = state.configured else {
        return Ok(());
    };
    let directory = std::env::var_os("SystemRoot").context("Windows directory missing")?;
    // SAFETY: The exports have the documented D3DKMT signatures, the output is live, and the
    // library outlives the calls.
    unsafe {
        let library = Library::new(std::path::PathBuf::from(directory).join("System32/gdi32.dll"))?;
        let set = library.get::<unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> i32>(
            b"D3DKMTSetProcessSchedulingPriorityClass\0",
        )?;
        let mut original = 2;
        if state.previous.is_none()
            && let Ok(get) =
                library.get::<unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> i32>(
                    b"D3DKMTGetProcessSchedulingPriorityClass\0",
                )
        {
            let _ = get(GetCurrentProcess().0, &mut original);
        }
        let code = set(GetCurrentProcess().0, priority);
        if code < 0 {
            bail!("resuming GPU process scheduling priority was denied ({code:#x})");
        }
        state.previous.get_or_insert(original);
    }
    Ok(())
}

pub(crate) fn restore() -> Result<()> {
    let mut state = PROCESS_PRIORITY.lock().unwrap();
    let Some(priority) = state.previous else {
        return Ok(());
    };
    let directory = std::env::var_os("SystemRoot").context("Windows directory missing")?;
    // SAFETY: The export has the documented D3DKMT signature and the library outlives the call.
    unsafe {
        let library = Library::new(std::path::PathBuf::from(directory).join("System32/gdi32.dll"))?;
        let set = library.get::<unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> i32>(
            b"D3DKMTSetProcessSchedulingPriorityClass\0",
        )?;
        let code = set(GetCurrentProcess().0, priority);
        if code < 0 {
            bail!("restoring GPU process scheduling priority was denied ({code:#x})");
        }
    }
    state.previous = None;
    Ok(())
}
pub fn configure(
    gpu: &crate::capture::Device,
    config: &butterpollo_config::config::Config,
) -> Result<()> {
    // SAFETY: the symbol types and repr(C) structs match the D3DKMT exports (the test checks their
    // layout), every pointer passed is a live local, and `library` outlives each symbol.
    unsafe {
        let device = gpu.device.cast::<IDXGIDevice>()?;
        // These device settings are independent of the privileged process
        // scheduling class. Preserve them even if that later request is denied.
        let thread_priority =
            thread_priority(gpu.vendor, Some(config.boolean(CAPTURE_PRIORITY_KEY, true)));
        // Also when it is normal: `raise_new_device` may have raised this device.
        set_thread_priority(&gpu.device, thread_priority);
        if let Err(error) = gpu.device.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1) {
            tracing::debug!(%error, "capture GPU frame latency remains at its default");
        }
        let directory = std::env::var_os("SystemRoot").context("Windows directory missing")?;
        let library = Library::new(std::path::PathBuf::from(directory).join("System32/gdi32.dll"))?;
        let set = library.get::<unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> i32>(
            b"D3DKMTSetProcessSchedulingPriorityClass\0",
        )?;
        let hags = if butterpollo_media_policy::encoder_gpu::is_nvidia(gpu.vendor)
            || butterpollo_media_policy::encoder_gpu::is_amd(gpu.vendor)
        {
            if let (Ok(open), Ok(query), Ok(close)) = (
                library.get::<unsafe extern "system" fn(*mut Open) -> i32>(
                    b"D3DKMTOpenAdapterFromLuid\0",
                ),
                library.get::<unsafe extern "system" fn(*mut Query) -> i32>(
                    b"D3DKMTQueryAdapterInfo\0",
                ),
                library
                    .get::<unsafe extern "system" fn(*mut Close) -> i32>(b"D3DKMTCloseAdapter\0"),
            ) {
                device
                    .GetAdapter()
                    .and_then(|adapter| adapter.GetDesc())
                    .map(|desc| hags(desc.AdapterLuid, *open, *query, *close))
                    .unwrap_or(false)
            } else {
                false
            }
        } else {
            false
        };
        let mut state = PROCESS_PRIORITY.lock().unwrap();
        let mut original = 2;
        if state.previous.is_none()
            && let Ok(get) =
                library.get::<unsafe extern "system" fn(*mut std::ffi::c_void, *mut i32) -> i32>(
                    b"D3DKMTGetProcessSchedulingPriorityClass\0",
                )
        {
            let _ = get(GetCurrentProcess().0, &mut original);
        }
        let realtime_hags = config.boolean("nvenc_realtime_hags", true);
        let amd_realtime = amd_realtime(config);
        let wanted = priority(gpu.vendor, hags, realtime_hags, amd_realtime);
        let priority = apply_priority(
            |class| set(GetCurrentProcess().0, class),
            wanted,
            &mut state.realtime_warned,
        )?;
        state.previous.get_or_insert(original);
        state.configured = Some(priority);
        tracing::info!(
            vendor = format!("{:#x}", gpu.vendor),
            hags,
            amd_realtime,
            realtime_hags,
            wanted,
            priority,
            thread_priority,
            "GPU process scheduling configured"
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn amd_stays_high_by_default_and_requests_realtime_only_when_opted_in() {
        assert_eq!(HIGH, 4);
        assert_eq!(REALTIME, 5);
        assert!(!amd_realtime(&butterpollo_config::config::Config::default()));
        let opted_in =
            butterpollo_config::config::Config::parse("amd_realtime_gpu_priority = true\n")
                .unwrap();
        assert!(amd_realtime(&opted_in));
        for hags in [false, true] {
            for realtime_hags in [false, true] {
                assert_eq!(priority(0x1002, hags, realtime_hags, false), HIGH);
                assert_eq!(priority(0x1002, hags, realtime_hags, true), REALTIME);
            }
        }
        for vendor in [0x8086, 0] {
            for hags in [false, true] {
                for realtime_hags in [false, true] {
                    for amd_rt in [false, true] {
                        assert_eq!(priority(vendor, hags, realtime_hags, amd_rt), HIGH);
                    }
                }
            }
        }
    }
    #[test]
    fn nvidia_requests_realtime_under_hags_by_default_and_high_when_disabled() {
        assert_eq!(REALTIME, 5);
        assert!(butterpollo_config::config::Config::default().boolean("nvenc_realtime_hags", true));
        assert_eq!(default_priority(0x10de, false), REALTIME);
        assert_eq!(default_priority(0x10de, true), REALTIME);
        assert_eq!(default_priority(0x1002, true), HIGH);
        assert_eq!(default_priority(0x1002, false), HIGH);
        for amd_rt in [false, true] {
            assert_eq!(priority(0x10de, false, true, amd_rt), REALTIME);
            assert_eq!(priority(0x10de, false, false, amd_rt), REALTIME);
            assert_eq!(priority(0x10de, true, true, amd_rt), REALTIME);
            assert_eq!(priority(0x10de, true, false, amd_rt), HIGH);
        }
    }
    #[test]
    fn capture_devices_are_raised_on_every_gpu_unless_the_setting_is_off() {
        use butterpollo_config::config::Config;
        let setting = |text: &str| {
            Some(
                Config::parse(text)
                    .unwrap()
                    .boolean(CAPTURE_PRIORITY_KEY, true),
            )
        };
        for vendor in [0x10de, 0x1002, 0x8086, 0] {
            assert_eq!(thread_priority(vendor, setting("")), 7);
            assert_eq!(
                thread_priority(vendor, setting("capture_gpu_priority = false\n")),
                0
            );
        }
        // A device no capture runs on.
        assert_eq!(thread_priority(0x1002, None), 7);
        for vendor in [0x10de, 0x8086, 0] {
            assert_eq!(thread_priority(vendor, None), 0);
        }
    }
    #[test]
    fn the_setting_reaches_the_capture_device() -> Result<()> {
        let _com = crate::capture::ComGuard::new()?;
        let Ok(gpu) = crate::capture::Device::new("") else {
            // No hardware adapter here.
            return Ok(());
        };
        let device = gpu.device.cast::<IDXGIDevice>()?;
        let read = || {
            // SAFETY: only reads the live device's own priority.
            unsafe { device.GetGPUThreadPriority() }
        };
        // SAFETY: only sets the live device's own priority.
        if unsafe { device.SetGPUThreadPriority(HIGHEST_THREAD) }.is_err() {
            // The driver refuses, so there is nothing to compare.
            return Ok(());
        }
        for (setting, wanted) in [(false, NORMAL_THREAD), (true, HIGHEST_THREAD)] {
            set_thread_priority(&gpu.device, thread_priority(gpu.vendor, Some(setting)));
            assert_eq!(read()?, wanted, "vendor {:#x}", gpu.vendor);
        }
        Ok(())
    }
    #[test]
    fn denied_realtime_falls_back_to_high_and_warns_once() -> Result<()> {
        const ACCESS_DENIED: i32 = 0xc000_0022_u32 as i32;
        let deny_realtime = |class| if class == REALTIME { ACCESS_DENIED } else { 0 };
        let mut warned = false;
        let mut calls = Vec::new();
        let class = apply_priority(
            |class| {
                calls.push(class);
                deny_realtime(class)
            },
            REALTIME,
            &mut warned,
        )?;
        assert_eq!((class, warned), (HIGH, true));
        assert_eq!(calls, [REALTIME, HIGH]);
        // Later denials keep high without a second warning.
        assert_eq!(apply_priority(deny_realtime, REALTIME, &mut warned)?, HIGH);
        assert!(warned);
        // Realtime allowed, or high wanted: one call and no warning.
        let mut fresh = false;
        assert_eq!(apply_priority(|_| 0, REALTIME, &mut fresh)?, REALTIME);
        assert_eq!(apply_priority(|_| 0, HIGH, &mut fresh)?, HIGH);
        assert!(!fresh);
        // High denied too fails loudly with the status.
        for wanted in [HIGH, REALTIME] {
            let error = apply_priority(|_| ACCESS_DENIED, wanted, &mut fresh).unwrap_err();
            assert!(format!("{error}").contains("0xc0000022"), "{error}");
        }
        assert!(!fresh);
        Ok(())
    }
    #[test]
    fn d3dkmt_structs_match_the_kernel_layout() {
        assert_eq!(std::mem::size_of::<Open>(), 12);
        assert_eq!(std::mem::size_of::<Query>(), 24);
        assert_eq!(std::mem::offset_of!(Query, data), 8);
        assert_eq!(std::mem::offset_of!(Query, size), 16);
        assert_eq!(std::mem::size_of::<Close>(), 4);
    }
    #[test]
    #[ignore = "requires a native D3D11 GPU"]
    fn live_adapter_configures_amd_high_by_default_and_realtime_when_opted_in() -> Result<()> {
        let _com = crate::capture::ComGuard::new()?;
        let gpu = crate::capture::Device::new("")?;
        let default_cfg = butterpollo_config::config::Config::default();
        configure(&gpu, &default_cfg)?;
        let device = gpu.device.cast::<IDXGIDevice>()?;
        let thread = || {
            // SAFETY: only reads the live device's own priority.
            unsafe { device.GetGPUThreadPriority() }
        };
        assert_eq!(thread()?, HIGHEST_THREAD);
        let default_class = PROCESS_PRIORITY.lock().unwrap().configured;
        if butterpollo_media_policy::encoder_gpu::is_amd(gpu.vendor) {
            assert_eq!(default_class, Some(HIGH));
        }
        let opted_in =
            butterpollo_config::config::Config::parse("amd_realtime_gpu_priority = true\n")?;
        configure(&gpu, &opted_in)?;
        let opted_in_class = PROCESS_PRIORITY.lock().unwrap().configured;
        if butterpollo_media_policy::encoder_gpu::is_amd(gpu.vendor) {
            assert!(
                matches!(opted_in_class, Some(HIGH) | Some(REALTIME)),
                "unexpected opted-in AMD priority class: {opted_in_class:?}"
            );
        }
        let off = butterpollo_config::config::Config::parse("capture_gpu_priority = false\n")?;
        configure(&gpu, &off)?;
        assert_eq!(thread()?, NORMAL_THREAD);
        restore()?;
        Ok(())
    }
}
