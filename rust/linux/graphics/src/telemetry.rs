//! On-demand hardware samples from /proc, the GPU drivers' files in /sys and NVIDIA's NVML. The
//! host owns polling and keeps driver calls off stream threads.
use crate::host_diag::{self, Gpu};
use anyhow::{Result, bail};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_int, c_uint, c_ulonglong, c_void},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

pub use butterpollo_config::config::HARDWARE_METRICS as METRICS;

/// The drivers' Windows libraries that some of upstream's modules ask for.
pub(crate) fn system_library(name: &str) -> Result<libloading::Library> {
    bail!("{name} is part of the Windows driver")
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Sample {
    pub cpu: BTreeMap<String, f64>,
    pub gpus: Vec<GpuSample>,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuSample {
    pub id: i32,
    pub name: String,
    pub metrics: BTreeMap<String, f64>,
}
fn wanted(selected: &[String], name: &str) -> bool {
    selected.is_empty() || selected.iter().any(|s| s == name)
}

pub struct Collector {
    selected: Vec<String>,
    cpu: Option<[u64; 2]>,
    gpus: Vec<Source>,
    nvml: Option<Nvml>,
}
/// Where one GPU's readings come from.
struct Source {
    gpu: Gpu,
    hwmon: Option<PathBuf>,
    nvml: Option<*mut c_void>,
    /// The last energy counter in microjoules, for drivers that count instead of measuring.
    energy: Option<(f64, Instant)>,
}
// SAFETY: NVML's device handles may be used from any thread, and only `Collector` uses them.
unsafe impl Send for Source {}

impl Collector {
    /// Construct, sample and drop on the host's single telemetry worker.
    pub fn new(selected: &[String]) -> Self {
        let mut gpus = vec![];
        let mut nvml = None;
        if selected.is_empty() || selected.iter().any(|s| s.starts_with("gpu_")) {
            let found = host_diag::gpus();
            if found.iter().any(|gpu| gpu.driver == "nvidia") {
                nvml = Nvml::open()
                    .inspect_err(
                        |error| tracing::debug!(%error, "NVIDIA hardware metrics unavailable"),
                    )
                    .ok();
            }
            for gpu in found {
                gpus.push(Source {
                    hwmon: fs::read_dir(gpu.path.join("hwmon"))
                        .ok()
                        .and_then(|mut entries| Some(entries.next()?.ok()?.path())),
                    nvml: nvml.as_ref().and_then(|nvml| nvml.device(&gpu.path)),
                    gpu,
                    energy: None,
                });
            }
        }
        Self {
            selected: selected.to_vec(),
            cpu: cpu_times(),
            gpus,
            nvml,
        }
    }
    pub fn sample(&mut self) -> Sample {
        let mut sample = Sample::default();
        if wanted(&self.selected, "cpu_usage_percent") {
            let next = cpu_times();
            if let Some(value) = self
                .cpu
                .zip(next)
                .and_then(|(old, new)| cpu_usage(old, new))
            {
                sample.cpu.insert("cpu_usage_percent".into(), value);
            }
            self.cpu = next;
        }
        for source in &mut self.gpus {
            let mut metrics = match (source.nvml, &self.nvml) {
                (Some(device), Some(nvml)) => nvml.sample(device),
                _ => source.sysfs(),
            };
            if let (Some(used), Some(total)) = (
                metrics.get("gpu_vram_used_mb").copied(),
                metrics.remove("total"),
            ) && total > 0.
            {
                let percent = used / total * 100.;
                metrics.insert("gpu_vram_usage_percent", percent.clamp(0., 100.));
            }
            let metrics: BTreeMap<String, f64> = metrics
                .into_iter()
                .filter(|(name, value)| value.is_finite() && wanted(&self.selected, name))
                .map(|(name, value)| (name.to_owned(), value))
                .collect();
            if !metrics.is_empty() {
                sample.gpus.push(GpuSample {
                    id: source.gpu.card as i32,
                    name: source.gpu.name.clone(),
                    metrics,
                });
            }
        }
        sample
    }
}
/// Busy and all time since boot, in clock ticks.
fn cpu_times() -> Option<[u64; 2]> {
    parse_cpu(&fs::read_to_string("/proc/stat").ok()?)
}
fn parse_cpu(stat: &str) -> Option<[u64; 2]> {
    let fields: Vec<u64> = stat
        .lines()
        .find_map(|line| line.strip_prefix("cpu "))?
        .split_whitespace()
        // Guest time is in user time already.
        .take(8)
        .map_while(|field| field.parse().ok())
        .collect();
    let idle = fields.get(3)? + fields.get(4).unwrap_or(&0);
    let all: u64 = fields.iter().sum();
    Some([all - idle, all])
}
fn cpu_usage(old: [u64; 2], new: [u64; 2]) -> Option<f64> {
    let all = new[1].checked_sub(old[1]).filter(|all| *all > 0)?;
    let busy = new[0].saturating_sub(old[0]);
    Some((busy as f64 / all as f64 * 100.).clamp(0., 100.))
}

type Metrics = BTreeMap<&'static str, f64>;
fn number(path: impl AsRef<Path>) -> Option<f64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}
impl Source {
    /// amdgpu, i915, xe and nouveau: their own files, and the hwmon files they share.
    fn sysfs(&mut self) -> Metrics {
        let mut metrics = Metrics::new();
        let mut put = |name, value: Option<f64>| {
            if let Some(value) = value {
                metrics.insert(name, value);
            }
        };
        let device = &self.gpu.path;
        put("gpu_usage_percent", number(device.join("gpu_busy_percent")));
        put(
            "gpu_encoder_percent",
            number(device.join("vcn_busy_percent")),
        );
        let mb = |name: &str| number(device.join(name)).map(|bytes| bytes / 1_048_576.);
        put("gpu_vram_used_mb", mb("mem_info_vram_used"));
        put("total", mb("mem_info_vram_total"));
        if let Some(hwmon) = &self.hwmon {
            let read = |name: &str| number(hwmon.join(name));
            let labelled = |kind: &str, wanted: &str| {
                (1..=8).find_map(|n| {
                    let label = fs::read_to_string(hwmon.join(format!("{kind}{n}_label"))).ok()?;
                    (label.trim() == wanted).then(|| read(&format!("{kind}{n}_input")))?
                })
            };
            let degrees = |value: Option<f64>| value.map(|v| v / 1000.);
            put(
                "gpu_temperature_c",
                degrees(labelled("temp", "edge").or_else(|| read("temp1_input"))),
            );
            put(
                "gpu_hotspot_temperature_c",
                degrees(labelled("temp", "junction")),
            );
            put("gpu_memory_temperature_c", degrees(labelled("temp", "mem")));
            put("gpu_clock_mhz", labelled("freq", "sclk").map(|hz| hz / 1e6));
            put(
                "gpu_memory_clock_mhz",
                labelled("freq", "mclk").map(|hz| hz / 1e6),
            );
            put(
                "gpu_voltage_mv",
                labelled("in", "vddgfx").or_else(|| read("in0_input")),
            );
            let fan = read("fan1_input");
            put("gpu_fan_rpm", fan);
            put(
                "gpu_fan_percent",
                fan.zip(read("fan1_max").filter(|max| *max > 0.))
                    .map(|(rpm, max)| (rpm / max * 100.).min(100.)),
            );
            let power = read("power1_average")
                .or_else(|| read("power1_input"))
                .map(|uw| uw / 1e6);
            // Intel counts energy instead.
            let power = power.or_else(|| {
                let now = (read("energy1_input")?, Instant::now());
                let (before, then) = self.energy.replace(now)?;
                let seconds = now.1.duration_since(then).as_secs_f64();
                (seconds > 0. && now.0 >= before).then(|| (now.0 - before) / 1e6 / seconds)
            });
            // Discrete AMD cards measure the board, the others the chip.
            let board = labelled("power", "PPT").is_some()
                || fs::read_to_string(hwmon.join("power1_label")).is_ok_and(|l| l.trim() == "PPT");
            put(
                if board {
                    "gpu_power_w"
                } else {
                    "gpu_board_power_w"
                },
                power,
            );
        }
        if !metrics.contains_key("gpu_clock_mhz")
            && let Some(mhz) = number(format!(
                "/sys/class/drm/card{}/gt_act_freq_mhz",
                self.gpu.card
            ))
        {
            metrics.insert("gpu_clock_mhz", mhz);
        }
        metrics
    }
}

/// NVIDIA's management library, bound from its public C ABI (nvml.h).
struct Nvml(libloading::Library);
#[repr(C)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}
#[repr(C)]
struct Memory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}
type Device = *mut c_void;
impl Nvml {
    fn open() -> Result<Self> {
        // SAFETY: the driver's own library, from the system's library path; nvmlInit_v2 takes no
        // arguments and is paired with nvmlShutdown on drop.
        unsafe {
            let library = libloading::Library::new("libnvidia-ml.so.1")?;
            let init: libloading::Symbol<unsafe extern "C" fn() -> c_int> =
                library.get(b"nvmlInit_v2\0")?;
            let code = init();
            if code != 0 {
                bail!("NVML does not start ({code})");
            }
            Ok(Self(library))
        }
    }
    fn device(&self, path: &Path) -> Option<Device> {
        let mut address = path.file_name()?.to_str()?.as_bytes().to_vec();
        address.push(0);
        let address = CStr::from_bytes_with_nul(&address).ok()?;
        let mut device = std::ptr::null_mut();
        // SAFETY: the declared C signature, a terminated text and a live out-pointer.
        unsafe {
            let get: libloading::Symbol<unsafe extern "C" fn(*const c_char, *mut Device) -> c_int> =
                self.0.get(b"nvmlDeviceGetHandleByPciBusId_v2\0").ok()?;
            (get(address.as_ptr(), &mut device) == 0).then_some(device)
        }
    }
    /// A reading of one unsigned number.
    fn uint(&self, name: &[u8], device: Device, argument: Option<c_uint>) -> Option<f64> {
        let mut value: c_uint = 0;
        // SAFETY: every name passed below has the signature chosen by `argument` in nvml.h.
        let code = unsafe {
            match argument {
                None => self
                    .0
                    .get::<unsafe extern "C" fn(Device, *mut c_uint) -> c_int>(name)
                    .ok()?(device, &mut value),
                Some(argument) => self
                    .0
                    .get::<unsafe extern "C" fn(Device, c_uint, *mut c_uint) -> c_int>(name)
                    .ok()?(device, argument, &mut value),
            }
        };
        (code == 0).then_some(f64::from(value))
    }
    fn sample(&self, device: Device) -> Metrics {
        let mut metrics = Metrics::new();
        // SAFETY: the signatures and structures are nvml.h's; all out-pointers are live locals.
        unsafe {
            let mut use_ = Utilization { gpu: 0, memory: 0 };
            if let Ok(get) = self
                .0
                .get::<unsafe extern "C" fn(Device, *mut Utilization) -> c_int>(
                    b"nvmlDeviceGetUtilizationRates\0",
                )
                && get(device, &mut use_) == 0
            {
                metrics.insert("gpu_usage_percent", use_.gpu.into());
            }
            let mut memory = Memory {
                total: 0,
                free: 0,
                used: 0,
            };
            if let Ok(get) = self
                .0
                .get::<unsafe extern "C" fn(Device, *mut Memory) -> c_int>(
                    b"nvmlDeviceGetMemoryInfo\0",
                )
                && get(device, &mut memory) == 0
            {
                metrics.insert("gpu_vram_used_mb", memory.used as f64 / 1_048_576.);
                metrics.insert("total", memory.total as f64 / 1_048_576.);
            }
            let (mut encoder, mut period) = (0, 0);
            if let Ok(get) = self
                .0
                .get::<unsafe extern "C" fn(Device, *mut c_uint, *mut c_uint) -> c_int>(
                    b"nvmlDeviceGetEncoderUtilization\0",
                )
                && get(device, &mut encoder, &mut period) == 0
            {
                metrics.insert("gpu_encoder_percent", encoder.into());
            }
        }
        for (metric, name, argument, factor) in [
            (
                "gpu_clock_mhz",
                &b"nvmlDeviceGetClockInfo\0"[..],
                Some(0),
                1.,
            ),
            (
                "gpu_memory_clock_mhz",
                b"nvmlDeviceGetClockInfo\0",
                Some(2),
                1.,
            ),
            (
                "gpu_temperature_c",
                b"nvmlDeviceGetTemperature\0",
                Some(0),
                1.,
            ),
            ("gpu_fan_percent", b"nvmlDeviceGetFanSpeed\0", None, 1.),
            (
                "gpu_board_power_w",
                b"nvmlDeviceGetPowerUsage\0",
                None,
                1e-3,
            ),
        ] {
            if let Some(value) = self.uint(name, device, argument) {
                metrics.insert(metric, value * factor);
            }
        }
        metrics
    }
}
impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: pairs with nvmlInit_v2; no device handle is used afterwards.
        unsafe {
            if let Ok(end) = self
                .0
                .get::<unsafe extern "C" fn() -> c_int>(b"nvmlShutdown\0")
            {
                end();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_use_is_the_share_of_time_not_idle() {
        let before = parse_cpu("cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1 1 1 1\n").unwrap();
        let after = parse_cpu("cpu  150 0 150 750 150 0 0 0 90 0\n").unwrap();
        assert_eq!(cpu_usage(before, after), Some(50.));
        assert_eq!(cpu_usage(after, after), None);
    }
    #[test]
    fn an_amd_card_reports_every_metric_its_driver_has() {
        let sys = tempfile::tempdir().unwrap();
        let hwmon = sys.path().join("hwmon/hwmon3");
        fs::create_dir_all(&hwmon).unwrap();
        let write = |path: PathBuf, text: &str| fs::write(path, format!("{text}\n")).unwrap();
        for (name, text) in [
            ("gpu_busy_percent", "42"),
            ("vcn_busy_percent", "7"),
            ("mem_info_vram_used", "4294967296"),
            ("mem_info_vram_total", "17179869184"),
        ] {
            write(sys.path().join(name), text);
        }
        for (name, text) in [
            ("temp1_label", "edge"),
            ("temp1_input", "51000"),
            ("temp2_label", "junction"),
            ("temp2_input", "63000"),
            ("temp3_label", "mem"),
            ("temp3_input", "70000"),
            ("freq1_label", "sclk"),
            ("freq1_input", "2400000000"),
            ("freq2_label", "mclk"),
            ("freq2_input", "1250000000"),
            ("in0_label", "vddgfx"),
            ("in0_input", "950"),
            ("fan1_input", "1500"),
            ("fan1_max", "3000"),
            ("power1_label", "PPT"),
            ("power1_average", "212000000"),
        ] {
            write(hwmon.join(name), text);
        }
        let gpu = Gpu {
            path: sys.path().into(),
            name: "Test".into(),
            ..Default::default()
        };
        let mut collector = Collector {
            selected: vec![],
            cpu: None,
            gpus: vec![Source {
                gpu,
                hwmon: Some(hwmon),
                nvml: None,
                energy: None,
            }],
            nvml: None,
        };
        let sample = collector.sample();
        let metrics = &sample.gpus[0].metrics;
        for (name, value) in [
            ("gpu_usage_percent", 42.),
            ("gpu_encoder_percent", 7.),
            ("gpu_vram_used_mb", 4096.),
            ("gpu_vram_usage_percent", 25.),
            ("gpu_temperature_c", 51.),
            ("gpu_hotspot_temperature_c", 63.),
            ("gpu_memory_temperature_c", 70.),
            ("gpu_clock_mhz", 2400.),
            ("gpu_memory_clock_mhz", 1250.),
            ("gpu_voltage_mv", 950.),
            ("gpu_fan_percent", 50.),
            ("gpu_power_w", 212.),
        ] {
            assert_eq!(metrics.get(name), Some(&value), "{name}");
        }
        assert!(
            metrics.keys().all(|name| METRICS.contains(&name.as_str())),
            "{metrics:?}"
        );
        collector.selected = vec!["gpu_fan_rpm".into()];
        assert_eq!(collector.sample().gpus[0].metrics.len(), 1);
    }
}
