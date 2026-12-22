//! Plugs each virtual controller, plays it as a client would and reads it back as a game would.
//!
//! It needs `/dev/uinput`, `/dev/uhid` and the kernel's controller drivers, and leaves no device.
//! `pad-check [profile...]`. The Steam Controller sends nothing to games while `hid_steam` has its
//! `lizard_mode`, unless Steam reads it: turn that off first.
#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{Context, Result, ensure};
    use butterpollo_input_policy::{input::Input, input_policy::Policy};
    use rubylight_linux_io::input::{GamepadThread, PadReport};
    use std::{
        collections::{BTreeMap, BTreeSet},
        fs::{File, OpenOptions},
        io::{Read, Write},
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
        path::PathBuf,
        time::{Duration, Instant},
    };

    const PROFILES: [&str; 7] = [
        "vigem_x360",
        "vhf_xbox_one",
        "vhf_xbox",
        "vhf_ds4",
        "vhf_ds5",
        "vhf_switch",
        "vhf_steam",
    ];
    /// The kernel driver that must take the profile's device, and whether it plays rumble.
    fn expected(profile: &str) -> (&'static str, bool) {
        match profile {
            "vhf_ds4" | "vhf_ds5" => ("playstation", true),
            "vhf_switch" => ("nintendo", true),
            "vhf_steam" => ("hid-steam", true),
            _ => ("", true),
        }
    }

    struct Node {
        path: PathBuf,
        name: String,
        driver: String,
        file: File,
    }
    fn nodes() -> BTreeSet<String> {
        std::fs::read_dir("/sys/class/input")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with("event"))
            .collect()
    }
    fn hidraws() -> BTreeSet<String> {
        std::fs::read_dir("/sys/class/hidraw")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    }
    fn open(name: &str) -> Result<Node> {
        let class = PathBuf::from("/sys/class/input").join(name).join("device");
        let path = PathBuf::from("/dev/input").join(name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| path.display().to_string())?;
        let driver = std::fs::read_link(class.join("device/driver"))
            .ok()
            .and_then(|link| Some(link.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        Ok(Node {
            name: std::fs::read_to_string(class.join("name"))?.trim().into(),
            path,
            driver,
            file,
        })
    }
    /// The last value of each event code the node sent.
    fn events(node: &Node) -> BTreeMap<(u16, u16), i32> {
        let mut seen = BTreeMap::new();
        let mut raw = [0u8; 24];
        while matches!((&node.file).read(&mut raw), Ok(24)) {
            let kind = u16::from_ne_bytes([raw[16], raw[17]]);
            let code = u16::from_ne_bytes([raw[18], raw[19]]);
            let value = i32::from_ne_bytes(raw[20..].try_into().unwrap());
            // Everything but reports and timestamps; a dropped report (0, 3) shows too.
            if (kind, code) != (0, 0) && kind != 4 {
                seen.insert((kind, code), value);
            }
        }
        seen
    }
    /// Uploads and starts a rumble effect; false when the node plays none.
    fn rumble(node: &Node, strong: u16, weak: u16) -> bool {
        // struct ff_effect, whose union starts at 16.
        let mut effect = [0u64; 6];
        // SAFETY: the array is 48 plain bytes, the size of `ff_effect`.
        let bytes = unsafe { std::slice::from_raw_parts_mut(effect.as_mut_ptr().cast::<u8>(), 48) };
        bytes[..2].copy_from_slice(&0x50u16.to_ne_bytes());
        bytes[2..4].copy_from_slice(&(-1i16).to_ne_bytes());
        bytes[10..12].copy_from_slice(&300u16.to_ne_bytes());
        bytes[16..18].copy_from_slice(&strong.to_ne_bytes());
        bytes[18..20].copy_from_slice(&weak.to_ne_bytes());
        const EVIOCSFF: u64 = (1 << 30) | (48 << 16) | (0x45 << 8) | 0x80;
        // SAFETY: the request reads and writes the 48 live bytes.
        if unsafe { libc::ioctl(node.file.as_raw_fd(), EVIOCSFF as _, effect.as_mut_ptr()) } < 0 {
            return false;
        }
        // SAFETY: as above.
        let bytes = unsafe { std::slice::from_raw_parts(effect.as_ptr().cast::<u8>(), 48) };
        let mut play = [0u8; 24];
        play[16..18].copy_from_slice(&0x15u16.to_ne_bytes());
        play[18..20].copy_from_slice(&bytes[2..4]);
        play[20..].copy_from_slice(&1i32.to_ne_bytes());
        (&node.file).write_all(&play).is_ok()
    }
    fn reports(pads: &GamepadThread, wait: Duration) -> Vec<(u16, Vec<u8>)> {
        let end = Instant::now() + wait;
        let mut all = vec![];
        while Instant::now() < end {
            all.extend(pads.reports().filter_map(|report| match report {
                PadReport::Feedback { kind, data, .. } => Some((kind, data)),
                _ => None,
            }));
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }
    fn state(buttons: u32, stick: i16, trigger: u8) -> Input {
        Input::Controller {
            id: 0,
            active: 1,
            buttons,
            left_trigger: trigger,
            right_trigger: 0,
            sticks: [stick, 0, 0, 0],
        }
    }

    fn check(profile: &str) -> Result<()> {
        let config = butterpollo_config::config::Config::parse(&format!("gamepad = {profile}"))?;
        let policy = Policy::resolve(&config)?;
        let id = butterpollo_input_policy::input_policy::gamepad_profile(profile);
        let (before, raw_before) = (nodes(), hidraws());
        let started = Instant::now();
        let pads = GamepadThread::new(id, policy, Default::default())?;
        pads.send(Input::Arrival {
            id: 0,
            kind: 2,
            capabilities: 0xff,
            buttons: 0xffff_ffff,
        });
        pads.send(state(0, 0, 0));
        ensure!(pads.wait_ready(1, Duration::from_secs(20)), "not plugged");
        let plugged = started.elapsed();
        // The kernel's driver makes its input devices after it has asked for what it needs.
        let (driver, plays) = expected(profile);
        let mut quiet = Instant::now();
        let mut names = BTreeSet::new();
        while started.elapsed() < Duration::from_secs(60)
            && (names.is_empty() || quiet.elapsed() < Duration::from_millis(1500))
        {
            let now: BTreeSet<_> = nodes().difference(&before).cloned().collect();
            if now != names {
                (names, quiet) = (now, Instant::now());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let appeared = quiet - started;
        std::thread::sleep(Duration::from_millis(500));
        let nodes_new: Vec<_> = names.iter().map(|name| open(name)).collect::<Result<_>>()?;
        println!("{profile}: plugged in {plugged:.1?}, input devices after {appeared:.1?}");
        for node in &nodes_new {
            println!(
                "  {} \"{}\" driver \"{}\"",
                node.path.display(),
                node.name,
                node.driver
            );
            ensure!(
                node.driver == driver,
                "driver {:?}, not {driver:?}",
                node.driver
            );
        }
        ensure!(
            !nodes_new.is_empty() || hidraws() != raw_before,
            "the kernel made no device"
        );
        for node in &nodes_new {
            events(node);
        }
        // South, right shoulder, D-pad up; the left stick and trigger; a finger; motion; charge.
        let mut all = vec![BTreeMap::new(); nodes_new.len()];
        for step in 0..20i16 {
            pads.send(state(0x1000 | 0x200 | 1, 10_000 + step * 1000, 200));
            pads.send(Input::ControllerTouch {
                id: 0,
                event: if step == 0 { 1 } else { 3 },
                touchpad: 0,
                pointer: 1,
                x: 0.25 + f32::from(step) / 40.,
                y: 0.5,
                pressure: 1.,
            });
            for (kind, z) in [(1, 9.8), (2, 90. + f32::from(step))] {
                pads.send(Input::Motion {
                    id: 0,
                    kind,
                    xyz: [0., 1., z],
                });
            }
            std::thread::sleep(Duration::from_millis(20));
            for (node, seen) in nodes_new.iter().zip(&mut all) {
                seen.extend(events(node));
            }
        }
        std::thread::sleep(Duration::from_millis(200));
        let mut keys = BTreeSet::new();
        for (node, mut seen) in nodes_new.iter().zip(all) {
            seen.extend(events(node));
            println!("  {}: {seen:?}", node.name);
            keys.extend(
                seen.into_iter()
                    .filter(|(_, value)| *value != 0)
                    .map(|(code, _)| code),
            );
        }
        if !nodes_new.is_empty() {
            ensure!(keys.iter().any(|(kind, _)| *kind == 1), "no button arrived");
        }
        pads.send(Input::Battery {
            id: 0,
            state: 2,
            percent: 40,
        });
        reports(&pads, Duration::from_millis(100));
        let mut played = false;
        for node in &nodes_new {
            played |= rumble(node, 0xc000, 0x4000);
        }
        let seen = reports(&pads, Duration::from_millis(1200));
        println!("  rumble {played}: {seen:?}");
        if plays {
            ensure!(played, "no node plays rumble");
            let loud = |(_, data): &(u16, Vec<u8>)| data.iter().any(|byte| *byte != 0);
            ensure!(seen.iter().any(loud), "no rumble came back");
        }
        for led in std::fs::read_dir("/sys/class/leds")?.flatten() {
            let path = led.path();
            let name = led.file_name().to_string_lossy().into_owned();
            if !name.ends_with(":red") && !name.ends_with(":rgb:indicator") {
                continue;
            }
            {
                let _ = std::fs::write(path.join("multi_intensity"), "10 200 30");
                std::fs::write(path.join("brightness"), "200")?;
                let seen = reports(&pads, Duration::from_millis(500));
                println!("  light {}: {seen:?}", path.display());
                ensure!(!seen.is_empty(), "the light did not come back");
            }
        }
        for supply in std::fs::read_dir("/sys/class/power_supply")?.flatten() {
            let read = |file| std::fs::read_to_string(supply.path().join(file)).unwrap_or_default();
            println!(
                "  battery {:?}: {} {}",
                supply.file_name(),
                read("status").trim(),
                read("capacity").trim()
            );
        }
        let stopping = Instant::now();
        pads.stop_within(Duration::from_secs(10))?;
        println!("  unplugged in {:.1?}", stopping.elapsed());
        let gone = Instant::now();
        while nodes() != before && gone.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        ensure!(nodes() == before, "a device stayed");
        Ok(())
    }

    pub(super) fn main() -> Result<()> {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .init();
        let wanted: Vec<String> = std::env::args().skip(1).collect();
        let mut failed = 0;
        for profile in PROFILES {
            if !wanted.is_empty() && !wanted.iter().any(|name| name == profile) {
                continue;
            }
            match check(profile) {
                Ok(()) => println!("{profile}: ok"),
                Err(error) => {
                    failed += 1;
                    println!("{profile}: FAILED: {error:#}");
                }
            }
        }
        ensure!(failed == 0, "{failed} profiles failed");
        Ok(())
    }
}
