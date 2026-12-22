//! KWin's displays through `kde_output_management_v2`: one connection for each question, and
//! one configuration for each change, which KWin applies as a whole.
use super::protocol::{
    device::{
        kde_output_device_mode_v2::{self as device_mode, KdeOutputDeviceModeV2},
        kde_output_device_registry_v2::{self as device_registry, KdeOutputDeviceRegistryV2},
        kde_output_device_v2::{self as device, KdeOutputDeviceV2},
    },
    management::{
        kde_mode_list_v2::KdeModeListV2,
        kde_output_configuration_v2::{self as configuration, KdeOutputConfigurationV2},
        kde_output_management_v2::KdeOutputManagementV2,
    },
};
use crate::heads::{APPLY, Change, Head, Mode, nearest};
use anyhow::{Context, Result, bail, ensure};
use std::{sync::OnceLock, time::Instant};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    event_created_child,
    protocol::wl_registry::{self, WlRegistry},
};

/// The first version with modes of one's own, and with the order of displays.
const NEEDED: u32 = 18;
const MANAGEMENT: u32 = 22;
const DEVICE: u32 = 26;
/// The first version that takes a mode's whole timing.
const EXACT: u32 = 22;

#[derive(Default)]
struct Listed {
    head: Head,
    modes: Vec<(KdeOutputDeviceModeV2, Mode, bool)>,
    current: Option<KdeOutputDeviceModeV2>,
    priority: u32,
    custom: bool,
    hdr: bool,
    gone: bool,
}
#[derive(Default)]
struct Outputs {
    manager: Option<KdeOutputManagementV2>,
    /// Newer versions list the displays through this object, older ones as globals.
    registry: Option<KdeOutputDeviceRegistryV2>,
    globals: Vec<(u32, u32)>,
    listed: Vec<(KdeOutputDeviceV2, Listed)>,
    result: Option<bool>,
    reason: String,
}
impl Outputs {
    fn of(&mut self, device: &KdeOutputDeviceV2) -> &mut Listed {
        let at = self
            .listed
            .iter()
            .position(|(known, _)| known == device)
            .unwrap_or_else(|| {
                self.listed.push((device.clone(), Listed::default()));
                self.listed.len() - 1
            });
        &mut self.listed[at].1
    }
    fn mode(
        &mut self,
        mode: &KdeOutputDeviceModeV2,
    ) -> Option<&mut (KdeOutputDeviceModeV2, Mode, bool)> {
        self.listed
            .iter_mut()
            .flat_map(|(_, listed)| &mut listed.modes)
            .find(|(known, ..)| known == mode)
    }
    fn named(&self, name: &str) -> Result<&(KdeOutputDeviceV2, Listed)> {
        self.listed
            .iter()
            .find(|(_, listed)| listed.head.name == name && !listed.gone)
            .with_context(|| format!("the display {name} is not connected"))
    }
}
impl Dispatch<WlRegistry, ()> for Outputs {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        if interface == KdeOutputManagementV2::interface().name && version >= NEEDED {
            state.manager = Some(registry.bind(name, version.min(MANAGEMENT), queue, ()));
        } else if interface == KdeOutputDeviceRegistryV2::interface().name {
            state.registry = Some(registry.bind(name, version.min(DEVICE), queue, ()));
        } else if interface == KdeOutputDeviceV2::interface().name && version >= NEEDED {
            state.globals.push((name, version.min(DEVICE)));
        }
    }
}
impl Dispatch<KdeOutputDeviceRegistryV2, ()> for Outputs {
    fn event(
        state: &mut Self,
        _: &KdeOutputDeviceRegistryV2,
        event: device_registry::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let device_registry::Event::Output { output } = event {
            state.of(&output);
        }
    }
    event_created_child!(Outputs, KdeOutputDeviceRegistryV2, [
        device_registry::EVT_OUTPUT_OPCODE => (KdeOutputDeviceV2, ()),
    ]);
}
impl Dispatch<KdeOutputDeviceV2, ()> for Outputs {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceV2,
        event: device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use device::Event;
        let listed = state.of(proxy);
        let head = &mut listed.head;
        match event {
            Event::Geometry {
                x,
                y,
                make,
                model,
                transform,
                ..
            } => {
                head.position = (x, y);
                head.description = [make.as_str(), model.as_str()].join(" ").trim().to_owned();
                head.make = make;
                head.model = model;
                head.transform = transform as u32;
            }
            Event::CurrentMode { mode } => listed.current = Some(mode),
            Event::Mode { mode } => listed.modes.push((mode, Mode::default(), false)),
            Event::Scale { factor } => head.scale = exact_scale(factor),
            Event::Enabled { enabled } => head.enabled = enabled != 0,
            Event::SerialNumber {
                serialNumber: serial,
            } => head.serial = serial,
            Event::Name { name } => head.name = name,
            Event::Capabilities { flags } => {
                let bits = match flags {
                    WEnum::Value(flags) => flags.bits(),
                    WEnum::Unknown(bits) => bits,
                };
                listed.hdr = bits & device::Capability::HighDynamicRange.bits() != 0;
                listed.custom = bits & device::Capability::CustomModes.bits() != 0;
            }
            Event::HighDynamicRange { hdr_enabled } => head.hdr = Some(hdr_enabled != 0),
            Event::Priority { priority } => listed.priority = priority,
            Event::Removed => listed.gone = true,
            _ => {}
        }
    }
    event_created_child!(Outputs, KdeOutputDeviceV2, [
        device::EVT_MODE_OPCODE => (KdeOutputDeviceModeV2, ()),
    ]);
}
impl Dispatch<KdeOutputDeviceModeV2, ()> for Outputs {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceModeV2,
        event: device_mode::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, device_mode::Event::Removed) {
            for (_, listed) in &mut state.listed {
                listed.modes.retain(|(known, ..)| known != proxy);
            }
            return;
        }
        let Some((_, mode, preferred)) = state.mode(proxy) else {
            return;
        };
        match event {
            device_mode::Event::Size { width, height } => {
                (mode.width, mode.height) = (width.max(0) as u32, height.max(0) as u32);
            }
            device_mode::Event::Refresh { refresh } => mode.refresh_mhz = refresh.max(0) as u32,
            device_mode::Event::Preferred => *preferred = true,
            _ => {}
        }
    }
}
impl Dispatch<KdeOutputConfigurationV2, ()> for Outputs {
    fn event(
        state: &mut Self,
        _: &KdeOutputConfigurationV2,
        event: configuration::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            configuration::Event::Applied => state.result = Some(true),
            configuration::Event::Failed => state.result = Some(false),
            configuration::Event::FailureReason { reason } => state.reason = reason,
        }
    }
}
delegate_noop!(Outputs: KdeOutputManagementV2);
delegate_noop!(Outputs: KdeModeListV2);

struct Session {
    outputs: Outputs,
    events: EventQueue<Outputs>,
}
impl Session {
    fn open() -> Result<Self> {
        let connection = crate::connect()?;
        let mut events = connection.new_event_queue();
        let queue = events.handle();
        let registry = connection.display().get_registry(&queue, ());
        let mut outputs = Outputs::default();
        events.roundtrip(&mut outputs)?;
        if outputs.registry.is_none() {
            for (name, version) in std::mem::take(&mut outputs.globals) {
                let device: KdeOutputDeviceV2 = registry.bind(name, version, &queue, ());
                outputs.of(&device);
            }
        }
        // The displays' own events follow their announcement.
        events.roundtrip(&mut outputs)?;
        events.roundtrip(&mut outputs)?;
        Ok(Self { outputs, events })
    }
    fn configure(
        &mut self,
        change: impl FnOnce(&Outputs, &KdeOutputConfigurationV2, &QueueHandle<Outputs>) -> Result<()>,
    ) -> Result<()> {
        let queue = self.events.handle();
        let manager = self
            .outputs
            .manager
            .clone()
            .context("KWin does not offer kde_output_management_v2")?;
        let configuration = manager.create_configuration(&queue, ());
        if let Err(error) = change(&self.outputs, &configuration, &queue) {
            configuration.destroy();
            return Err(error);
        }
        self.outputs.result = None;
        self.outputs.reason.clear();
        configuration.apply();
        let end = Instant::now() + APPLY;
        let result = loop {
            self.events.roundtrip(&mut self.outputs)?;
            if let Some(result) = self.outputs.result {
                break result;
            }
            ensure!(Instant::now() < end, "KWin did not answer in time");
        };
        configuration.destroy();
        ensure!(
            result,
            "KWin refused the display layout: {}",
            self.outputs.reason
        );
        Ok(())
    }
}

pub(super) fn available() -> bool {
    static NEW_ENOUGH: OnceLock<bool> = OnceLock::new();
    if !crate::is_wayland() {
        return false;
    }
    // Not remembered while the compositor cannot be reached.
    match NEW_ENOUGH.get() {
        Some(known) => *known,
        None => Session::open()
            .is_ok_and(|session| *NEW_ENOUGH.get_or_init(|| session.outputs.manager.is_some())),
    }
}
pub(super) fn heads() -> Result<Vec<Head>> {
    let listed = Session::open()?.outputs.listed;
    let lowest = listed
        .iter()
        .filter(|(_, one)| one.head.enabled && !one.gone)
        .map(|(_, one)| one.priority)
        .min();
    Ok(listed
        .into_iter()
        .filter(|(_, one)| !one.gone)
        .map(|(_, one)| {
            let mode = |wanted: &KdeOutputDeviceModeV2| {
                one.modes
                    .iter()
                    .find(|(known, ..)| known == wanted)
                    .map(|(_, mode, _)| *mode)
            };
            Head {
                mode: one.current.as_ref().and_then(mode),
                preferred: one.modes.iter().find(|(.., first)| *first).map(|m| m.1),
                modes: one.modes.iter().map(|(_, mode, _)| *mode).collect(),
                primary: one.head.enabled && Some(one.priority) == lowest,
                hdr: one.head.hdr.filter(|_| one.hdr),
                ..one.head
            }
        })
        .collect())
}
pub(super) fn apply(changes: &[Change]) -> Result<()> {
    let mut session = Session::open()?;
    session.configure(|outputs, configuration, _| {
        for change in changes {
            let (device, listed) = outputs.named(&change.name)?;
            if let Some(enabled) = change.enabled {
                configuration.enable(device, i32::from(enabled));
                if !enabled {
                    continue;
                }
            }
            if let Some(wanted) = change.mode {
                let modes: Vec<Mode> = listed.modes.iter().map(|(_, mode, _)| *mode).collect();
                let found = nearest(&modes, wanted)
                    .and_then(|found| listed.modes.iter().find(|(_, mode, _)| *mode == found));
                let Some((mode, ..)) = found else {
                    bail!(
                        "{} has no mode {}x{}",
                        change.name,
                        wanted.width,
                        wanted.height
                    );
                };
                configuration.mode(device, mode);
            }
            if let Some((x, y)) = change.position {
                configuration.position(device, x, y);
            }
            if let Some(scale) = change.scale {
                configuration.scale(device, scale);
            }
            if let Some(turn) = change.transform {
                configuration.transform(device, turn as i32);
            }
            if let Some(hdr) = change.hdr {
                ensure!(listed.hdr, "KWin shows no HDR on {}", change.name);
                configuration.set_high_dynamic_range(device, u32::from(hdr));
                configuration.set_wide_color_gamut(device, u32::from(hdr));
            }
            if change.primary == Some(true) {
                first(outputs, configuration, device);
            }
        }
        Ok(())
    })
}
/// Puts `device` first and keeps the order of the others.
fn first(outputs: &Outputs, configuration: &KdeOutputConfigurationV2, device: &KdeOutputDeviceV2) {
    let mut others: Vec<_> = outputs
        .listed
        .iter()
        .filter(|(other, listed)| other != device && !listed.gone && listed.head.enabled)
        .collect();
    others.sort_by_key(|(_, listed)| listed.priority);
    configuration.set_priority(device, 1);
    for (place, (other, _)) in (2..).zip(others) {
        configuration.set_priority(other, place);
    }
}
pub(super) fn add_mode(name: &str, wanted: Mode) -> Result<()> {
    let mut session = Session::open()?;
    session.configure(|outputs, configuration, queue| {
        let (device, listed) = outputs.named(name)?;
        ensure!(listed.custom, "KWin takes no modes for {name}");
        let manager = outputs
            .manager
            .as_ref()
            .context("KWin's protocol is gone")?;
        let modes = manager.create_mode_list(queue, ());
        if modes.version() >= EXACT {
            // No cable carries it: a blank of any length does, and the clock gives the exact rate.
            let (across, down) = (wanted.width + 160, wanted.height + 40);
            let pixels = u64::from(across) * u64::from(down) * u64::from(wanted.refresh_mhz);
            modes.add_cvt(
                u32::try_from((pixels + 500_000) / 1_000_000)?,
                wanted.width,
                wanted.width + 48,
                wanted.width + 80,
                across,
                0,
                wanted.height,
                wanted.height + 3,
                wanted.height + 8,
                down,
                0,
                0,
            );
        } else {
            modes.set_resolution(wanted.width, wanted.height);
            modes.set_refresh_rate(wanted.refresh_mhz);
            modes.set_reduced_blanking(1);
            modes.add_mode();
        }
        configuration.set_custom_modes(device, &modes);
        modes.destroy();
        Ok(())
    })
}
/// The scale KWin means. It keeps multiples of 1/120 and sends 1/256 steps, so 1.1 arrives as
/// 1.1015625, which would make a 4K display 5 pixels too narrow and the next one overlap it.
fn exact_scale(sent: f64) -> f64 {
    (sent * 120.).round() / 120.
}

#[cfg(test)]
mod tests {
    use super::exact_scale;

    #[test]
    fn a_scale_survives_the_protocols_rounding() {
        for step in 60..=360 {
            let scale = f64::from(step) / 120.;
            let sent = (scale * 256.).round() / 256.;
            assert_eq!(exact_scale(sent), scale);
        }
        assert_eq!((3840. / exact_scale(1.101_562_5)).round(), 3491.);
    }
}
