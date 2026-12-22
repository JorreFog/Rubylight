//! The input records and constants the shared event code builds, with their Windows names.
#![allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VIRTUAL_KEY(pub(super) u16);

macro_rules! flags {
    ($name:ident) => {
        #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
        pub(super) struct $name(pub(super) u32);
        impl std::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }
        }
        impl std::ops::BitAnd for $name {
            type Output = Self;
            fn bitand(self, other: Self) -> Self {
                Self(self.0 & other.0)
            }
        }
        impl std::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, other: Self) {
                self.0 |= other.0;
            }
        }
    };
}
#[cfg(test)]
impl KEYBD_EVENT_FLAGS {
    pub(super) fn contains(self, other: Self) -> bool {
        self & other == other
    }
}
flags!(KEYBD_EVENT_FLAGS);
flags!(MOUSE_EVENT_FLAGS);

pub(super) const KEYEVENTF_EXTENDEDKEY: KEYBD_EVENT_FLAGS = KEYBD_EVENT_FLAGS(1);
pub(super) const KEYEVENTF_KEYUP: KEYBD_EVENT_FLAGS = KEYBD_EVENT_FLAGS(2);
pub(super) const KEYEVENTF_UNICODE: KEYBD_EVENT_FLAGS = KEYBD_EVENT_FLAGS(4);
pub(super) const KEYEVENTF_SCANCODE: KEYBD_EVENT_FLAGS = KEYBD_EVENT_FLAGS(8);

pub(super) const MOUSEEVENTF_MOVE: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x1);
pub(super) const MOUSEEVENTF_LEFTDOWN: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x2);
pub(super) const MOUSEEVENTF_LEFTUP: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x4);
pub(super) const MOUSEEVENTF_RIGHTDOWN: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x8);
pub(super) const MOUSEEVENTF_RIGHTUP: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x10);
pub(super) const MOUSEEVENTF_MIDDLEDOWN: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x20);
pub(super) const MOUSEEVENTF_MIDDLEUP: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x40);
pub(super) const MOUSEEVENTF_XDOWN: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x80);
pub(super) const MOUSEEVENTF_XUP: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x100);
pub(super) const MOUSEEVENTF_WHEEL: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x800);
pub(super) const MOUSEEVENTF_HWHEEL: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x1000);
pub(super) const MOUSEEVENTF_VIRTUALDESK: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x4000);
pub(super) const MOUSEEVENTF_ABSOLUTE: MOUSE_EVENT_FLAGS = MOUSE_EVENT_FLAGS(0x8000);

#[derive(Clone, Copy, Default)]
pub(super) struct KEYBDINPUT {
    pub(super) wVk: VIRTUAL_KEY,
    pub(super) wScan: u16,
    pub(super) dwFlags: KEYBD_EVENT_FLAGS,
    #[allow(dead_code)]
    pub(super) time: u32,
}
#[derive(Clone, Copy, Default)]
pub(super) struct MOUSEINPUT {
    pub(super) dx: i32,
    pub(super) dy: i32,
    pub(super) mouseData: u32,
    pub(super) dwFlags: MOUSE_EVENT_FLAGS,
    #[allow(dead_code)]
    pub(super) time: u32,
}
#[derive(Clone, Copy)]
pub(super) union INPUT_0 {
    pub(super) mi: MOUSEINPUT,
    pub(super) ki: KEYBDINPUT,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct INPUT_TYPE(u32);
pub(super) const INPUT_MOUSE: INPUT_TYPE = INPUT_TYPE(0);
pub(super) const INPUT_KEYBOARD: INPUT_TYPE = INPUT_TYPE(1);
#[derive(Clone, Copy)]
pub(super) struct INPUT {
    pub(super) r#type: INPUT_TYPE,
    pub(super) Anonymous: INPUT_0,
}
/// Only [`super::keyboard_mouse`]'s own `inject` uses these; here [`super::device::inject`]
/// takes its place.
#[allow(non_snake_case, dead_code)]
pub(super) unsafe fn SendInput(inputs: &[INPUT], _size: i32) -> u32 {
    super::device::inject(inputs) as u32
}
pub(super) const MAPVK_VK_TO_VSC: u32 = 0;
/// The set-1 scan code of a virtual key on a US keyboard, 0 for none.
#[allow(non_snake_case)]
pub(super) unsafe fn MapVirtualKeyW(key: u32, _kind: u32) -> u32 {
    crate::keylayout::SCANCODES
        .get(key as usize)
        .copied()
        .map_or(0, u32::from)
}
