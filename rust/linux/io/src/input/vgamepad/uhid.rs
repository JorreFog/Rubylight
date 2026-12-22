//! HID devices through `/dev/uhid` (`linux/uhid.h`).
use rubylight_vgamepad_proto::profiles::ProfileDefinition;
use std::{
    fs::{File, OpenOptions},
    io::{Error, ErrorKind, Read, Result, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
};

const DESTROY: u32 = 1;
const OPEN: u32 = 4;
const OUTPUT: u32 = 6;
const GET_REPORT: u32 = 9;
const GET_REPORT_REPLY: u32 = 10;
const CREATE2: u32 = 11;
const INPUT2: u32 = 12;
const SET_REPORT: u32 = 13;
const SET_REPORT_REPLY: u32 = 14;
const TYPE_OUTPUT: u8 = 1;
const TYPE_INPUT: u8 = 2;
const DATA_MAX: usize = 4096;
/// The largest event, a creation: the type and its fields before and with the descriptor.
const EVENT_MAX: usize = 4 + 128 + 64 + 64 + 2 + 2 + 4 * 4 + DATA_MAX;

pub(super) fn open() -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uhid")
}
pub(super) fn available() -> bool {
    use std::ffi::CStr;
    const PATH: &CStr = c"/dev/uhid";
    // SAFETY: the path is terminated.
    unsafe { libc::access(PATH.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

pub(super) enum Request {
    Opened,
    Output {
        data: Vec<u8>,
    },
    Get {
        id: u32,
        report: u8,
        input: bool,
    },
    Set {
        id: u32,
        report: u8,
        output: bool,
        data: Vec<u8>,
    },
}

pub(super) struct Device {
    file: File,
}
/// The bus, name and unique string of a profile's device on the slot.
fn identity(definition: &ProfileDefinition, slot: u32) -> (u16, &'static str, String) {
    use rubylight_vgamepad_proto::protocol::Profile;
    let name = match definition.id {
        Profile::DualShock4 => "Sony Interactive Entertainment Wireless Controller",
        Profile::DualSense => "Sony Interactive Entertainment DualSense Wireless Controller",
        Profile::SwitchPro => "Nintendo Co., Ltd. Pro Controller",
        Profile::SwitchJoyConLeft => "Joy-Con (L)",
        Profile::SwitchJoyConRight => "Joy-Con (R)",
        Profile::SteamController => "Valve Software Steam Controller",
        _ => "Rubylight Controller",
    };
    // Joy-Cons only exist on Bluetooth.
    let bus = match definition.id {
        Profile::SwitchJoyConLeft | Profile::SwitchJoyConRight => 5,
        _ => super::super::uinput::BUS_USB,
    };
    (bus, name, format!("rubylight-{slot}"))
}
/// `UHID_CREATE2` for the profile.
fn creation(definition: &ProfileDefinition, slot: u32) -> Vec<u8> {
    let (bus, name, unique) = identity(definition, slot);
    let mut event = Vec::with_capacity(EVENT_MAX);
    event.extend_from_slice(&CREATE2.to_ne_bytes());
    let mut text = |value: &str, size: usize| {
        let end = event.len() + size;
        event.extend_from_slice(&value.as_bytes()[..value.len().min(size - 1)]);
        event.resize(end, 0);
    };
    text(name, 128);
    text(&format!("rubylight/input{slot}"), 64);
    text(&unique, 64);
    event.extend_from_slice(&(definition.report_descriptor.len() as u16).to_ne_bytes());
    event.extend_from_slice(&bus.to_ne_bytes());
    for value in [
        definition.vendor_id,
        definition.product_id,
        definition.version_number,
        0,
    ] {
        event.extend_from_slice(&u32::from(value).to_ne_bytes());
    }
    event.extend_from_slice(definition.report_descriptor);
    event
}
/// What the kernel's event asks for.
fn request(event: &[u8]) -> Option<Request> {
    let number = |at: usize| Some(u32::from_ne_bytes(event.get(at..at + 4)?.try_into().ok()?));
    let short = |at: usize| Some(u16::from_ne_bytes(event.get(at..at + 2)?.try_into().ok()?));
    let data = |at: usize, size: u16| {
        let size = usize::from(size).min(DATA_MAX);
        Some(event.get(at..at + size)?.to_vec())
    };
    match number(0)? {
        OPEN => Some(Request::Opened),
        OUTPUT => Some(Request::Output {
            data: data(4, short(4 + DATA_MAX)?)?,
        }),
        GET_REPORT => Some(Request::Get {
            id: number(4)?,
            report: *event.get(8)?,
            input: *event.get(9)? == TYPE_INPUT,
        }),
        SET_REPORT => Some(Request::Set {
            id: number(4)?,
            report: *event.get(8)?,
            output: *event.get(9)? == TYPE_OUTPUT,
            data: data(12, short(10)?)?,
        }),
        _ => None,
    }
}
impl Device {
    pub(super) fn create(definition: &ProfileDefinition, slot: u32) -> Result<Self> {
        let device = Self { file: open()? };
        device.send(&creation(definition, slot))?;
        Ok(device)
    }
    pub(super) fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }
    fn send(&self, event: &[u8]) -> Result<()> {
        // The kernel fills what an event leaves out with zeros.
        let written = (&self.file).write(event)?;
        if written == event.len() {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::WriteZero,
                "uhid took part of an event",
            ))
        }
    }
    /// One input report, its id first.
    pub(super) fn input(&self, report: &[u8]) -> Result<()> {
        let mut event = [0u8; 6 + 128];
        let length = report.len().min(event.len() - 6);
        event[..4].copy_from_slice(&INPUT2.to_ne_bytes());
        event[4..6].copy_from_slice(&(length as u16).to_ne_bytes());
        event[6..6 + length].copy_from_slice(&report[..length]);
        self.send(&event[..6 + length])
    }
    /// Answers a report request; `None` says there is no such report.
    pub(super) fn reply(&self, id: u32, report: Option<&[u8]>) {
        let bytes = report.unwrap_or_default();
        let mut event = Vec::with_capacity(12 + bytes.len());
        event.extend_from_slice(&GET_REPORT_REPLY.to_ne_bytes());
        event.extend_from_slice(&id.to_ne_bytes());
        let error = if report.is_some() {
            0
        } else {
            libc::EIO as u16
        };
        event.extend_from_slice(&error.to_ne_bytes());
        event.extend_from_slice(&(bytes.len() as u16).to_ne_bytes());
        event.extend_from_slice(bytes);
        let _ = self.send(&event);
    }
    pub(super) fn acknowledge(&self, id: u32, accepted: bool) {
        let mut event = [0; 10];
        event[..4].copy_from_slice(&SET_REPORT_REPLY.to_ne_bytes());
        event[4..8].copy_from_slice(&id.to_ne_bytes());
        let error = if accepted { 0 } else { libc::EIO as u16 };
        event[8..].copy_from_slice(&error.to_ne_bytes());
        let _ = self.send(&event);
    }
    /// The next request, skipping events that need no answer.
    pub(super) fn read(&self) -> Option<Request> {
        let mut event = [0u8; EVENT_MAX];
        loop {
            match (&self.file).read(&mut event) {
                Ok(length) => {
                    if let Some(request) = request(&event[..length]) {
                        return Some(request);
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.send(&DESTROY.to_ne_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_vgamepad_proto::{profiles::find_profile, protocol::Profile};

    #[test]
    fn a_creation_has_the_kernels_layout() {
        let pad = find_profile(Profile::DualSense).unwrap();
        let event = creation(pad, 3);
        assert_eq!(event.len(), 280 + pad.report_descriptor.len());
        assert_eq!(event[..4], 11u32.to_ne_bytes());
        assert!(event[4..].starts_with(b"Sony"));
        assert!(event[196..].starts_with(b"rubylight-3\0"));
        assert_eq!(
            event[260..262],
            (pad.report_descriptor.len() as u16).to_ne_bytes()
        );
        assert_eq!(event[262..264], 3u16.to_ne_bytes());
        assert_eq!(event[264..268], 0x054cu32.to_ne_bytes());
        assert_eq!(event[268..272], 0x0ce6u32.to_ne_bytes());
        assert_eq!(&event[280..], pad.report_descriptor);
    }

    #[test]
    fn kernel_requests_are_read_at_their_offsets() {
        let mut output = vec![0; 4 + DATA_MAX + 3];
        output[..4].copy_from_slice(&OUTPUT.to_ne_bytes());
        output[4..7].copy_from_slice(&[5, 1, 2]);
        output[4 + DATA_MAX..6 + DATA_MAX].copy_from_slice(&3u16.to_ne_bytes());
        assert!(matches!(request(&output), Some(Request::Output { data }) if data == [5, 1, 2]));
        let mut get = vec![0; 12];
        get[..4].copy_from_slice(&GET_REPORT.to_ne_bytes());
        get[4..8].copy_from_slice(&7u32.to_ne_bytes());
        get[8] = 0x12;
        assert!(matches!(
            request(&get),
            Some(Request::Get {
                id: 7,
                report: 0x12,
                input: false
            })
        ));
        // A length beyond what arrived is no request.
        output[4 + DATA_MAX..6 + DATA_MAX].copy_from_slice(&u16::MAX.to_ne_bytes());
        output.truncate(4 + DATA_MAX + 2);
        assert!(
            matches!(request(&output), Some(Request::Output { data }) if data.len() == DATA_MAX)
        );
        assert!(request(&[4]).is_none());
    }
}
