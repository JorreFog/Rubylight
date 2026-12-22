//! The virtual keyboard and mice every stream shares, and the way from `INPUT` records to them.
use super::{
    uinput::{Axis, Description, Device, EV_ABS, EV_KEY, EV_REL, Emit, SYN, available},
    wayland::Virtual,
    win::*,
};
use anyhow::{Context, Result};
use std::sync::{Arc, Mutex, PoisonError, Weak};

const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
const REL_WHEEL_HI_RES: u16 = 11;
const REL_HWHEEL_HI_RES: u16 = 12;
const BTN_LEFT: u16 = 0x110;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_LEFTCTRL: u16 = 29;

enum Backend {
    Uinput {
        keyboard: Device,
        mouse: Device,
        /// Absolute motion across the whole desktop, a device of its own as in a VM's tablet:
        /// games that read relative motion must not see it.
        tablet: Device,
    },
    Wayland(Virtual),
}
pub(super) struct Devices {
    backend: Backend,
    /// Scroll not yet a whole notch, vertical and horizontal, for `REL_WHEEL`.
    notches: Mutex<[i32; 2]>,
    /// The first half of a surrogate pair.
    surrogate: Mutex<Option<u16>>,
}
/// Keeps the shared devices plugged.
pub(super) struct Lease(#[allow(dead_code)] Arc<Devices>);

static DEVICES: Mutex<Weak<Devices>> = Mutex::new(Weak::new());

pub(super) fn acquire() -> Result<Lease> {
    let mut slot = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(devices) = slot.upgrade() {
        return Ok(Lease(devices));
    }
    let backend = match uinput_devices() {
        Ok(backend) => {
            tracing::info!("input goes to uinput devices");
            backend
        }
        Err(uinput) => match Virtual::open() {
            Ok(wayland) => {
                tracing::info!(
                    reason = %format!("{uinput:#}"),
                    "input goes to the compositor's virtual devices"
                );
                Backend::Wayland(wayland)
            }
            Err(wayland) => {
                tracing::debug!(%wayland, "no virtual input through the compositor");
                return Err(uinput);
            }
        },
    };
    let devices = Arc::new(Devices {
        backend,
        notches: Mutex::default(),
        surrogate: Mutex::default(),
    });
    *slot = Arc::downgrade(&devices);
    Ok(Lease(devices))
}
fn uinput_devices() -> Result<Backend> {
    let none = &mut std::iter::empty::<u16>();
    let plain = Description {
        name: "",
        id: None,
        phys: None,
        keys: none,
        relative: &[],
        axes: &[],
        properties: &[],
        force_feedback: false,
        leds: &[],
    };
    let keyboard = Device::create(Description {
        name: "Rubylight Keyboard",
        // Every key below the buttons, and the few media keys above them.
        keys: &mut (1u16..=0xf8).chain(0x160..=0x1bd).chain(0x1d0..=0x1df),
        ..plain
    })?;
    let mouse = Device::create(Description {
        name: "Rubylight Mouse",
        id: None,
        phys: None,
        keys: &mut (BTN_LEFT..BTN_LEFT + 8),
        relative: &[
            REL_X,
            REL_Y,
            REL_WHEEL,
            REL_HWHEEL,
            REL_WHEEL_HI_RES,
            REL_HWHEEL_HI_RES,
        ],
        axes: &[],
        properties: &[],
        force_feedback: false,
        leds: &[],
    })?;
    let whole = Axis {
        maximum: 65535,
        ..Default::default()
    };
    let tablet = Device::create(Description {
        name: "Rubylight Absolute Mouse",
        id: None,
        phys: None,
        keys: &mut (BTN_LEFT..BTN_LEFT + 3),
        relative: &[],
        axes: &[(0, whole), (1, whole)],
        properties: &[],
        force_feedback: false,
        leds: &[],
    })?;
    Ok(Backend::Uinput {
        keyboard,
        mouse,
        tablet,
    })
}

/// The evdev key of a key record: a set-1 scan code, extended or not, or a virtual key.
pub(super) fn evdev_key(input: &KEYBDINPUT) -> Option<u16> {
    if input.dwFlags & KEYEVENTF_UNICODE != KEYBD_EVENT_FLAGS(0) {
        return None;
    }
    let extended = input.dwFlags & KEYEVENTF_EXTENDEDKEY != KEYBD_EVENT_FLAGS(0);
    if input.dwFlags & KEYEVENTF_SCANCODE == KEYBD_EVENT_FLAGS(0) {
        // Keypad Enter shares its virtual key with Enter.
        if extended && input.wVk.0 == 0x0d {
            return Some(96);
        }
        return crate::keylayout::evdev_of_vk(input.wVk.0, None);
    }
    let scan = input.wScan;
    if extended {
        return Some(match scan {
            0x1c => 96,
            0x1d => 97,
            0x35 => 98,
            0x37 => 99,
            0x38 => 100,
            0x45 => 69,
            0x46 => 0x19b,
            0x47 => 102,
            0x48 => 103,
            0x49 => 104,
            0x4b => 105,
            0x4d => 106,
            0x4f => 107,
            0x50 => 108,
            0x51 => 109,
            0x52 => 110,
            0x53 => 111,
            0x5b => 125,
            0x5c => 126,
            0x5d => 127,
            0x5e => 116,
            0x5f => 142,
            0x63 => 143,
            0x10 => 165,
            0x19 => 163,
            0x20 => 113,
            0x21 => 140,
            0x22 => 164,
            0x24 => 166,
            0x2e => 114,
            0x30 => 115,
            0x32 => 172,
            0x65 => 217,
            0x66 => 156,
            0x67 => 173,
            0x68 => 128,
            0x69 => 159,
            0x6a => 158,
            0x6b => 157,
            0x6c => 155,
            0x6d => 226,
            _ => return None,
        });
    }
    Some(match scan {
        0x54 => 99,
        1..=0x58 => scan,
        0x64..=0x6e => 183 + scan - 0x64,
        0x76 => 194,
        0x70 => 93,
        0x73 => 89,
        0x79 => 92,
        0x7b => 94,
        0x7d => 124,
        0x7e => 121,
        0xf1 => 123,
        0xf2 => 122,
        _ => return None,
    })
}

/// The US key and shift state that types an ASCII character.
fn ascii_key(c: char) -> Option<(u16, bool)> {
    const ROWS: [(&str, &str, u16); 4] = [
        ("`", "~", 41),
        ("1234567890-=", "!@#$%^&*()_+", 2),
        ("qwertyuiop[]", "QWERTYUIOP{}", 16),
        ("asdfghjkl;'", "ASDFGHJKL:\"", 30),
    ];
    let find = |(plain, shifted, first): (&str, &str, u16)| {
        plain
            .find(c)
            .map(|at| (first + at as u16, false))
            .or_else(|| shifted.find(c).map(|at| (first + at as u16, true)))
    };
    match c {
        '\n' | '\r' => Some((28, false)),
        '\t' => Some((15, false)),
        ' ' => Some((57, false)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        _ => ROWS
            .into_iter()
            .find_map(find)
            .or_else(|| find(("zxcvbnm,./", "ZXCVBNM<>?", 44))),
    }
}

impl Devices {
    fn keys(&self, events: &[(u16, bool)]) -> Result<()> {
        match &self.backend {
            Backend::Uinput { keyboard, .. } => {
                let mut out = Vec::with_capacity(events.len() * 2);
                for &(code, down) in events {
                    out.extend([Emit(EV_KEY, code, i32::from(down)), SYN]);
                }
                keyboard.emit(&out)
            }
            Backend::Wayland(wayland) => wayland.keys(events),
        }
    }
    /// Types a character: with its US key, or as Ctrl+Shift+U and its number, the way GTK, Qt
    /// with IBus and Chromium take any other one from a keyboard.
    fn type_character(&self, c: char) -> Result<()> {
        let mut events = vec![];
        if let Some((key, shift)) = ascii_key(c) {
            if shift {
                events.push((KEY_LEFTSHIFT, true));
            }
            events.extend([(key, true), (key, false)]);
            if shift {
                events.push((KEY_LEFTSHIFT, false));
            }
        } else {
            let held = [KEY_LEFTCTRL, KEY_LEFTSHIFT];
            events.extend(held.map(|key| (key, true)));
            events.extend([(22, true), (22, false)]);
            events.extend(held.map(|key| (key, false)));
            for digit in format!("{:x}", u32::from(c)).chars() {
                let (key, _) = ascii_key(digit).expect("hexadecimal digits have keys");
                events.extend([(key, true), (key, false)]);
            }
            events.extend([(57, true), (57, false)]);
        }
        self.keys(&events)
    }
    fn unicode(&self, unit: u16) -> Result<()> {
        let mut surrogate = self
            .surrogate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if (0xd800..0xdc00).contains(&unit) {
            *surrogate = Some(unit);
            return Ok(());
        }
        let units = [surrogate.take().unwrap_or(unit), unit];
        let units = if units[0] == unit {
            &units[1..]
        } else {
            &units[..]
        };
        for c in char::decode_utf16(units.iter().copied()).flatten() {
            self.type_character(c)?;
        }
        Ok(())
    }
    fn mouse(&self, input: &MOUSEINPUT, out: &mut Vec<Emit>) -> Result<()> {
        let has = |flag: MOUSE_EVENT_FLAGS| input.dwFlags & flag != MOUSE_EVENT_FLAGS(0);
        if has(MOUSEEVENTF_MOVE) {
            if has(MOUSEEVENTF_ABSOLUTE) {
                debug_assert!(has(MOUSEEVENTF_VIRTUALDESK));
                self.flush(out)?;
                let (x, y) = (input.dx.clamp(0, 65535), input.dy.clamp(0, 65535));
                match &self.backend {
                    Backend::Uinput { tablet, .. } => {
                        tablet.emit(&[Emit(EV_ABS, 0, x), Emit(EV_ABS, 1, y), SYN])?;
                    }
                    Backend::Wayland(wayland) => wayland.absolute(x as u32, y as u32)?,
                }
            } else {
                if input.dx != 0 {
                    out.push(Emit(EV_REL, REL_X, input.dx));
                }
                if input.dy != 0 {
                    out.push(Emit(EV_REL, REL_Y, input.dy));
                }
                out.push(SYN);
            }
        }
        for (down, up, button) in [
            (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 1),
            (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 2),
            // BTN_SIDE and BTN_EXTRA.
            (
                MOUSEEVENTF_XDOWN,
                MOUSEEVENTF_XUP,
                if input.mouseData == 2 { 4 } else { 3 },
            ),
        ] {
            if has(down) || has(up) {
                out.extend([Emit(EV_KEY, BTN_LEFT + button, i32::from(has(down))), SYN]);
            }
        }
        for (flag, index, hi_res, notch) in [
            (MOUSEEVENTF_WHEEL, 0, REL_WHEEL_HI_RES, REL_WHEEL),
            (MOUSEEVENTF_HWHEEL, 1, REL_HWHEEL_HI_RES, REL_HWHEEL),
        ] {
            if has(flag) {
                let amount = input.mouseData as i32;
                let mut left = self.notches.lock().unwrap_or_else(PoisonError::into_inner);
                left[index] += amount;
                let whole = left[index] / 120;
                left[index] -= whole * 120;
                out.push(Emit(EV_REL, hi_res, amount));
                if whole != 0 {
                    out.push(Emit(EV_REL, notch, whole));
                }
                out.push(SYN);
            }
        }
        Ok(())
    }
    /// Writes the mouse events collected so far.
    fn flush(&self, out: &mut Vec<Emit>) -> Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let result = match &self.backend {
            Backend::Uinput { mouse, .. } => mouse.emit(out),
            Backend::Wayland(wayland) => wayland.mouse(out),
        };
        out.clear();
        result
    }
    /// How many of `inputs` went out, in order, and why the next did not.
    fn inject(&self, inputs: &[INPUT]) -> (usize, Result<()>) {
        let mut mouse = Vec::new();
        // Records whose mouse events are collected but not written.
        let mut waiting = 0;
        for (index, input) in inputs.iter().enumerate() {
            let result = if input.r#type == INPUT_KEYBOARD {
                // SAFETY: a keyboard record holds `ki`.
                let key = unsafe { input.Anonymous.ki };
                let down = key.dwFlags & KEYEVENTF_KEYUP == KEYBD_EVENT_FLAGS(0);
                self.flush(&mut mouse).and_then(|()| {
                    waiting = 0;
                    if key.dwFlags & KEYEVENTF_UNICODE != KEYBD_EVENT_FLAGS(0) {
                        if down {
                            self.unicode(key.wScan)
                        } else {
                            Ok(())
                        }
                    } else if let Some(code) = evdev_key(&key) {
                        self.keys(&[(code, down)])
                    } else {
                        // No keyboard has it, as on Windows, where nothing hears of it.
                        Ok(())
                    }
                })
            } else {
                // SAFETY: every other record holds `mi`.
                let result = self.mouse(unsafe { &input.Anonymous.mi }, &mut mouse);
                waiting += 1;
                result
            };
            if let Err(error) = result {
                return (index + 1 - waiting.max(1), Err(error));
            }
        }
        match self.flush(&mut mouse) {
            Ok(()) => (inputs.len(), Ok(())),
            Err(error) => (inputs.len() - waiting, Err(error)),
        }
    }
}

/// Sends the records to the shared devices; returns how many went out, in order.
pub(super) fn inject(inputs: &[INPUT]) -> usize {
    let devices = DEVICES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade();
    let Some(devices) = devices else {
        return 0;
    };
    let (sent, result) = devices.inject(inputs);
    if let Err(error) = result {
        tracing::debug!(error = %format!("{error:#}"), "input was not delivered");
    }
    sent
}

/// Moves the mouse by nothing visible, which counts as activity and lights the displays.
pub(crate) fn nudge() -> Result<()> {
    let lease = acquire()?;
    let motion = |x| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dwFlags: MOUSEEVENTF_MOVE,
                ..Default::default()
            },
        },
    };
    // A device plugged just now is opened by the desktop first.
    if available() && Arc::strong_count(&lease.0) == 1 {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    lease
        .0
        .inject(&[motion(1), motion(-1)])
        .1
        .context("moving the mouse")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(code: u16, extended: bool) -> Option<u16> {
        evdev_key(&KEYBDINPUT {
            wScan: code,
            dwFlags: if extended {
                KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY
            } else {
                KEYEVENTF_SCANCODE
            },
            ..Default::default()
        })
    }
    #[test]
    fn scan_codes_become_evdev_keys() {
        assert_eq!(scan(0x1e, false), Some(30));
        assert_eq!(scan(0x4b, true), Some(105));
        assert_eq!(scan(0x4b, false), Some(75));
        assert_eq!(scan(0x1c, true), Some(96));
        assert_eq!(scan(0x64, false), Some(183));
        assert_eq!(scan(0x76, false), Some(194));
    }
    #[test]
    fn ascii_has_us_keys() {
        assert_eq!(ascii_key('a'), Some((30, false)));
        assert_eq!(ascii_key('A'), Some((30, true)));
        assert_eq!(ascii_key('?'), Some((53, true)));
        assert_eq!(ascii_key('='), Some((13, false)));
        assert_eq!(ascii_key('é'), None);
        for c in ' '..='~' {
            assert!(ascii_key(c).is_some(), "{c:?} has no key");
        }
    }
}
