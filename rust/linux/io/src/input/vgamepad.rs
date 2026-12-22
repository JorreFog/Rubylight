//! Virtual controllers in this process, answering the requests of the Windows gamepad driver.
//!
//! The reports, feature answers and feedback are the driver's own state machine
//! (`rubylight-vgamepad-proto`). PlayStation, Switch and Steam controllers are HID devices through
//! `/dev/uhid`, so the kernel's own drivers and Steam see real hardware. Xbox controllers have no
//! HID driver on Linux; they are the input devices `xpad` would make, through `/dev/uinput`.

mod evdev;
mod uhid;

use rubylight_vgamepad_proto::{
    lifecycle::{DeviceState, DriverStatus, PendingSubmit, SC26_TICK_MS},
    profiles,
    protocol::{
        BatteryStateRequest, ControllerIdRequest, CreateControllerRequest, InputStateRequest,
        MAX_CONTROLLERS, MotionStateRequest, Profile, SteamControllerAttributesRequest,
        TouchStateRequest,
    },
    report_pump::MAX_REPORT_BYTES,
};
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::Foundation::{
        ERROR_DEVICE_REMOVED, ERROR_INVALID_FUNCTION, ERROR_NO_MORE_ITEMS, ERROR_NOT_FOUND,
        ERROR_NOT_SUPPORTED, HANDLE, WIN32_ERROR,
    },
    core::{Error, Result},
};

const OWNER: usize = 1;
/// A Switch controller reports all the time, and its kernel driver paces its requests by that.
const SWITCH_PERIOD: Duration = Duration::from_millis(15);
/// Slots as the driver has them.
const SLOTS: usize = MAX_CONTROLLERS as usize;

enum Device {
    Hid(uhid::Device),
    Xbox(evdev::Pad),
}
impl Device {
    fn fd(&self) -> i32 {
        match self {
            Self::Hid(device) => device.fd(),
            Self::Xbox(pad) => pad.fd(),
        }
    }
}
struct Shared {
    state: Mutex<Box<DeviceState>>,
    devices: Mutex<[Option<Arc<Device>>; SLOTS]>,
    started: Instant,
    /// Tells the thread of a changed set of devices.
    wake: OwnedFd,
    /// Tells the gamepad thread of feedback.
    feedback: OwnedFd,
    stop: AtomicBool,
}
/// The driver's side of one client's controllers. They leave with it.
pub(super) struct Driver {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
fn event() -> std::io::Result<OwnedFd> {
    // SAFETY: eventfd takes no pointers, and the new descriptor is owned once.
    unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
fn set(event: &OwnedFd) {
    let one = 1u64;
    // SAFETY: eight live bytes are written; a full counter is a set event.
    unsafe { libc::write(event.as_raw_fd(), (&raw const one).cast(), 8) };
}
fn refused(status: DriverStatus) -> Error {
    let code: WIN32_ERROR = match status {
        DriverStatus::NoMoreEntries => ERROR_NO_MORE_ITEMS,
        DriverStatus::NotFound => ERROR_NOT_FOUND,
        DriverStatus::DeviceNotReady | DriverStatus::DevicePoweredOff => ERROR_DEVICE_REMOVED,
        DriverStatus::NotSupported => ERROR_INVALID_FUNCTION,
        _ => ERROR_NOT_SUPPORTED,
    };
    Error::new(code.to_hresult(), format!("virtual controller: {status:?}"))
}
fn failed(error: std::io::Error) -> Error {
    Error::from(error)
}
fn is_xbox(profile: Profile) -> bool {
    matches!(profile, Profile::XboxOne | Profile::XboxSeries)
}
/// Whether this user may make any virtual controller.
pub(super) fn available() -> bool {
    super::uinput::available() || uhid::available()
}
/// The profiles this user may make, as a bit for each.
fn available_profiles() -> u32 {
    let (uinput, uhid) = (super::uinput::available(), uhid::available());
    (1..=32)
        .filter_map(Profile::from_raw)
        .filter(|profile| profiles::find_profile(*profile).is_some())
        .filter(|profile| if is_xbox(*profile) { uinput } else { uhid })
        .fold(0, |mask, profile| mask | profile.bit())
}

/// Whether feedback of this slot waits to be collected.
fn waiting(state: &DeviceState, slot: u32) -> bool {
    state.slots.get(slot as usize).is_some_and(|slot| {
        slot.feedback_pending || !slot.haptic_queue.is_empty() || !slot.settings_queue.is_empty()
    })
}

impl Driver {
    pub(super) fn open() -> anyhow::Result<Self> {
        anyhow::ensure!(
            available(),
            "neither /dev/uinput nor /dev/uhid can be opened; load the uinput and uhid modules and let this user write to them (the package's udev rule does)"
        );
        let mut state = Box::new(DeviceState::new());
        state.powered = true;
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            devices: Mutex::default(),
            started: Instant::now(),
            wake: event()?,
            feedback: event()?,
            stop: AtomicBool::new(false),
        });
        let served = shared.clone();
        let thread = std::thread::Builder::new()
            .name("controllers".into())
            .spawn(move || {
                let _priority = crate::os_helpers::InputPriority::enter();
                served.serve();
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }
    /// Set while feedback waits for [`Self::control`] to collect it.
    pub(super) fn feedback_event(&self) -> HANDLE {
        HANDLE(self.shared.feedback.as_raw_fd())
    }
    pub(super) fn feedback_ready(&self, slot: u32) -> bool {
        waiting(&lock(&self.shared.state), slot)
    }
    /// Answers the Windows driver's request `function`.
    pub(super) fn control(&self, function: u32, data: &[u8], out: &mut [u8]) -> Result<usize> {
        let shared = &*self.shared;
        let malformed = || refused(DriverStatus::InvalidParameter);
        match function {
            0x800 => {
                let mut info = lock(&shared.state).fill_query_info();
                info.available_profiles = available_profiles();
                let bytes = info.to_bytes();
                out.get_mut(..bytes.len())
                    .ok_or_else(malformed)?
                    .copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            0x801 => {
                let request = CreateControllerRequest::from_bytes(data).ok_or_else(malformed)?;
                shared.create(&request, None).map(|()| 0)
            }
            0x802 => {
                let request = ControllerIdRequest::from_bytes(data).ok_or_else(malformed)?;
                shared.destroy(request.controller_id).map(|()| 0)
            }
            0x803 => {
                let request = InputStateRequest::from_bytes(data).ok_or_else(malformed)?;
                let mut state = lock(&shared.state);
                let next = state
                    .submit_input_state(OWNER, &request, shared.now(), true)
                    .map_err(refused)?
                    .0;
                if let Some(Device::Xbox(pad)) = shared.device(request.controller_id).as_deref() {
                    return pad.submit(&request).map_err(failed).map(|()| 0);
                }
                shared.flush(&mut state, next).map(|()| 0)
            }
            0x804 => {
                let request = ControllerIdRequest::from_bytes(data).ok_or_else(malformed)?;
                let event = lock(&shared.state)
                    .poll_feedback(OWNER, &request)
                    .map_err(refused)?
                    .to_bytes();
                out.get_mut(..event.len())
                    .ok_or_else(malformed)?
                    .copy_from_slice(&event);
                Ok(event.len())
            }
            0x805 => {
                let request = TouchStateRequest::from_bytes(data).ok_or_else(malformed)?;
                shared.update(|state, now| state.submit_touch_state(OWNER, &request, now))
            }
            0x806 => {
                let request = MotionStateRequest::from_bytes(data).ok_or_else(malformed)?;
                shared.update(|state, now| state.submit_motion_state(OWNER, &request, now, true))
            }
            0x807 => {
                let request = BatteryStateRequest::from_bytes(data).ok_or_else(malformed)?;
                shared.update(|state, now| state.submit_battery_state(OWNER, &request, now))
            }
            0x808 => {
                let request =
                    SteamControllerAttributesRequest::from_bytes(data).ok_or_else(malformed)?;
                match lock(&shared.state).set_sc_attributes(OWNER, &request) {
                    DriverStatus::Success => Ok(0),
                    status => Err(refused(status)),
                }
            }
            _ => Err(refused(DriverStatus::NotSupported)),
        }
    }
    /// Plugs an Xbox 360 controller, which the Windows driver leaves to ViGEmBus.
    pub(super) fn plug_xbox_360(&self, slot: u32) -> Result<()> {
        let mut request = CreateControllerRequest {
            controller_id: slot,
            requested_profile: Profile::XboxOne as u16,
            ..Default::default()
        };
        request.header = rubylight_vgamepad_proto::protocol::RequestHeader::new(
            CreateControllerRequest::WIRE_SIZE as u32,
        );
        self.shared.create(&request, Some(evdev::Model::Xbox360))
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        set(&self.shared.wake);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The devices leave with their descriptors.
        *lock(&self.shared.devices) = Default::default();
    }
}

impl Shared {
    fn now(&self) -> u64 {
        self.started.elapsed().as_micros() as u64
    }
    fn device(&self, slot: u32) -> Option<Arc<Device>> {
        lock(&self.devices).get(slot as usize)?.clone()
    }
    fn create(&self, request: &CreateControllerRequest, model: Option<evdev::Model>) -> Result<()> {
        let slot = request.controller_id;
        let mut state = lock(&self.state);
        let (definition, generation) = state
            .check_create_preflight(OWNER, request)
            .map_err(refused)?;
        state
            .begin_create(OWNER, request, generation, false)
            .map_err(refused)?;
        state.publish_vhf(slot, slot as usize + 1);
        // The kernel's driver asks for features as soon as the device exists.
        state.commit_start(slot, OWNER, true);
        let device = if is_xbox(definition.id) {
            evdev::Pad::create(model.unwrap_or(evdev::Model::of(definition.id)), slot)
                .map(Device::Xbox)
        } else {
            uhid::Device::create(definition, slot)
                .map(Device::Hid)
                .map_err(anyhow::Error::new)
        };
        match device {
            Ok(device) => {
                lock(&self.devices)[slot as usize] = Some(Arc::new(device));
                let _ = state.on_vhf_ready_for_next_report(slot, self.now());
                drop(state);
                set(&self.wake);
                Ok(())
            }
            Err(error) => {
                state.begin_destroy_owned(OWNER, slot);
                state.finish_destroy_owned(slot, OWNER);
                Err(Error::new(
                    ERROR_NOT_SUPPORTED.to_hresult(),
                    format!("{error:#}"),
                ))
            }
        }
    }
    fn destroy(&self, slot: u32) -> Result<()> {
        let mut state = lock(&self.state);
        state.begin_destroy_checked(OWNER, slot).map_err(refused)?;
        state.finish_destroy_owned(slot, OWNER);
        let device = lock(&self.devices)[slot as usize].take();
        drop(state);
        drop(device);
        set(&self.wake);
        Ok(())
    }
    fn update(
        &self,
        change: impl FnOnce(
            &mut DeviceState,
            u64,
        ) -> std::result::Result<Option<PendingSubmit>, DriverStatus>,
    ) -> Result<usize> {
        let mut state = lock(&self.state);
        let next = change(&mut state, self.now()).map_err(refused)?;
        self.flush(&mut state, next).map(|()| 0)
    }
    /// Writes `next` and every report waiting behind it: the kernel takes each at once.
    fn flush(&self, state: &mut DeviceState, mut next: Option<PendingSubmit>) -> Result<()> {
        while let Some(submit) = next.take() {
            let slot = submit.controller_id;
            let device = self.device(slot);
            let report = &state.slots[slot as usize].pump.in_flight;
            let written = match device.as_deref() {
                Some(Device::Hid(device)) => device.input(&report.data[..submit.length as usize]),
                _ => Ok(()),
            };
            state.submit_finish(slot, written.is_ok());
            written.map_err(failed)?;
            next = state.on_vhf_ready_for_next_report(slot, self.now()).0;
        }
        Ok(())
    }

    /// The driver's thread: the kernel's requests, and the reports a real controller repeats.
    fn serve(&self) {
        let mut devices: Vec<(u32, Arc<Device>)> = Vec::new();
        let mut polls: Vec<libc::pollfd> = Vec::new();
        let poll = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut switch_due = Instant::now();
        let mut changed = true;
        while !self.stop.load(Ordering::Acquire) {
            if std::mem::take(&mut changed) {
                devices.clear();
                devices.extend(
                    lock(&self.devices)
                        .iter()
                        .enumerate()
                        .filter_map(|(slot, device)| Some((slot as u32, device.clone()?))),
                );
                polls.clear();
                polls.push(poll(self.wake.as_raw_fd()));
                polls.extend(devices.iter().map(|(_, device)| poll(device.fd())));
            }
            let wait = self.tick(&devices, &mut switch_due);
            let timeout = wait.map(|wait| libc::timespec {
                tv_sec: wait.as_secs() as _,
                tv_nsec: wait.subsec_nanos().into(),
            });
            let timeout = timeout
                .as_ref()
                .map_or(std::ptr::null(), |timeout| timeout as *const libc::timespec);
            // SAFETY: the array and the timeout are live for the call.
            let ready = unsafe {
                libc::ppoll(
                    polls.as_mut_ptr(),
                    polls.len() as _,
                    timeout,
                    std::ptr::null(),
                )
            };
            if ready <= 0 {
                continue;
            }
            if polls[0].revents != 0 {
                let mut count = 0u64;
                // SAFETY: eight live bytes are read into.
                unsafe { libc::read(self.wake.as_raw_fd(), (&raw mut count).cast(), 8) };
                changed = true;
            }
            for (index, (slot, device)) in devices.iter().enumerate() {
                if polls[index + 1].revents & libc::POLLIN != 0 {
                    self.answer(*slot, device);
                } else if polls[index + 1].revents != 0 {
                    // A device the kernel closed: its next request reports it.
                    polls[index + 1].fd = -1;
                }
            }
        }
    }
    /// Sends what is due without a request; returns the time until the next.
    fn tick(&self, devices: &[(u32, Arc<Device>)], switch_due: &mut Instant) -> Option<Duration> {
        let mut wait: Option<Duration> = None;
        let mut sooner = |next: Duration| wait = Some(wait.map_or(next, |wait| wait.min(next)));
        for (slot, device) in devices {
            if let Device::Xbox(pad) = &**device
                && let (rumble, Some(next)) = pad.rumble(Instant::now())
            {
                self.rumble(*slot, rumble);
                sooner(next);
            } else if let Device::Xbox(pad) = &**device {
                self.rumble(*slot, pad.rumble(Instant::now()).0);
            }
        }
        let mut state = lock(&self.state);
        let of = |state: &DeviceState, wanted: fn(Profile) -> bool| {
            devices.iter().any(|(slot, _)| {
                state.slots[*slot as usize]
                    .selected_profile
                    .is_some_and(wanted)
            })
        };
        if of(&state, profiles::is_steam_controller) {
            let (submits, count, ..) = state.sc26_keepalive_collect(self.now());
            for submit in submits.into_iter().take(count) {
                let _ = self.flush(&mut state, submit);
            }
            sooner(Duration::from_millis(u64::from(SC26_TICK_MS)));
        }
        if of(&state, profiles::is_switch) {
            let now = Instant::now();
            if now >= *switch_due {
                *switch_due = now + SWITCH_PERIOD;
                for (slot, device) in devices {
                    if let Device::Hid(device) = &**device
                        && state.slots[*slot as usize]
                            .selected_profile
                            .is_some_and(profiles::is_switch)
                    {
                        self.repeat(&mut state, *slot, device);
                    }
                }
            }
            sooner(switch_due.saturating_duration_since(now));
        }
        wait
    }
    /// Sends the controller's present state again.
    fn repeat(&self, state: &mut DeviceState, slot: u32, device: &uhid::Device) {
        let mut report = [0; MAX_REPORT_BYTES];
        if let Ok(length) = state.on_get_input_report(slot, 0, &mut report, self.now()) {
            let _ = device.input(&report[..length]);
        }
    }
    fn rumble(&self, slot: u32, rumble: Option<(u16, u16)>) {
        use rubylight_vgamepad_proto::{profiles::xbox_series, protocol::XboxRumbleFeedback};
        let Some((low_frequency, high_frequency)) = rumble else {
            return;
        };
        let mut state = lock(&self.state);
        let slot = &mut state.slots[slot as usize];
        slot.feedback = xbox_series::encode_feedback(
            slot.controller_id,
            &XboxRumbleFeedback {
                low_frequency,
                high_frequency,
                ..Default::default()
            },
        );
        slot.feedback_pending = true;
        drop(state);
        set(&self.feedback);
    }
    /// Handles everything the kernel asked of one device.
    fn answer(&self, slot: u32, device: &Device) {
        let device = match device {
            Device::Hid(device) => device,
            Device::Xbox(pad) => {
                pad.answer(Instant::now());
                return;
            }
        };
        while let Some(request) = device.read() {
            let mut state = lock(&self.state);
            match request {
                // Whoever opens the device learns the present state at once.
                uhid::Request::Opened => self.repeat(&mut state, slot, device),
                uhid::Request::Output { data } => {
                    let Some(&report) = data.first() else {
                        continue;
                    };
                    let (_, next, _) = state.on_write_report(slot, report, &data, self.now());
                    let _ = self.flush(&mut state, next);
                    drop(state);
                    if self.has_feedback(slot) {
                        set(&self.feedback);
                    }
                }
                uhid::Request::Get { id, report, input } => {
                    let mut answer = [0; 512];
                    let length = if input {
                        state.on_get_input_report(slot, report, &mut answer, self.now())
                    } else {
                        state.on_get_feature(slot, report, &mut answer)
                    };
                    drop(state);
                    let answer = length.ok().map(|length| &answer[..length]);
                    device.reply(id, answer);
                }
                uhid::Request::Set {
                    id,
                    report,
                    output,
                    data,
                } => {
                    let status = if output {
                        let (status, next, _) =
                            state.on_write_report(slot, report, &data, self.now());
                        let _ = self.flush(&mut state, next);
                        status
                    } else {
                        state.on_set_feature(slot, report, &data)
                    };
                    drop(state);
                    device.acknowledge(id, status.is_success());
                    if self.has_feedback(slot) {
                        set(&self.feedback);
                    }
                }
            }
        }
    }
    fn has_feedback(&self, slot: u32) -> bool {
        waiting(&lock(&self.state), slot)
    }
}
