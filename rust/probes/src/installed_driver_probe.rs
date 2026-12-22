//! Whether input sent through the installed gamepad driver arrives in other programs.
//!
//! `installed_driver_probe [--gamepad SETTING] [--xinput] [--restart]` opens the host's own input
//! injector, which plugs in the virtual keyboard, mouse, touchpad and one controller, and reads
//! what they send back as any program would: raw input, with the device each event came from. It
//! exits with 0 once all four arrived through their virtual device; with `--xinput` the
//! controller must show up there too.
//!
//! With `--restart` it then prints `READY` and waits for a line on its standard input, before
//! which the caller ends the driver's process. From then on every key and mouse move must still
//! arrive (injected, while the devices are gone), all four must come back through the restarted
//! driver, and the controller must be a new one with no old one left beside it.
//!
//! It must run in the signed-in console session, where Windows delivers the input of virtual
//! devices, as an administrator and beside the host's DLLs. It presses F13, moves the mouse and
//! puts a finger on the touchpad, so never run it on a PC in use.
//! `rust/release/driver_update.py` runs it on a GitHub runner.
use anyhow::{Context, Result, bail, ensure};
use butterpollo_input_policy::input::{Contact, Input, MAX_CONTACTS};
use butterpollo_win_io::{input::Injector, process::is_console_session_for_virtual_hid_quiet};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::BufRead,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::HumanInterfaceDevice::{
            HIDP_STATUS_SUCCESS, HidP_GetUsageValue, HidP_GetUsages, HidP_Input,
            HidP_MaxUsageListLength, PHIDP_PREPARSED_DATA,
        },
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32},
        UI::{Input::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

/// F13: no keyboard has it and no program on a fresh Windows uses it.
const KEY: u16 = 0x7C;
/// A mouse move of its own length, told apart from the host's cursor wake.
const STEP: i16 = 3;
/// Moonlight's A button, which is button 1 of the virtual controller and XInput's 0x1000.
const BUTTON_A: u32 = 0x1000;
const PAGE_DESKTOP: u16 = 0x01;
const PAGE_BUTTON: u16 = 0x09;
const PAGE_DIGITIZER: u16 = 0x0D;
const USAGE_GAMEPAD: u16 = 0x05;
const USAGE_TOUCHPAD: u16 = 0x05;
const USAGE_TIP: u16 = 0x42;
/// How long one event may take to arrive.
const ARRIVAL: Duration = Duration::from_secs(1);
/// How long a virtual device may take to be plugged in and take over.
const PLUG: Duration = Duration::from_secs(30);
/// How long the restarted driver may take: the host opens the keyboard and mouse again every
/// five seconds, for a minute.
const RETURN: Duration = Duration::from_secs(90);

/// The device an event came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    /// SendInput, which has no device.
    Injected,
    Keyboard,
    Mouse,
    Touchpad,
    /// A gamepad, with its raw input handle: a new one for each device plugged in.
    Controller(isize),
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    KeyDown,
    KeyUp,
    Moved,
    /// A controller's report, and whether its first button is down.
    Pad(bool),
    /// A touchpad's report: a finger's place on it while one touches.
    Finger(Option<u32>),
}

static SEEN: Mutex<Vec<(Source, Event)>> = Mutex::new(Vec::new());

/// A device's name, or None for injected input and a device that is gone.
fn device_name(device: HANDLE) -> Option<String> {
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the name's length in characters.
    unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICENAME, None, &mut size) };
    let mut buffer = vec![0u16; size as usize + 1];
    // SAFETY: the buffer holds more than `size` characters.
    let read = unsafe {
        GetRawInputDeviceInfoW(
            Some(device),
            RIDI_DEVICENAME,
            Some(buffer.as_mut_ptr().cast()),
            &mut size,
        )
    };
    (read != u32::MAX).then(|| {
        String::from_utf16_lossy(&buffer[..(read as usize).min(buffer.len())])
            .trim_end_matches('\0')
            .to_ascii_uppercase()
    })
}

/// The device behind a keyboard's or mouse's event.
fn source(device: HANDLE) -> Source {
    if device.is_invalid() || device.0.is_null() {
        return Source::Injected;
    }
    match device_name(device) {
        Some(name) if name.contains("VID_1209&PID_52B3") => Source::Keyboard,
        Some(name) if name.contains("VID_1209&PID_52B1") => Source::Mouse,
        _ => Source::Other,
    }
}

/// The HID report layout of a device, as Windows gives it to programs.
fn layout(device: HANDLE) -> Option<Vec<u64>> {
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the size in bytes.
    unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_PREPARSEDDATA, None, &mut size) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: the buffer holds at least `size` bytes.
    let read = unsafe {
        GetRawInputDeviceInfoW(
            Some(device),
            RIDI_PREPARSEDDATA,
            Some(data.as_mut_ptr().cast()),
            &mut size,
        )
    };
    (read != u32::MAX && read != 0).then_some(data)
}

/// What a HID device is: (usage page, usage).
fn kind(device: HANDLE) -> Option<(u16, u16)> {
    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = info.cbSize;
    // SAFETY: the buffer is a RID_DEVICE_INFO of the size given.
    let read = unsafe {
        GetRawInputDeviceInfoW(
            Some(device),
            RIDI_DEVICEINFO,
            Some((&mut info as *mut RID_DEVICE_INFO).cast()),
            &mut size,
        )
    };
    if read == u32::MAX || info.dwType != RIM_TYPEHID {
        return None;
    }
    // SAFETY: a HID device's information holds the `hid` member.
    let hid = unsafe { info.Anonymous.hid };
    Some((hid.usUsagePage, hid.usUsage))
}

/// The usages of `page` that are on in a report.
fn usages(layout: &[u64], report: &mut [u8], page: u16) -> Vec<u16> {
    let layout = PHIDP_PREPARSED_DATA(layout.as_ptr() as isize);
    // SAFETY: `layout` points at the device's own preparsed data, alive for the call.
    let mut count = unsafe { HidP_MaxUsageListLength(HidP_Input, Some(page), layout) };
    let mut list = vec![0u16; count as usize];
    // SAFETY: the list holds `count` usages, and the report is the device's own.
    let status = unsafe {
        HidP_GetUsages(
            HidP_Input,
            page,
            None,
            list.as_mut_ptr(),
            &mut count,
            layout,
            report,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return Vec::new();
    }
    list.truncate(count as usize);
    list
}

/// The horizontal place of a report's first finger.
fn finger_x(layout: &[u64], report: &[u8]) -> Option<u32> {
    let layout = PHIDP_PREPARSED_DATA(layout.as_ptr() as isize);
    let mut value = 0;
    // SAFETY: `layout` points at the device's own preparsed data, alive for the call, and the
    // report is the device's own.
    let status = unsafe {
        HidP_GetUsageValue(
            HidP_Input,
            PAGE_DESKTOP,
            None,
            0x30,
            &mut value,
            layout,
            report,
        )
    };
    (status == HIDP_STATUS_SUCCESS).then_some(value)
}

/// The events in one WM_INPUT.
fn read(input: HRAWINPUT) -> Vec<(Source, Event)> {
    let header = size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the size in bytes.
    unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, header) };
    if (size as usize) < size_of::<RAWINPUTHEADER>() {
        return Vec::new();
    }
    // At least a whole RAWINPUT, which a keyboard's data is shorter than.
    let mut data = vec![0u64; (size as usize).max(size_of::<RAWINPUT>()).div_ceil(8)];
    // SAFETY: the buffer holds at least `size` bytes and is aligned for RAWINPUT.
    let read = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some(data.as_mut_ptr().cast()),
            &mut size,
            header,
        )
    };
    if read == u32::MAX {
        return Vec::new();
    }
    let raw = data.as_ptr().cast::<RAWINPUT>();
    // SAFETY: the buffer holds a whole RAWINPUT, whose header Windows filled in.
    let header = unsafe { (*raw).header };
    match RID_DEVICE_INFO_TYPE(header.dwType) {
        RIM_TYPEKEYBOARD => {
            // SAFETY: a keyboard's raw input holds RAWKEYBOARD.
            let key = unsafe { (*raw).data.keyboard };
            if key.VKey != KEY {
                return Vec::new();
            }
            let up = u32::from(key.Flags) & RI_KEY_BREAK != 0;
            let event = if up { Event::KeyUp } else { Event::KeyDown };
            vec![(source(header.hDevice), event)]
        }
        RIM_TYPEMOUSE => {
            // SAFETY: a mouse's raw input holds RAWMOUSE.
            let mouse = unsafe { (*raw).data.mouse };
            if (mouse.lLastX, mouse.lLastY) != (i32::from(STEP), 0) {
                return Vec::new();
            }
            vec![(source(header.hDevice), Event::Moved)]
        }
        RIM_TYPEHID => {
            let Some(kind) = kind(header.hDevice) else {
                return Vec::new();
            };
            let Some(layout) = layout(header.hDevice) else {
                return Vec::new();
            };
            // SAFETY: a HID device's raw input holds RAWHID, `dwCount` reports of `dwSizeHid`
            // bytes from `bRawData` on.
            let (length, reports) = unsafe {
                let hid = &raw const (*raw).data.hid;
                ((*hid).dwSizeHid as usize, &raw const (*hid).bRawData)
            };
            let start = reports as usize - data.as_ptr() as usize;
            // SAFETY: the buffer's own bytes, all initialized.
            let bytes = unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), size_of_val(&data[..]))
            };
            let end = (size as usize).min(bytes.len());
            if length == 0 || start >= end {
                return Vec::new();
            }
            bytes[start..end]
                .chunks_exact(length)
                .filter_map(|report| {
                    let mut report = report.to_vec();
                    match kind {
                        (PAGE_DESKTOP, USAGE_GAMEPAD) => Some((
                            Source::Controller(header.hDevice.0 as isize),
                            Event::Pad(usages(&layout, &mut report, PAGE_BUTTON).contains(&1)),
                        )),
                        (PAGE_DIGITIZER, USAGE_TOUCHPAD) => {
                            let touching =
                                usages(&layout, &mut report, PAGE_DIGITIZER).contains(&USAGE_TIP);
                            let place = touching.then(|| finger_x(&layout, &report)).flatten();
                            Some((Source::Touchpad, Event::Finger(place)))
                        }
                        _ => None,
                    }
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_INPUT {
        let events = read(HRAWINPUT(lparam.0 as _));
        SEEN.lock().unwrap().extend(events);
    }
    // SAFETY: the default procedure for the probe's own window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Opens the hidden window that takes raw input in the background and runs it until the
/// process ends.
fn listen(ready: &mpsc::Sender<windows::core::Result<()>>) {
    let open = || -> windows::core::Result<()> {
        // SAFETY: the window class, window and raw input registration are the probe's own and
        // live until the process ends.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("RubylightInstalledDriverProbe"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("RubylightInstalledDriverProbe"),
                PCWSTR::null(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            )?;
            let devices = [
                (PAGE_DESKTOP, 0x02),
                (PAGE_DESKTOP, 0x06),
                (PAGE_DESKTOP, USAGE_GAMEPAD),
                (PAGE_DIGITIZER, USAGE_TOUCHPAD),
            ]
            .map(|(page, usage)| RAWINPUTDEVICE {
                usUsagePage: page,
                usUsage: usage,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            });
            RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32)
        }
    };
    let opened = open();
    let failed = opened.is_err();
    if ready.send(opened).is_err() || failed {
        return;
    }
    let mut message = MSG::default();
    // SAFETY: the message is the live local, for this thread's own window.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        // SAFETY: as above.
        unsafe { DispatchMessageW(&message) };
    }
}

/// The raw input handles of the gamepads Windows lists now.
fn gamepads() -> Result<BTreeSet<isize>> {
    let entry = size_of::<RAWINPUTDEVICELIST>() as u32;
    let mut count = 0u32;
    // SAFETY: a null list asks for the number of devices.
    unsafe { GetRawInputDeviceList(None, &mut count, entry) };
    // A device can join between the calls.
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize + 8];
    count = list.len() as u32;
    // SAFETY: the list holds `count` entries of the size given.
    let read = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, entry) };
    ensure!(read != u32::MAX, "Windows did not list its input devices");
    Ok(list[..read as usize]
        .iter()
        .filter(|device| kind(device.hDevice) == Some((PAGE_DESKTOP, USAGE_GAMEPAD)))
        .map(|device| device.hDevice.0 as isize)
        .collect())
}

/// XInput's buttons, by controller index.
struct XInput(libloading::Library);
impl XInput {
    fn open() -> Result<Self> {
        // SAFETY: the system's own library, loaded only from System32.
        let library = unsafe {
            libloading::os::windows::Library::load_with_flags(
                "xinput1_4.dll",
                LOAD_LIBRARY_SEARCH_SYSTEM32.0,
            )
        }?;
        Ok(Self(library.into()))
    }
    fn buttons(&self) -> Result<Vec<(u32, u16)>> {
        type GetState = unsafe extern "system" fn(u32, *mut [u32; 4]) -> u32;
        // SAFETY: the signature matches XInputGetState: [u32; 4] has XINPUT_STATE's 16-byte
        // size and 4-byte alignment, and the library outlives the symbol.
        let get: libloading::Symbol<GetState> = unsafe { self.0.get(b"XInputGetState\0") }?;
        Ok((0..4)
            .filter_map(|index| {
                let mut state = [0u32; 4];
                // SAFETY: the index is in XInput's range and the output holds an XINPUT_STATE.
                // Its second member starts with the 16 buttons.
                (unsafe { get(index, &mut state) } == 0).then(|| (index, state[1] as u16))
            })
            .collect())
    }
}

fn pad(buttons: u32) -> Input {
    Input::Controller {
        id: 0,
        active: 1,
        buttons,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    }
}

fn finger(event: u8, x: f32) -> Input {
    let mut contacts = [Contact {
        event: 0,
        id: 0,
        x: 0.0,
        y: 0.0,
    }; MAX_CONTACTS];
    contacts[0] = Contact {
        event,
        id: 1,
        x,
        y: 0.5,
    };
    Input::Touchpad {
        frame: true,
        buttons: 0,
        width_mm: 100,
        height_mm: 60,
        contacts,
        contacts_len: 1,
    }
}

struct Probe {
    injector: Injector,
}
impl Probe {
    fn send(&mut self, input: &Input) -> Result<()> {
        self.injector.apply(input)
    }
    /// Keeps the injector going as the host's control loop does, until `found` sees what it
    /// waits for in the events after `mark`, or `limit` passes.
    fn wait<T>(
        &mut self,
        mark: usize,
        limit: Duration,
        found: impl Fn(&[(Source, Event)]) -> Option<T>,
    ) -> Result<Option<T>> {
        let end = Instant::now() + limit;
        loop {
            self.injector.refresh()?;
            if let Some(found) = found(&SEEN.lock().unwrap()[mark..]) {
                return Ok(Some(found));
            }
            if Instant::now() >= end {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    /// Sends one event through `device` and says where it came from, None if it never arrived.
    fn try_once(&mut self, device: Device) -> Result<Option<Source>> {
        let mark = SEEN.lock().unwrap().len();
        let from = |wanted: Event| {
            move |seen: &[(Source, Event)]| {
                seen.iter()
                    .find(|(_, event)| *event == wanted)
                    .map(|(source, _)| *source)
            }
        };
        match device {
            Device::Keyboard => {
                let key = |down| Input::Keyboard {
                    key: KEY,
                    modifiers: 0,
                    flags: 0,
                    down,
                };
                self.send(&key(true))?;
                let pressed = self.wait(mark, ARRIVAL, from(Event::KeyDown))?;
                self.send(&key(false))?;
                let released = self.wait(mark, ARRIVAL, from(Event::KeyUp))?;
                if pressed.is_some() && released.is_none() {
                    println!("the key stayed down");
                    return Ok(None);
                }
                Ok(pressed)
            }
            Device::Mouse => {
                self.send(&Input::Relative { x: STEP, y: 0 })?;
                self.wait(mark, ARRIVAL, from(Event::Moved))
            }
            Device::Controller => {
                self.send(&pad(BUTTON_A))?;
                let pressed = self.wait(mark, ARRIVAL, from(Event::Pad(true)))?;
                let mark = SEEN.lock().unwrap().len();
                self.send(&pad(0))?;
                let released = self.wait(mark, ARRIVAL, from(Event::Pad(false)))?;
                Ok(pressed.filter(|_| released.is_some()))
            }
            Device::Touchpad => {
                // A finger that moves from a quarter to three quarters of the surface.
                let place = |seen: &[(Source, Event)]| {
                    seen.iter().rev().find_map(|(_, event)| match event {
                        Event::Finger(place) => *place,
                        _ => None,
                    })
                };
                self.send(&finger(1, 0.25))?;
                let first = self.wait(mark, ARRIVAL, place)?;
                self.send(&finger(3, 0.75))?;
                let moved = match first {
                    Some(first) => self.wait(mark, ARRIVAL, |seen| {
                        place(seen).filter(|x| *x > first + first / 2)
                    })?,
                    None => None,
                };
                let mark = SEEN.lock().unwrap().len();
                self.send(&finger(2, 0.75))?;
                let lifted = self.wait(mark, ARRIVAL, from(Event::Finger(None)))?;
                Ok(moved.and(lifted))
            }
        }
    }
    /// Sends events through `device` until one arrives from its virtual device.
    fn settle(&mut self, device: Device, limit: Duration) -> Result<Source> {
        let started = Instant::now();
        let mut routes = BTreeMap::<Option<Source>, usize>::new();
        while started.elapsed() < limit {
            let from = self.try_once(device)?;
            if let Some(from) = from.filter(|from| device.is(*from)) {
                println!(
                    "{device:?}: arrives from its virtual device after {} ms",
                    started.elapsed().as_millis()
                );
                return Ok(from);
            }
            *routes.entry(from).or_default() += 1;
            // A device that is still being plugged in.
            self.wait(0, Duration::from_millis(50), |_| None::<()>)?;
        }
        bail!(
            "{device:?}: nothing arrived from its virtual device in {} s; events came from {routes:?}",
            limit.as_secs()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Device {
    Keyboard,
    Mouse,
    Controller,
    Touchpad,
}
impl Device {
    const ALL: [Self; 4] = [
        Self::Keyboard,
        Self::Mouse,
        Self::Controller,
        Self::Touchpad,
    ];
    fn is(self, source: Source) -> bool {
        match self {
            Self::Keyboard => source == Source::Keyboard,
            Self::Mouse => source == Source::Mouse,
            Self::Controller => matches!(source, Source::Controller(_)),
            Self::Touchpad => source == Source::Touchpad,
        }
    }
}

/// The controller as XInput sees it: pressed and released again on one index.
fn check_xinput(probe: &mut Probe) -> Result<()> {
    let xinput = XInput::open().context("xinput1_4.dll")?;
    let mut waiting = |down: bool| -> Result<()> {
        let buttons = if down { BUTTON_A } else { 0 };
        probe.send(&pad(buttons))?;
        let end = Instant::now() + PLUG;
        loop {
            probe.injector.refresh()?;
            let seen = xinput.buttons()?;
            if seen
                .iter()
                .any(|(_, now)| u32::from(*now) & BUTTON_A == buttons)
            {
                println!("XInput: button down {down}, controllers {seen:?}");
                return Ok(());
            }
            ensure!(
                Instant::now() < end,
                "XInput did not show the button as down {down}; its controllers: {seen:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    waiting(true)?;
    waiting(false)
}

/// The driver's process ends while all four devices are in use.
fn check_restart(probe: &mut Probe, before: Source) -> Result<()> {
    let (sender, gone) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = sender.send(std::io::stdin().lock().read_line(&mut line).map(|_| line));
    });
    println!("READY");
    // In use until the last moment: the mouse moves while the caller ends the process.
    let line = loop {
        match gone.recv_timeout(Duration::from_millis(20)) {
            Ok(line) => break line?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                probe.send(&Input::Relative { x: 1, y: 0 })?;
                probe.injector.refresh()?;
            }
            Err(error) => return Err(error.into()),
        }
    };
    ensure!(line.trim() == "GONE", "the driver's process was not ended");
    let started = Instant::now();
    let mut back = BTreeMap::<&str, u128>::new();
    let mut injected = BTreeSet::new();
    let mut lost = Vec::new();
    let mut controller = None;
    while back.len() < Device::ALL.len() {
        ensure!(
            started.elapsed() < RETURN,
            "after {} s only {back:?} came back; injected meanwhile: {injected:?}",
            RETURN.as_secs()
        );
        for device in Device::ALL {
            let from = probe.try_once(device)?;
            let name = match device {
                Device::Keyboard => "keyboard",
                Device::Mouse => "mouse",
                Device::Controller => "controller",
                Device::Touchpad => "touchpad",
            };
            let at = started.elapsed().as_millis();
            match from {
                Some(from) if device.is(from) => {
                    if device == Device::Controller {
                        controller = Some(from);
                    }
                    back.entry(name).or_insert(at);
                }
                Some(_) => {
                    if injected.insert(name) {
                        println!("{name}: injected {at} ms after the driver's process ended");
                    }
                }
                // The controller and the touchpad have nothing to fall back to.
                None if matches!(device, Device::Keyboard | Device::Mouse) => {
                    lost.push((name, at));
                }
                None => {}
            }
        }
    }
    println!("back after the driver's process ended, in ms: {back:?}");
    ensure!(
        lost.is_empty(),
        "keyboard or mouse input was lost, at ms: {lost:?}"
    );
    ensure!(
        injected.len() == 2,
        "the keyboard and mouse never fell back ({injected:?}): the driver's process did not end"
    );
    ensure!(
        controller.is_some_and(|now| now != before),
        "the controller was not replaced: {before:?}, now {controller:?}"
    );
    Ok(())
}

fn run(gamepad: &str, restart: bool, xinput: bool) -> Result<()> {
    ensure!(
        is_console_session_for_virtual_hid_quiet(),
        "this session is not the console session, where Windows delivers virtual devices' input"
    );
    let earlier = gamepads()?;
    ensure!(
        earlier.is_empty(),
        "{} gamepads are already connected",
        earlier.len()
    );
    let (ready, opened) = mpsc::channel();
    std::thread::spawn(move || listen(&ready));
    opened.recv()?.context("opening the raw input window")?;
    let mut probe = Probe {
        injector: Injector::new("", gamepad)?,
    };
    probe.send(&Input::Arrival {
        id: 0,
        kind: 1,
        capabilities: 0,
        buttons: 0,
    })?;
    probe.send(&pad(0))?;
    let mut controller = Source::Other;
    for device in Device::ALL {
        let from = probe.settle(device, PLUG)?;
        if device == Device::Controller {
            controller = from;
        }
    }
    if xinput {
        check_xinput(&mut probe)?;
    }
    if restart {
        check_restart(&mut probe, controller)?;
        let now = gamepads()?;
        ensure!(now.len() == 1, "{} gamepads instead of one", now.len());
    }
    drop(probe);
    let end = Instant::now() + Duration::from_secs(10);
    while !gamepads()?.is_empty() {
        ensure!(Instant::now() < end, "the controller stayed plugged in");
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("PASSED");
    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let mut gamepad = "vhf_xbox".to_owned();
    let (mut restart, mut xinput) = (false, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.len()) {
            ("--restart", _) => restart = true,
            ("--xinput", _) => xinput = true,
            ("--gamepad", 1..) => gamepad = args.next().unwrap_or_default(),
            _ => {
                eprintln!(
                    "usage: installed_driver_probe [--gamepad SETTING] [--xinput] [--restart]"
                );
                std::process::exit(2);
            }
        }
    }
    if let Err(error) = run(&gamepad, restart, xinput) {
        println!("FAILED: {error:#}");
        std::process::exit(1);
    }
}
