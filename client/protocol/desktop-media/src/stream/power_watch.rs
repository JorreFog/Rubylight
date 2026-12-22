//! What the stream costs this device, read every few seconds while it runs: the battery's watts and
//! charge, and whether the system slows itself down because of heat (`nightjar_policy::power`).
//!
//! Reading a battery can take milliseconds (a laptop's embedded controller answers for it), so a
//! thread of its own does it, not the one that draws. iOS gives these values at once, but the
//! battery's only on the main thread, so there the drawing thread reads them.

use std::time::Duration;

use nightjar_policy::power::Reading;

/// Often enough for a mean over a minute, seldom enough to cost nothing.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// The readings of one stream; the thread ends with it.
#[cfg(not(any(target_os = "ios", target_os = "tvos")))]
pub(super) struct PowerWatch {
    shared: std::sync::Arc<(std::sync::Mutex<Shared>, std::sync::Condvar)>,
}

#[cfg(not(any(target_os = "ios", target_os = "tvos")))]
#[derive(Default)]
struct Shared {
    fresh: Option<Reading>,
    stopped: bool,
}

#[cfg(not(any(target_os = "ios", target_os = "tvos")))]
impl PowerWatch {
    pub fn start() -> Self {
        let shared = std::sync::Arc::<(std::sync::Mutex<Shared>, std::sync::Condvar)>::default();
        let theirs = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("nightjar-power".into())
            .spawn(move || {
                let mut source = Source::default();
                loop {
                    let reading = source.read();
                    let mut state = super::lock(&theirs.0);
                    if state.stopped {
                        return;
                    }
                    state.fresh = Some(reading);
                    let (state, _) = theirs
                        .1
                        .wait_timeout_while(state, LOOK_EVERY, |state| !state.stopped)
                        .unwrap_or_else(|p| p.into_inner());
                    if state.stopped {
                        return;
                    }
                }
            });
        if let Err(e) = spawned {
            eprintln!("nightjar: no power readings: no thread to read them ({e})");
        }
        Self { shared }
    }

    /// The reading since the last call, if there is one.
    pub fn take(&mut self) -> Option<Reading> {
        super::lock(&self.shared.0).fresh.take()
    }
}

/// The thread is not joined: it may be inside a slow read, and holds nothing of the stream.
#[cfg(not(any(target_os = "ios", target_os = "tvos")))]
impl Drop for PowerWatch {
    fn drop(&mut self) {
        super::lock(&self.shared.0).stopped = true;
        self.shared.1.notify_all();
    }
}

#[cfg(any(target_os = "ios", target_os = "tvos"))]
pub(super) struct PowerWatch {
    read_at: Option<std::time::Instant>,
}

#[cfg(any(target_os = "ios", target_os = "tvos"))]
impl PowerWatch {
    pub fn start() -> Self {
        Self { read_at: None }
    }

    /// The reading, when the last one is old enough. Main thread only. Apple tells an app the
    /// charge and the heat, but no watts.
    pub fn take(&mut self) -> Option<Reading> {
        if self.read_at.is_some_and(|at| at.elapsed() < LOOK_EVERY) {
            return None;
        }
        self.read_at = Some(std::time::Instant::now());
        let (percent, on_battery) = crate::ios_bridge::battery();
        Some(Reading {
            percent,
            on_battery,
            heat: super::macos_activity::heat(),
            ..Reading::default()
        })
    }
}

/// Watts from volts and amperes, both in millionths, in milliwatts.
#[cfg(any(target_os = "linux", test))]
fn milli(micro_a: u64, micro_b: u64) -> u64 {
    (u128::from(micro_a) * u128::from(micro_b) / 1_000_000_000).min(u128::from(u64::MAX)) as u64
}

#[cfg(any(target_os = "linux", test))]
mod linux {
    //! sysfs: the batteries that feed the computer, and the kernel's own signs of throttling.

    use std::path::{Path, PathBuf};

    use nightjar_policy::power::{Heat, Reading};

    pub struct Source {
        root: PathBuf,
        /// Intel's count of thermal throttles at the last look.
        throttles: Option<u64>,
    }

    impl Default for Source {
        fn default() -> Self {
            Self::at("/sys")
        }
    }

    fn text(path: PathBuf) -> Option<String> {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_owned())
    }

    /// A value in millionths; some drivers give a discharge a minus sign.
    fn number(path: PathBuf) -> Option<u64> {
        text(path)?.parse::<i64>().ok().map(i64::unsigned_abs)
    }

    fn entries(dir: PathBuf) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        paths.sort();
        paths
    }

    #[derive(Default)]
    struct Batteries {
        count: u32,
        percent_sum: u32,
        discharging: bool,
        draw_mw: Option<u64>,
        left_mwh: Option<u64>,
        full_mwh: Option<u64>,
    }

    impl Source {
        pub fn at(root: impl AsRef<Path>) -> Self {
            Self {
                root: root.as_ref().to_owned(),
                throttles: None,
            }
        }

        pub fn read(&mut self) -> Reading {
            let mut all = Batteries::default();
            for dir in entries(self.root.join("class/power_supply")) {
                // A controller's or mouse's battery is a "Device" one: it feeds itself.
                if text(dir.join("type")).as_deref() != Some("Battery")
                    || text(dir.join("scope")).as_deref() == Some("Device")
                    || text(dir.join("present")).as_deref() == Some("0")
                {
                    continue;
                }
                Self::add(&mut all, &dir);
            }
            let percent = match (all.left_mwh, all.full_mwh) {
                // Two batteries of different size: by what is in them.
                (Some(left), Some(full)) if all.count > 1 && full > 0 => {
                    Some((left * 100 / full).min(100) as u8)
                }
                _ => all
                    .percent_sum
                    .checked_div(all.count)
                    .map(|percent| percent.min(100) as u8),
            };
            let small = |value: Option<u64>| value.and_then(|value| u32::try_from(value).ok());
            Reading {
                percent,
                on_battery: all.discharging,
                draw_mw: small(all.draw_mw).filter(|_| all.discharging),
                left_mwh: small(all.left_mwh),
                heat: self.heat(),
            }
        }

        fn add(all: &mut Batteries, dir: &Path) {
            let Some(percent) = number(dir.join("capacity")) else {
                return;
            };
            all.count += 1;
            all.percent_sum += percent.min(100) as u32;
            let volts = number(dir.join("voltage_now"));
            // Either energy and power, or charge and current, which the voltage turns into them.
            let energy = |energy: &str, charge: &str| {
                number(dir.join(energy))
                    .map(|micro| micro / 1000)
                    .or_else(|| Some(super::milli(number(dir.join(charge))?, volts?)))
            };
            let plus = |sum: &mut Option<u64>, value: Option<u64>| {
                if let Some(value) = value {
                    *sum = Some(sum.unwrap_or(0).saturating_add(value));
                }
            };
            plus(&mut all.left_mwh, energy("energy_now", "charge_now"));
            plus(&mut all.full_mwh, energy("energy_full", "charge_full"));
            if text(dir.join("status")).as_deref() == Some("Discharging") {
                all.discharging = true;
                plus(&mut all.draw_mw, energy("power_now", "current_now"));
            }
        }

        fn heat(&mut self) -> Heat {
            let throttles = number(
                self.root
                    .join("devices/system/cpu/cpu0/thermal_throttle/package_throttle_count"),
            );
            let before = std::mem::replace(&mut self.throttles, throttles);
            let more = matches!((before, throttles), (Some(before), Some(now)) if now > before);
            if more || self.kernel_cools_the_processor() || self.gpu_throttles() {
                Heat::Hot
            } else {
                Heat::Normal
            }
        }

        /// The kernel holds the processor's clock down because a thermal zone passed its limit.
        /// Fans are cooling devices too, but only the processor's cost speed.
        fn kernel_cools_the_processor(&self) -> bool {
            entries(self.root.join("class/thermal")).iter().any(|dir| {
                dir.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("cooling_device"))
                    && text(dir.join("type")).as_deref() == Some("Processor")
                    && number(dir.join("cur_state")).is_some_and(|state| state > 0)
            })
        }

        /// The Steam Deck and other AMD handhelds: the graphics firmware's own word. Only where
        /// there is one graphics card, as asking a sleeping second one would wake it.
        fn gpu_throttles(&self) -> bool {
            // "card0", not its outputs ("card0-eDP-1") or its second face ("renderD128").
            let card = |path: &PathBuf| {
                path.file_name()
                    .and_then(|name| name.to_str()?.strip_prefix("card"))
                    .is_some_and(|number| number.parse::<u32>().is_ok())
            };
            let mut metrics = entries(self.root.join("class/drm"))
                .into_iter()
                .filter(card)
                .map(|card| card.join("device/gpu_metrics"))
                .filter(|path| path.exists());
            let (Some(only), None) = (metrics.next(), metrics.next()) else {
                return false;
            };
            std::fs::read(only).is_ok_and(|table| throttled_by_heat(&table))
        }
    }

    /// Bits 32 to 47 of the kernel's independent throttle status (`amdgpu_smu.h`,
    /// `SMU_THROTTLER_TEMP_*`, `VRHOT*`, `PROCHOT_*`) are heat; power and current limits, which a
    /// handheld runs into all the time by design, are below. The status is in tables 2.2 to 2.4
    /// (`gpu_metrics_v2_2`, `kgd_pp_interface.h`).
    pub fn throttled_by_heat(table: &[u8]) -> bool {
        const HEAT: u64 = 0xFFFF << 32;
        const STATUS: usize = 120;
        let (Some([_, _, 2, 2..=4]), Some(status)) =
            (table.first_chunk::<4>(), table.get(STATUS..STATUS + 8))
        else {
            return false;
        };
        let status = u64::from_le_bytes(status.try_into().expect("eight bytes"));
        // All ones is what the driver leaves where the firmware gives nothing.
        status != u64::MAX && status & HEAT != 0
    }
}

#[cfg(target_os = "linux")]
use linux::Source;

#[cfg(windows)]
#[derive(Default)]
struct Source {}

#[cfg(windows)]
impl Source {
    /// The battery as Windows adds it up. Windows has no plain word for throttling, so no heat.
    fn read(&mut self) -> Reading {
        use windows::Win32::System::Power::{
            CallNtPowerInformation, SYSTEM_BATTERY_STATE, SystemBatteryState,
        };
        let mut state = SYSTEM_BATTERY_STATE::default();
        // SAFETY: `state` is writable and its size is given.
        let status = unsafe {
            CallNtPowerInformation(
                SystemBatteryState,
                None,
                0,
                Some((&raw mut state).cast()),
                std::mem::size_of::<SYSTEM_BATTERY_STATE>() as u32,
            )
        };
        if status.is_err() {
            return Reading::default();
        }
        windows_reading(
            state.BatteryPresent,
            state.Discharging,
            state.MaxCapacity,
            state.RemainingCapacity,
            state.Rate,
        )
    }
}

/// `SYSTEM_BATTERY_STATE` in our terms. `rate` is a signed number of milliwatts, negative while
/// discharging, and 0x80000000 when the battery does not tell; capacities unknown are all ones.
#[cfg(any(windows, test))]
fn windows_reading(present: bool, discharging: bool, full: u32, left: u32, rate: u32) -> Reading {
    if !present {
        return Reading::default();
    }
    let known = |value: u32| (value != u32::MAX && value != 0).then_some(value);
    let rate = (rate != 0x8000_0000).then_some(rate as i32);
    Reading {
        percent: known(full)
            .filter(|_| left != u32::MAX)
            .map(|full| (u64::from(left) * 100 / u64::from(full)).min(100) as u8),
        on_battery: discharging,
        draw_mw: rate
            .filter(|rate| discharging && *rate < 0)
            .map(i32::unsigned_abs),
        left_mwh: known(left),
        ..Reading::default()
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct Source {}

#[cfg(target_os = "macos")]
impl Source {
    fn read(&mut self) -> Reading {
        Reading {
            heat: super::macos_activity::heat(),
            ..super::macos_activity::battery()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::linux::{Source, throttled_by_heat};
    use super::*;
    use nightjar_policy::power::Heat;
    use std::path::{Path, PathBuf};

    /// A made-up `/sys` that goes away with the test.
    struct Sys(PathBuf);

    impl Sys {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("nightjar-sys-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn put(&self, dir: &str, files: &[(&str, &str)]) {
            let dir = self.0.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            for (name, text) in files {
                std::fs::write(dir.join(name), format!("{text}\n")).unwrap();
            }
        }

        fn read(&self) -> Reading {
            Source::at(&self.0).read()
        }
    }

    impl Drop for Sys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl AsRef<Path> for Sys {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    #[test]
    fn a_handhelds_battery_reads_from_charge_and_current() {
        let sys = Sys::new("deck");
        // A charge gauge as the Steam Deck's, and a controller's battery that is not the Deck's.
        sys.put(
            "class/power_supply/BAT1",
            &[
                ("type", "Battery"),
                ("present", "1"),
                ("status", "Discharging"),
                ("capacity", "62"),
                ("voltage_now", "7700000"),
                ("current_now", "1500000"),
                ("charge_now", "3200000"),
                ("charge_full", "5200000"),
            ],
        );
        sys.put(
            "class/power_supply/ACAD",
            &[("type", "Mains"), ("online", "0")],
        );
        sys.put(
            "class/power_supply/ps-controller-battery-0",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("status", "Discharging"),
                ("capacity", "5"),
            ],
        );
        assert_eq!(
            sys.read(),
            Reading {
                percent: Some(62),
                on_battery: true,
                draw_mw: Some(11_550),
                left_mwh: Some(24_640),
                heat: Heat::Normal,
            }
        );
    }

    #[test]
    fn two_batteries_add_up_and_a_charger_draws_nothing() {
        let sys = Sys::new("two");
        let battery = |status, now, full, power| {
            [
                ("type", "Battery"),
                ("status", status),
                ("capacity", "50"),
                ("energy_now", now),
                ("energy_full", full),
                ("power_now", power),
            ]
        };
        sys.put(
            "class/power_supply/BAT0",
            &battery("Unknown", "20000000", "20000000", "0"),
        );
        sys.put(
            "class/power_supply/BAT1",
            &battery("Discharging", "10000000", "60000000", "-9500000"),
        );
        let reading = sys.read();
        assert_eq!(reading.percent, Some(37), "30 of 80 Wh");
        assert_eq!(
            (reading.draw_mw, reading.left_mwh),
            (Some(9_500), Some(30_000))
        );
        sys.put("class/power_supply/BAT1", &[("status", "Charging")]);
        let reading = sys.read();
        assert_eq!((reading.on_battery, reading.draw_mw), (false, None));
    }

    #[test]
    fn a_desktop_with_a_lying_sensor_is_neither_hot_nor_on_battery() {
        let sys = Sys::new("desktop");
        // As one PC reports it: 105 °C for ever, over the zone's own "hot" mark.
        sys.put(
            "class/thermal/thermal_zone0",
            &[
                ("type", "acpitz"),
                ("temp", "105000"),
                ("trip_point_1_temp", "105000"),
            ],
        );
        sys.put(
            "class/thermal/cooling_device0",
            &[
                ("type", "Processor"),
                ("cur_state", "0"),
                ("max_state", "3"),
            ],
        );
        sys.put(
            "class/thermal/cooling_device1",
            &[("type", "Fan"), ("cur_state", "7")],
        );
        assert_eq!(sys.read(), Reading::default());
        sys.put("class/thermal/cooling_device0", &[("cur_state", "2")]);
        assert_eq!(sys.read().heat, Heat::Hot);
    }

    #[test]
    fn intels_throttle_count_is_hot_only_while_it_grows() {
        let sys = Sys::new("intel");
        let count = |n: &str| {
            sys.put(
                "devices/system/cpu/cpu0/thermal_throttle",
                &[("package_throttle_count", n)],
            );
        };
        let mut source = Source::at(&sys);
        count("812");
        assert_eq!(
            source.read().heat,
            Heat::Normal,
            "counted since the PC started"
        );
        count("815");
        assert_eq!(source.read().heat, Heat::Hot);
        assert_eq!(source.read().heat, Heat::Normal);
    }

    #[test]
    fn a_decks_graphics_say_when_heat_slows_them() {
        let table = |content: u8, status: u64| {
            let mut table = vec![0u8; 128];
            table[..4].copy_from_slice(&[128, 0, 2, content]);
            table[120..].copy_from_slice(&status.to_le_bytes());
            table
        };
        const EDGE: u64 = 1 << 35;
        const POWER: u64 = 1 << 5 | 1 << 16;
        for content in 2..=4 {
            assert!(throttled_by_heat(&table(content, EDGE | POWER)));
            assert!(
                !throttled_by_heat(&table(content, POWER)),
                "its power limit is no heat"
            );
            assert!(
                !throttled_by_heat(&table(content, u64::MAX)),
                "nothing reported"
            );
        }
        // 2.1 ends before the status; 3.0 and graphics cards' 1.3 hold something else there.
        assert!(!throttled_by_heat(&table(1, EDGE)[..120]));
        assert!(!throttled_by_heat(&table(1, EDGE)));
        let mut card = table(3, EDGE);
        card[2] = 1;
        assert!(!throttled_by_heat(&card));
        assert!(!throttled_by_heat(&[]));

        // Read from the only card; not from two, one of which may sleep.
        let sys = Sys::new("gpu");
        sys.put("class/drm/card0/device", &[]);
        std::fs::write(
            sys.0.join("class/drm/card0/device/gpu_metrics"),
            table(3, EDGE),
        )
        .unwrap();
        sys.put("class/drm/card0-eDP-1", &[("status", "connected")]);
        // The same card again, for programs that only compute with it.
        sys.put("class/drm/renderD128/device", &[("gpu_metrics", "")]);
        assert_eq!(sys.read().heat, Heat::Hot);
        sys.put("class/drm/card1/device", &[("gpu_metrics", "")]);
        assert_eq!(sys.read().heat, Heat::Normal);
    }

    #[test]
    fn windows_reports_a_signed_rate() {
        let rate = |mw: i32| mw as u32;
        assert_eq!(
            windows_reading(true, true, 50_000, 20_000, rate(-14_200)),
            Reading {
                percent: Some(40),
                on_battery: true,
                draw_mw: Some(14_200),
                left_mwh: Some(20_000),
                heat: Heat::Normal,
            }
        );
        let charging = windows_reading(true, false, 50_000, 50_001, rate(22_000));
        assert_eq!((charging.percent, charging.draw_mw), (Some(100), None));
        let silent = windows_reading(true, true, u32::MAX, u32::MAX, 0x8000_0000);
        assert_eq!(
            silent,
            Reading {
                on_battery: true,
                ..Reading::default()
            }
        );
        assert_eq!(windows_reading(false, false, 0, 0, 0), Reading::default());
    }
}
