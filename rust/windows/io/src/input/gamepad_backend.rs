//! Virtual gamepad driver backend dispatch and VHF/ViGEmBus availability diagnostics.

use super::gamepads::{GamepadTouchRequest, request};
#[cfg(target_os = "linux")]
use super::vgamepad;
#[cfg(windows)]
use super::{open_interface, vigem};
#[cfg(windows)]
use anyhow::Context;
use anyhow::{Result, bail};
use butterpollo_input_policy::{
    input_latency::{DRIVER_CALLS, Device},
    input_policy::{
        USBIP_DUALSENSE, USBIP_SWITCH2, VHF_AUTO, VHF_SWITCH, VIGEM_DS4, VIGEM_PROFILES, VIGEM_X360,
    },
};
use windows::Win32::Foundation::*;
#[cfg(windows)]
use windows::{Win32::System::IO::DeviceIoControl, core::GUID};

#[cfg(windows)]
// Never built on Linux; the path lets rustfmt find the file from the Linux crate.
#[cfg_attr(target_os = "linux", path = "gamepad_backend/recovery.rs")]
pub(super) mod recovery;

/// The VHF driver's device, which on Linux this process serves itself.
#[cfg(windows)]
pub(super) type VhfDevice = HANDLE;
#[cfg(target_os = "linux")]
pub(super) type VhfDevice = vgamepad::Driver;

/// Starts bounded off-thread PnP recovery for a stopped, failed VHF devnode (#138).
pub(super) fn recover_driver() -> bool {
    #[cfg(windows)]
    return recovery::request() == recovery::RecoveryState::InProgress;
    #[cfg(target_os = "linux")]
    false
}

/// Whether bounded VHF devnode recovery is currently running or settling.
pub(super) fn recovery_in_progress() -> bool {
    #[cfg(windows)]
    return recovery::in_progress();
    #[cfg(target_os = "linux")]
    false
}
/// Whether the VHF driver is there, without opening it.
pub(super) fn present() -> bool {
    #[cfg(windows)]
    return super::gamepads::interface_present(VHF_INTERFACE);
    #[cfg(target_os = "linux")]
    vgamepad::available()
}
const IGNORED: &str = "controller input is ignored while keyboard and mouse remain available";

/// A chosen ViGEmBus pad without the driver: no other pad stands in, which a
/// tool waiting for this one wouldn't see either (#74).
#[cfg(windows)]
#[derive(Debug)]
struct VigemMissing(&'static str);
#[cfg(windows)]
impl std::fmt::Display for VigemMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("ViGEmBus could not be opened")
    }
}

/// What the stream says when no controller can be made, with what fixes it.
#[cfg(target_os = "linux")]
pub(super) fn unavailable(error: &anyhow::Error) -> String {
    format!("Virtual controllers unavailable ({error:#}); {IGNORED}.")
}
/// What the stream says about a driver that won't open, with what fixes it.
#[cfg(windows)]
pub(super) fn unavailable(error: &anyhow::Error) -> String {
    if error.downcast_ref::<VigemMissing>().is_some() {
        return unavailable_detail(
            error,
            None,
            recovery::DevnodeState::Unknown,
            recovery::RecoveryState::Idle,
        );
    }
    let recorded = crate::steam::registry_string(
        windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        "SOFTWARE\\Rubylight\\VirtualGamepad",
        "Problem",
    );
    unavailable_detail(error, recorded, recovery::inspect(), recovery::state())
}
#[cfg(all(test, windows))]
fn unavailable_text(error: &anyhow::Error, recorded: Option<String>) -> String {
    unavailable_detail(
        error,
        recorded,
        recovery::DevnodeState::Unknown,
        recovery::RecoveryState::Idle,
    )
}
#[cfg(windows)]
fn unavailable_detail(
    error: &anyhow::Error,
    recorded: Option<String>,
    devnode: recovery::DevnodeState,
    state: recovery::RecoveryState,
) -> String {
    if let Some(VigemMissing(pad)) = error.downcast_ref::<VigemMissing>() {
        format!(
            "{pad} (ViGEmBus) controller unavailable ({error:#}); {IGNORED}. Rubylight doesn't install ViGEmBus: install it from github.com/nefarius/ViGEmBus/releases, or choose another controller type."
        )
    } else {
        recovery::diagnosis(error, recorded, devnode, state)
    }
}

/// The VHF gamepad driver's device interface.
#[cfg(windows)]
pub(super) const VHF_INTERFACE: GUID =
    GUID::from_u128(rubylight_vgamepad_proto::protocol::DEVICE_INTERFACE_GUID);

/// The VHF driver no longer accepts this client's handle: it answers every
/// request on it with ERROR_INVALID_HANDLE, as it did about half a second
/// after a pad was plugged following a boot (#138). Only a new handle can
/// help; the pads on this one are closed and the driver opened again.
#[derive(Debug)]
pub(super) struct DriverLost;
impl std::fmt::Display for DriverLost {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the virtual gamepad driver no longer accepts the host's handle")
    }
}
/// Whether an error is the VHF driver refusing the host's handle itself.
pub(super) fn driver_lost(error: &anyhow::Error) -> bool {
    error.downcast_ref::<DriverLost>().is_some()
}
/// A VHF driver's answer, marked [`DriverLost`] when it refused the handle or
/// its UMDF host process terminated (`ERROR_DRIVER_PROCESS_TERMINATED`,
/// `0x8007050B`, #310). Only a real handle reaches the driver: the USB/IP
/// profiles' placeholder fails with its own error before any request.
pub(super) fn driver_error(error: windows::core::Error) -> anyhow::Error {
    if error.code() == E_HANDLE || error.code() == ERROR_DRIVER_PROCESS_TERMINATED.to_hresult() {
        anyhow::Error::new(error).context(DriverLost)
    } else {
        error.into()
    }
}

/// A VHF create-controller (`0x801`) answer: `E_HANDLE` (`0x80070006`),
/// `ERROR_DRIVER_PROCESS_TERMINATED` (`0x8007050B`, #310), and
/// `ERROR_NO_MORE_ITEMS` (`0x80070103`, stale child/slot after AFK disconnect)
/// mark the handle lost so the thread closes it and reopens cleanly (#138).
pub(super) fn plug_error(error: windows::core::Error) -> anyhow::Error {
    if error.code() == E_HANDLE
        || error.code() == ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
        || error.code() == ERROR_NO_MORE_ITEMS.to_hresult()
    {
        anyhow::Error::new(error).context(DriverLost)
    } else {
        error.into()
    }
}

/// Translates Moonlight's `LI_BATTERY_STATE_*` (`4=NOT_CHARGING`, `5=FULL`)
/// to [`rubylight_vgamepad_proto::protocol::BatteryState`] (`4=Full`, `5=NotCharging`).
pub(super) fn vhf_battery_state(state: u8) -> u8 {
    use rubylight_vgamepad_proto::protocol::BatteryState;
    (match state {
        1 => BatteryState::NotPresent,
        2 => BatteryState::Discharging,
        3 => BatteryState::Charging,
        4 => BatteryState::NotCharging,
        5 => BatteryState::Full,
        _ => BatteryState::Unknown,
    }) as u8
}

/// Builds the 12-byte VHF IOCTL header with a slot id on the stack.
fn header_with_slot(size: u32, slot: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0..4].copy_from_slice(&size.to_le_bytes());
    b[4..6].copy_from_slice(&2u16.to_le_bytes());
    b[8..12].copy_from_slice(&slot.to_le_bytes());
    b
}

fn plug_packet(slot: u32, profile: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..12].copy_from_slice(&header_with_slot(16, slot));
    b[12..14].copy_from_slice(&profile.to_le_bytes());
    b
}

fn submit_packet(slot: u32, buttons: u32, left: u8, right: u8, sticks: &[i16; 4]) -> [u8; 28] {
    let mut b = [0u8; 28];
    b[0..12].copy_from_slice(&header_with_slot(28, slot));
    b[12..16].copy_from_slice(&buttons.to_le_bytes());
    for (i, stick) in sticks.iter().enumerate() {
        let offset = 16 + i * 2;
        b[offset..offset + 2].copy_from_slice(&stick.to_le_bytes());
    }
    b[24] = left;
    b[25] = right;
    b
}

fn motion_packet(slot: u32, kind: u8, xyz: &[f32; 3]) -> [u8; 28] {
    let mut b = [0u8; 28];
    b[0..12].copy_from_slice(&header_with_slot(28, slot));
    b[12] = kind;
    for (i, f) in xyz.iter().enumerate() {
        let offset = 16 + i * 4;
        let scaled = (*f as f64 * 1000.).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
        b[offset..offset + 4].copy_from_slice(&scaled.to_le_bytes());
    }
    b
}

fn battery_packet(slot: u32, state: u8, percent: u8) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..12].copy_from_slice(&header_with_slot(16, slot));
    b[12] = percent;
    b[13] = vhf_battery_state(state);
    b
}

pub(super) enum Backend {
    /// The VHF gamepad driver, which the installer brings: Xbox One, Xbox
    /// Series, DualShock 4, DualSense, Switch Pro and Steam Controller pads in
    /// 16 slots.
    Vhf(Option<VhfDevice>),
    /// ViGEmBus, only when `gamepad = vigem_x360` or `vigem_ds4` asks for it.
    #[cfg(windows)]
    Vigem(vigem::Client),
    /// Tests: a driver whose answers are scripted, for the paths that need a
    /// real driver's failures and recovery.
    #[cfg(test)]
    Fake(fake::Driver),
}
impl Backend {
    #[cfg(windows)]
    fn vigem(client: Result<vigem::Client>, profile: u16) -> Result<(Self, u32)> {
        let pad = if profile == VIGEM_DS4 {
            "DualShock 4"
        } else {
            "Xbox 360"
        };
        Ok((
            Self::Vigem(client.context(VigemMissing(pad))?),
            VIGEM_PROFILES,
        ))
    }
    /// Whether another slot may help when the driver refuses one: each VHF
    /// slot is the driver's own, and ViGEmBus has none.
    pub(super) fn every_slot_differs(&self) -> bool {
        matches!(self, Self::Vhf(_))
    }
    /// Whether the driver removes a client's pads as its handle closes, as
    /// ViGEmBus and the first-party VHF driver (`EvtFileCleanup`) do.
    pub(super) fn frees_pads_on_close(&self) -> bool {
        match self {
            #[cfg(windows)]
            Self::Vigem(_) => true,
            Self::Vhf(device) => device.is_some(),
            #[cfg(test)]
            Self::Fake(_) => false,
        }
    }
    /// Returns the profiles the installed driver offers, as a bit per profile.
    pub(super) fn open(profile: u16) -> Result<(Self, u32)> {
        if profile == USBIP_DUALSENSE {
            return Ok((Self::Vhf(None), 1 << 5));
        }
        // Every controller is a Switch 2 Pro Controller over usbip-win2.
        if profile == USBIP_SWITCH2 {
            return Ok((Self::Vhf(None), 1 << (VHF_SWITCH - 1)));
        }
        if matches!(profile, VIGEM_X360 | VIGEM_DS4) {
            #[cfg(windows)]
            return Self::vigem(vigem::Client::open(), profile);
            // The same Xbox 360 and DualShock 4 controllers, without that driver.
            #[cfg(target_os = "linux")]
            return Ok((Self::Vhf(Some(vgamepad::Driver::open()?)), VIGEM_PROFILES));
        }
        #[cfg(target_os = "linux")]
        let handle = vgamepad::Driver::open()?;
        #[cfg(windows)]
        let handle = match open_interface(VHF_INTERFACE) {
            Ok(handle) => handle,
            Err(error) => {
                if recovery::should_request_for_open_error(&error, recovery::inspect()) {
                    let _ = recovery::request();
                }
                return Err(error);
            }
        };
        let mut backend = Self::Vhf(Some(handle));
        let out = backend.call(0x800, &request(8, None), 28)?;
        if out.len() != 28
            || u16::from_le_bytes(out[4..6].try_into().unwrap())
                != rubylight_vgamepad_proto::protocol::PROTOCOL_VERSION
        {
            bail!("incompatible VHF gamepad protocol");
        }
        let available = u32::from_le_bytes(out[12..16].try_into().unwrap());
        if !matches!(profile, 0 | VHF_AUTO) && available & (1 << (profile - 1)) == 0 {
            bail!("configured controller profile is unavailable in the installed VHF driver");
        }
        #[cfg(windows)]
        recovery::healthy();
        Ok((backend, available))
    }
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Vhf(_) => "VHF",
            #[cfg(windows)]
            Self::Vigem(_) => "ViGEmBus",
            #[cfg(test)]
            Self::Fake(_) => "fake",
        }
    }
    #[cfg(target_os = "linux")]
    fn ioctl_into(
        &mut self,
        function: u32,
        data: &[u8],
        out: &mut [u8],
    ) -> windows::core::Result<usize> {
        match self {
            Self::Vhf(Some(driver)) => driver.control(function, data, out),
            _ => Err(windows::core::Error::new(
                ERROR_NOT_SUPPORTED.to_hresult(),
                "no virtual controller device: a USB/IP controller profile opens none",
            )),
        }
    }
    #[cfg(windows)]
    fn ioctl_into(
        &mut self,
        function: u32,
        data: &[u8],
        out: &mut [u8],
    ) -> windows::core::Result<usize> {
        // SAFETY: self owns a synchronous device handle; both initialized buffers and
        // the byte-count output live through DeviceIoControl, with lengths within their allocations.
        unsafe {
            let mut n = 0;
            DeviceIoControl(
                match self {
                    Self::Vhf(Some(handle)) => *handle,
                    // Not ERROR_INVALID_HANDLE: that is the driver's own
                    // answer when it lost a real handle (#138).
                    _ => {
                        return Err(windows::core::Error::new(
                            ERROR_NOT_SUPPORTED.to_hresult(),
                            "no VHF gamepad device: a USB/IP controller profile opens none",
                        ));
                    }
                },
                (0x22 << 16) | (3 << 14) | (function << 2),
                Some(data.as_ptr().cast()),
                data.len() as u32,
                (!out.is_empty()).then_some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut n),
                None,
            )?;
            Ok(n as usize)
        }
    }
    fn ioctl(
        &mut self,
        function: u32,
        data: &[u8],
        output: usize,
    ) -> windows::core::Result<Vec<u8>> {
        let mut result = vec![0; output];
        let n = self.ioctl_into(function, data, &mut result)?;
        result.truncate(n);
        Ok(result)
    }
    /// A request to the VHF driver, its refusal of the handle marked.
    fn call(&mut self, function: u32, data: &[u8], output: usize) -> Result<Vec<u8>> {
        self.ioctl(function, data, output).map_err(driver_error)
    }
    /// A write-only request to the VHF driver with no output allocation.
    fn call_empty(&mut self, function: u32, data: &[u8]) -> Result<()> {
        self.ioctl_into(function, data, &mut [])
            .map(|_| ())
            .map_err(driver_error)
    }
    pub(super) fn plug(&mut self, slot: u32, profile: u16) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            return driver.plug(slot);
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return client.plug(slot, profile);
        }
        #[cfg(target_os = "linux")]
        if profile == VIGEM_X360
            && let Self::Vhf(Some(driver)) = self
        {
            return driver.plug_xbox_360(slot).map_err(plug_error);
        }
        #[cfg(target_os = "linux")]
        let profile = if profile == VIGEM_DS4 { 5 } else { profile };
        let b = plug_packet(slot, profile);
        self.ioctl_into(0x801, &b, &mut []).map_err(plug_error)?;
        Ok(())
    }
    pub(super) fn unplug(&mut self, slot: u32) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            return driver.unplug(slot);
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return client.unplug(slot);
        }
        self.call_empty(0x802, &header_with_slot(12, slot))
    }
    pub(super) fn submit(
        &mut self,
        slot: u32,
        buttons: u32,
        left: u8,
        right: u8,
        sticks: &[i16; 4],
    ) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            driver.last_buttons = Some(buttons);
            return driver.submit(slot);
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return DRIVER_CALLS.timed(Device::Gamepad, || {
                client.submit(slot, buttons, left, right, sticks)
            });
        }
        let b = submit_packet(slot, buttons, left, right, sticks);
        DRIVER_CALLS.timed(Device::Gamepad, || self.call_empty(0x803, &b))
    }
    pub(super) fn motion(&mut self, slot: u32, kind: u8, xyz: &[f32; 3]) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            driver.motion_calls.push((slot, kind));
            return Ok(());
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return DRIVER_CALLS.timed(Device::Gamepad, || client.motion(slot, kind, xyz));
        }
        let b = motion_packet(slot, kind, xyz);
        DRIVER_CALLS.timed(Device::Gamepad, || self.call_empty(0x806, &b))
    }
    pub(super) fn touch(&mut self, update: &GamepadTouchRequest) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(_) = self {
            return Ok(());
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return DRIVER_CALLS.timed(Device::Gamepad, || {
                client.touch(update.global, update.slot, update.event, update.position)
            });
        }
        DRIVER_CALLS.timed(Device::Gamepad, || self.call_empty(0x805, &update.packet))
    }
    pub(super) fn battery(&mut self, slot: u32, state: u8, percent: u8) -> Result<()> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            driver.battery_calls.push((slot, state, percent));
            return Ok(());
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return client.battery(slot, state, percent);
        }
        let b = battery_packet(slot, state, percent);
        self.call_empty(0x807, &b)
    }
    /// The real Steam Controller's firmware attributes for a Steam Controller
    /// slot. A driver that predates the request fails it with
    /// ERROR_INVALID_FUNCTION.
    pub(super) fn steam_attributes(
        &mut self,
        slot: u32,
        attributes: &butterpollo_input_policy::steam_pad::SteamAttributes,
    ) -> Result<()> {
        use butterpollo_input_policy::steam_pad::{ATTRIBUTES_IOCTL, attributes_request};
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            driver.steam_attributes.push((slot, *attributes));
            return Ok(());
        }
        self.call_empty(ATTRIBUTES_IOCTL, &attributes_request(slot, attributes))
    }
    pub(super) fn feedback(&mut self, slot: u32) -> Result<Option<(u16, Vec<u8>)>> {
        #[cfg(test)]
        if let Self::Fake(driver) = self {
            return driver.feedback(slot);
        }
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            return client.feedback(slot);
        }
        let req = header_with_slot(12, slot);
        let mut out = [0u8; 48];
        decode_feedback_slice(self.ioctl_into(0x804, &req, &mut out).map(|n| &out[..n]))
    }
}

impl Backend {
    /// The event a pad's pending feedback request signals; VHF has none and
    /// is polled.
    pub(super) fn wait_handle(&self, slot: u32) -> Option<HANDLE> {
        match self {
            #[cfg(windows)]
            Self::Vigem(client) => client.wait_handle(slot),
            #[cfg(target_os = "linux")]
            Self::Vhf(Some(driver)) => Some(driver.feedback_event()),
            Self::Vhf(_) => None,
            #[cfg(test)]
            Self::Fake(_) => None,
        }
    }
    pub(super) fn feedback_ready(&self, slot: u32) -> bool {
        match self {
            #[cfg(windows)]
            Self::Vigem(client) => client.feedback_ready(slot),
            #[cfg(target_os = "linux")]
            Self::Vhf(Some(driver)) => driver.feedback_ready(slot),
            Self::Vhf(_) => false,
            #[cfg(test)]
            Self::Fake(_) => false,
        }
    }
    /// Resets per-slot feedback deduplication state (such as ViGEm DS4 lightbar cache)
    /// when controllers are released/parked so identical re-sent feedback after reconnect
    /// is not suppressed.
    pub(super) fn reset_feedback_state(&mut self) {
        #[cfg(windows)]
        if let Self::Vigem(client) = self {
            client.reset_feedback_state();
        }
    }
    /// Keeps a ViGEmBus DualShock 4's report flowing; VHF pads need nothing.
    pub(super) fn refresh(&mut self) -> Result<()> {
        match self {
            #[cfg(windows)]
            Self::Vigem(client) => client.refresh(),
            Self::Vhf(_) => Ok(()),
            #[cfg(test)]
            Self::Fake(_) => Ok(()),
        }
    }
    /// The slots whose client should be asked for motion again.
    pub(super) fn motion_requests(&mut self) -> Vec<u32> {
        match self {
            #[cfg(windows)]
            Self::Vigem(client) => client.motion_requests(),
            Self::Vhf(_) => Vec::new(),
            #[cfg(test)]
            Self::Fake(_) => Vec::new(),
        }
    }
}

fn decode_feedback_slice(result: windows::core::Result<&[u8]>) -> Result<Option<(u16, Vec<u8>)>> {
    let b = match result {
        // libvirtualgamepad's poll_feedback consumes one pending event, or
        // returns STATUS_NO_MORE_ENTRIES. An empty queue is normal at 125 Hz.
        Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => return Ok(None),
        result => result.map_err(driver_error)?,
    };
    if b.len() == 48 {
        let kind = u16::from_le_bytes(b[12..14].try_into().unwrap());
        let len = u16::from_le_bytes(b[14..16].try_into().unwrap()) as usize;
        if kind != 0 && len <= 32 {
            return Ok(Some((kind, b[16..16 + len].to_vec())));
        }
    }
    Ok(None)
}

#[cfg(test)]
fn decode_feedback(result: windows::core::Result<Vec<u8>>) -> Result<Option<(u16, Vec<u8>)>> {
    match result {
        Ok(b) => decode_feedback_slice(Ok(&b)),
        Err(error) => decode_feedback_slice(Err(error)),
    }
}

#[cfg(windows)]
impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: open_interface transferred this handle to Backend, which closes it
        // exactly once after its synchronous I/O has completed.
        unsafe {
            if let Self::Vhf(Some(handle)) = self {
                let _ = CloseHandle(*handle);
            }
        }
    }
}

/// A driver whose answers a test scripts: the post-sleep recovery needs a
/// request to fail and then succeed, without a Windows device.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};

    #[derive(Default)]
    pub(crate) struct Driver {
        /// Every request, in the order the pads made it: `plug 2`, `submit 2`,
        /// `unplug 0`, `feedback 2`.
        pub(crate) calls: Vec<String>,
        pub(crate) plugs: VecDeque<Result<()>>,
        pub(crate) unplugs: VecDeque<Result<()>>,
        pub(crate) submits: VecDeque<Result<()>>,
        /// What each slot's feedback poll answers; an empty queue is no report.
        pub(crate) feedback: BTreeMap<u32, FeedbackQueue>,
        /// Every `steam_attributes` payload forwarded to the virtual driver.
        pub(crate) steam_attributes:
            Vec<(u32, butterpollo_input_policy::steam_pad::SteamAttributes)>,
        /// Last button word passed to `submit`, for verifying host-side remapping and chords.
        pub(crate) last_buttons: Option<u32>,
        /// `(slot, kind)` pairs passed to `motion`.
        pub(crate) motion_calls: Vec<(u32, u8)>,
        /// `(slot, state, percent)` triples passed to `battery`.
        pub(crate) battery_calls: Vec<(u32, u8, u8)>,
    }
    pub(crate) type FeedbackQueue = VecDeque<Result<Option<(u16, Vec<u8>)>>>;
    impl Driver {
        fn answer(queue: &mut VecDeque<Result<()>>) -> Result<()> {
            queue.pop_front().unwrap_or(Ok(()))
        }
        pub(super) fn plug(&mut self, slot: u32) -> Result<()> {
            self.calls.push(format!("plug {slot}"));
            Self::answer(&mut self.plugs)
        }
        pub(super) fn unplug(&mut self, slot: u32) -> Result<()> {
            self.calls.push(format!("unplug {slot}"));
            Self::answer(&mut self.unplugs)
        }
        pub(super) fn submit(&mut self, slot: u32) -> Result<()> {
            self.calls.push(format!("submit {slot}"));
            Self::answer(&mut self.submits)
        }
        pub(super) fn feedback(&mut self, slot: u32) -> Result<Option<(u16, Vec<u8>)>> {
            self.calls.push(format!("feedback {slot}"));
            self.feedback
                .get_mut(&slot)
                .and_then(VecDeque::pop_front)
                .unwrap_or(Ok(None))
        }
    }
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod tests;
