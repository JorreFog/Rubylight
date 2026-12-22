//! Xbox controllers as the kernel's `xpad` driver presents them.
use super::super::uinput::{
    Axis, BUS_USB, Description, Device, EV_ABS, EV_FF, EV_KEY, EV_UINPUT, Emit, FF_GAIN, SYN,
    UI_FF_ERASE, UI_FF_UPLOAD,
};
use rubylight_vgamepad_proto::protocol::{InputStateRequest, Profile, button_mask as button};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Model {
    Xbox360,
    XboxOne,
    XboxSeries,
}
impl Model {
    pub(super) fn of(profile: Profile) -> Self {
        match profile {
            Profile::XboxSeries => Self::XboxSeries,
            _ => Self::XboxOne,
        }
    }
    /// The name, and the product and version of Microsoft's.
    fn identity(self) -> (&'static str, u16, u16) {
        match self {
            Self::Xbox360 => ("Microsoft X-Box 360 pad", 0x028e, 0x0110),
            Self::XboxOne => ("Microsoft X-Box One S pad", 0x02ea, 0x0408),
            Self::XboxSeries => ("Microsoft Xbox Series S|X Controller", 0x0b12, 0x0509),
        }
    }
    fn trigger_maximum(self) -> i32 {
        match self {
            Self::XboxOne | Self::XboxSeries => 1023,
            Self::Xbox360 => 255,
        }
    }
    fn keys(self) -> impl Iterator<Item = (u32, u16)> {
        KEYS.into_iter().filter(move |(mask, _)| match *mask {
            button::MISC => self == Self::XboxSeries,
            button::PADDLE_1 | button::PADDLE_2 | button::PADDLE_3 | button::PADDLE_4 => {
                matches!(self, Self::XboxOne | Self::XboxSeries)
            }
            _ => true,
        })
    }
}
/// `BTN_*` codes of `linux/input-event-codes.h` as `xpad` uses them.
const KEYS: [(u32, u16); 16] = [
    (button::SOUTH, 0x130),
    (button::EAST, 0x131),
    (button::WEST, 0x133),
    (button::NORTH, 0x134),
    (button::LEFT_SHOULDER, 0x136),
    (button::RIGHT_SHOULDER, 0x137),
    (button::BACK, 0x13a),
    (button::START, 0x13b),
    (button::HOME, 0x13c),
    (button::LEFT_STICK, 0x13d),
    (button::RIGHT_STICK, 0x13e),
    // BTN_TRIGGER_HAPPY5 to 8.
    (button::PADDLE_1, 0x2c4),
    (button::PADDLE_2, 0x2c5),
    (button::PADDLE_3, 0x2c6),
    (button::PADDLE_4, 0x2c7),
    // KEY_RECORD, the Share button.
    (button::MISC, 167),
];
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_Z: u16 = 2;
const ABS_RX: u16 = 3;
const ABS_RY: u16 = 4;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

/// An effect a game uploaded, and until when it plays.
struct Effect {
    motors: (u16, u16),
    length: Option<Duration>,
    delay: Duration,
    playing: Option<(Instant, Option<Instant>)>,
}
struct Motors {
    effects: BTreeMap<i16, Effect>,
    gain: u16,
    last: (u16, u16),
}
impl Motors {
    fn new() -> Self {
        Self {
            effects: BTreeMap::new(),
            gain: u16::MAX,
            last: (0, 0),
        }
    }
    fn play(&mut self, id: i16, times: i32, now: Instant) {
        if let Some(effect) = self.effects.get_mut(&id) {
            effect.playing = (times > 0).then(|| {
                let start = now + effect.delay;
                (
                    start,
                    effect.length.map(|length| start + length * times as u32),
                )
            });
        }
    }
    /// The motors now, when they changed, and the time to look again.
    fn rumble(&mut self, now: Instant) -> (Option<(u16, u16)>, Option<Duration>) {
        let mut next: Option<Instant> = None;
        let mut motors = (0u16, 0u16);
        for effect in self.effects.values_mut() {
            let Some((start, end)) = effect.playing else {
                continue;
            };
            if end.is_some_and(|end| now >= end) {
                effect.playing = None;
                continue;
            }
            let turn = if now < start { Some(start) } else { end };
            next = match (next, turn) {
                (Some(next), Some(turn)) => Some(next.min(turn)),
                (next, turn) => next.or(turn),
            };
            if now >= start {
                motors.0 = motors.0.saturating_add(effect.motors.0);
                motors.1 = motors.1.saturating_add(effect.motors.1);
            }
        }
        let scaled = |motor: u16| (u32::from(motor) * u32::from(self.gain) / 0xffff) as u16;
        let motors = (scaled(motors.0), scaled(motors.1));
        let changed = std::mem::replace(&mut self.last, motors) != motors;
        (
            changed.then_some(motors),
            next.map(|next| next.saturating_duration_since(now)),
        )
    }
}

pub(super) struct Pad {
    device: Device,
    model: Model,
    /// What the kernel was told last.
    last: Mutex<InputStateRequest>,
    motors: Mutex<Motors>,
}
impl Pad {
    pub(super) fn create(model: Model, slot: u32) -> anyhow::Result<Self> {
        let (name, product, version) = model.identity();
        let stick = Axis {
            minimum: -32768,
            maximum: 32767,
            fuzz: 16,
            flat: 128,
            ..Axis::default()
        };
        let trigger = Axis {
            maximum: model.trigger_maximum(),
            ..Axis::default()
        };
        let hat = Axis {
            minimum: -1,
            maximum: 1,
            ..Axis::default()
        };
        let device = Device::create(Description {
            name,
            id: Some((BUS_USB, 0x045e, product, version)),
            phys: Some(&format!("rubylight/input{slot}")),
            keys: &mut model.keys().map(|(_, key)| key),
            relative: &[],
            axes: &[
                (ABS_X, stick),
                (ABS_Y, stick),
                (ABS_Z, trigger),
                (ABS_RX, stick),
                (ABS_RY, stick),
                (ABS_RZ, trigger),
                (ABS_HAT0X, hat),
                (ABS_HAT0Y, hat),
            ],
            properties: &[],
            force_feedback: true,
            leds: &[],
        })?;
        Ok(Self {
            device,
            model,
            last: Mutex::default(),
            motors: Mutex::new(Motors::new()),
        })
    }
    pub(super) fn fd(&self) -> i32 {
        self.device.fd()
    }
    pub(super) fn submit(&self, state: &InputStateRequest) -> std::io::Result<()> {
        let mut last = super::lock(&self.last);
        let events = changes(self.model, &last, state);
        if !events.is_empty() {
            self.device.emit(&events).map_err(std::io::Error::other)?;
        }
        *last = *state;
        Ok(())
    }
    /// Takes the effects games upload, start and stop.
    pub(super) fn answer(&self, now: Instant) {
        while let Some(event) = self.device.read() {
            let mut motors = super::lock(&self.motors);
            match (event.type_, event.code) {
                (EV_UINPUT, UI_FF_UPLOAD) => {
                    if let Some(effect) = self.device.upload(event.value) {
                        let playing = motors.effects.get(&effect.id).and_then(|old| old.playing);
                        motors.effects.insert(
                            effect.id,
                            Effect {
                                motors: effect.rumble().unwrap_or_default(),
                                length: (effect.length_ms > 0)
                                    .then(|| Duration::from_millis(effect.length_ms.into())),
                                delay: Duration::from_millis(effect.delay_ms.into()),
                                playing,
                            },
                        );
                    }
                }
                (EV_UINPUT, UI_FF_ERASE) => {
                    if let Some(id) = self.device.erase(event.value) {
                        motors.effects.remove(&id);
                    }
                }
                (EV_FF, FF_GAIN) => motors.gain = event.value.clamp(0, 0xffff) as u16,
                (EV_FF, id) => motors.play(id as i16, event.value, now),
                _ => {}
            }
        }
    }
    pub(super) fn rumble(&self, now: Instant) -> (Option<(u16, u16)>, Option<Duration>) {
        super::lock(&self.motors).rumble(now)
    }
}
/// The events between two states, ended by a report.
fn changes(model: Model, from: &InputStateRequest, to: &InputStateRequest) -> Vec<Emit> {
    let hat = |state: &InputStateRequest, low: u32, high: u32| {
        i32::from(state.buttons & high != 0) - i32::from(state.buttons & low != 0)
    };
    let trigger = |value: u8| i32::from(value) * model.trigger_maximum() / 255;
    let axes = |state: &InputStateRequest| {
        [
            (ABS_X, i32::from(state.left_x)),
            // Up is negative here.
            (ABS_Y, !i32::from(state.left_y)),
            (ABS_Z, trigger(state.left_trigger)),
            (ABS_RX, i32::from(state.right_x)),
            (ABS_RY, !i32::from(state.right_y)),
            (ABS_RZ, trigger(state.right_trigger)),
            (ABS_HAT0X, hat(state, button::DPAD_LEFT, button::DPAD_RIGHT)),
            (ABS_HAT0Y, hat(state, button::DPAD_UP, button::DPAD_DOWN)),
        ]
    };
    let mut events: Vec<Emit> = model
        .keys()
        .filter(|(mask, _)| (from.buttons ^ to.buttons) & mask != 0)
        .map(|(mask, key)| Emit(EV_KEY, key, i32::from(to.buttons & mask != 0)))
        .collect();
    events.extend(
        axes(from)
            .into_iter()
            .zip(axes(to))
            .filter(|(from, to)| from != to)
            .map(|(_, (axis, value))| Emit(EV_ABS, axis, value)),
    );
    if !events.is_empty() {
        events.push(SYN);
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triples(events: &[Emit]) -> Vec<(u16, u16, i32)> {
        events.iter().map(|e| (e.0, e.1, e.2)).collect()
    }

    #[test]
    fn only_changes_are_sent_with_xpads_codes_and_directions() {
        let rest = InputStateRequest::default();
        let held = InputStateRequest {
            buttons: button::SOUTH | button::DPAD_UP | button::MISC,
            left_y: i16::MAX,
            right_trigger: 255,
            ..rest
        };
        assert_eq!(
            triples(&changes(Model::XboxOne, &rest, &held)),
            [
                (EV_KEY, 0x130, 1),
                (EV_ABS, ABS_Y, -32768),
                (EV_ABS, ABS_RZ, 1023),
                (EV_ABS, ABS_HAT0Y, -1),
                (0, 0, 0)
            ],
            "an Xbox One controller has no Share button"
        );
        assert!(triples(&changes(Model::XboxSeries, &rest, &held)).contains(&(EV_KEY, 167, 1)));
        assert!(triples(&changes(Model::Xbox360, &rest, &held)).contains(&(EV_ABS, ABS_RZ, 255)));
        assert!(changes(Model::XboxOne, &held, &held).is_empty());
    }

    #[test]
    fn effects_add_up_end_and_follow_the_gain() {
        let now = Instant::now();
        let after = |ms| now + Duration::from_millis(ms);
        let mut motors = Motors::new();
        let effect = |motors, ms: Option<u64>| Effect {
            motors,
            length: ms.map(Duration::from_millis),
            delay: Duration::ZERO,
            playing: None,
        };
        motors.effects.insert(0, effect((0x4000, 0), Some(100)));
        motors.effects.insert(1, effect((0xf000, 0x1000), None));
        motors.play(0, 2, now);
        assert_eq!(
            motors.rumble(now),
            (Some((0x4000, 0)), Some(Duration::from_millis(200)))
        );
        assert_eq!(motors.rumble(after(10)).0, None, "nothing changed");
        motors.play(1, 1, after(10));
        assert_eq!(motors.rumble(after(20)).0, Some((0xffff, 0x1000)));
        assert_eq!(motors.rumble(after(200)), (Some((0xf000, 0x1000)), None));
        motors.gain = 0x7fff;
        assert_eq!(motors.rumble(after(201)).0, Some((0x77ff, 0x07ff)));
        motors.play(1, 0, after(202));
        assert_eq!(motors.rumble(after(203)), (Some((0, 0)), None));
    }
}
