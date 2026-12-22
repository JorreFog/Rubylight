//! Keyboard and mouse through a wlroots compositor's virtual devices, for users whose
//! `/dev/uinput` is closed.
use super::uinput::{EV_KEY, EV_REL, EV_SYN, Emit};
use anyhow::{Context, Result};
use rubylight_linux_desktop::{
    wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_keyboard::KeymapFormat,
            wl_pointer::{Axis, AxisSource, ButtonState},
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
        },
    },
    wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    },
    wayland_protocols_wlr::virtual_pointer::v1::client::{
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    },
};
use std::{
    io::Write,
    os::fd::{AsFd, FromRawFd},
    sync::{Mutex, PoisonError},
    time::Instant,
};

struct State;
impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);

const KEYMAP: &str = concat!(
    "xkb_keymap {\n",
    "xkb_keycodes { include \"evdev+aliases(qwerty)\" };\n",
    "xkb_types { include \"complete\" };\n",
    "xkb_compat { include \"complete\" };\n",
    "xkb_symbols { include \"pc+us+inet(evdev)\" };\n",
    "};\n\0"
);

/// The keys that change modifiers, with their bit in a US keymap.
const MODIFIERS: [(u16, u32); 9] = [
    (42, 1),
    (54, 1),
    (29, 4),
    (97, 4),
    (56, 8),
    (100, 8),
    (125, 64),
    (126, 64),
    (58, 0),
];

struct Held {
    down: Vec<u16>,
    caps: bool,
    num: bool,
}
pub(super) struct Virtual {
    connection: Connection,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    held: Mutex<Held>,
    started: Instant,
    _queue: Mutex<EventQueue<State>>,
}
impl Virtual {
    pub(super) fn open() -> Result<Self> {
        let connection = rubylight_linux_desktop::connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let seat: WlSeat = globals.bind(&handle, 1..=1, ()).context("no seat")?;
        let pointers: ZwlrVirtualPointerManagerV1 = globals
            .bind(&handle, 1..=1, ())
            .context("the compositor has no virtual pointers")?;
        let keyboards: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&handle, 1..=1, ())
            .context("the compositor has no virtual keyboards")?;
        let pointer = pointers.create_virtual_pointer(Some(&seat), &handle, ());
        let keyboard = keyboards.create_virtual_keyboard(&seat, &handle, ());
        // SAFETY: the name is terminated; a valid descriptor is owned by the file alone.
        let mut keymap = unsafe {
            let fd = libc::memfd_create(c"keymap".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error()).context("the keymap's memory");
            }
            std::fs::File::from_raw_fd(fd)
        };
        keymap.write_all(KEYMAP.as_bytes())?;
        keyboard.keymap(
            KeymapFormat::XkbV1 as u32,
            keymap.as_fd(),
            KEYMAP.len() as u32,
        );
        queue
            .roundtrip(&mut State)
            .context("the compositor refused virtual input")?;
        Ok(Self {
            connection,
            pointer,
            keyboard,
            held: Mutex::new(Held {
                down: vec![],
                caps: false,
                num: false,
            }),
            started: Instant::now(),
            _queue: Mutex::new(queue),
        })
    }
    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }
    fn send(&self) -> Result<()> {
        self.connection
            .flush()
            .context("the compositor's connection for input ended")
    }
    pub(super) fn keys(&self, events: &[(u16, bool)]) -> Result<()> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        for &(code, down) in events {
            self.keyboard
                .key(self.time(), u32::from(code), u32::from(down));
            held.down.retain(|key| *key != code);
            if down {
                held.down.push(code);
                match code {
                    58 => held.caps ^= true,
                    69 => held.num ^= true,
                    _ => {}
                }
            }
            if code == 69 || MODIFIERS.iter().any(|(key, _)| *key == code) {
                let depressed = MODIFIERS
                    .iter()
                    .filter(|(key, _)| held.down.contains(key))
                    .fold(0, |mask, (_, bit)| mask | bit);
                let locked = if held.caps { 2 } else { 0 } | if held.num { 16 } else { 0 };
                self.keyboard.modifiers(depressed, 0, locked, 0);
            }
        }
        self.send()
    }
    pub(super) fn absolute(&self, x: u32, y: u32) -> Result<()> {
        self.pointer
            .motion_absolute(self.time(), x, y, 65535, 65535);
        self.pointer.frame();
        self.send()
    }
    /// Mouse events as an evdev mouse would report them.
    pub(super) fn mouse(&self, events: &[Emit]) -> Result<()> {
        let time = self.time();
        let (mut dx, mut dy) = (0, 0);
        for &Emit(kind, code, value) in events {
            match (kind, code) {
                (EV_REL, 0) => dx += value,
                (EV_REL, 1) => dy += value,
                // High-resolution wheel steps: a notch is 15 units, and up is negative.
                (EV_REL, 11 | 12) => {
                    let (axis, value) = if code == 11 {
                        (Axis::VerticalScroll, -value)
                    } else {
                        (Axis::HorizontalScroll, value)
                    };
                    self.pointer.axis_source(AxisSource::Wheel);
                    self.pointer.axis_discrete(
                        time,
                        axis,
                        f64::from(value) * 15. / 120.,
                        value / 120,
                    );
                }
                (EV_KEY, button) => {
                    let state = if value != 0 {
                        ButtonState::Pressed
                    } else {
                        ButtonState::Released
                    };
                    self.pointer.button(time, u32::from(button), state);
                }
                (EV_SYN, _) => {
                    if dx != 0 || dy != 0 {
                        self.pointer.motion(time, f64::from(dx), f64::from(dy));
                        (dx, dy) = (0, 0);
                    }
                    self.pointer.frame();
                }
                _ => {}
            }
        }
        self.send()
    }
}
impl Drop for Virtual {
    fn drop(&mut self) {
        self.pointer.destroy();
        self.keyboard.destroy();
        let _ = self.connection.flush();
    }
}
