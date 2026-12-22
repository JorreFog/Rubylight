//! Which player's instance a stream's controller belongs to.
use crate::input::PadReport;
use anyhow::Result;
use butterpollo_input_policy::input::Input;
use butterpollo_session::nucleus::coop::MAX_PLAYERS;
use std::time::{Duration, Instant};

pub const RETIRE_TIMEOUT: Duration = Duration::from_secs(3);
const RELEASE_SETTLE: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(20);
pub const KEYBOARD_MOUSE_LIMIT: &str = "Co-op streams take controller input only: keyboard, mouse, touch and pen cannot reach one player's game instance yet";
pub const SECOND_CONTROLLER_LIMIT: &str = "Each co-op player has one controller: only this device's first controller reaches its game instance";
pub const CONTROLLER_AHEAD: &str = "nucleus_controller_ahead";

pub trait XInput: Send {
    fn connected(&mut self) -> Result<[bool; MAX_PLAYERS]>;
}
pub fn free(_xinput: &mut dyn XInput) -> Result<usize> {
    Err(super::unsupported())
}
/// Windows' numbered controller slots, which Linux does not have.
pub struct System(super::Never);
impl System {
    pub fn open() -> Result<Self> {
        Err(super::unsupported())
    }
}
impl XInput for System {
    fn connected(&mut self) -> Result<[bool; MAX_PLAYERS]> {
        match self.0 {}
    }
}
/// Run `release`, which unplugs other streams' controllers and returns how
/// many pads they had plugged in, then wait until XInput shows that many
/// fewer controllers, so the session's [`free`] and [`plug`] don't see one
/// still leaving. Pads that never reached XInput (PlayStation and Switch
/// profiles) end the wait after [`RELEASE_SETTLE`].
pub fn released(xinput: &mut dyn XInput, release: impl FnOnce() -> Result<u32>) -> Result<()> {
    let count = |connected: [bool; MAX_PLAYERS]| connected.iter().filter(|c| **c).count();
    let before = count(xinput.connected()?);
    let plugged = release()? as usize;
    if plugged == 0 {
        return Ok(());
    }
    let wanted = before.saturating_sub(plugged);
    let deadline = Instant::now() + RELEASE_SETTLE;
    loop {
        let now = count(xinput.connected()?);
        if now <= wanted {
            return Ok(());
        }
        if Instant::now() >= deadline {
            tracing::info!(
                before,
                now,
                plugged,
                "Co-op helper: some released controllers were not XInput controllers"
            );
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
}
/// Why a player's input event did not reach a pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// The slot's pad is fixed for the session: arrivals, sensors, battery
    /// and haptics settings of the client's controller do not change it.
    Ignored,
    /// Keyboard, mouse, touch or pen: [`KEYBOARD_MOUSE_LIMIT`].
    KeyboardMouse,
    /// A controller other than the client's first: [`SECOND_CONTROLLER_LIMIT`].
    SecondController,
}
impl Dropped {
    /// What the stream tells the player, when it tells them anything.
    pub fn limit(self) -> Option<&'static str> {
        match self {
            Self::Ignored => None,
            Self::KeyboardMouse => Some(KEYBOARD_MOUSE_LIMIT),
            Self::SecondController => Some(SECOND_CONTROLLER_LIMIT),
        }
    }
}
/// Slot `slot`'s pad state from a client's controller `event`, in a session
/// of `players` pads. The client's first controller (the lowest it reports
/// connected) plays; the pad keeps every slot's pad plugged, since the
/// thread unplugs pads missing from `active`.
pub fn route(event: Input, slot: usize, players: usize) -> Result<Input, Dropped> {
    let all = ((1u32 << players) - 1) as u16;
    match event {
        Input::Controller {
            id,
            active,
            buttons,
            left_trigger,
            right_trigger,
            sticks,
        } => {
            // A client whose routed (lowest) controller left — either the last one
            // (`active == 0`) or a lower id than any remaining controller — sends one
            // last state: the slot's pad is released, never unplugged.
            let released = active == 0 || u32::from(id) < active.trailing_zeros();
            if !released && id != active.trailing_zeros() as u16 {
                return Err(Dropped::SecondController);
            }
            Ok(Input::Controller {
                id: slot as u16,
                active: all,
                buttons: if released { 0 } else { buttons },
                left_trigger: if released { 0 } else { left_trigger },
                right_trigger: if released { 0 } else { right_trigger },
                sticks: if released { [0; 4] } else { sticks },
            })
        }
        Input::Relative { .. }
        | Input::Absolute { .. }
        | Input::MouseButton { .. }
        | Input::Scroll { .. }
        | Input::Keyboard { .. }
        | Input::Text(_)
        | Input::Touch { .. }
        | Input::Pen { .. }
        | Input::Touchpad { .. } => Err(Dropped::KeyboardMouse),
        _ => Err(Dropped::Ignored),
    }
}
/// The client's controller a pad's feedback is for: slot k's pad is
/// controller k; the player's own is their first, 0.
pub fn feedback(report: PadReport, players: usize) -> Option<(usize, PadReport)> {
    match report {
        PadReport::Feedback { id, kind, data } if usize::from(id) < players => {
            Some((usize::from(id), PadReport::Feedback { id: 0, kind, data }))
        }
        _ => None,
    }
}
