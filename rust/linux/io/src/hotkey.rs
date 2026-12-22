//! A global hotkey, seen by the evdev monitor whatever window has the focus.
use crate::local_input::{RawInputPacket, RawInputSubscription, subscribe_raw_input};
use anyhow::Result;
use std::sync::Mutex;

pub struct Hotkey {
    _subscription: RawInputSubscription,
}

const ALT: u32 = 1;
const CONTROL: u32 = 2;
const SHIFT: u32 = 4;
const WIN: u32 = 8;

fn modifier(vkey: u16) -> u32 {
    match vkey {
        0x10 | 0xa0 | 0xa1 => SHIFT,
        0x11 | 0xa2 | 0xa3 => CONTROL,
        0x12 | 0xa4 | 0xa5 => ALT,
        0x5b | 0x5c => WIN,
        _ => 0,
    }
}

/// Whether this key event completes `key` with exactly `wanted` held.
fn step(held: &mut Vec<u16>, vkey: u16, up: bool, key: u32, wanted: u32) -> bool {
    if up {
        held.retain(|k| *k != vkey);
        return false;
    }
    let repeated = held.contains(&vkey);
    if !repeated {
        held.push(vkey);
    }
    let modifiers = held.iter().fold(0, |all, k| all | modifier(*k));
    !repeated && u32::from(vkey) == key && modifiers == wanted & 15
}

impl Hotkey {
    /// Calls `pressed` on each press of `key` (a virtual-key code) with `modifiers` (MOD_* bits)
    /// held, until dropped.
    pub fn register(key: u32, modifiers: u32, pressed: impl Fn() + Send + 'static) -> Result<Self> {
        let state = Mutex::new((Vec::new(), pressed));
        Ok(Self {
            _subscription: subscribe_raw_input(move |packet| {
                if let RawInputPacket::Keyboard { vkey, flags, .. } = packet {
                    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                    if step(&mut state.0, vkey, flags & 1 != 0, key, modifiers) {
                        (state.1)();
                    }
                }
            })?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_exact_chord_fires_once() {
        let mut held = Vec::new();
        assert!(!step(&mut held, 0xa2, false, 0x78, CONTROL | ALT));
        assert!(!step(&mut held, 0x78, false, 0x78, CONTROL | ALT));
        step(&mut held, 0x78, true, 0x78, CONTROL | ALT);
        assert!(!step(&mut held, 0xa4, false, 0x78, CONTROL | ALT));
        assert!(step(&mut held, 0x78, false, 0x78, CONTROL | ALT));
        assert!(!step(&mut held, 0x78, false, 0x78, CONTROL | ALT));
    }
}
