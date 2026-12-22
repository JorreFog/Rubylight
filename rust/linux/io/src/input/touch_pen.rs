//! Touch contacts, a pen and a touchpad as uinput devices.
use super::uinput::{Axis, Description, Device, EV_ABS, EV_KEY, Emit, SYN};
use super::*;
use butterpollo_input_policy::virtual_hid::Contact;

const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_PRESSURE: u16 = 0x18;
const ABS_DISTANCE: u16 = 0x19;
const ABS_TILT_X: u16 = 0x1a;
const ABS_TILT_Y: u16 = 0x1b;
const ABS_Z: u16 = 2;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_TOUCH_MAJOR: u16 = 0x30;
const ABS_MT_TOUCH_MINOR: u16 = 0x31;
const ABS_MT_ORIENTATION: u16 = 0x34;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;
const ABS_MT_PRESSURE: u16 = 0x3a;
const BTN_LEFT: u16 = 0x110;
const BTN_TOOL_PEN: u16 = 0x140;
const BTN_TOOL_RUBBER: u16 = 0x141;
const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOOL_QUINTTAP: u16 = 0x148;
const BTN_TOUCH: u16 = 0x14a;
const BTN_STYLUS: u16 = 0x14b;
const BTN_STYLUS2: u16 = 0x14c;
const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
const PROP_POINTER: u16 = 0;
const PROP_DIRECT: u16 = 1;
const PROP_BUTTONPAD: u16 = 2;
const RANGE: i32 = 65535;
const CONTACTS: usize = 32;

fn axis(maximum: i32) -> Axis {
    Axis {
        maximum,
        ..Default::default()
    }
}
/// How the desktop places what a touch screen or tablet reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    /// Its surface is the whole desktop.
    Desktop,
    /// Its surface is the stream's display.
    Output,
}

/// Has the desktop put `device` on `output`, where it can be told to.
fn place(device: &Device, output: &str) -> Place {
    if rubylight_linux_desktop::outputs().is_ok_and(|outputs| outputs.len() <= 1) {
        return Place::Output;
    }
    let Some(node) = device.event_node() else {
        return Place::Desktop;
    };
    // KWin lists devices by event node; it needs a moment to open a new one.
    let kwin = crate::dbus::session().is_ok_and(|bus| {
        crate::dbus::running(&bus, "org.kde.KWin")
            && (0..20).any(|attempt| {
                if attempt > 0 {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let path = format!("/org/kde/KWin/InputDevice/{node}");
                bus.call_method(
                    Some("org.kde.KWin"),
                    path.as_str(),
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &(
                        "org.kde.KWin.InputDevice",
                        "outputName",
                        zbus::zvariant::Value::from(output),
                    ),
                )
                .is_ok()
            })
    });
    if kwin { Place::Output } else { Place::Desktop }
}
/// The stream position on the device's axes.
fn axes(place: Place, rect: RECT, screen: RECT, (x, y): (f32, f32)) -> (i32, i32) {
    let (x, y) = (f64::from(x.clamp(0., 1.)), f64::from(y.clamp(0., 1.)));
    let scale = |from: i32, to: i32, first: i32, last: i32, at: f64| {
        let at = f64::from(from) + at * f64::from((to - from - 1).max(0));
        let span = f64::from((last - first).max(1));
        ((at + 0.5 - f64::from(first)) / span * f64::from(RANGE)) as i32
    };
    match place {
        Place::Output => ((x * f64::from(RANGE)) as i32, (y * f64::from(RANGE)) as i32),
        Place::Desktop => (
            scale(rect.left, rect.right, screen.left, screen.right, x),
            scale(rect.top, rect.bottom, screen.top, screen.bottom, y),
        ),
    }
}

/// The device's place on `output`, looked up again when the stream moves to another.
fn placed(cached: &mut Option<(String, Place)>, device: &Device, output: &str) -> Place {
    match cached {
        Some((on, place)) if on == output => *place,
        _ => {
            let place = place(device, output);
            *cached = Some((output.to_owned(), place));
            place
        }
    }
}
/// The slots of a multitouch device by client contact.
#[derive(Default)]
struct Slots {
    ids: [Option<u32>; CONTACTS],
    next: i32,
}
impl Slots {
    fn find(&self, id: u32) -> Option<usize> {
        self.ids.iter().position(|slot| *slot == Some(id))
    }
    fn take(&mut self, id: u32, limit: usize, out: &mut Vec<Emit>) -> Option<usize> {
        let slot = self.ids[..limit].iter().position(Option::is_none)?;
        self.ids[slot] = Some(id);
        self.next = (self.next + 1) & 0xffff;
        out.extend([
            Emit(EV_ABS, ABS_MT_SLOT, slot as i32),
            Emit(EV_ABS, ABS_MT_TRACKING_ID, self.next),
        ]);
        Some(slot)
    }
    fn free(&mut self, slot: usize, out: &mut Vec<Emit>) {
        self.ids[slot] = None;
        out.extend([
            Emit(EV_ABS, ABS_MT_SLOT, slot as i32),
            Emit(EV_ABS, ABS_MT_TRACKING_ID, -1),
        ]);
    }
    fn count(&self) -> usize {
        self.ids.iter().flatten().count()
    }
}

#[derive(Default)]
pub(super) struct Touch {
    device: Option<Device>,
    /// The output the device was put on, and how that went.
    place: Option<(String, Place)>,
    slots: Slots,
    /// The pass's moves not written yet: one report carries every finger's latest place.
    moves: Vec<Emit>,
}
impl Touch {
    fn create() -> Result<Device> {
        Device::create(Description {
            name: "Rubylight Touch",
            id: None,
            phys: None,
            keys: &mut std::iter::once(BTN_TOUCH),
            relative: &[],
            axes: &[
                (ABS_X, axis(RANGE)),
                (ABS_Y, axis(RANGE)),
                (ABS_MT_SLOT, axis(CONTACTS as i32 - 1)),
                (ABS_MT_TOUCH_MAJOR, axis(RANGE)),
                (ABS_MT_TOUCH_MINOR, axis(RANGE)),
                (
                    ABS_MT_ORIENTATION,
                    Axis {
                        minimum: -90,
                        maximum: 90,
                        ..Default::default()
                    },
                ),
                (ABS_MT_POSITION_X, axis(RANGE)),
                (ABS_MT_POSITION_Y, axis(RANGE)),
                (ABS_MT_TRACKING_ID, axis(0xffff)),
                (ABS_MT_PRESSURE, axis(1024)),
            ],
            properties: &[PROP_DIRECT],
            force_feedback: false,
            leds: &[],
        })
    }
    /// Plugs the device before the first contact, which the desktop would otherwise miss: it
    /// needs a moment to open a new device.
    pub(super) fn prepare(&mut self) -> Result<()> {
        self.device = Some(Self::create()?);
        Ok(())
    }
    fn write(&self, events: &mut Vec<Emit>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        events.push(SYN);
        match &self.device {
            Some(device) => device.emit(events),
            None => Ok(()),
        }
    }
}

/// The one pen, between its frames.
#[derive(Default)]
pub(super) struct Pen {
    device: Option<Device>,
    place: Option<(String, Place)>,
    /// The tool in range.
    tool: Option<u16>,
    down: bool,
}
impl Pen {
    fn create() -> Result<Device> {
        // libinput takes a tablet only with a physical size; 100 units a millimetre is a
        // surface of 65 cm, whose shape follows the display it is on.
        let place = Axis {
            maximum: RANGE,
            resolution: 100,
            ..Default::default()
        };
        let tilt = Axis {
            minimum: -90,
            maximum: 90,
            resolution: 57,
            ..Default::default()
        };
        Device::create(Description {
            name: "Rubylight Pen",
            id: None,
            phys: None,
            keys: &mut [
                BTN_TOOL_PEN,
                BTN_TOOL_RUBBER,
                BTN_TOUCH,
                BTN_STYLUS,
                BTN_STYLUS2,
            ]
            .into_iter(),
            relative: &[],
            axes: &[
                (ABS_X, place),
                (ABS_Y, place),
                (
                    ABS_Z,
                    Axis {
                        minimum: -180,
                        maximum: 179,
                        ..Default::default()
                    },
                ),
                (ABS_PRESSURE, axis(4095)),
                (ABS_DISTANCE, axis(1024)),
                (ABS_TILT_X, tilt),
                (ABS_TILT_Y, tilt),
            ],
            properties: &[PROP_DIRECT],
            force_feedback: false,
            leds: &[],
        })
    }
    pub(super) fn prepare(&mut self) -> Result<()> {
        self.device = Some(Self::create()?);
        Ok(())
    }
    /// Lifts the pen and takes it out of range.
    pub(super) fn cancel(&mut self) -> Result<()> {
        let Some(tool) = self.tool.take() else {
            return Ok(());
        };
        self.down = false;
        let Some(device) = &self.device else {
            return Ok(());
        };
        device.emit(&[
            Emit(EV_ABS, ABS_PRESSURE, 0),
            Emit(EV_KEY, BTN_TOUCH, 0),
            Emit(EV_KEY, BTN_STYLUS, 0),
            Emit(EV_KEY, BTN_STYLUS2, 0),
            Emit(EV_KEY, tool, 0),
            SYN,
        ])
    }
}
/// Windows' tilt along each axis from a lean of `tilt` degrees towards `rotation`.
fn tilt_axes(tilt: u8, rotation: u16) -> Option<(i32, i32)> {
    if tilt == u8::MAX || rotation == u16::MAX {
        return None;
    }
    let angle = f64::from(rotation).to_radians();
    let tilt = f64::from(tilt.min(90)).to_radians();
    let up = tilt.cos().max(0.);
    let along = |side: f64| (side * tilt.sin()).atan2(up).to_degrees().round() as i32;
    Some((along(-(-angle).sin()), along(-(angle).cos())))
}

/// A client's touchpad, as large as it says.
pub(super) struct Touchpad {
    device: Device,
    size: (u16, u16),
    slots: Slots,
    button: bool,
}
impl Touchpad {
    const LIMIT: usize = 5;
    fn create((width, height): (u16, u16)) -> Result<Self> {
        const RESOLUTION: i32 = 40;
        let place = |millimetres: u16| Axis {
            maximum: i32::from(millimetres.clamp(20, 500)) * RESOLUTION,
            resolution: RESOLUTION,
            ..Default::default()
        };
        let device = Device::create(Description {
            name: "Rubylight Touchpad",
            id: None,
            phys: None,
            keys: &mut [
                BTN_LEFT,
                BTN_TOOL_FINGER,
                BTN_TOOL_QUINTTAP,
                BTN_TOUCH,
                BTN_TOOL_DOUBLETAP,
                BTN_TOOL_DOUBLETAP + 1,
                BTN_TOOL_DOUBLETAP + 2,
            ]
            .into_iter(),
            relative: &[],
            axes: &[
                (ABS_X, place(width)),
                (ABS_Y, place(height)),
                (ABS_MT_SLOT, axis(Self::LIMIT as i32 - 1)),
                (ABS_MT_POSITION_X, place(width)),
                (ABS_MT_POSITION_Y, place(height)),
                (ABS_MT_TRACKING_ID, axis(0xffff)),
            ],
            properties: &[PROP_POINTER, PROP_BUTTONPAD],
            force_feedback: false,
            leds: &[],
        })?;
        Ok(Self {
            device,
            size: (width, height),
            slots: Slots::default(),
            button: false,
        })
    }
    /// The tool keys that say how many fingers touch, `before` and now.
    fn fingers(before: usize, now: usize, out: &mut Vec<Emit>) {
        if before == now {
            return;
        }
        let tool = |count| match count {
            1 => Some(BTN_TOOL_FINGER),
            2 => Some(BTN_TOOL_DOUBLETAP),
            3 => Some(BTN_TOOL_DOUBLETAP + 1),
            4 => Some(BTN_TOOL_DOUBLETAP + 2),
            5.. => Some(BTN_TOOL_QUINTTAP),
            _ => None,
        };
        if (before == 0) != (now == 0) {
            out.push(Emit(EV_KEY, BTN_TOUCH, i32::from(now > 0)));
        }
        if let Some(tool) = tool(before) {
            out.push(Emit(EV_KEY, tool, 0));
        }
        if let Some(tool) = tool(now) {
            out.push(Emit(EV_KEY, tool, 1));
        }
    }
    fn apply(&mut self, buttons: u8, contacts: &[Contact]) -> Result<()> {
        let mut out = vec![];
        let before = self.slots.count();
        let place = |at: f32, millimetres: u16| {
            (at.clamp(0., 1.) * f32::from(millimetres.clamp(20, 500)) * 40.) as i32
        };
        for contact in contacts {
            let slot = self.slots.find(contact.id);
            match contact.event {
                1 | 3 => {
                    let slot = match slot {
                        Some(slot) => {
                            out.push(Emit(EV_ABS, ABS_MT_SLOT, slot as i32));
                            slot
                        }
                        None => match self.slots.take(contact.id, Self::LIMIT, &mut out) {
                            Some(slot) => slot,
                            None => continue,
                        },
                    };
                    let (x, y) = (place(contact.x, self.size.0), place(contact.y, self.size.1));
                    out.extend([
                        Emit(EV_ABS, ABS_MT_POSITION_X, x),
                        Emit(EV_ABS, ABS_MT_POSITION_Y, y),
                    ]);
                    if slot == 0 {
                        out.extend([Emit(EV_ABS, ABS_X, x), Emit(EV_ABS, ABS_Y, y)]);
                    }
                }
                2 | 4 | 6 => {
                    if let Some(slot) = slot {
                        self.slots.free(slot, &mut out);
                    }
                }
                7 => {
                    for slot in 0..Self::LIMIT {
                        if self.slots.ids[slot].is_some() {
                            self.slots.free(slot, &mut out);
                        }
                    }
                }
                _ => {}
            }
        }
        Self::fingers(before, self.slots.count(), &mut out);
        let button = buttons & 1 != 0;
        if button != std::mem::replace(&mut self.button, button) {
            out.push(Emit(EV_KEY, BTN_LEFT, i32::from(button)));
        }
        if out.is_empty() {
            return Ok(());
        }
        out.push(SYN);
        self.device.emit(&out)
    }
    pub(super) fn release(&mut self) -> Result<()> {
        let all = Contact {
            event: 7,
            id: 0,
            x: 0.,
            y: 0.,
        };
        self.apply(0, &[all])
    }
}

impl Injector {
    fn surface(&mut self) -> Option<(RECT, RECT)> {
        let rect = self.display()?;
        let screen = *self
            .virtual_screen
            .get_or_insert_with(display_rect::virtual_screen);
        Some((rect, screen))
    }
    pub(super) fn flush_touch_moves(&mut self) -> Result<()> {
        let mut moves = std::mem::take(&mut self.touch.moves);
        self.touch.write(&mut moves)
    }
    pub(super) fn cancel_touches(&mut self) -> Result<()> {
        self.touch.moves.clear();
        let mut out = vec![];
        for slot in 0..CONTACTS {
            if self.touch.slots.ids[slot].is_some() {
                self.touch.slots.free(slot, &mut out);
            }
        }
        if out.is_empty() {
            return Ok(());
        }
        out.push(Emit(EV_KEY, BTN_TOUCH, 0));
        let result = self.touch.write(&mut out);
        if result.is_err() {
            // Unplugging the device lifts what it held.
            self.touch.device = None;
        }
        result
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn touch(
        &mut self,
        event: u8,
        id: u32,
        x: f32,
        y: f32,
        pressure: f32,
        major: f32,
        minor: f32,
        rotation: u16,
    ) -> Result<()> {
        if event == 7 {
            return self.cancel_touches();
        }
        let known = self.touch.slots.find(id);
        if known.is_none() && event != 1 {
            // Touch screens report no hover.
            return Ok(());
        }
        let Some((rect, screen)) = self.surface() else {
            return Ok(());
        };
        if self.touch.device.is_none() {
            self.touch.device = Some(Touch::create()?);
        }
        let device = self.touch.device.as_ref().expect("created above");
        let place = placed(&mut self.touch.place, device, &self.output);
        let mut out = vec![];
        if matches!(event, 2 | 4 | 6) {
            let Some(slot) = known else { return Ok(()) };
            self.touch.slots.free(slot, &mut out);
            if self.touch.slots.count() == 0 {
                out.push(Emit(EV_KEY, BTN_TOUCH, 0));
            }
            return self.touch.write(&mut out);
        }
        let first = self.touch.slots.count() == 0;
        let slot = match known {
            Some(slot) => {
                out.push(Emit(EV_ABS, ABS_MT_SLOT, slot as i32));
                slot
            }
            None => match self.touch.slots.take(id, CONTACTS, &mut out) {
                Some(slot) => slot,
                None => bail!("touch pointer limit reached"),
            },
        };
        let (px, py) = axes(place, rect, screen, self.on_display(x, y));
        out.extend([
            Emit(EV_ABS, ABS_MT_POSITION_X, px),
            Emit(EV_ABS, ABS_MT_POSITION_Y, py),
        ]);
        let pressure = if pressure > 0. {
            (pressure.clamp(0., 1.) * 1024.) as i32
        } else {
            512
        };
        out.push(Emit(EV_ABS, ABS_MT_PRESSURE, pressure.max(1)));
        if major > 0. || minor > 0. {
            let size = |value: f32| {
                if value.is_nan() {
                    0
                } else {
                    (value.clamp(0., 1.) * RANGE as f32) as i32
                }
            };
            out.extend([
                Emit(EV_ABS, ABS_MT_TOUCH_MAJOR, size(major.max(minor))),
                Emit(EV_ABS, ABS_MT_TOUCH_MINOR, size(minor.min(major))),
            ]);
        }
        if rotation != u16::MAX {
            let half = i32::from(rotation % 180);
            let turned = if half > 90 { half - 180 } else { half };
            out.push(Emit(EV_ABS, ABS_MT_ORIENTATION, turned));
        }
        if slot == 0 {
            out.extend([Emit(EV_ABS, ABS_X, px), Emit(EV_ABS, ABS_Y, py)]);
        }
        if event == 3 {
            self.touch.moves.append(&mut out);
            return Ok(());
        }
        if first {
            out.push(Emit(EV_KEY, BTN_TOUCH, 1));
        }
        self.touch.write(&mut out)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pen(
        &mut self,
        event: u8,
        tool: u8,
        buttons: u8,
        x: f32,
        y: f32,
        pressure: f32,
        rotation: u16,
        tilt: u8,
        roll: u16,
    ) -> Result<()> {
        if matches!(event, 4 | 6 | 7) {
            return self.pen.cancel();
        }
        if self.pen.tool.is_none() && !matches!(event, 0 | 1) {
            return Ok(());
        }
        let Some((rect, screen)) = self.surface() else {
            return Ok(());
        };
        if self.pen.device.is_none() {
            self.pen.device = Some(Pen::create()?);
        }
        let mut out = vec![];
        let key = if tool == 2 {
            BTN_TOOL_RUBBER
        } else {
            BTN_TOOL_PEN
        };
        if self.pen.tool.is_some_and(|held| held != key) {
            // The eraser end takes over: one tool leaves before the other comes.
            self.pen.cancel()?;
        }
        if self.pen.tool.replace(key).is_none() {
            out.push(Emit(EV_KEY, key, 1));
        }
        let down = match event {
            0 | 2 => false,
            1 | 3 => true,
            _ => self.pen.down,
        };
        let device = self.pen.device.as_ref().expect("created above");
        let place = placed(&mut self.pen.place, device, &self.output);
        if event != 5 {
            let (px, py) = axes(place, rect, screen, self.on_display(x, y));
            out.extend([Emit(EV_ABS, ABS_X, px), Emit(EV_ABS, ABS_Y, py)]);
            let pressed = if !down {
                0
            } else if pressure > 0. {
                ((pressure.clamp(0., 1.) * 4095.) as i32).max(1)
            } else {
                2048
            };
            out.push(Emit(EV_ABS, ABS_PRESSURE, pressed));
            // A hovering client sends its distance in place of the pressure.
            let distance = if down {
                0
            } else {
                ((pressure.clamp(0., 1.) * 1024.) as i32).max(1)
            };
            out.push(Emit(EV_ABS, ABS_DISTANCE, distance));
            if let Some((tilt_x, tilt_y)) = tilt_axes(tilt, rotation) {
                out.extend([
                    Emit(EV_ABS, ABS_TILT_X, tilt_x),
                    Emit(EV_ABS, ABS_TILT_Y, tilt_y),
                ]);
            }
            if roll != u16::MAX {
                out.push(Emit(EV_ABS, ABS_Z, i32::from(roll % 360) - 180));
            }
        }
        if down != std::mem::replace(&mut self.pen.down, down) {
            out.push(Emit(EV_KEY, BTN_TOUCH, i32::from(down)));
        }
        // 1 primary, 2 secondary, 4 tertiary.
        out.extend([
            Emit(EV_KEY, BTN_STYLUS, i32::from(buttons & 1 != 0)),
            Emit(EV_KEY, BTN_STYLUS2, i32::from(buttons & 6 != 0)),
            SYN,
        ]);
        let result = self.pen.device.as_ref().expect("created above").emit(&out);
        if result.is_err() {
            self.pen = Pen::default();
        }
        result
    }
    pub(super) fn touchpad_packet(
        &mut self,
        buttons: u8,
        width_mm: u16,
        height_mm: u16,
        contacts: &[Contact],
    ) {
        if self.touchpad_refused || !self.policy.native_touchpad {
            return;
        }
        let size = (width_mm, height_mm);
        if self.touchpad.as_ref().is_none_or(|pad| pad.size != size) {
            self.touchpad = None;
            match Touchpad::create(size) {
                Ok(pad) => {
                    tracing::info!(width_mm, height_mm, "virtual touchpad plugged");
                    self.warnings.clear("touchpad");
                    self.touchpad = Some(pad);
                }
                Err(error) => {
                    self.touchpad_refused = true;
                    self.warnings.set(
                        "touchpad",
                        format!("The client's touchpad cannot be used: {error:#}"),
                    );
                    return;
                }
            }
        }
        if let Some(pad) = &mut self.touchpad
            && let Err(error) = pad.apply(buttons, contacts)
        {
            tracing::warn!(error = %format!("{error:#}"), "the virtual touchpad refused a report");
            self.touchpad = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contacts_map_onto_the_streams_display() {
        let screen = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let right = RECT {
            left: 1920,
            ..screen
        };
        let (x, y) = axes(Place::Desktop, right, screen, (0., 0.5));
        assert!((x - RANGE / 2).abs() < 20 && (y - RANGE / 2).abs() < 40);
        assert_eq!(axes(Place::Output, right, screen, (1., 0.)), (RANGE, 0));
    }
    #[test]
    fn tilt_is_split_by_its_direction() {
        assert_eq!(tilt_axes(u8::MAX, 0), None);
        assert_eq!(tilt_axes(0, 90), Some((0, 0)));
        let (x, y) = tilt_axes(45, 90).unwrap();
        assert_eq!((x.abs(), y), (45, 0));
    }
    #[test]
    fn slots_are_reused() {
        let mut slots = Slots::default();
        let mut out = vec![];
        assert_eq!(slots.take(7, 2, &mut out), Some(0));
        assert_eq!(slots.take(9, 2, &mut out), Some(1));
        assert_eq!(slots.take(11, 2, &mut out), None);
        slots.free(0, &mut out);
        assert_eq!(slots.take(11, 2, &mut out), Some(0));
        assert_eq!(slots.count(), 2);
    }
}
