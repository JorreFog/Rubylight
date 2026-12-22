//! Virtual input devices through `/dev/uinput`.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
};

pub(super) const EV_SYN: u16 = 0;
pub(super) const EV_KEY: u16 = 1;
pub(super) const EV_REL: u16 = 2;
pub(super) const EV_ABS: u16 = 3;
pub(super) const EV_MSC: u16 = 4;
pub(super) const EV_LED: u16 = 0x11;
pub(super) const EV_FF: u16 = 0x15;
pub(super) const EV_UINPUT: u16 = 0x101;
pub(super) const UI_FF_UPLOAD: u16 = 1;
pub(super) const UI_FF_ERASE: u16 = 2;
pub(super) const FF_RUMBLE: u16 = 0x50;
pub(super) const FF_GAIN: u16 = 0x60;

const BUS_VIRTUAL: u16 = 6;
pub(super) const BUS_USB: u16 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Id {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}
#[repr(C)]
struct Setup {
    id: Id,
    name: [u8; 80],
    ff_effects_max: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Axis {
    pub(super) value: i32,
    pub(super) minimum: i32,
    pub(super) maximum: i32,
    pub(super) fuzz: i32,
    pub(super) flat: i32,
    pub(super) resolution: i32,
}
#[repr(C)]
struct AbsSetup {
    code: u16,
    axis: Axis,
}
/// `struct ff_effect`; the union holds a rumble effect or something this host does not play.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Effect {
    pub(super) kind: u16,
    pub(super) id: i16,
    direction: u16,
    trigger: [u16; 2],
    pub(super) length_ms: u16,
    pub(super) delay_ms: u16,
    union: EffectUnion,
}
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct EffectUnion([u8; 32]);
impl Effect {
    /// Strong and weak motor of a rumble effect.
    pub(super) fn rumble(&self) -> Option<(u16, u16)> {
        let at = |i: usize| u16::from_ne_bytes([self.union.0[i], self.union.0[i + 1]]);
        (self.kind == FF_RUMBLE).then(|| (at(0), at(2)))
    }
}
#[repr(C)]
struct FfUpload {
    request_id: u32,
    retval: i32,
    effect: Effect,
    old: Effect,
}
#[repr(C)]
struct FfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

const fn code(direction: u64, number: u64, size: usize) -> u64 {
    (direction << 30) | ((size as u64) << 16) | (0x55 << 8) | number
}
const UI_DEV_CREATE: u64 = code(0, 1, 0);
const UI_DEV_DESTROY: u64 = code(0, 2, 0);
const UI_DEV_SETUP: u64 = code(1, 3, size_of::<Setup>());
const UI_ABS_SETUP: u64 = code(1, 4, size_of::<AbsSetup>());
const UI_SET_EVBIT: u64 = code(1, 100, 4);
const UI_SET_KEYBIT: u64 = code(1, 101, 4);
const UI_SET_RELBIT: u64 = code(1, 102, 4);
const UI_SET_ABSBIT: u64 = code(1, 103, 4);
const UI_SET_MSCBIT: u64 = code(1, 104, 4);
const UI_SET_LEDBIT: u64 = code(1, 105, 4);
const UI_SET_FFBIT: u64 = code(1, 107, 4);
const UI_SET_PHYS: u64 = code(1, 108, size_of::<*const u8>());
const UI_SET_PROPBIT: u64 = code(1, 110, 4);
const UI_GET_SYSNAME: u64 = code(2, 44, 64);
const UI_BEGIN_FF_UPLOAD: u64 = code(3, 200, size_of::<FfUpload>());
const UI_END_FF_UPLOAD: u64 = code(1, 201, size_of::<FfUpload>());
const UI_BEGIN_FF_ERASE: u64 = code(3, 202, size_of::<FfErase>());
const UI_END_FF_ERASE: u64 = code(1, 203, size_of::<FfErase>());

#[derive(Clone, Copy)]
pub(super) struct Emit(pub(super) u16, pub(super) u16, pub(super) i32);
pub(super) const SYN: Emit = Emit(EV_SYN, 0, 0);

pub(super) struct Description<'a> {
    pub(super) name: &'a str,
    /// Bus, vendor, product, version; `None` for a plain virtual device.
    pub(super) id: Option<(u16, u16, u16, u16)>,
    pub(super) phys: Option<&'a str>,
    pub(super) keys: &'a mut dyn Iterator<Item = u16>,
    pub(super) relative: &'a [u16],
    pub(super) axes: &'a [(u16, Axis)],
    pub(super) properties: &'a [u16],
    pub(super) force_feedback: bool,
    pub(super) leds: &'a [u16],
}

/// Whether this process may make virtual devices.
pub(super) fn available() -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static READ: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, yes)) = *read
        && at.elapsed() < Duration::from_secs(5)
    {
        return yes;
    }
    let yes = open().is_ok();
    *read = Some((Instant::now(), yes));
    yes
}
fn open() -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")
}

pub(super) struct Device {
    file: File,
}
impl Device {
    pub(super) fn create(description: Description<'_>) -> Result<Self> {
        let file = open().context(
            "/dev/uinput cannot be opened; load the uinput module and let this user write to it (the package's udev rule does)",
        )?;
        let device = Self { file };
        device
            .configure(description)
            .context("creating a virtual input device")?;
        Ok(device)
    }
    fn set(&self, request: u64, value: u16) -> std::io::Result<()> {
        // SAFETY: these requests take an integer by value.
        check(unsafe { libc::ioctl(self.fd(), request as _, libc::c_int::from(value)) })
    }
    fn configure(&self, description: Description<'_>) -> std::io::Result<()> {
        let mut keys = description.keys.peekable();
        if keys.peek().is_some() {
            self.set(UI_SET_EVBIT, EV_KEY)?;
        }
        for key in keys {
            self.set(UI_SET_KEYBIT, key)?;
        }
        if !description.relative.is_empty() {
            self.set(UI_SET_EVBIT, EV_REL)?;
        }
        for &axis in description.relative {
            self.set(UI_SET_RELBIT, axis)?;
        }
        if !description.leds.is_empty() {
            self.set(UI_SET_EVBIT, EV_LED)?;
            for &led in description.leds {
                self.set(UI_SET_LEDBIT, led)?;
            }
        }
        for &property in description.properties {
            self.set(UI_SET_PROPBIT, property)?;
        }
        if description.force_feedback {
            self.set(UI_SET_EVBIT, EV_FF)?;
            // Rumble, and the periodic effects the kernel plays as rumble.
            for effect in [FF_RUMBLE, 0x51, 0x58, 0x59, 0x5a, FF_GAIN] {
                self.set(UI_SET_FFBIT, effect)?;
            }
        }
        if !description.axes.is_empty() {
            self.set(UI_SET_EVBIT, EV_ABS)?;
        }
        for &(axis, range) in description.axes {
            self.set(UI_SET_ABSBIT, axis)?;
            if axis == 0x28 {
                self.set(UI_SET_EVBIT, EV_MSC)?;
                self.set(UI_SET_MSCBIT, 5)?;
            }
            let setup = AbsSetup {
                code: axis,
                axis: range,
            };
            // SAFETY: the structure is live and has the size the request names.
            check(unsafe { libc::ioctl(self.fd(), UI_ABS_SETUP as _, &raw const setup) })?;
        }
        if let Some(phys) = description.phys {
            let phys = std::ffi::CString::new(phys)?;
            // SAFETY: the kernel copies the terminated string.
            check(unsafe { libc::ioctl(self.fd(), UI_SET_PHYS as _, phys.as_ptr()) })?;
        }
        let (bustype, vendor, product, version) =
            description.id.unwrap_or((BUS_VIRTUAL, 0x1209, 0x5242, 1));
        let mut setup = Setup {
            id: Id {
                bustype,
                vendor,
                product,
                version,
            },
            name: [0; 80],
            ff_effects_max: if description.force_feedback { 16 } else { 0 },
        };
        let length = description.name.len().min(79);
        setup.name[..length].copy_from_slice(&description.name.as_bytes()[..length]);
        // SAFETY: the structure is live and has the size the request names; create takes nothing.
        unsafe {
            check(libc::ioctl(self.fd(), UI_DEV_SETUP as _, &raw const setup))?;
            check(libc::ioctl(self.fd(), UI_DEV_CREATE as _))
        }
    }
    pub(super) fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
    /// Writes one report in one call.
    pub(super) fn emit(&self, events: &[Emit]) -> Result<()> {
        let mut raw = [libc::input_event {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: 0,
            code: 0,
            value: 0,
        }; 64];
        for chunk in events.chunks(raw.len()) {
            for (slot, event) in raw.iter_mut().zip(chunk) {
                (slot.type_, slot.code, slot.value) = (event.0, event.1, event.2);
            }
            let size = chunk.len() * size_of::<libc::input_event>();
            // SAFETY: the first `size` bytes are initialised events.
            let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), size) };
            let written = (&self.file).write(bytes)?;
            ensure!(
                written == size,
                "the virtual input device took only part of a report"
            );
        }
        Ok(())
    }
    /// The next event the kernel has for the device: a feedback request or an LED.
    pub(super) fn read(&self) -> Option<libc::input_event> {
        let mut raw = [0u8; size_of::<libc::input_event>()];
        match (&self.file).read(&mut raw) {
            Ok(length) if length == raw.len() => {
                // SAFETY: the kernel wrote one whole event; it has no invalid bit patterns.
                Some(unsafe { raw.as_ptr().cast::<libc::input_event>().read_unaligned() })
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => self.read(),
            _ => None,
        }
    }
    /// Answers an effect upload and returns the effect.
    pub(super) fn upload(&self, request: i32) -> Option<Effect> {
        // SAFETY: an all-zero request is valid, and both calls get a live structure of their size.
        unsafe {
            let mut upload: FfUpload = std::mem::zeroed();
            upload.request_id = request as u32;
            check(libc::ioctl(
                self.fd(),
                UI_BEGIN_FF_UPLOAD as _,
                &raw mut upload,
            ))
            .ok()?;
            upload.retval = 0;
            check(libc::ioctl(
                self.fd(),
                UI_END_FF_UPLOAD as _,
                &raw const upload,
            ))
            .ok()?;
            Some(upload.effect)
        }
    }
    /// Answers an effect removal and returns the effect's id.
    pub(super) fn erase(&self, request: i32) -> Option<i16> {
        // SAFETY: as in `upload`.
        unsafe {
            let mut erase: FfErase = std::mem::zeroed();
            erase.request_id = request as u32;
            check(libc::ioctl(
                self.fd(),
                UI_BEGIN_FF_ERASE as _,
                &raw mut erase,
            ))
            .ok()?;
            erase.retval = 0;
            check(libc::ioctl(
                self.fd(),
                UI_END_FF_ERASE as _,
                &raw const erase,
            ))
            .ok()?;
            Some(erase.effect_id as i16)
        }
    }
    /// The device's event node, such as `event12`.
    pub(super) fn event_node(&self) -> Option<String> {
        let mut name = [0u8; 64];
        // SAFETY: the buffer has the 64 bytes the request names.
        check(unsafe { libc::ioctl(self.fd(), UI_GET_SYSNAME as _, name.as_mut_ptr()) }).ok()?;
        let name = std::ffi::CStr::from_bytes_until_nul(&name)
            .ok()?
            .to_str()
            .ok()?;
        std::fs::read_dir(format!("/sys/devices/virtual/input/{name}"))
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .find(|entry| entry.starts_with("event"))
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the request takes no argument.
        unsafe { libc::ioctl(self.fd(), UI_DEV_DESTROY as _) };
    }
}
fn check(result: libc::c_int) -> std::io::Result<()> {
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_have_the_kernels_layout() {
        assert_eq!(size_of::<Setup>(), 92);
        assert_eq!(size_of::<AbsSetup>(), 28);
        assert_eq!(size_of::<Effect>(), 48);
        assert_eq!(size_of::<FfUpload>(), 104);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_ABS_SETUP, 0x401c_5504);
        assert_eq!(UI_BEGIN_FF_UPLOAD, 0xc068_55c8);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
    }
    #[test]
    fn a_keyboard_can_be_made_where_uinput_is_open() {
        if !available() {
            eprintln!("not run: /dev/uinput is not available here");
            return;
        }
        let device = Device::create(Description {
            name: "Rubylight test keyboard",
            id: None,
            phys: None,
            keys: &mut (1..=100),
            relative: &[],
            axes: &[],
            properties: &[],
            force_feedback: false,
            leds: &[],
        })
        .unwrap();
        assert!(device.event_node().is_some());
        device
            .emit(&[Emit(EV_KEY, 183, 1), SYN, Emit(EV_KEY, 183, 0), SYN])
            .unwrap();
    }
}
