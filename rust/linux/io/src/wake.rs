//! Wake-on-LAN and sleep: adapter facts, NIC wake settings through the ethtool ioctl, idle time
//! and inhibitors.
use crate::net::{hardware, physical_names, sysfs, wireless};
use anyhow::{Context, Result, ensure};
use butterpollo_session::wake::{Adapter, ApplyReport, FixPlan, Medium, NicReport, SystemFacts};
use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::RwLock,
    time::{Duration, Instant},
};

fn mac(text: Option<String>) -> Option<[u8; 6]> {
    let bytes: Vec<u8> = text?
        .split(':')
        .map(|b| u8::from_str_radix(b, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    bytes.try_into().ok().filter(|mac| *mac != [0; 6])
}
/// A GUID made of the interface's index and name, stable while the name is: the settings report
/// is keyed by it.
fn guid(name: &str) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(name.as_bytes());
    let hex: String = hash[..16].iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{{{}-{}-{}-{}-{}}}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}
fn names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != "lo")
        .collect();
    names.sort();
    names
}

/// Every adapter, with the facts the MAC policy and the NIC report need.
pub fn adapters() -> Result<Vec<Adapter>> {
    let addresses = crate::net::adapter_addresses()?;
    Ok(names()
        .into_iter()
        .map(|name| {
            let mut own: Vec<(IpAddr, u8)> = addresses
                .iter()
                .filter(|(n, ..)| *n == name)
                .map(|(_, ip, prefix)| (*ip, *prefix))
                .collect();
            own.sort();
            let hardware = hardware(&name);
            Adapter {
                index: sysfs(&name, "ifindex")
                    .and_then(|i| i.parse().ok())
                    .unwrap_or(0),
                guid: guid(&name),
                mac: mac(sysfs(&name, "address")),
                permanent: hardware
                    .then(|| permanent_mac(&name).or_else(|| mac(sysfs(&name, "address"))))
                    .flatten(),
                hardware,
                connector: hardware,
                medium: if wireless(&name) {
                    Medium::Wifi
                } else if hardware && sysfs(&name, "type").as_deref() == Some("1") {
                    Medium::Wired
                } else {
                    Medium::Other
                },
                connected: sysfs(&name, "operstate").as_deref() == Some("up"),
                metric: crate::net::default_metric(&name).unwrap_or(u32::MAX),
                ipv4: own
                    .iter()
                    .filter_map(|(ip, prefix)| match ip {
                        IpAddr::V4(ip) => Some((*ip, *prefix)),
                        IpAddr::V6(_) => None,
                    })
                    .collect(),
                addresses: own.into_iter().map(|(ip, _)| ip).collect(),
                name,
            }
        })
        .collect())
}

/// The PC's own address on its default route.
pub fn default_route_source() -> Result<Option<IpAddr>> {
    // Connecting a datagram socket only reads the routing table.
    let source = |bind: &str, public: &str| {
        let socket = std::net::UdpSocket::bind(bind).ok()?;
        socket.connect(public).ok()?;
        let ip = socket.local_addr().ok()?.ip().to_canonical();
        (!ip.is_unspecified()).then_some(ip)
    };
    Ok(source("0.0.0.0:0", "8.8.8.8:9").or_else(|| source("[::]:0", "[2001:4860:4860::8888]:9")))
}

const ETHTOOL_GWOL: u32 = 5;
const ETHTOOL_SWOL: u32 = 6;
const ETHTOOL_GPERMADDR: u32 = 0x20;
const WAKE_MAGIC: u32 = 1 << 5;
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WolInfo {
    cmd: u32,
    supported: u32,
    options: u32,
    password: [u8; 6],
}
#[repr(C)]
struct PermanentAddress {
    cmd: u32,
    size: u32,
    data: [u8; 32],
}
fn ethtool<T>(name: &str, value: &mut T) -> std::io::Result<()> {
    // SAFETY: a new socket owned once; the request names the interface and points at `value`,
    // whose first field is the command and which has that command's layout.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut request: libc::ifreq = std::mem::zeroed();
        for (to, from) in request.ifr_name[..libc::IFNAMSIZ - 1]
            .iter_mut()
            .zip(name.bytes())
        {
            *to = from as libc::c_char;
        }
        request.ifr_ifru.ifru_data = (value as *mut T).cast();
        const SIOCETHTOOL: libc::c_ulong = 0x8946;
        if libc::ioctl(fd.as_raw_fd(), SIOCETHTOOL as _, &mut request) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}
fn permanent_mac(name: &str) -> Option<[u8; 6]> {
    let mut address = PermanentAddress {
        cmd: ETHTOOL_GPERMADDR,
        size: 32,
        data: [0; 32],
    };
    ethtool(name, &mut address).ok()?;
    let mac: [u8; 6] = address.data[..6].try_into().unwrap();
    (address.size == 6 && mac != [0; 6]).then_some(mac)
}
fn wol(name: &str) -> std::io::Result<WolInfo> {
    let mut info = WolInfo {
        cmd: ETHTOOL_GWOL,
        ..Default::default()
    };
    ethtool(name, &mut info).map(|()| info)
}

/// Which adapters [`read_nics`] last found armed, by GUID in upper case.
static ARMED: RwLock<Option<HashMap<String, bool>>> = RwLock::new(None);
/// The cached readiness of `adapter`; `None` until [`read_nics`] has read it.
pub fn armed(adapter: &Adapter) -> Option<bool> {
    ARMED
        .read()
        .unwrap()
        .as_ref()?
        .get(&adapter.guid.to_ascii_uppercase())
        .copied()
}
pub fn remember_armed(armed: impl IntoIterator<Item = (String, bool)>) {
    *ARMED.write().unwrap() = Some(
        armed
            .into_iter()
            .map(|(guid, armed)| (guid.to_ascii_uppercase(), armed))
            .collect(),
    );
}

pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(180);
pub const SETTINGS_TIMEOUT: Duration =
    Duration::from_secs(READ_TIMEOUT.as_secs() + APPLY_TIMEOUT.as_secs() + 20);

/// The wake settings of every physical adapter. Reading them needs CAP_NET_ADMIN on some
/// kernels; a refusal is reported per adapter.
pub fn read_nics() -> Result<NicReport> {
    use butterpollo_session::wake::NicSettings;
    let adapters = physical_names()
        .into_iter()
        .map(|name| {
            let mut settings = NicSettings {
                guid: guid(&name),
                pnp: std::fs::canonicalize(format!("/sys/class/net/{name}/device"))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                name: name.clone(),
                ..Default::default()
            };
            match wol(&name) {
                Ok(info) if info.supported & WAKE_MAGIC != 0 => {
                    let on = info.options & WAKE_MAGIC != 0;
                    let device = sysfs(&name, "device/power/wakeup");
                    settings.wake_enable = Some(on && device.as_deref() != Some("disabled"));
                    settings.magic_packet_only = Some(info.options & !WAKE_MAGIC == 0);
                    settings.keywords = BTreeMap::from([(
                        "*WAKEONMAGICPACKET".to_owned(),
                        u8::from(on).to_string(),
                    )]);
                }
                Ok(_) => settings.wake_enable = Some(false),
                Err(error) => settings.errors.push(format!("wake settings: {error}")),
            }
            settings
        })
        .collect();
    let report = NicReport { adapters };
    remember_armed(
        report
            .adapters
            .iter()
            .map(|nic| (nic.guid.clone(), nic.armed())),
    );
    Ok(report)
}

/// Turns magic-packet wake on for the planned adapters. The setting takes effect at once and
/// needs CAP_NET_ADMIN; it lasts until the next restart unless a `.link` file repeats it.
pub fn apply_nics(plan: &FixPlan) -> Result<ApplyReport> {
    let mut report = ApplyReport::default();
    let names = physical_names();
    for fix in &plan.adapters {
        let Some(name) = names
            .iter()
            .find(|name| guid(name).eq_ignore_ascii_case(&fix.guid))
        else {
            report.errors.push(format!("{}: no such adapter", fix.guid));
            continue;
        };
        let applied = wol(name).and_then(|mut info| {
            info.cmd = ETHTOOL_SWOL;
            info.options = WAKE_MAGIC;
            ethtool(name, &mut info)
        });
        if let Err(error) = applied {
            report.errors.push(format!(
                "{name}: {error}. Run: sudo ethtool -s {name} wol g"
            ));
        }
    }
    Ok(report)
}

/// Runs `command` with `input` on its stdin; its exit status, stdout and stderr. It is killed if
/// it hasn't finished within `timeout`.
pub fn output_within(
    command: &mut std::process::Command,
    input: &[u8],
    timeout: Duration,
) -> Result<(std::process::ExitStatus, String, String)> {
    use std::{
        io::{Read, Write},
        process::Stdio,
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", command.get_program().to_string_lossy()))?;
    let read = |stream: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    };
    let stdout = read(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = read(child.stderr.take().map(|s| Box::new(s) as _));
    let mut stdin = child.stdin.take().context("the child has no stdin")?;
    let input = input.to_vec();
    std::thread::spawn(move || stdin.write_all(&input));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("did not finish within {timeout:?} and was stopped");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let left = Duration::from_secs(1);
    Ok((
        status,
        stdout.recv_timeout(left).unwrap_or_default(),
        stderr.recv_timeout(left).unwrap_or_default(),
    ))
}

pub fn system_facts() -> Result<SystemFacts> {
    let states = crate::power::sleep_states()?;
    Ok(SystemFacts {
        s3: states.s3 || states.s1,
        modern_standby: false,
        hibernate: states.hibernate,
        // Fast startup is a Windows feature.
        hiberboot: None,
    })
}

/// logind's inhibitors as the `ES_*` flags the idle policy reads.
pub fn execution_state() -> Result<u32> {
    use butterpollo_session::wake::idle::{ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
    let blocked = crate::power::blocked()?;
    let mut state = 0;
    for what in blocked.split(':') {
        match what {
            "sleep" => state |= ES_SYSTEM_REQUIRED,
            "idle" => state |= ES_DISPLAY_REQUIRED,
            _ => {}
        }
    }
    Ok(state)
}

pub fn slept_ms() -> Result<u64> {
    crate::power::slept_ms()
}

/// Seconds since the last keyboard or mouse input, from the last change of the kernel's input
/// interrupts as the desktop reports it: Mutter's idle monitor, the freedesktop screen saver
/// interface, or logind's idle hint.
pub fn idle_seconds() -> Result<u32> {
    if let Some(at) = crate::local_input::last_input() {
        return Ok(at.elapsed().as_secs().min(604_800) as u32);
    }
    let bus = crate::dbus::session()?;
    let mutter = bus
        .call_method(
            Some("org.gnome.Mutter.IdleMonitor"),
            "/org/gnome/Mutter/IdleMonitor/Core",
            Some("org.gnome.Mutter.IdleMonitor"),
            "GetIdletime",
            &(),
        )
        .ok()
        .and_then(|m| m.body().deserialize::<u64>().ok())
        .map(|ms| ms / 1000);
    let seconds = match mutter {
        Some(seconds) => seconds,
        None => {
            let ms: u32 = bus
                .call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "GetSessionIdleTime",
                    &(),
                )
                .context("no idle time: /dev/input cannot be read and the desktop reports none")?
                .body()
                .deserialize()?;
            u64::from(ms) / 1000
        }
    };
    Ok(seconds.min(604_800) as u32)
}

pub const IDLE_FAILED: u32 = 0x8000_0000;
pub const IDLE_READ: u32 = 0x4000_0000;
/// Linux keeps 8 bits of an exit code, so this helper only serves a host running as root, which
/// reads the time itself.
pub fn idle_exit_code() -> u32 {
    idle_seconds().map_or(IDLE_FAILED | 1, |seconds| IDLE_READ | seconds)
}

pub fn suspend() -> Result<()> {
    crate::power::suspend()
}

/// A logind inhibitor, and for the display also the desktop's, held until dropped.
pub struct PowerRequest {
    _login: Option<crate::power::Inhibitor>,
    screen: Option<(zbus::blocking::Connection, u32)>,
}
impl PowerRequest {
    /// Keeps the PC from sleeping.
    pub fn system_required(reason: &str) -> Result<Self> {
        Ok(Self {
            _login: Some(crate::power::inhibit("sleep:idle", reason)?),
            screen: None,
        })
    }
    /// Keeps the display on and unlocked, and the PC awake.
    pub fn display_required(reason: &str) -> Result<Self> {
        let login = crate::power::inhibit("sleep:idle", reason);
        let screen = crate::dbus::session().and_then(|bus| {
            let cookie: u32 = bus
                .call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "Inhibit",
                    &("Rubylight", reason),
                )?
                .body()
                .deserialize()?;
            Ok((bus, cookie))
        });
        ensure!(
            login.is_ok() || screen.is_ok(),
            "keep the display on: {:#}",
            login.err().unwrap()
        );
        Ok(Self {
            _login: login.ok(),
            screen: screen.ok(),
        })
    }
}
impl Drop for PowerRequest {
    fn drop(&mut self) {
        if let Some((bus, cookie)) = self.screen.take() {
            let _ = bus.call_method(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                Some("org.freedesktop.ScreenSaver"),
                "UnInhibit",
                &(cookie,),
            );
        }
    }
}

/// Seconds without input after which a launch wakes the console display.
pub const WAKE_IDLE_SECONDS: u32 = 60;
pub fn should_wake(idle_seconds: u32) -> bool {
    idle_seconds >= WAKE_IDLE_SECONDS
}
/// Wakes an off display with the net-zero mouse move the clients use.
pub fn wake_console(reason: &str) -> Result<()> {
    tracing::info!(reason, "waking the display");
    crate::input::nudge()
}
pub fn wake_console_if_idle(reason: &str) -> bool {
    match idle_seconds() {
        Ok(seconds) if should_wake(seconds) => match wake_console(reason) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "the display could not be woken"
                );
                false
            }
        },
        Ok(_) => false,
        Err(error) => {
            tracing::debug!(error = format!("{error:#}"), "the idle time is unknown");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_stopped_at_its_deadline() {
        let mut command = std::process::Command::new("sleep");
        command.arg("5");
        let started = Instant::now();
        assert!(output_within(&mut command, b"", Duration::from_millis(100)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        let (status, out, _) = output_within(
            &mut std::process::Command::new("cat"),
            b"hello",
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(out, "hello");
    }

    #[test]
    fn adapters_have_stable_ids() {
        assert_eq!(guid("eth0"), guid("eth0"));
        assert_ne!(guid("eth0"), guid("eth1"));
        assert_eq!(guid("eth0").len(), 38);
        assert_eq!(
            mac(Some("02:00:00:00:00:01".into())),
            Some([2, 0, 0, 0, 0, 1])
        );
        adapters().unwrap();
    }
}
