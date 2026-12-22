//! Radeon Control Center support (plan slice A5).
//!
//! [`adlx`] probes and drives ADLX 3D settings, [`control`] validates,
//! journals and restores changes (shared with [`crate::nvidia_settings`]),
//! and [`helper`] / [`worker`] run ADLX calls in short-lived helper processes.
//!
//! `model` is the pure mapping layer (unit-tested on fakes), `adlx` the FFI that fills it.
//! `cargo run --example radeon_probe` prints the result as JSON.
#[cfg_attr(
    target_os = "linux",
    path = "../../../../linux/graphics/src/radeon/adlx.rs"
)]
pub mod adlx;
pub mod control;
#[cfg(all(test, windows))]
mod hardware;
#[cfg_attr(
    target_os = "linux",
    path = "../../../../linux/graphics/src/radeon/helper.rs"
)]
pub mod helper;
pub mod model;
#[cfg_attr(
    target_os = "linux",
    path = "../../../../linux/graphics/src/radeon/owner.rs"
)]
pub mod owner;
pub mod worker;

pub use adlx::{AdlxBackend, AdlxInfo, DriverInfo, GpuReport, Probe, probe};
pub use control::{
    BackendError, Change, Controller, Entry, ErrorKind, GpuIdentity, GpuInfo, Journal,
    RadeonBackend, RawSettingKeys, RestoreReport, Scope, WriteError,
};
pub use model::{Kind, Setting, State, Writable};

use serde::Serialize;

/// Whose driver settings the panel controls: the maker of the GPU the host streams from. The
/// controller, journal and worker are the same for both; only the backend differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Driver {
    #[default]
    Radeon,
    Nvidia,
}

impl Driver {
    /// The stream's GPU decides. Unknown (no display, several GPUs and none chosen), a Radeon
    /// present keeps the Radeon panel, else an NVIDIA GPU gets the NVIDIA one.
    pub fn for_stream(stream: Option<u32>, vendors: &[u32]) -> Self {
        use butterpollo_media_policy::encoder_gpu::{is_amd, is_nvidia};
        match stream {
            Some(vendor) if is_nvidia(vendor) => Self::Nvidia,
            Some(vendor) if is_amd(vendor) => Self::Radeon,
            _ if !vendors.iter().any(|v| is_amd(*v)) && vendors.iter().any(|v| is_nvidia(*v)) => {
                Self::Nvidia
            }
            _ => Self::Radeon,
        }
    }

    /// The name the panel's texts give the driver.
    pub fn name(self) -> &'static str {
        match self {
            Self::Radeon => "Radeon",
            Self::Nvidia => "NVIDIA",
        }
    }

    /// The journal file in the host's directory.
    pub fn journal_file(self) -> &'static str {
        match self {
            Self::Radeon => control::JOURNAL_FILE,
            Self::Nvidia => crate::nvidia_settings::JOURNAL_FILE,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_panel_controls_the_driver_of_the_gpu_the_host_streams_from() {
        use super::Driver;
        const AMD: u32 = 0x1002;
        const NVIDIA: u32 = 0x10DE;
        const INTEL: u32 = 0x8086;
        assert_eq!(
            Driver::for_stream(Some(NVIDIA), &[AMD, NVIDIA]),
            Driver::Nvidia
        );
        assert_eq!(
            Driver::for_stream(Some(AMD), &[AMD, NVIDIA]),
            Driver::Radeon
        );
        // Unknown: a Radeon keeps the Radeon panel, else an NVIDIA GPU gets its own.
        assert_eq!(Driver::for_stream(None, &[AMD, NVIDIA]), Driver::Radeon);
        assert_eq!(Driver::for_stream(None, &[INTEL, NVIDIA]), Driver::Nvidia);
        assert_eq!(
            Driver::for_stream(Some(INTEL), &[INTEL, NVIDIA]),
            Driver::Nvidia
        );
        assert_eq!(Driver::for_stream(None, &[]), Driver::Radeon);
        assert_ne!(Driver::Radeon.journal_file(), Driver::Nvidia.journal_file());
    }

    #[test]
    fn startup_recovery_with_no_journal_does_nothing_and_needs_no_adlx() {
        use super::{control::JOURNAL_FILE, worker::*};
        struct NoDriver;
        impl super::RadeonBackend for NoDriver {
            fn read(&mut self, _: i32) -> Result<Vec<super::Setting>, super::BackendError> {
                panic!("an empty journal needs no driver read")
            }
            fn write(
                &mut self,
                _: i32,
                _: &str,
                _: &super::model::Value,
            ) -> Result<(), super::BackendError> {
                panic!("an empty journal needs no driver write")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let worker = Worker::start(NoDriver, dir.path().join(JOURNAL_FILE), Timing::default());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while worker.status().phase == Phase::Recovering {
            assert!(std::time::Instant::now() < end, "the recovery never ended");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(worker.status().phase, Phase::Ready);
        assert!(!dir.path().join(JOURNAL_FILE).exists());
    }
}

/// The Windows release the probe ran on, from the registry; on Linux the distribution and kernel.
#[derive(Clone, Debug, Default, Serialize)]
pub struct WindowsInfo {
    pub product: Option<String>,
    pub display_version: Option<String>,
    pub build: Option<String>,
    /// Update build revision, so `build.ubr` reads like `26200.9550`.
    pub ubr: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub windows: WindowsInfo,
    #[serde(flatten)]
    pub probe: Probe,
}

/// Probe ADLX and record the Windows build next to it.
pub fn report() -> anyhow::Result<Report> {
    Ok(Report {
        windows: windows_info(),
        probe: probe()?,
    })
}

#[cfg(target_os = "linux")]
fn windows_info() -> WindowsInfo {
    WindowsInfo {
        product: crate::host_diag::cached().os.clone(),
        build: crate::host_diag::kernel(),
        ..Default::default()
    }
}
#[cfg(windows)]
fn windows_info() -> WindowsInfo {
    use windows::{
        Win32::System::Registry::{
            HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
        },
        core::{PCWSTR, w},
    };
    const KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let text = |name: PCWSTR| -> Option<String> {
        let mut buffer = [0u16; 128];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        // SAFETY: The key and value names are terminated and `size` matches the live buffer.
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                KEY,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .ok()
            .ok()?;
        }
        let length = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        String::from_utf16(&buffer[..length]).ok()
    };
    let mut ubr = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: The names are terminated and the output is a live u32 of the declared size.
    let ubr = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            KEY,
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut ubr).cast()),
            Some(&mut size),
        )
        .ok()
        .ok()
        .map(|()| ubr)
    };
    WindowsInfo {
        product: text(w!("ProductName")),
        display_version: text(w!("DisplayVersion")),
        build: text(w!("CurrentBuildNumber")),
        ubr,
    }
}
