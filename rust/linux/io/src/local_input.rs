//! The PC's own mouse and keyboards, read from evdev: a monitor for takeover and idle detection
//! and for global hotkeys. It reads `/dev/input` and needs the udev access tag or the `input`
//! group; the devices Rubylight itself injects are left out.
use crate::process::Event;
use anyhow::{Result, bail};
use std::{
    collections::HashMap,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// One packet, in the terms of Windows Raw Input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawInputPacket {
    Mouse {
        has_device: bool,
        is_local_device: bool,
        button_flags: u16,
        last_x: i32,
        last_y: i32,
        extra_info: u32,
    },
    Keyboard {
        has_device: bool,
        is_local_device: bool,
        vkey: u16,
        flags: u16,
        extra_info: u32,
    },
}

type Callback = Arc<dyn Fn(RawInputPacket) + Send + Sync>;
type Unhealthy = Arc<dyn Fn() + Send + Sync>;
struct Subscriber {
    packet: Callback,
    unhealthy: Unhealthy,
}
struct Hub {
    subscribers: Mutex<HashMap<u64, Arc<Subscriber>>>,
    healthy: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    stop: Event,
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.stop.set();
    }
}
static HUB: Mutex<Weak<Hub>> = Mutex::new(Weak::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static LAST_INPUT: Mutex<Option<Instant>> = Mutex::new(None);

/// When the PC's own mouse or keyboard was last used, while the monitor runs.
pub(crate) fn last_input() -> Option<Instant> {
    let hub = HUB
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade()?;
    if !hub.healthy.load(Ordering::Acquire) {
        return None;
    }
    *LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct RawInputSubscription {
    hub: Arc<Hub>,
    id: u64,
}
impl RawInputSubscription {
    pub fn is_healthy(&self) -> bool {
        self.hub.healthy.load(Ordering::Acquire)
    }
    pub fn is_alive(&self) -> bool {
        self.hub.alive.load(Ordering::Acquire)
    }
    pub fn health_flag(&self) -> Arc<AtomicBool> {
        self.hub.healthy.clone()
    }
    pub fn alive_flag(&self) -> Arc<AtomicBool> {
        self.hub.alive.clone()
    }
}
impl Drop for RawInputSubscription {
    fn drop(&mut self) {
        self.hub
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_SYN: u16 = 0;
const BTN_LEFT: u16 = 0x110;
const KEY_A: u16 = 30;

struct Device {
    fd: OwnedFd,
    mouse: (i32, i32, u16),
}

fn bits(fd: &OwnedFd, kind: u16, out: &mut [u8]) -> bool {
    // EVIOCGBIT(kind, len)
    let request = 0x8000_4520u64 | u64::from(kind) | ((out.len() as u64) << 16);
    // SAFETY: the kernel writes at most the length encoded in the request.
    unsafe { libc::ioctl(fd.as_raw_fd(), request as _, out.as_mut_ptr()) >= 0 }
}
fn has(bits: &[u8], bit: u16) -> bool {
    bits.get(usize::from(bit / 8))
        .is_some_and(|b| b & (1 << (bit % 8)) != 0)
}
/// Opens a device that is a real mouse or keyboard; `Ok(None)` for anything else.
fn open(name: &str) -> std::io::Result<Option<Device>> {
    let system = PathBuf::from("/sys/class/input").join(name).join("device");
    let real = std::fs::canonicalize(&system).unwrap_or_default();
    // Rubylight's own devices, and other programs' uinput devices, are not the PC's own.
    if real.starts_with("/sys/devices/virtual/input") {
        return Ok(None);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(PathBuf::from("/dev/input").join(name))?;
    let fd = OwnedFd::from(file);
    let mut keys = [0u8; 96];
    if !bits(&fd, EV_KEY, &mut keys) || !(has(&keys, BTN_LEFT) || has(&keys, KEY_A)) {
        return Ok(None);
    }
    Ok(Some(Device {
        fd,
        mouse: (0, 0, 0),
    }))
}

fn scan(devices: &mut HashMap<String, Device>) -> (usize, usize) {
    let (mut events, mut refused) = (0, 0);
    let mut present = std::collections::HashSet::new();
    for entry in std::fs::read_dir("/dev/input")
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with("event") {
            continue;
        }
        events += 1;
        present.insert(name.clone());
        if devices.contains_key(&name) {
            continue;
        }
        match open(&name) {
            Ok(Some(device)) => {
                devices.insert(name, device);
            }
            Ok(None) => {}
            Err(_) => refused += 1,
        }
    }
    devices.retain(|name, _| present.contains(name));
    (events, refused)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

/// The mouse's events until one frame ends, or each key at once.
fn packet(device: &mut Device, event: InputEvent) -> Option<RawInputPacket> {
    match (event.kind, event.code) {
        (EV_REL, 0) => device.mouse.0 += event.value,
        (EV_REL, 1) => device.mouse.1 += event.value,
        // Wheel movement counts as use of the mouse: RI_MOUSE_WHEEL.
        (EV_REL, 8) => device.mouse.2 |= 0x400,
        (EV_KEY, code @ 0x110..=0x114) => {
            let bit = (code - BTN_LEFT) * 2 + u16::from(event.value == 0);
            device.mouse.2 |= 1 << bit;
        }
        (EV_KEY, code) if code < 0x100 && event.value != 2 => {
            let vkey = crate::keylayout::vk_of_evdev(code)?;
            return Some(RawInputPacket::Keyboard {
                has_device: true,
                is_local_device: true,
                vkey,
                flags: u16::from(event.value == 0),
                extra_info: 0,
            });
        }
        (EV_SYN, 0) if device.mouse != (0, 0, 0) => {
            let (last_x, last_y, button_flags) = std::mem::take(&mut device.mouse);
            return Some(RawInputPacket::Mouse {
                has_device: true,
                is_local_device: true,
                button_flags,
                last_x,
                last_y,
                extra_info: 0,
            });
        }
        _ => {}
    }
    None
}

fn watch_folder() -> Result<OwnedFd> {
    // SAFETY: a new descriptor owned once; the path is a C string.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if fd < 0 {
            bail!("watch /dev/input: {}", std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        // IN_ATTRIB: udev changes the access rights after the node appears.
        libc::inotify_add_watch(
            fd.as_raw_fd(),
            c"/dev/input".as_ptr(),
            libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB,
        );
        Ok(fd)
    }
}

fn pump(hub: Weak<Hub>, stop: Event, folder: OwnedFd, mut devices: HashMap<String, Device>) {
    loop {
        let names: Vec<String> = devices.keys().cloned().collect();
        let mut polls: Vec<libc::pollfd> = [stop.fd(), folder.as_raw_fd()]
            .into_iter()
            .chain(names.iter().map(|n| devices[n].fd.as_raw_fd()))
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: live entries for descriptors this thread keeps open.
        unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as _, -1) };
        if polls[0].revents != 0 {
            return;
        }
        let Some(hub) = hub.upgrade() else { return };
        if polls[1].revents != 0 {
            let mut buffer = [0u8; 4096];
            // SAFETY: drains into a live buffer of the passed length.
            while unsafe {
                libc::read(folder.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len())
            } > 0
            {}
            scan(&mut devices);
        }
        let mut packets = Vec::new();
        for (name, poll) in names.iter().zip(&polls[2..]) {
            if poll.revents == 0 {
                continue;
            }
            let Some(device) = devices.get_mut(name) else {
                continue;
            };
            let mut gone = poll.revents & (libc::POLLERR | libc::POLLHUP) != 0;
            loop {
                // SAFETY: an all-zero event is valid.
                let mut events: [InputEvent; 32] = unsafe { std::mem::zeroed() };
                // SAFETY: the read is bounded by the array.
                let read = unsafe {
                    libc::read(
                        device.fd.as_raw_fd(),
                        events.as_mut_ptr().cast(),
                        size_of_val(&events),
                    )
                };
                if read <= 0 {
                    gone |= std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODEV);
                    break;
                }
                for event in &events[..read as usize / size_of::<InputEvent>()] {
                    packets.extend(packet(device, *event));
                }
            }
            if gone {
                devices.remove(name);
            }
        }
        if !packets.is_empty() {
            *LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            let subscribers: Vec<_> = hub
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .cloned()
                .collect();
            for packet in packets {
                for subscriber in &subscribers {
                    (subscriber.packet)(packet);
                }
            }
        }
        let healthy = !devices.is_empty();
        if hub.healthy.swap(healthy, Ordering::AcqRel) && !healthy {
            for subscriber in hub
                .subscribers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
            {
                (subscriber.unhealthy)();
            }
        }
    }
}

fn hub() -> Result<Arc<Hub>> {
    let mut slot = HUB.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(hub) = slot.upgrade().filter(|h| h.alive.load(Ordering::Acquire)) {
        return Ok(hub);
    }
    let folder = watch_folder()?;
    let mut devices = HashMap::new();
    let (events, refused) = scan(&mut devices);
    if devices.is_empty() && refused > 0 {
        bail!(
            "the PC's own mouse and keyboard cannot be watched: {refused} of {events} input devices refuse this user. Install Rubylight's udev rules, or add the user to the input group"
        );
    }
    let hub = Arc::new(Hub {
        subscribers: Mutex::default(),
        healthy: Arc::new(AtomicBool::new(!devices.is_empty())),
        alive: Arc::new(AtomicBool::new(true)),
        stop: Event::new()?,
    });
    let (weak, stop, alive) = (Arc::downgrade(&hub), hub.stop.clone(), hub.alive.clone());
    std::thread::Builder::new()
        .name("local-input".into())
        .spawn(move || {
            pump(weak, stop, folder, devices);
            alive.store(false, Ordering::Release);
        })?;
    *slot = Arc::downgrade(&hub);
    Ok(hub)
}

pub fn subscribe_raw_input(
    on_packet: impl Fn(RawInputPacket) + Send + Sync + 'static,
) -> Result<RawInputSubscription> {
    subscribe_raw_input_monitored(on_packet, || {})
}
pub fn subscribe_raw_input_monitored(
    on_packet: impl Fn(RawInputPacket) + Send + Sync + 'static,
    on_unhealthy: impl Fn() + Send + Sync + 'static,
) -> Result<RawInputSubscription> {
    let hub = hub()?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    hub.subscribers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            id,
            Arc::new(Subscriber {
                packet: Arc::new(on_packet),
                unhealthy: Arc::new(on_unhealthy),
            }),
        );
    Ok(RawInputSubscription { hub, id })
}

/// Watches the PC's own mouse until dropped.
pub struct Watch {
    _subscription: RawInputSubscription,
}
const NOTICE_EVERY: Duration = Duration::from_millis(250);
/// Calls `on_input` when someone uses the PC's own mouse, at most every [`NOTICE_EVERY`].
pub fn watch(on_input: impl Fn() + Send + 'static) -> Result<Watch> {
    let state = Mutex::new((None::<Instant>, on_input));
    Ok(Watch {
        _subscription: subscribe_raw_input(move |packet| {
            if !matches!(packet, RawInputPacket::Mouse { .. }) {
                return;
            }
            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.0.is_none_or(|at| at.elapsed() >= NOTICE_EVERY) {
                state.0 = Some(Instant::now());
                (state.1)();
            }
        })?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_mouse_events_is_one_packet() {
        let mut device = Device {
            fd: std::fs::File::open("/dev/null").unwrap().into(),
            mouse: (0, 0, 0),
        };
        let event = |kind, code, value| InputEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            kind,
            code,
            value,
        };
        assert_eq!(packet(&mut device, event(EV_REL, 0, 3)), None);
        assert_eq!(packet(&mut device, event(EV_REL, 1, -2)), None);
        assert_eq!(packet(&mut device, event(EV_KEY, BTN_LEFT, 1)), None);
        assert_eq!(
            packet(&mut device, event(EV_SYN, 0, 0)),
            Some(RawInputPacket::Mouse {
                has_device: true,
                is_local_device: true,
                button_flags: 1,
                last_x: 3,
                last_y: -2,
                extra_info: 0
            })
        );
        assert_eq!(packet(&mut device, event(EV_SYN, 0, 0)), None);
        assert!(matches!(
            packet(&mut device, event(EV_KEY, KEY_A, 1)),
            Some(RawInputPacket::Keyboard {
                vkey: 0x41,
                flags: 0,
                ..
            })
        ));
        assert_eq!(packet(&mut device, event(EV_KEY, KEY_A, 2)), None);
    }
}
