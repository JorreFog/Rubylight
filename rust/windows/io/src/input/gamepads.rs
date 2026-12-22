//! Virtual gamepad lifecycle, controller reports, and feedback.
//! Updated 2026-12-21 to skip repeated removal work for a settled controller mask.
//! Updated 2026-12-22 to replace USB/IP pads whose connection broke.

use super::*;
use butterpollo_input_policy::{
    input_policy::{
        VHF_STEAM_CONTROLLER, VHF_SWITCH_JOYCON_LEFT, VHF_SWITCH_JOYCON_RIGHT, VIGEM_DS4,
    },
    steam_pad,
};

#[cfg_attr(target_os = "linux", path = "gamepads/attach.rs")]
mod attach;
#[cfg_attr(target_os = "linux", path = "gamepads/feedback.rs")]
mod feedback;
#[cfg_attr(target_os = "linux", path = "gamepads/slots.rs")]
mod slots;
#[cfg_attr(target_os = "linux", path = "gamepads/submit.rs")]
mod submit;
#[cfg_attr(target_os = "linux", path = "gamepads/touch.rs")]
mod touch;

use attach::profile_name;
#[cfg(test)]
use attach::{steam_controller_fallback, steam_controls_fallback, switch_fallback};
#[cfg(test)]
use feedback::{FEEDBACK_DRAIN, poll_feedback};
use feedback::{FeedbackFailure, SlotFeedbackCounters};
/// Default client motion sensor request rate (Hz) for DualSense, DS4, and Switch Pro profiles.
pub(in crate::input) const DEFAULT_MOTION_RATE_HZ: u16 = 200;
/// Motion sensor request rate (Hz) for `vhf_steam` (matches the Steam Controller 2026's 4 ms HID cadence).
pub(in crate::input) const VHF_STEAM_MOTION_RATE_HZ: u16 = 250;
#[cfg(windows)]
pub(super) use slots::interface_present;
#[cfg(windows)]
pub use slots::open_interface;
#[cfg(test)]
use slots::reclaim;
use slots::{SLOTS, STRANDED, device_removed, plug_in_free_slot, reclaim_until_lost};
pub(super) use slots::{Slot, request};
#[cfg(test)]
use submit::profile_button_word;
pub(super) use touch::GamepadTouchRequest;
use touch::{CCAP_DUAL_TOUCHPAD, gamepad_touch_request};

pub struct Gamepads {
    backend: gamepad_backend::Backend,
    pub(super) active: BTreeMap<u16, u16>,
    /// Mask whose removal work finished successfully. Invalidate when
    /// something outside a controller state can add an absent slot.
    reconciled: Option<u16>,
    profile: u16,
    available: u32,
    profiles: BTreeMap<u16, u16>,
    arrivals: BTreeMap<u16, (u8, u16)>,
    states: BTreeMap<u16, (Event, butterpollo_input_policy::input_policy::BackButton)>,
    /// Last controller state successfully submitted to the VHF backend per slot,
    /// used to suppress identical repeats on `VHF_STEAM_CONTROLLER` (nightjar#395).
    last_submitted_state: BTreeMap<u16, steam_pad::ControllerState>,
    policy: butterpollo_input_policy::input_policy::Policy,
    started: std::time::Instant,
    pointers: BTreeMap<(u8, u32), u8>,
    unsupported_touchpads: BTreeSet<u8>,
    /// The last feedback report forwarded for each controller.
    last_feedback: BTreeMap<u16, (u16, Vec<u8>)>,
    feedback_failures: BTreeMap<u16, FeedbackFailure>,
    /// Feedback reports read from the driver since the thread last asked.
    feedback_drained: usize,
    /// Compact 12-byte per-slot feedback counters logged once when a controller unplugs.
    slot_feedback: [SlotFeedbackCounters; 16],
    /// When each pad the driver's device lost was last created again: a driver
    /// that stays gone is asked [`RECREATE_RETRY`] apart for that pad, from
    /// the input path and the feedback poll, not at every state and poll.
    recreated_at: BTreeMap<u16, Instant>,
    /// Controllers the client removed but whose pad the driver would not
    /// unplug. They stay in `active` and later states retry the unplug; a
    /// feedback poll must never create one again, or a pad nobody has
    /// reappears after sleep.
    dropped: BTreeSet<u16>,
    /// Steam Deck clients' controllers attached as real Steam Decks.
    pub(super) decks: BTreeMap<u16, steam_deck_pad::DeckPad>,
    /// Controllers a Steam Deck could not be attached for; they keep their
    /// VHF pad until they arrive again.
    deck_failed: BTreeSet<u16>,
    /// Whether Steam was running when each controller carrying on-screen Steam Controller
    /// controls arrived under Automatic. Asked once per connection: `ensure` plugs a pad again
    /// when its profile changes, and Steam starting later must not swap it. Forgotten when the
    /// controller arrives again or leaves.
    steam_at_arrival: BTreeMap<u16, bool>,
    /// How Steam is looked for; tests answer instead.
    steam_running: fn() -> bool,
    /// Controllers whose on-screen Steam Controller controls got another pad in an app started
    /// through Steam: the session's warning stays while any does.
    steam_fallbacks: BTreeSet<u16>,
    /// [`Gamepads::steam_at_arrival`] of the pads before, closed after the
    /// driver refused their handle: each controller's replayed arrival keeps
    /// its answer instead of asking again (#138).
    carried_steam: BTreeMap<u16, bool>,
    pub(super) dualsenses: BTreeMap<u16, dualsense_pad::DualSensePad>,
    dualsense_failed: BTreeSet<u16>,
    /// Controllers attached as Switch 2 Pro Controllers over usbip-win2.
    pub(super) switch2s: BTreeMap<u16, switch2_pad::Switch2Pad>,
    /// Controllers a Switch 2 Pro Controller could not be attached for; they
    /// keep their VHF pad until they arrive again.
    switch2_failed: BTreeSet<u16>,
    /// Controllers whose USB/IP pad had no connection to usbip-win2 at the last look, and when
    /// that was ([`Gamepads::replace_unlinked_usb_pads`]).
    usb_unlinked: BTreeSet<u16>,
    usb_checked_at: Option<Instant>,
    /// When a controller's USB/IP pad last lost its connection. It is attached again, but a loss
    /// soon after another counts as a failed attach until the controller arrives again.
    usb_lost_at: BTreeMap<u16, Instant>,
    /// Controllers that lost their pad so, whose client is still to be told to stop rumbling.
    usb_stopped: Vec<u16>,
    /// The battery state and percentage each controller's client last reported. Clients report
    /// a change only, so a pad made later gets it from here ([`Gamepads::restore_battery`]).
    batteries: BTreeMap<u16, (u8, u8)>,
    /// USB vendor and product of each controller whose client said which it
    /// is (0x55000080), sent before its arrival.
    identities: BTreeMap<u16, (u16, u16)>,
    warnings: std::sync::Arc<butterpollo_session::session::Warnings>,
    /// Each Steam Controller client's real firmware attributes, applied
    /// again whenever its pad is plugged anew.
    steam_attributes: BTreeMap<u16, steam_pad::SteamAttributes>,
    /// Pre-arrival `0x5500_0008` attributes buffered until `Event::Arrival` confirms
    /// `LI_CTYPE_STEAM` + `LI_CCAP_STEAM_ATTRIBUTES` (discarded for any other arrival).
    pending_steam_attributes: BTreeMap<u16, steam_pad::SteamAttributes>,
    /// Haptic reports for Steam Controller pads whose client has no real pads:
    /// the gamepad thread synthesizes rumble from them.
    steam_haptics: Vec<steam_pad::SteamHaptic>,
    /// Whether the installed driver answered the attributes request as one
    /// that predates it; logged once.
    steam_attributes_unsupported: bool,
    /// The driver refused this handle ([`gamepad_backend::DriverLost`]): the
    /// gamepad thread closes these pads and opens the driver again (#138).
    lost: bool,
    /// Completed background USB/IP pad attaches waiting to be installed.
    pub(super) attaches:
        std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<attach::CompletedAttach>>>,
    /// Lock-free readiness flag paired with `attaches` so 250–1000 Hz `apply()` / `attach_ready()`
    /// skip locking `attaches` when no background attach has completed.
    pub(super) attach_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// In-flight USB/IP pad attaches keyed by kind and controller ID -> generation.
    pub(super) attaching: BTreeMap<(attach::AttachKind, u16), u64>,
    /// Cancellation flags paired with in-flight `attaching` entries.
    pub(super) attach_cancels:
        BTreeMap<(attach::AttachKind, u16), std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Bitmask of controllers that received non-zero gyroscope samples since connect/release,
    /// so `release_all()` zeroes their gyro on silence/Couch Menu/park without sending
    /// spurious motion packets to non-gyro controllers.
    motion_seen: u16,
    /// Background USB/IP pad detaches still holding a [`Slot`], joined before reusing `id` or teardown.
    /// Those of [`LOST_PAD`] are joined at teardown only, or when every slot is taken.
    pub(super) detaching: Vec<(u16, std::thread::JoinHandle<()>)>,
    next_attach_gen: u64,
    /// Wakes the owning gamepad thread when a background attach finishes.
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Controller slot currently holding Guide/Home (`0x0400`) via `guide_button_hotkey`.
    guide_override: Option<u16>,
    /// Controllers whose async USB/IP attach completed with motion sensors and need a motion request.
    pending_motion_requests: Vec<(u8, u16)>,
    /// Test hook overriding USB/IP background plug without calling `usbip.exe`.
    #[cfg(test)]
    pub(super) test_attach_hook: Option<TestAttachHook>,
}

#[cfg(test)]
pub(super) type TestAttachHook =
    std::sync::Arc<dyn Fn(attach::AttachKind, u16) -> Result<()> + Send + Sync>;

/// What pads closed after the driver refused their handle hand to the pads
/// opened next (#138).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PadMemory {
    /// Whether Steam was running at each controller's arrival.
    pub(super) steam_at_arrival: BTreeMap<u16, bool>,
    /// Controllers left without a Steam Controller, whose warning is up.
    pub(super) steam_fallbacks: BTreeSet<u16>,
    /// Each controller's last reported battery.
    pub(super) batteries: BTreeMap<u16, (u8, u8)>,
}

/// How often each pad the driver's device lost is created again while the
/// driver keeps refusing, so a sleep that leaves the driver gone is not asked
/// at every controller state or 8 ms feedback poll.
const RECREATE_RETRY: Duration = Duration::from_secs(1);

/// The ID in [`Gamepads::detaching`] of pads whose connection broke, no controller's own. Windows
/// has unplugged them already, so the controller's next pad need not wait for usbip.exe, which
/// would hold up the client's other controllers for as long.
const LOST_PAD: u16 = u16::MAX;

fn retain_usb_pads<T: Send + 'static>(
    pads: &mut BTreeMap<u16, T>,
    active: u16,
    detaching: &mut Vec<(u16, std::thread::JoinHandle<()>)>,
) {
    for (id, pad) in pads.extract_if(.., |id, _| active & (1 << *id) == 0) {
        spawn_usb_detach(detaching, id, pad);
    }
}

fn spawn_usb_detach<T: Send + 'static>(
    detaching: &mut Vec<(u16, std::thread::JoinHandle<()>)>,
    id: u16,
    pad: T,
) {
    detaching.retain(|(_, h)| !h.is_finished());
    // If thread creation fails, dropping `Err` drops the closure and `pad` inline.
    if let Ok(handle) = std::thread::Builder::new()
        .name("usbip-detach".into())
        .spawn(move || drop(pad))
    {
        detaching.push((id, handle));
    }
}

impl Gamepads {
    pub(super) fn detach_usb_pad<T: Send + 'static>(&mut self, id: u16, pad: T) {
        spawn_usb_detach(&mut self.detaching, id, pad);
    }
    pub(super) fn wait_detach(&mut self, target: Option<u16>) {
        let mut keep = Vec::new();
        for (id, handle) in self.detaching.drain(..) {
            if target.is_none_or(|wanted| wanted == id) {
                let _ = handle.join();
            } else if !handle.is_finished() {
                keep.push((id, handle));
            } else {
                let _ = handle.join();
            }
        }
        self.detaching = keep;
    }
    pub(super) fn wait_detach_before_plug(&mut self, id: u16) {
        self.wait_detach(Some(id));
        if !self.detaching.is_empty() && SLOTS.lock().unwrap().iter().all(|&used| used) {
            self.wait_detach(None);
        }
    }
    pub(super) fn set_warnings(
        &mut self,
        warnings: std::sync::Arc<butterpollo_session::session::Warnings>,
    ) {
        self.warnings = warnings;
    }
    pub(super) fn preserves_native_paddles(&self, id: u16) -> bool {
        self.decks.contains_key(&id)
            || self.switch2s.contains_key(&id)
            || matches!(
                self.profiles.get(&id).copied(),
                Some(VHF_STEAM_CONTROLLER | VHF_SWITCH_JOYCON_LEFT | VHF_SWITCH_JOYCON_RIGHT)
            )
    }
    pub(super) fn apply_back_grips_for_profile(
        &self,
        id: u16,
        buttons: u32,
        left_trigger: u8,
        right_trigger: u8,
    ) -> (u32, u8, u8) {
        if self.preserves_native_paddles(id) {
            (buttons, left_trigger, right_trigger)
        } else {
            self.policy
                .map_back_grips(buttons, left_trigger, right_trigger)
        }
    }
    pub(super) fn set_policy(
        &mut self,
        policy: butterpollo_input_policy::input_policy::Policy,
    ) -> Result<()> {
        self.reconciled = None;
        let was_steam = self.policy.steam_app;
        self.policy = policy;
        if !was_steam && self.policy.steam_app {
            self.steam_at_arrival.clear();
        }
        let ids: Vec<u16> = self.active.keys().copied().collect();
        let mut failure = None;
        for id in ids {
            if self.dropped.contains(&id) {
                continue;
            }
            if let Err(error) = self.ensure_and_seed(id) {
                failure.get_or_insert(error);
                continue;
            }
            if let Some(&(kind, capabilities)) = self.arrivals.get(&id) {
                let pad = if self.dualsenses.contains_key(&id) {
                    Some(butterpollo_input_policy::input_policy::VHF_DUALSENSE)
                } else {
                    self.profiles.get(&id).copied()
                };
                match pad {
                    Some(profile) => self.note_steam_controls(id, kind, capabilities, profile),
                    None => self.forget_steam_fallback(id),
                }
            }
        }
        self.note(failure.map_or(Ok(()), Err))
    }
    pub fn open(profile: u16) -> Result<Self> {
        Self::open_options(
            profile,
            butterpollo_input_policy::input_policy::Policy::resolve(&Default::default())?,
            Default::default(),
        )
    }
    pub(super) fn open_options(
        profile: u16,
        policy: butterpollo_input_policy::input_policy::Policy,
        warnings: std::sync::Arc<butterpollo_session::session::Warnings>,
    ) -> Result<Self> {
        let (backend, available) = gamepad_backend::Backend::open(profile)?;
        Ok(Self {
            backend,
            active: BTreeMap::new(),
            reconciled: None,
            profile: if profile == VHF_AUTO { 0 } else { profile },
            available,
            profiles: BTreeMap::new(),
            arrivals: BTreeMap::new(),
            states: BTreeMap::new(),
            last_submitted_state: BTreeMap::new(),
            policy,
            started: std::time::Instant::now(),
            pointers: BTreeMap::new(),
            unsupported_touchpads: BTreeSet::new(),
            last_feedback: BTreeMap::new(),
            feedback_failures: BTreeMap::new(),
            feedback_drained: 0,
            slot_feedback: [SlotFeedbackCounters::default(); 16],
            recreated_at: BTreeMap::new(),
            dropped: BTreeSet::new(),
            decks: BTreeMap::new(),
            deck_failed: BTreeSet::new(),
            steam_at_arrival: BTreeMap::new(),
            steam_running: steam_deck_pad::steam_running,
            steam_fallbacks: BTreeSet::new(),
            carried_steam: BTreeMap::new(),
            dualsenses: BTreeMap::new(),
            dualsense_failed: BTreeSet::new(),
            switch2s: BTreeMap::new(),
            switch2_failed: BTreeSet::new(),
            usb_unlinked: BTreeSet::new(),
            usb_checked_at: None,
            usb_lost_at: BTreeMap::new(),
            usb_stopped: Vec::new(),
            batteries: BTreeMap::new(),
            identities: BTreeMap::new(),
            warnings,
            steam_attributes: BTreeMap::new(),
            pending_steam_attributes: BTreeMap::new(),
            steam_haptics: Vec::new(),
            steam_attributes_unsupported: false,
            lost: false,
            attaches: Default::default(),
            attach_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            attaching: BTreeMap::new(),
            attach_cancels: BTreeMap::new(),
            motion_seen: 0,
            detaching: Vec::new(),
            next_attach_gen: 0,
            wake: None,
            guide_override: None,
            pending_motion_requests: Vec::new(),
            #[cfg(test)]
            test_attach_hook: None,
        })
    }
    fn reconcile_controllers(&mut self, active: u16) -> Result<()> {
        // Motion is on a different channel and may arrive after removal.
        self.motion_seen &= active;
        if self.reconciled == Some(active) {
            return Ok(());
        }
        // An early return on driver loss cannot certify either mask.
        self.reconciled = None;
        // Only clear identities for slots that were already present and just left,
        // preserving a pre-arrival ControllerIdentity sent before its Arrival while
        // another controller is active.
        let left_mask = self
            .arrivals
            .keys()
            .chain(self.active.keys())
            .chain(self.decks.keys())
            .chain(self.dualsenses.keys())
            .chain(self.switch2s.keys())
            .fold(0u16, |mask, i| mask | (1 << i))
            & !active;
        retain_usb_pads(&mut self.decks, active, &mut self.detaching);
        retain_usb_pads(&mut self.dualsenses, active, &mut self.detaching);
        retain_usb_pads(&mut self.switch2s, active, &mut self.detaching);
        self.identities.retain(|i, _| left_mask & (1 << *i) == 0);
        self.switch2_failed.retain(|i| active & (1 << *i) != 0);
        self.usb_lost_at.retain(|i, _| active & (1 << *i) != 0);
        self.usb_stopped.retain(|i| active & (1 << *i) != 0);
        self.retain_attaching_active(active);
        self.pending_motion_requests
            .retain(|(i, _)| active & (1 << *i) != 0);
        self.arrivals.retain(|i, _| active & (1 << *i) != 0);
        self.steam_at_arrival.retain(|i, _| active & (1 << *i) != 0);
        self.carried_steam.retain(|i, _| active & (1 << *i) != 0);
        // A USB/IP pad that leaves is never forgotten through `forget_pad`.
        if self.steam_fallbacks.iter().any(|i| active & (1 << *i) == 0) {
            self.steam_fallbacks.retain(|i| active & (1 << *i) != 0);
            if self.steam_fallbacks.is_empty() {
                self.warnings.clear("input_steam_controls");
            }
        }
        self.steam_attributes.retain(|i, _| active & (1 << *i) != 0);
        self.pending_steam_attributes
            .retain(|i, _| left_mask & (1 << *i) == 0);
        self.dualsense_failed.retain(|i| active & (1 << *i) != 0);
        self.batteries.retain(|i, _| active & (1 << *i) != 0);
        self.states.retain(|i, _| active & (1 << *i) != 0);
        self.last_submitted_state
            .retain(|i, _| active & (1 << *i) != 0);
        if self
            .guide_override
            .is_some_and(|gid| active & (1 << gid) == 0)
        {
            self.guide_override = None;
        }
        // A pad this state turns back on is not on its way out: only
        // the client's removal had deferred its unplug.
        self.dropped.retain(|i| active & (1 << *i) == 0);
        // Failed unplugs stay in active so the next state retries them.
        let gone = self.active.keys().fold(0u16, |mask, i| mask | (1 << i)) & !active;
        for i in (0..16u16).filter(|i| gone & (1 << i) != 0) {
            let global = self.active[&i];
            if let Err(error) = self.backend.unplug(u32::from(global)) {
                if gamepad_backend::driver_lost(&error) {
                    self.lost = true;
                    return Err(error);
                }
                self.dropped.insert(i);
                tracing::debug!(
                    controller = i,
                    error = format!("{error:#}"),
                    "virtual controller removal failed"
                );
                continue;
            }
            self.forget_pad(i, global);
        }
        self.reconciled = self.dropped.is_empty().then_some(active);
        Ok(())
    }

    pub fn apply(&mut self, event: &Event) -> Result<()> {
        self.finish_attaches()?;
        match event {
            Event::Controller {
                id,
                active,
                buttons,
                left_trigger,
                right_trigger,
                sticks,
            } => {
                if *id >= 16 {
                    bail!("controller ID out of range");
                }
                self.reconcile_controllers(*active)?;
                if active & (1 << id) == 0 {
                    return Ok(());
                }
                if self.decks.contains_key(id) {
                    let state = self
                        .states
                        .entry(*id)
                        .or_insert_with(|| (event.clone(), Default::default()));
                    state.0 = event.clone();
                    let mut emulated = state.1.update_with_chord(
                        *buttons,
                        self.started.elapsed(),
                        self.policy.back_button_timeout,
                        self.policy.guide_button_chord.buttons(),
                    );
                    if self.guide_override == Some(*id) {
                        emulated |= butterpollo_input_policy::guide_hotkey::GUIDE_BUTTON_BIT;
                    }
                    let out = Event::Controller {
                        id: *id,
                        active: *active,
                        buttons: emulated,
                        left_trigger: *left_trigger,
                        right_trigger: *right_trigger,
                        sticks: *sticks,
                    };
                    if let Some(deck) = self.decks.get(id) {
                        deck.apply(&out);
                    }
                    return Ok(());
                }
                // It has grip buttons of its own: no back grip mapping.
                if self.ensure_switch2(*id)? {
                    let state = self
                        .states
                        .entry(*id)
                        .or_insert_with(|| (event.clone(), Default::default()));
                    state.0 = event.clone();
                    let mut emulated = state.1.update_with_chord(
                        *buttons,
                        self.started.elapsed(),
                        self.policy.back_button_timeout,
                        self.policy.guide_button_chord.buttons(),
                    );
                    if self.guide_override == Some(*id) {
                        emulated |= butterpollo_input_policy::guide_hotkey::GUIDE_BUTTON_BIT;
                    }
                    let out = Event::Controller {
                        id: *id,
                        active: *active,
                        buttons: emulated,
                        left_trigger: *left_trigger,
                        right_trigger: *right_trigger,
                        sticks: *sticks,
                    };
                    if let Some(pad) = self.switch2s.get(id) {
                        pad.apply(&out);
                    }
                    return Ok(());
                }
                self.ensure(*id)?;
                // Store physical buttons before back-grip remapping so `guide_button_chord`
                // matches physical paddles even when `back_grip_*` remaps those paddles on short
                // taps, and holding for Guide suppresses the paddle before grip remapping runs.
                let state = self
                    .states
                    .entry(*id)
                    .or_insert_with(|| (event.clone(), Default::default()));
                state.0 = event.clone();
                let emulated = state.1.update_with_chord(
                    *buttons,
                    self.started.elapsed(),
                    self.policy.back_button_timeout,
                    self.policy.guide_button_chord.buttons(),
                );
                let (buttons, left_trigger, right_trigger) =
                    self.apply_back_grips_for_profile(*id, emulated, *left_trigger, *right_trigger);
                self.submit_state(*id, buttons, left_trigger, right_trigger, sticks)?;
            }
            Event::Arrival {
                id,
                kind,
                capabilities,
                ..
            } => {
                self.reconciled = None;
                let id = u16::from(*id);
                if self
                    .arrivals
                    .get(&id)
                    .is_some_and(|old| *old != (*kind, *capabilities))
                {
                    self.batteries.remove(&id);
                    if (self
                        .attaching
                        .contains_key(&(attach::AttachKind::DualSense, id))
                        || self
                            .attaching
                            .contains_key(&(attach::AttachKind::Switch2, id)))
                        && !self.active.contains_key(&id)
                    {
                        self.states.remove(&id);
                    }
                    if let Some(pad) = self.decks.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    if let Some(pad) = self.dualsenses.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    self.cancel_attach(attach::AttachKind::Deck, id);
                    self.cancel_attach(attach::AttachKind::DualSense, id);
                }
                // A controller that is no longer a Switch 2 Pro Controller
                // (another one in its place) gets its own pad.
                if (self.switch2s.contains_key(&id)
                    || self
                        .attaching
                        .contains_key(&(attach::AttachKind::Switch2, id)))
                    && !butterpollo_input_policy::input_policy::wants_switch2(
                        self.profile,
                        self.identities.get(&id).copied(),
                    )
                {
                    if let Some(pad) = self.switch2s.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    self.cancel_attach(attach::AttachKind::Switch2, id);
                }
                // Likewise, detach or cancel a Steam Deck attachment if the
                // arrival or identity now identifies a physical Steam Controller (2026).
                if (self.decks.contains_key(&id)
                    || self.attaching.contains_key(&(attach::AttachKind::Deck, id)))
                    && !butterpollo_input_policy::input_policy::wants_steam_deck(
                        self.profile,
                        self.policy.steam_deck,
                        Some((*kind, *capabilities)),
                        self.identities.get(&id).copied(),
                    )
                {
                    if let Some(pad) = self.decks.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    self.cancel_attach(attach::AttachKind::Deck, id);
                }
                self.last_submitted_state.remove(&id);
                self.pending_motion_requests
                    .retain(|(i, _)| u16::from(*i) != id);
                let prev_arrival = self.arrivals.insert(id, (*kind, *capabilities));
                // Accept pre-arrival 0x5500_0008 attributes only when Arrival confirms
                // LI_CTYPE_STEAM + LI_CCAP_STEAM_ATTRIBUTES (preserving 0x4000 scoping);
                // keep freshly stored attributes across a same-slot Steam reconnect, and
                // discard them for any non-Steam or non-0x4000 arrival.
                let mut steam_attrs_updated = false;
                if *kind == butterpollo_input_policy::input_policy::CTYPE_STEAM
                    && *capabilities & steam_pad::LI_CCAP_STEAM_ATTRIBUTES != 0
                {
                    if let Some(pending) = self.pending_steam_attributes.remove(&id) {
                        if pending.valid_mask != 0 {
                            self.steam_attributes.insert(id, pending);
                            steam_attrs_updated = true;
                        }
                    } else if !matches!(
                        prev_arrival,
                        Some((
                            butterpollo_input_policy::input_policy::CTYPE_STEAM,
                            prev_caps,
                        )) if prev_caps & steam_pad::LI_CCAP_STEAM_ATTRIBUTES != 0
                    ) {
                        self.steam_attributes.remove(&id);
                    }
                } else {
                    self.pending_steam_attributes.remove(&id);
                    self.steam_attributes.remove(&id);
                }
                self.dualsense_failed.remove(&id);
                if let Some(pad) = self.dualsenses.get(&id) {
                    pad.capabilities(*capabilities);
                }
                // A controller that arrives again may try a Steam Deck or a
                // Switch 2 Pro Controller again, and asks again whether Steam runs.
                self.deck_failed.remove(&id);
                self.switch2_failed.remove(&id);
                self.usb_lost_at.remove(&id);
                // An arrival replayed on pads opened after the driver refused
                // the last ones' handle keeps their answer: Steam starting
                // meanwhile must not make the pad a Steam Controller (#138).
                match self.carried_steam.remove(&id) {
                    Some(running) => self.steam_at_arrival.insert(id, running),
                    None => self.steam_at_arrival.remove(&id),
                };
                // The client says this controller is here, whatever a
                // removal whose unplug failed left behind.
                self.dropped.remove(&id);
                if !self.ensure_switch2(id)? && !self.ensure_deck(id)? {
                    let was_steam = self.profiles.get(&id) == Some(&VHF_STEAM_CONTROLLER);
                    self.ensure_and_seed(id)?;
                    if steam_attrs_updated
                        && was_steam
                        && self.profiles.get(&id) == Some(&VHF_STEAM_CONTROLLER)
                    {
                        self.send_steam_attributes(id);
                    }
                }
                // Whichever branch gave it its pad (a USB/IP DualSense returns from `ensure`
                // early), and also when the pad stayed as it was.
                let pad = if self.dualsenses.contains_key(&id) {
                    Some(butterpollo_input_policy::input_policy::VHF_DUALSENSE)
                } else {
                    self.profiles.get(&id).copied()
                };
                match pad {
                    Some(profile) => self.note_steam_controls(id, *kind, *capabilities, profile),
                    None => self.forget_steam_fallback(id),
                }
            }
            Event::Motion { id, kind, xyz } => {
                let slot = u16::from(*id);
                if slot < 16 && *kind == 2 && xyz.iter().any(|&v| v != 0.0) {
                    self.motion_seen |= 1 << slot;
                }
                if let Some(pad) = self.dualsenses.get(&slot) {
                    pad.apply(event);
                    return Ok(());
                }
                if let Some(pad) = self.switch2s.get(&slot) {
                    pad.apply(event);
                    return Ok(());
                }
                if let Some(deck) = self.decks.get(&slot) {
                    deck.apply(event);
                    return Ok(());
                }
                // Only arrival and state packets create a pad: motion travels on
                // another channel and can arrive after the pad was removed.
                if !self.motion_supported(slot) {
                    return Ok(());
                }
                self.backend.motion(self.slot(slot)?, *kind, xyz)?;
            }
            Event::ControllerTouch { id, .. } if self.dualsenses.contains_key(&u16::from(*id)) => {
                self.dualsenses[&u16::from(*id)].apply(event);
            }
            Event::ControllerTouch { id, .. } if self.decks.contains_key(&u16::from(*id)) => {
                self.decks[&u16::from(*id)].apply(event);
            }
            Event::ControllerTouch { id, touchpad, .. } => {
                // The driver exposes one PlayStation touch surface with two
                // contacts. A client that announced two touchpads gets them
                // side by side on it; a second touchpad that was not announced
                // is never reinterpreted as the first.
                let dual = self
                    .arrivals
                    .get(&u16::from(*id))
                    .is_some_and(|(_, capabilities)| capabilities & CCAP_DUAL_TOUCHPAD != 0);
                if *touchpad > u8::from(dual) {
                    if self.unsupported_touchpads.insert(*id) {
                        tracing::warn!(
                            controller = id,
                            touchpad,
                            dual,
                            "controller touchpad ignored: the virtual gamepad driver has one touch surface, shared by two touchpads only when the client announced both"
                        );
                    }
                    return Ok(());
                }
                let (Some(profile), Some(global)) = (
                    self.profiles.get(&u16::from(*id)).copied(),
                    self.active.get(&u16::from(*id)).copied(),
                ) else {
                    return Ok(());
                };
                if let Some(b) = gamepad_touch_request(&self.pointers, profile, global, event, dual)
                {
                    self.backend.touch(&b)?;
                    b.submitted(&mut self.pointers);
                }
            }
            Event::Battery { id, state, percent } if *id < 16 => {
                self.reconciled = None;
                let id = u16::from(*id);
                self.batteries.insert(id, (*state, *percent));
                self.battery(id)?;
            }
            Event::SteamAttributes(attributes) => {
                self.reconciled = None;
                use steam_pad::LI_CCAP_STEAM_ATTRIBUTES;
                // Ignore empty probes (valid_mask == 0) so Issue #90's virtual_attributes guard
                // stays intact instead of forwarding zeroed fields over the driver defaults.
                if attributes.valid_mask == 0 {
                    return Ok(());
                }
                let id = u16::from(attributes.controller);
                match self.arrivals.get(&id).copied() {
                    Some((kind, capabilities))
                        if kind == butterpollo_input_policy::input_policy::CTYPE_STEAM
                            && capabilities & LI_CCAP_STEAM_ATTRIBUTES != 0 =>
                    {
                        self.pending_steam_attributes.remove(&id);
                        self.steam_attributes.insert(id, *attributes);
                        self.send_steam_attributes(id);
                    }
                    // Buffer pre-arrival attributes whether the slot is empty or currently holds
                    // a different controller type that an incoming LI_CTYPE_STEAM arrival is
                    // about to replace. Non-Steam arrivals discard pending_steam_attributes.
                    _ => {
                        self.pending_steam_attributes.insert(id, *attributes);
                    }
                }
            }
            Event::ControllerIdentity(identity) => {
                self.reconciled = None;
                let id = u16::from(identity.controller);
                let new = (identity.vendor, identity.product);
                // Another controller in this slot: the arrival that follows
                // chooses its pad again.
                let prev = self.identities.insert(id, new);
                let changed = prev != Some(new);
                if prev.is_some_and(|old| old != new) {
                    if let Some(pad) = self.switch2s.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    self.cancel_attach(attach::AttachKind::Switch2, id);
                }
                let mut cancelled_deck = false;
                if (self.decks.contains_key(&id)
                    || self.attaching.contains_key(&(attach::AttachKind::Deck, id)))
                    && !butterpollo_input_policy::input_policy::wants_steam_deck(
                        self.profile,
                        self.policy.steam_deck,
                        self.arrivals.get(&id).copied(),
                        Some(new),
                    )
                {
                    if let Some(pad) = self.decks.remove(&id) {
                        self.detach_usb_pad(id, pad);
                    }
                    self.cancel_attach(attach::AttachKind::Deck, id);
                    cancelled_deck = true;
                }
                if cancelled_deck
                    && let Some((kind, capabilities)) = self.arrivals.get(&id).copied()
                {
                    // Preserve any #138 carried Steam answer already loaded by the replayed
                    // Arrival (or still waiting in carried_steam) so Steam starting during
                    // recovery never swaps the pad mid-stream.
                    if let Some(running) = self.carried_steam.remove(&id) {
                        self.steam_at_arrival.insert(id, running);
                    }
                    self.last_submitted_state.remove(&id);
                    self.ensure_and_seed(id)?;
                    let pad = if self.dualsenses.contains_key(&id) {
                        Some(butterpollo_input_policy::input_policy::VHF_DUALSENSE)
                    } else {
                        self.profiles.get(&id).copied()
                    };
                    match pad {
                        Some(profile) => self.note_steam_controls(id, kind, capabilities, profile),
                        None => self.forget_steam_fallback(id),
                    }
                } else if changed
                    && self.active.contains_key(&id)
                    && self.arrivals.contains_key(&id)
                    && !self.decks.contains_key(&id)
                    && !self.switch2s.contains_key(&id)
                    && !self.dualsenses.contains_key(&id)
                {
                    // Reconcile an already-plugged VHF pad if ControllerIdentity arrived late or
                    // changed (e.g. Joy-Con combining/uncombining), seeding held inputs onto it.
                    self.ensure_and_seed(id)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn has_any_pad(&self, id: u16) -> bool {
        self.active.contains_key(&id)
            || self.dualsenses.contains_key(&id)
            || self.decks.contains_key(&id)
            || self.switch2s.contains_key(&id)
    }

    fn first_active_pad(&self) -> Option<u16> {
        self.active
            .keys()
            .chain(self.dualsenses.keys())
            .chain(self.decks.keys())
            .chain(self.switch2s.keys())
            .copied()
            .min()
    }

    fn submit_guide_target(&mut self, id: u16) -> Result<()> {
        let (emulated, lt, rt, sticks) =
            self.states
                .get_mut(&id)
                .map_or((0, 0, 0, [0; 4]), |(e, back)| match *e {
                    Event::Controller {
                        buttons,
                        left_trigger,
                        right_trigger,
                        sticks,
                        ..
                    } => {
                        let buttons = back.update_with_chord(
                            buttons,
                            self.started.elapsed(),
                            self.policy.back_button_timeout,
                            self.policy.guide_button_chord.buttons(),
                        );
                        (buttons, left_trigger, right_trigger, sticks)
                    }
                    _ => (0, 0, 0, [0; 4]),
                });
        let (buttons, lt, rt) = self.apply_back_grips_for_profile(id, emulated, lt, rt);
        let effective_buttons = if self.guide_override == Some(id) {
            buttons | butterpollo_input_policy::guide_hotkey::GUIDE_BUTTON_BIT
        } else {
            buttons
        };
        if let Some(deck) = self.decks.get(&id) {
            deck.apply(&Event::Controller {
                id,
                active: 1 << id,
                buttons: effective_buttons,
                left_trigger: lt,
                right_trigger: rt,
                sticks,
            });
            return Ok(());
        }
        if let Some(pad) = self.switch2s.get(&id) {
            pad.apply(&Event::Controller {
                id,
                active: 1 << id,
                buttons: effective_buttons,
                left_trigger: lt,
                right_trigger: rt,
                sticks,
            });
            return Ok(());
        }
        if self.profile == butterpollo_input_policy::input_policy::USBIP_SWITCH2
            && self
                .attaching
                .contains_key(&(attach::AttachKind::Switch2, id))
        {
            return Ok(());
        }
        self.submit_state(id, buttons, lt, rt, &sticks)
    }

    /// Presses or releases the virtual controller Guide/Home button (`0x0400`) on behalf of
    /// `guide_button_hotkey`. If no controller is plugged in yet when `pressed` is true, plugs
    /// virtual controller slot 0 on demand so keyboard/HTPC users can open Steam Overlay.
    pub(super) fn set_guide_override(&mut self, pressed: bool) -> Result<()> {
        self.reconciled = None;
        if pressed {
            let id = self
                .guide_override
                .filter(|&id| self.has_any_pad(id))
                .or_else(|| self.first_active_pad())
                .unwrap_or(0);
            if !self.has_any_pad(id) && !self.ensure_switch2(id)? {
                self.ensure(id)?;
            }
            self.guide_override = Some(id);
            self.submit_guide_target(id)?;
        } else if let Some(id) = self.guide_override.take()
            && self.has_any_pad(id)
        {
            self.submit_guide_target(id)?;
        }
        Ok(())
    }
    pub(super) fn release_all(&mut self) -> Result<()> {
        self.reconciled = None;
        let guide_slot = self.guide_override.take();
        let motion_seen = std::mem::take(&mut self.motion_seen);
        // Reset feedback deduplication caches so a reconnecting or un-parked
        // client receives the next rumble/lightbar/trigger write even if it
        // matches the pre-disconnect value.
        self.last_feedback.clear();
        for deck in self.decks.values_mut() {
            deck.reset_feedback_state();
        }
        for pad in self.switch2s.values_mut() {
            pad.reset_feedback_state();
        }
        self.backend.reset_feedback_state();
        // Pending USB pads are absent from the attached set below. A park
        // during attachment must discard any held controls as well.
        self.states.retain(|id, _| {
            self.active.contains_key(id)
                || (!self
                    .attaching
                    .contains_key(&(attach::AttachKind::DualSense, *id))
                    && !self
                        .attaching
                        .contains_key(&(attach::AttachKind::Switch2, *id)))
        });
        let ids: BTreeSet<_> = self
            .active
            .keys()
            .filter(|id| !self.dropped.contains(id))
            .chain(self.decks.keys())
            .chain(self.dualsenses.keys())
            .chain(self.switch2s.keys())
            .copied()
            .collect();
        let active = ids.iter().fold(0, |mask, id| mask | (1 << id));
        // A VHF pad that never got a state or a touch holds nothing (except a slot where
        // `guide_button_hotkey` pressed Guide without a prior controller state, or where
        // non-zero gyro was sent). The driver refused the neutral report to one a launch's
        // controller preparation had plugged a millisecond earlier (0x80070016). It stays
        // in `active`, which would otherwise unplug it.
        let untouched = |id: &u16| {
            self.active.contains_key(id)
                && guide_slot != Some(*id)
                && (*id >= 16 || motion_seen & (1 << *id) == 0)
                && !self.states.contains_key(id)
                && !self.pointers.keys().any(|(pad, _)| u16::from(*pad) == *id)
        };
        let ids: Vec<_> = ids.into_iter().filter(|id| !untouched(id)).collect();
        let mut failure = None;
        for id in ids {
            self.last_submitted_state.remove(&id);
            for event in [
                Event::Controller {
                    id,
                    active,
                    buttons: 0,
                    left_trigger: 0,
                    right_trigger: 0,
                    sticks: [0; 4],
                },
                Event::ControllerTouch {
                    id: id as u8,
                    event: 7,
                    touchpad: 0,
                    pointer: 0,
                    x: 0.,
                    y: 0.,
                    pressure: 0.,
                },
                Event::ControllerTouch {
                    id: id as u8,
                    event: 7,
                    touchpad: 1,
                    pointer: 0,
                    x: 0.,
                    y: 0.,
                    pressure: 0.,
                },
            ] {
                if matches!(event, Event::ControllerTouch { touchpad: 1, .. })
                    && !self.decks.contains_key(&id)
                    && !self
                        .arrivals
                        .get(&id)
                        .is_some_and(|(_, caps)| caps & CCAP_DUAL_TOUCHPAD != 0)
                {
                    continue;
                }
                if let Err(error) = self.apply(&event) {
                    failure.get_or_insert(error);
                }
            }
            if id < 16
                && motion_seen & (1 << id) != 0
                && let Err(error) = self.apply(&Event::Motion {
                    id: id as u8,
                    kind: 2,
                    xyz: [0.0; 3],
                })
            {
                failure.get_or_insert(error);
            }
        }
        for pad in self.dualsenses.values() {
            pad.clear_pcm();
        }
        failure.map_or(Ok(()), Err)
    }
    /// What the pads opened after these must keep (#138).
    pub(super) fn memory(&self) -> PadMemory {
        // Answers carried from the pads before whose arrival was not replayed
        // yet stay; the pads' own answer wins.
        let mut steam_at_arrival = self.carried_steam.clone();
        steam_at_arrival.extend(&self.steam_at_arrival);
        PadMemory {
            steam_at_arrival,
            steam_fallbacks: self.steam_fallbacks.clone(),
            batteries: self.batteries.clone(),
        }
    }
    /// Takes over what the pads before kept: their Steam answers for the
    /// replayed arrivals, and the controllers whose warning is still up, so
    /// it clears when they leave.
    pub(super) fn remember(&mut self, memory: PadMemory) {
        self.reconciled = None;
        self.carried_steam = memory.steam_at_arrival;
        self.steam_fallbacks.extend(memory.steam_fallbacks);
        self.batteries = memory.batteries;
    }
    /// Marks the pads lost when `result` is the driver refusing their handle.
    pub(super) fn note(&mut self, result: Result<()>) -> Result<()> {
        self.lost |= result.as_ref().is_err_and(gamepad_backend::driver_lost);
        result
    }
    /// Whether the driver refused this handle, so the pads must be closed.
    pub(super) fn lost(&self) -> bool {
        self.lost
    }
    /// Whether the VHF driver's device is still there once it refused the
    /// handle: the driver lost the host's open, or its device failed.
    pub(super) fn driver_present(&self) -> bool {
        gamepad_backend::present()
    }
    /// The events of the plugged pads' pending feedback requests.
    pub(super) fn wait_handles(&self, handles: &mut Vec<HANDLE>) {
        for &global in self.active.values() {
            handles.extend(self.backend.wait_handle(u32::from(global)));
        }
    }
    /// Whether a plugged pad's feedback request has completed.
    pub(super) fn feedback_ready(&self) -> bool {
        self.active
            .values()
            .any(|&global| self.backend.feedback_ready(u32::from(global)))
    }
    /// Feedback reports read from the driver since the last call.
    pub(super) fn take_feedback_drained(&mut self) -> usize {
        std::mem::take(&mut self.feedback_drained)
    }
    /// Haptic reports Steam wrote to a virtual Steam Controller whose client
    /// has no real pads, since the last call.
    pub(super) fn take_steam_haptics(&mut self) -> Vec<steam_pad::SteamHaptic> {
        std::mem::take(&mut self.steam_haptics)
    }
    pub(super) fn haptics(&self) -> Vec<butterpollo_input_policy::haptics::Frame> {
        self.dualsenses
            .values()
            .flat_map(|pad| pad.haptics())
            .collect()
    }
    pub(super) fn speaker(&self) -> Vec<butterpollo_input_policy::haptics::Frame> {
        self.dualsenses.values().flat_map(|p| p.speaker()).collect()
    }
    pub(super) fn audio_out_ready(&self) -> bool {
        self.dualsenses
            .values()
            .any(dualsense_pad::DualSensePad::audio_out_ready)
    }
    pub(super) fn audio(&mut self, id: u16, kind: u16, payload: &[u8]) {
        if let Some(pad) = self.dualsenses.get(&id) {
            pad.audio(kind, payload);
        }
    }
    pub(super) fn audio_ready(&self) -> u16 {
        // DualSensePad::plug returns only after HID/audio enumeration succeeds.
        self.dualsenses.keys().fold(0, |mask, id| mask | (1 << id))
    }
    pub(super) fn set_wake(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        for pad in self.dualsenses.values() {
            pad.set_wake(std::sync::Arc::clone(&wake));
        }
        self.wake = Some(wake);
    }
    pub(super) fn attach_ready(&self) -> bool {
        self.attach_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(test)]
#[cfg_attr(target_os = "linux", path = "gamepads/recovery_tests.rs")]
mod recovery_tests;
#[cfg(test)]
#[cfg_attr(target_os = "linux", path = "gamepads/tests.rs")]
mod tests;
