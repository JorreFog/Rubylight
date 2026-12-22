//! Unit tests for [`Gamepads`] release, device-removal recovery, refresh, and shared helpers.

use super::*;
use std::collections::VecDeque;

#[cfg_attr(target_os = "linux", path = "tests/feedback_touch.rs")]
mod feedback_touch;
#[cfg_attr(target_os = "linux", path = "tests/steam_profiles.rs")]
mod steam_profiles;

fn touch(id: u8, touchpad: u8, event: u8, pointer: u32) -> Event {
    Event::ControllerTouch {
        id,
        touchpad,
        event,
        pointer,
        x: 0.25,
        y: 0.5,
        pressure: 1.0,
    }
}

/// Held by the tests that check a slot stays stranded, and by those whose driver unplugs any
/// slot: their `ensure` reclaims every stranded slot, another test's too.
static STRANDED_SLOTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(super) fn stranded_slots() -> std::sync::MutexGuard<'static, ()> {
    STRANDED_SLOTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn release_skips_a_pad_that_holds_nothing_and_stays_loud_for_one_that_does() {
    // A backend without a driver handle: every report to it fails.
    let mut pads = Gamepads::open_options(
        butterpollo_input_policy::input_policy::USBIP_DUALSENSE,
        butterpollo_input_policy::input_policy::Policy::resolve(&Default::default()).unwrap(),
        Default::default(),
    )
    .unwrap();
    pads.profile = 0;
    // Plugged by a launch's controller preparation, then released at park.
    pads.active.insert(0, 15);
    pads.profiles.insert(0, 1);
    pads.release_all().unwrap();
    assert_eq!(pads.active.get(&0), Some(&15), "still plugged");

    let neutral = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    };
    pads.states.insert(0, (neutral, Default::default()));
    assert!(
        pads.release_all().is_err(),
        "a pad with a state is released"
    );
    pads.states.clear();
    pads.pointers.insert((0, 17), 0);
    assert!(
        pads.release_all().is_err(),
        "a pad with a touch is released"
    );
    pads.pointers.clear();
    // An HTPC keyboard-only Guide press (`guide_override = Some(0)`) with no prior controller
    // state must NOT be skipped as untouched on disconnect, or Guide stays stuck down.
    pads.guide_override = Some(0);
    assert!(
        pads.release_all().is_err(),
        "a pad holding keyboard-driven Guide override must be released"
    );
    assert_eq!(pads.guide_override, None);
    // Drop would unplug through the missing handle and strand slot 15.
    pads.active.clear();
}

/// A Steam Controller's left grip touch and a Switch 2 Pro Controller's C
/// button share a flag; only the Steam Controller's pad may see it
/// (nightjar#125: the host masked the grip away for every pad).
#[test]
fn the_steam_controllers_left_grip_bit_reaches_its_own_pad() {
    use butterpollo_input_policy::input_policy::VHF_STEAM_CONTROLLER;
    use butterpollo_input_policy::switch2::BUTTON_C;
    assert_eq!(BUTTON_C, 0x0040_0000);
    assert_eq!(
        profile_button_word(Some(VHF_STEAM_CONTROLLER), BUTTON_C | 0x1000),
        BUTTON_C | 0x1000
    );
    // Every other pad has no grip sense, and its C press is not a button there.
    for profile in [None, Some(4), Some(6)] {
        assert_eq!(profile_button_word(profile, BUTTON_C | 0x1000), 0x1000);
    }
}

/// Windows retires the virtual pads when it leaves D0; the driver answers every
/// request with ERROR_DEVICE_REMOVED until its slot is created again, and no
/// other driver error is a reason to create one. The driver refusing the
/// handle itself (#138) closes the pads instead, which only its answer marks.
#[test]
fn only_the_drivers_device_removed_error_creates_the_pad_again() {
    use gamepad_backend::{driver_error, driver_lost};
    use windows::Win32::Foundation::{E_HANDLE, ERROR_DEVICE_REMOVED};
    let removed = anyhow::Error::new(windows::core::Error::from_hresult(
        ERROR_DEVICE_REMOVED.to_hresult(),
    ));
    assert!(device_removed(&removed));
    assert!(!driver_lost(&removed));
    assert!(device_removed(
        &removed.context("the gamepad driver could not report feedback")
    ));
    let refused = driver_error(windows::core::Error::from_hresult(E_HANDLE));
    assert!(!device_removed(&refused));
    assert!(driver_lost(&refused));
    assert!(format!("{refused:#}").contains("0x80070006"), "{refused:#}");
    let refused = refused.context("the gamepad driver could not plug a vhf_ds5 controller");
    assert!(driver_lost(&refused), "through added context");
    assert!(!device_removed(&refused));
    // A bare E_HANDLE, not from the driver, is neither.
    let bare = anyhow::Error::new(windows::core::Error::from_hresult(E_HANDLE));
    assert!(!device_removed(&bare));
    assert!(!driver_lost(&bare));
    assert!(!driver_lost(&driver_error(ERROR_DEVICE_REMOVED.into())));
    assert!(!device_removed(&anyhow::anyhow!("injected failure")));
    assert!(!driver_lost(&anyhow::anyhow!("injected failure")));
}

fn refused_error() -> anyhow::Error {
    gamepad_backend::driver_error(windows::core::Error::from_hresult(
        windows::Win32::Foundation::E_HANDLE,
    ))
}

/// #138: a state the driver refuses the handle for marks the pads lost for
/// the gamepad thread to close; the pad is not created again in place.
#[test]
fn a_refused_handle_marks_the_pads_lost_without_creating_the_pad_again() {
    use super::super::gamepad_thread::Pads;
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads).submits.push_back(Err(refused_error()));
    let error = Pads::apply(&mut pads, &state(0, 1)).unwrap_err();
    assert!(gamepad_backend::driver_lost(&error));
    assert!(Pads::lost(&pads));
    assert_eq!(script(&mut pads).calls, ["submit 2"], "no plug, no retry");
    assert!(!pads.recreated_at.contains_key(&0));
    // Slot 2 was never reserved here: closing must not free it.
    pads.active.clear();
    // Any other failure leaves the pads open.
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .submits
        .push_back(Err(anyhow::anyhow!("injected failure")));
    assert!(Pads::apply(&mut pads, &state(0, 1)).is_err());
    assert!(!Pads::lost(&pads));
    pads.active.clear();
}

/// #138: the refusal showed first in the feedback poll, 118 times a second.
/// One poll marks the pads lost, and none is a pad to create again.
#[test]
fn a_feedback_poll_refused_the_handle_marks_the_pads_lost() {
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .feedback
        .insert(2, VecDeque::from([Err(refused_error())]));
    assert!(pads.feedback().is_empty());
    assert!(pads.lost());
    assert_eq!(script(&mut pads).calls, ["feedback 2"], "no plug");
    pads.active.clear();
}

/// Lost pads are closed without unplug requests on the refused handle, and
/// their slots are free for the pads opened next rather than stranded.
#[test]
fn lost_pads_free_their_slots_without_unplugging() {
    let _stranded = stranded_slots();
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    std::mem::forget(slot);
    let mut pads = scripted_pads();
    pads.active.insert(0, global);
    script(&mut pads)
        .unplugs
        .push_back(Err(anyhow::anyhow!("unplug sent on a refused handle")));
    pads.lost = true;
    drop(pads);
    assert!(!STRANDED.lock().unwrap().contains(&global));
    assert!(!SLOTS.lock().unwrap()[global as usize]);
}

/// A re-creation the driver refuses keeps the pad, so its next input tries
/// again, and a pad that is not plugged has nothing to create.
#[test]
fn a_recreate_without_the_driver_keeps_the_pad_for_the_next_attempt() {
    let mut pads = broken_pads();
    assert!(pads.recreate(0).is_ok(), "no pad, nothing to create");
    pads.active.insert(0, 15);
    pads.profiles.insert(0, 4);
    assert!(
        pads.recreate(0).is_err(),
        "the broken driver reports its error"
    );
    assert_eq!(pads.active.get(&0), Some(&15));
    assert_eq!(pads.profiles.get(&0), Some(&4));
    // A ViGEmBus pad goes through the same plug: the client replaces the
    // target in the same slot if its bus ever reports the device gone.
    #[cfg(windows)]
    {
        pads.backend = gamepad_backend::Backend::Vigem(vigem::Client::detached().unwrap());
    }
    pads.profiles
        .insert(0, butterpollo_input_policy::input_policy::VIGEM_X360);
    assert!(pads.recreate(0).is_err());
    assert_eq!(pads.active.get(&0), Some(&15));
    pads.active.clear();
}

/// Windows leaves D0: the VHF driver answers input with ERROR_DEVICE_REMOVED
/// until its slot is created again. The same slot is plugged, the state is
/// retried, and no second pad is made.
#[test]
fn a_device_removed_submit_creates_the_same_pad_again_and_retries_it() {
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .submits
        .push_back(Err(device_removed_error()));
    pads.apply(&state(0, 1)).unwrap();
    assert_eq!(
        script(&mut pads).calls,
        ["submit 2", "plug 2", "submit 2"],
        "the same slot is created again and the state retried once"
    );
    assert_eq!(pads.active.get(&0), Some(&2), "one pad, in its slot");
    assert_eq!(pads.active.len(), 1);
    assert_eq!(pads.profiles.get(&0), Some(&4));
    assert!(pads.recreated_at.contains_key(&0));

    // A driver that is still gone waits: no second plug within the second.
    script(&mut pads)
        .submits
        .push_back(Err(device_removed_error()));
    assert!(pads.apply(&state(0, 1)).is_err());
    assert_eq!(
        script(&mut pads)
            .calls
            .iter()
            .filter(|call| call.starts_with("plug"))
            .count(),
        1,
        "throttled"
    );
    pads.active.clear();
}

/// The one-second retry belongs to the pad, not to every pad a client has: a
/// second controller that is lost while the first waits is created again at
/// once.
#[test]
fn a_recreate_waits_a_second_for_that_pad_and_not_for_the_others() {
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.active.insert(1, 3);
    pads.profiles.insert(0, 4);
    pads.profiles.insert(1, 4);
    for id in [0, 1] {
        script(&mut pads)
            .submits
            .push_back(Err(device_removed_error()));
        pads.apply(&state(id, 0b11)).unwrap();
    }
    assert_eq!(
        script(&mut pads).calls,
        [
            "submit 2", "plug 2", "submit 2", "submit 3", "plug 3", "submit 3"
        ]
    );
    let now = Instant::now();
    assert!(pads.recreate_due(4, now));
    assert!(!pads.recreate_due(4, now + RECREATE_RETRY / 2));
    assert!(
        pads.recreate_due(4, now + RECREATE_RETRY),
        "asked again after the second"
    );
    pads.active.clear();
}

/// A game's rumble poll can find the pad gone before the player touches
/// anything; the slot is created again before the next controller state.
#[test]
fn a_feedback_poll_that_finds_the_device_gone_creates_the_pad_again() {
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .feedback
        .insert(2, VecDeque::from([Err(device_removed_error())]));
    assert!(pads.feedback().is_empty());
    assert_eq!(script(&mut pads).calls, ["feedback 2", "plug 2"]);
    assert_eq!(pads.active.get(&0), Some(&2));
    // The poll is throttled like the input path while the driver stays gone.
    script(&mut pads)
        .feedback
        .insert(2, VecDeque::from([Err(device_removed_error())]));
    assert!(pads.feedback().is_empty());
    assert_eq!(
        script(&mut pads)
            .calls
            .iter()
            .filter(|call| call.starts_with("plug"))
            .count(),
        1,
        "no plug within the second"
    );
    pads.active.clear();
}

/// A pad the client removed whose unplug the driver refused is never created
/// again by a feedback poll; a sleep that takes the device lets the deferred
/// unplug finish instead.
#[test]
fn a_feedback_poll_never_brings_back_a_pad_the_client_removed() {
    let _stranded = stranded_slots();
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    std::mem::forget(slot);
    let mut pads = scripted_pads();
    pads.active.insert(0, global);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .unplugs
        .push_back(Err(anyhow::anyhow!("the driver is busy")));
    // The client's mask no longer has the controller: its removal is deferred.
    pads.apply(&state(0, 0)).unwrap();
    assert_eq!(pads.active.get(&0), Some(&global));
    assert!(pads.dropped.contains(&0));
    // The poll finds the device gone and the unplug now works: it is never
    // plugged again.
    script(&mut pads).feedback.insert(
        u32::from(global),
        VecDeque::from([Err(device_removed_error())]),
    );
    assert!(pads.feedback().is_empty());
    assert!(!pads.active.contains_key(&0), "the pad is gone");
    assert!(!pads.dropped.contains(&0));
    assert!(
        !SLOTS.lock().unwrap()[global as usize],
        "its slot is free again"
    );
    assert_eq!(
        script(&mut pads).calls,
        [
            format!("unplug {global}"),
            format!("feedback {global}"),
            format!("unplug {global}")
        ]
    );
}

#[test]
fn unchanged_controller_mask_retries_unplug_and_cleans_late_state() {
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    std::mem::forget(slot);
    pads.active.insert(0, global);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .unplugs
        .push_back(Err(anyhow::anyhow!("driver busy")));
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.dropped.contains(&0));
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.active.is_empty());
    assert_eq!(
        script(&mut pads).calls,
        [format!("unplug {global}"), format!("unplug {global}")]
    );
    pads.apply(&Event::Motion {
        id: 0,
        kind: 2,
        xyz: [1., 0., 0.],
    })
    .unwrap();
    assert_eq!(pads.motion_seen, 1);
    pads.apply(&state(0, 0)).unwrap();
    assert_eq!(pads.motion_seen, 0);
    pads.remember(PadMemory {
        steam_at_arrival: BTreeMap::from([(0, true)]),
        steam_fallbacks: BTreeSet::from([0]),
        batteries: BTreeMap::from([(0, (2, 40))]),
    });
    pads.apply(&state(0, 0)).unwrap();
    assert_eq!(pads.memory(), PadMemory::default());
}

/// A client that sends the controller active again says the removal is over:
/// the pad must not be forgotten as removed by the next feedback poll.
#[test]
fn a_state_that_turns_a_pad_back_on_clears_its_deferred_removal() {
    let mut pads = scripted_pads();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    script(&mut pads)
        .unplugs
        .push_back(Err(anyhow::anyhow!("the driver is busy")));
    // The client's mask no longer has the controller: its removal is deferred.
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.dropped.contains(&0));
    // The next state has it back before the poll.
    pads.apply(&state(0, 1)).unwrap();
    assert!(
        !pads.dropped.contains(&0),
        "a pad the client turns on again is not being removed"
    );
    script(&mut pads).calls.clear();
    script(&mut pads)
        .feedback
        .insert(2, VecDeque::from([Err(device_removed_error())]));
    assert!(pads.feedback().is_empty());
    assert_eq!(
        script(&mut pads).calls,
        ["feedback 2", "plug 2"],
        "the poll re-creates the active pad instead of forgetting it"
    );
    pads.active.clear();
}

/// A back-button timeout due on two pads: one pad's failed submit must not
/// skip the other's update, and the last error is reported.
#[test]
fn refresh_updates_every_pad_and_returns_the_last_failure() {
    let mut pads = scripted_pads();
    pads.policy.back_button_timeout = Some(Duration::ZERO);
    for id in [0u16, 1] {
        pads.active.insert(id, id + 2);
        pads.profiles.insert(id, 4);
        pads.apply(&Event::Controller {
            id,
            active: 0b11,
            buttons: 0x20,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        })
        .unwrap();
    }
    // The timeout has passed: both pads' back buttons are due.
    std::thread::sleep(Duration::from_millis(150));
    script(&mut pads).calls.clear();
    script(&mut pads).submits = VecDeque::from([
        Err(anyhow::anyhow!("first pad failed")),
        Err(anyhow::anyhow!("second pad failed")),
    ]);
    let error = pads.refresh().unwrap_err();
    assert!(format!("{error:#}").contains("second pad failed"));
    assert_eq!(
        script(&mut pads).calls,
        ["submit 2", "submit 3"],
        "the second pad was updated after the first failed"
    );
    pads.active.clear();
}

/// The back-button update takes the same device-removed path as a controller
/// state: the slot is created again and the update retried.
#[test]
fn refresh_recreates_a_pad_whose_driver_device_was_removed() {
    let mut pads = scripted_pads();
    pads.policy.back_button_timeout = Some(Duration::ZERO);
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x20,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    script(&mut pads).calls.clear();
    script(&mut pads).submits = VecDeque::from([Err(device_removed_error()), Ok(())]);
    pads.refresh().unwrap();
    assert_eq!(
        script(&mut pads).calls,
        ["submit 2", "plug 2", "submit 2"],
        "the slot was created again and the update retried"
    );
    pads.active.clear();
}

/// A multi-button `guide_button_chord` (`lb+rb+start+select`) triggers Guide
/// through `Gamepads` and suppresses all four chord buttons until release.
#[test]
fn custom_guide_button_chord_emulates_guide_on_gamepads() {
    let mut pads = scripted_pads();
    pads.policy.back_button_timeout = Some(Duration::ZERO);
    pads.policy.guide_button_chord =
        butterpollo_input_policy::input_policy::GuideButtonChord::parse("lb+rb+start+select")
            .unwrap();
    pads.active.insert(0, 2);
    pads.profiles.insert(0, 4);

    // Partial chord passes through without pressing Guide.
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x0100 | 0x0200 | 0x0010,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(script(&mut pads).last_buttons, Some(0x0310));

    // Full chord fires Guide (0x0400) immediately and suppresses LB+RB+Start+Select.
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x0100 | 0x0200 | 0x0010 | 0x0020,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(script(&mut pads).last_buttons, Some(0x0400));

    // Staggered release keeps remaining chord buttons suppressed until all four lift.
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x0010 | 0x0020,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(script(&mut pads).last_buttons, Some(0x0400));

    // A physical paddle trigger (`r4`) still fires Guide even when `back_grip_r4` is mapped to A:
    // short press emits A, while firing suppresses R4 so A is not pressed alongside Guide.
    // Clear prior controller state so the 100 ms Guide pulse from the earlier scenario does not
    // carry over into these independent assertions.
    pads.states.clear();
    pads.policy.back_grips[0] = Some(butterpollo_input_policy::input_policy::GripTarget::Buttons(
        0x1000,
    ));
    pads.policy.guide_button_chord =
        butterpollo_input_policy::input_policy::GuideButtonChord::parse("r4").unwrap();
    pads.policy.back_button_timeout = Some(Duration::from_millis(500));
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: butterpollo_input_policy::input_policy::PADDLES[0],
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(script(&mut pads).last_buttons, Some(0x1000));

    pads.states.clear();
    pads.policy.back_button_timeout = Some(Duration::ZERO);
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: butterpollo_input_policy::input_policy::PADDLES[0],
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(script(&mut pads).last_buttons, Some(0x0400));

    // Direct USB pads (`initial_usb_state`) apply Guide chord emulation while keeping native grips.
    pads.states.clear();
    pads.policy.back_button_timeout = Some(Duration::from_millis(500));
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: butterpollo_input_policy::input_policy::PADDLES[0],
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    })
    .unwrap();
    assert!(matches!(
        pads.initial_usb_state(0),
        Some(Event::Controller { buttons, .. })
            if buttons == butterpollo_input_policy::input_policy::PADDLES[0]
    ));
    pads.policy.back_button_timeout = Some(Duration::ZERO);
    assert!(matches!(
        pads.initial_usb_state(0),
        Some(Event::Controller { buttons, .. }) if buttons == 0x0400
    ));
    pads.active.clear();
}

/// A driver whose answers a test scripts, for the paths that only a real
/// sleep can otherwise reach.
fn scripted_pads() -> Gamepads {
    let mut pads = broken_pads();
    pads.profile = butterpollo_input_policy::input_policy::VHF_XBOX_SERIES;
    pads.available = 1 << (butterpollo_input_policy::input_policy::VHF_XBOX_SERIES - 1);
    pads.backend = gamepad_backend::Backend::Fake(Default::default());
    pads
}

fn script(pads: &mut Gamepads) -> &mut gamepad_backend::fake::Driver {
    match &mut pads.backend {
        gamepad_backend::Backend::Fake(driver) => driver,
        _ => unreachable!("scripted pads"),
    }
}

fn state(id: u16, active: u16) -> Event {
    Event::Controller {
        id,
        active,
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    }
}

#[test]
fn prepared_vhf_xbox_counts_the_actual_profiles_for_this_launch() {
    use butterpollo_input_policy::input_policy::VHF_DUALSENSE;
    let _stranded = stranded_slots();
    let pads = GamepadThread::spawn_reported(
        || {
            let mut pads = scripted_pads();
            pads.profile = 0;
            pads.policy.motion_as_ds4 = true;
            pads.available |= 1 << (VHF_DUALSENSE - 1);
            Ok(pads)
        },
        Default::default(),
    )
    .unwrap();
    let arrival = |id, capabilities| Event::Arrival {
        id,
        kind: 1,
        capabilities,
        buttons: 0,
    };
    // Same client type, but Automatic gives the controller with motion a DualSense.
    pads.send(arrival(0, 0));
    pads.send(arrival(4, 0x10));
    pads.send(arrival(15, 0));
    assert!(pads.wait_ready(0x8011, Duration::from_secs(2)));
    assert_eq!(pads.prepared_vhf_xbox(0x8011), 2);
    assert_eq!(pads.prepared_vhf_xbox(0x8010), 1);
    assert_eq!(pads.prepared_vhf_xbox(0x0010), 0);

    // On reuse a new arrival can replace an Xbox pad at the same slot.
    pads.park();
    pads.activate();
    pads.send(arrival(15, 0x10));
    assert!(pads.wait_ready(0x8000, Duration::from_secs(2)));
    assert_eq!(pads.prepared_vhf_xbox(0x8000), 0);
    assert_eq!(pads.prepared_vhf_xbox(0x8011), 1);

    pads.send(state(0, 0));
    let deadline = Instant::now() + Duration::from_secs(2);
    while pads.plugged_pads() != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(pads.prepared_vhf_xbox(0x8011), 0);
}

#[test]
fn prepared_vhf_xbox_includes_xbox_one_and_excludes_vigem() {
    use butterpollo_input_policy::input_policy::{VHF_XBOX_ONE, VIGEM_X360};
    let mut pads = broken_pads();
    pads.profiles.insert(0, VHF_XBOX_ONE);
    pads.profiles.insert(1, VIGEM_X360);
    assert_eq!(pads.vhf_xbox_pads(), 1);
}

#[test]
fn forced_dualsense_remembers_only_the_latest_state_while_attaching() {
    let mut pads = scripted_pads();
    pads.profile = butterpollo_input_policy::input_policy::USBIP_DUALSENSE;
    pads.attaching.insert((attach::AttachKind::DualSense, 0), 1);
    pads.apply(&state(0, 1)).unwrap();
    let held = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x1000,
        left_trigger: 55,
        right_trigger: 32,
        sticks: [12, -34, 56, -78],
    };
    pads.apply(&held).unwrap();
    assert!(pads.active.is_empty());
    assert_eq!(pads.initial_dualsense_state(0), Some(held));
    pads.apply(&state(0, 1)).unwrap();
    assert_eq!(pads.initial_dualsense_state(0), Some(state(0, 1)));
    pads.release_all().unwrap();
    assert!(pads.initial_dualsense_state(0).is_none());
    pads.apply(&state(0, 1)).unwrap();
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.initial_dualsense_state(0).is_none());
    assert!(pads.attaching.is_empty());
}

#[test]
fn forced_dualsense_still_reports_a_failed_attach() {
    let mut pads = scripted_pads();
    pads.profile = butterpollo_input_policy::input_policy::USBIP_DUALSENSE;
    pads.test_attach_hook = Some(std::sync::Arc::new(|_, _| anyhow::bail!("attach failed")));
    pads.apply(&state(0, 1)).unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while !pads.attach_ready() && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(pads.finish_attaches().is_err());
    assert!(pads.apply(&state(0, 1)).is_err());
    assert!(pads.initial_dualsense_state(0).is_none());
}

#[test]
fn retire_vhf_for_usbip_preserves_held_controls_and_guide_for_usb_pad_seeding() {
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = 0;
    // Temporary VHF pad receives held controls while USB/IP DualSense / Switch 2 attaches.
    let held = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x3010,
        left_trigger: 120,
        right_trigger: 200,
        sticks: [1200, -3400, 5600, -7800],
    };
    pads.apply(&held).unwrap();
    assert!(pads.active.contains_key(&0));

    // Retiring the temporary VHF pad for USB/IP handoff must NOT wipe `self.states`
    // before `initial_dualsense_state` / `initial_usb_state` seeds the USB/IP pad.
    pads.retire_vhf_for_usbip(0);
    assert!(!pads.active.contains_key(&0));
    assert_eq!(pads.initial_dualsense_state(0), Some(held.clone()));
    assert_eq!(pads.initial_usb_state(0), Some(held));

    // Active `guide_override` merges onto the preserved held controls (never zeroed).
    pads.guide_override = Some(0);
    let expected_guide = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x3010 | butterpollo_input_policy::guide_hotkey::GUIDE_BUTTON_BIT,
        left_trigger: 120,
        right_trigger: 200,
        sticks: [1200, -3400, 5600, -7800],
    };
    assert_eq!(
        pads.initial_dualsense_state(0),
        Some(expected_guide.clone())
    );
    assert_eq!(pads.initial_usb_state(0), Some(expected_guide));
}

#[test]
fn finish_attaches_deck_handoff_retires_vhf_and_preserves_held_state() {
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = 0;
    let held = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x5000,
        left_trigger: 77,
        right_trigger: 144,
        sticks: [42, -84, 168, -336],
    };
    pads.apply(&held).unwrap();
    assert!(pads.active.contains_key(&0));

    let slot = Slot::reserve().unwrap();
    let deck = steam_deck_pad::DeckPad::stub(slot);
    pads.attaching.insert((attach::AttachKind::Deck, 0), 1);
    pads.attaches
        .lock()
        .unwrap()
        .push_back(attach::CompletedAttach {
            kind: attach::AttachKind::Deck,
            id: 0,
            generation: 1,
            outcome: attach::AttachOutcome::Deck(Ok(deck)),
        });
    pads.attach_pending
        .store(true, std::sync::atomic::Ordering::Release);
    pads.finish_attaches().unwrap();

    assert!(!pads.active.contains_key(&0));
    assert!(pads.decks.contains_key(&0));
    assert_eq!(pads.initial_usb_state(0), Some(held));

    // Disconnecting the controller clears its preserved state and detaches cleanly.
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.initial_usb_state(0).is_none());
    pads.wait_detach(None);
}

/// Its connection to usbip-win2 breaks mid-stream: Windows unplugged the pad, and the controller
/// did nothing until the driver attached it again half a minute later.
#[test]
fn a_usb_pad_that_lost_its_connection_is_attached_again_and_then_replaced() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = 0;
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    pads.test_attach_hook = Some({
        let asked = std::sync::Arc::clone(&asked);
        std::sync::Arc::new(move |kind: attach::AttachKind, id: u16| {
            assert_eq!((kind, id), (attach::AttachKind::Deck, 0));
            asked.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("no usbip-win2 in a test")
        })
    });
    let deck = butterpollo_input_policy::input_policy::CTYPE_STEAM;
    pads.arrivals.insert(0, (deck, 0x608));
    pads.arrivals.insert(1, (deck, 0x608));
    let held = Event::Controller {
        id: 0,
        active: 3,
        buttons: 0x1000,
        left_trigger: 9,
        right_trigger: 0,
        sticks: [1, 2, 3, 4],
    };
    pads.states.insert(0, (held.clone(), Default::default()));
    let unlinked = || steam_deck_pad::DeckPad::unlinked(Slot::reserve().unwrap());
    pads.decks.insert(0, unlinked());
    pads.decks
        .insert(1, steam_deck_pad::DeckPad::stub(Slot::reserve().unwrap()));

    let start = Instant::now();
    let check = |n: u32| start + attach::USB_CHECK * n;
    pads.replace_unlinked_usb_pads(check(0)).unwrap();
    pads.replace_unlinked_usb_pads(check(1) - Duration::from_millis(1))
        .unwrap();
    assert!(pads.decks.contains_key(&0), "one look is not enough");
    pads.replace_unlinked_usb_pads(check(1)).unwrap();
    assert!(!pads.decks.contains_key(&0));
    assert!(
        pads.active.contains_key(&0),
        "plays on a virtual pad meanwhile"
    );
    assert_eq!(pads.initial_usb_state(0), Some(held));
    let stops = |pads: &mut Gamepads| {
        let mut reports = pads.feedback();
        reports.retain(|report| *report == (0, 4, vec![0; 8]));
        reports.len()
    };
    assert_eq!((stops(&mut pads), stops(&mut pads)), (1, 0), "rumble stops");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pads.attach_ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1, "asked to attach it again");
    pads.finish_attaches().unwrap();

    let lose_again = |pads: &mut Gamepads, at: u32| {
        pads.deck_failed.clear();
        pads.retire_vhf_for_usbip(0);
        pads.decks.insert(0, unlinked());
        pads.replace_unlinked_usb_pads(check(at - 1)).unwrap();
        pads.replace_unlinked_usb_pads(check(at)).unwrap();
        assert!(!pads.decks.contains_key(&0) && pads.active.contains_key(&0));
    };
    // Attached again, and lost again much later: that is no reason to give it up.
    let span = super::super::gamepad_thread::LOST_SPAN.as_secs() as u32;
    lose_again(&mut pads, 1 + span);
    assert!(pads.deck_failed.is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pads.attach_ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 2, "attached again as before");
    pads.finish_attaches().unwrap();
    // Soon after: like a failed attach until the controller arrives again.
    lose_again(&mut pads, 2 * span);
    assert!(pads.deck_failed.contains(&0));
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(pads.decks.contains_key(&1), "a linked pad is left alone");
    pads.wait_detach(None);
}

/// usbip.exe may take 15 seconds, likeliest just after it lost a pad. The client's other
/// controllers stood still meanwhile.
#[test]
fn a_lost_usb_pad_is_replaced_without_waiting_for_its_detach() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = 0;
    pads.test_attach_hook = Some(std::sync::Arc::new(|_, _| {
        anyhow::bail!("no usbip-win2 in a test")
    }));
    let deck = butterpollo_input_policy::input_policy::CTYPE_STEAM;
    pads.arrivals.insert(0, (deck, 0x608));
    let detached = std::sync::Arc::new(AtomicBool::new(false));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let lost = steam_deck_pad::DeckPad::unlinked(Slot::reserve().unwrap()).on_detach({
        let detached = std::sync::Arc::clone(&detached);
        move || {
            let _ = released.recv_timeout(Duration::from_secs(10));
            detached.store(true, Ordering::SeqCst);
        }
    });
    pads.decks.insert(0, lost);

    let start = Instant::now();
    pads.replace_unlinked_usb_pads(start).unwrap();
    pads.replace_unlinked_usb_pads(start + attach::USB_CHECK)
        .unwrap();
    assert!(!pads.decks.contains_key(&0) && pads.active.contains_key(&0));
    pads.apply(&state(0, 1)).unwrap();
    assert!(
        !detached.load(Ordering::SeqCst),
        "neither the new pad nor the next input waited for it"
    );
    drop(release);
    pads.wait_detach(None);
    assert!(detached.load(Ordering::SeqCst), "teardown does wait");
}

/// Clients report the battery after the arrival and then only when it changes. A pad made after
/// that report, over USB/IP or once the driver was gone, showed a full one.
#[test]
fn a_pad_made_later_shows_the_battery_the_client_reported() {
    use butterpollo_input_policy::input_policy::VHF_DS4;
    let _stranded = stranded_slots();
    let ds4_pads = || {
        let mut pads = scripted_pads();
        pads.profile = VHF_DS4;
        pads.available |= 1 << (VHF_DS4 - 1);
        pads
    };
    let arrival = Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    };
    let levels = |pads: &mut Gamepads| -> Vec<(u8, u8)> {
        let calls = std::mem::take(&mut script(pads).battery_calls);
        calls
            .into_iter()
            .map(|(_, state, level)| (state, level))
            .collect()
    };
    let mut pads = ds4_pads();
    pads.apply(&arrival).unwrap();
    assert!(levels(&mut pads).is_empty());
    pads.apply(&Event::Battery {
        id: 0,
        state: 2,
        percent: 40,
    })
    .unwrap();
    assert_eq!(levels(&mut pads), [(2, 40)]);
    // After sleep the driver's pad is made again.
    pads.recreate(0).unwrap();
    assert_eq!(levels(&mut pads), [(2, 40)]);

    // The driver refused its handle: other pads take over.
    let mut reopened = ds4_pads();
    reopened.remember(pads.memory());
    reopened.apply(&arrival).unwrap();
    assert_eq!(levels(&mut reopened), [(2, 40)]);
    // The next controller in the slot does not inherit it.
    reopened.apply(&state(0, 0)).unwrap();
    reopened.apply(&arrival).unwrap();
    assert!(levels(&mut reopened).is_empty());

    // A DualSense finishes attaching over USB/IP.
    let pad = dualsense_pad::DualSensePad::unlinked(Slot::reserve().unwrap());
    assert_eq!(pad.battery(), 0x2a, "a new one is full");
    pads.attaching.insert((attach::AttachKind::DualSense, 0), 1);
    pads.attaches
        .lock()
        .unwrap()
        .push_back(attach::CompletedAttach {
            kind: attach::AttachKind::DualSense,
            id: 0,
            generation: 1,
            outcome: attach::AttachOutcome::DualSense(Ok(pad)),
        });
    pads.attach_pending
        .store(true, std::sync::atomic::Ordering::Release);
    pads.finish_attaches().unwrap();
    assert_eq!(pads.dualsenses[&0].battery(), 0x04);
}

#[test]
fn profile_switch_unplug_failure_keeps_profiles_synced_with_active() {
    let mut driver = gamepad_backend::fake::Driver::default();
    driver
        .unplugs
        .push_back(Err(anyhow::anyhow!("transient unplug failure")));
    let mut pads = scripted_pads();
    pads.profile = 0;
    pads.available |= 1 << (butterpollo_input_policy::input_policy::VHF_DUALSENSE - 1);
    pads.backend = gamepad_backend::Backend::Fake(driver);
    pads.active.insert(0, 2);
    pads.profiles
        .insert(0, butterpollo_input_policy::input_policy::VHF_XBOX_SERIES);
    // Arrival announces Steam Deck/PlayStation capabilities that want a different profile.
    pads.arrivals.insert(0, (2, 0));
    let err = pads.ensure(0).unwrap_err();
    assert!(format!("{err:#}").contains("transient unplug failure"));
    assert_eq!(pads.active.get(&0), Some(&2));
    assert_eq!(
        pads.profiles.get(&0),
        Some(&butterpollo_input_policy::input_policy::VHF_XBOX_SERIES),
        "failed unplug during profile switch must not drop profiles entry while active remains"
    );
    pads.active.clear();
}

#[test]
fn usbip_disconnect_clears_guide_override() {
    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = 0;
    let slot = Slot::reserve().unwrap();
    let deck = steam_deck_pad::DeckPad::stub(slot);
    pads.decks.insert(0, deck);
    pads.guide_override = Some(0);

    // Disconnecting controller 0 (e.g. last USB/IP pad leaving) clears `guide_override`.
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.decks.is_empty());
    assert_eq!(pads.guide_override, None);
    pads.wait_detach(None);

    // Disconnecting USB/IP pad 0 while pad 1 remains active also clears `guide_override`.
    let slot = Slot::reserve().unwrap();
    pads.decks.insert(0, steam_deck_pad::DeckPad::stub(slot));
    pads.active.insert(1, 3);
    pads.profiles
        .insert(1, butterpollo_input_policy::input_policy::VHF_XBOX_SERIES);
    pads.guide_override = Some(0);
    pads.apply(&state(1, 0b10)).unwrap();
    assert!(pads.decks.is_empty());
    assert_eq!(pads.guide_override, None);
    pads.active.clear();
    pads.wait_detach(None);
}

fn device_removed_error() -> anyhow::Error {
    anyhow::Error::new(windows::core::Error::from_hresult(
        windows::Win32::Foundation::ERROR_DEVICE_REMOVED.to_hresult(),
    ))
}

/// Gamepads whose driver handle is missing: every plug and unplug fails.
fn broken_pads() -> Gamepads {
    let mut pads = Gamepads::open_options(
        butterpollo_input_policy::input_policy::USBIP_DUALSENSE,
        butterpollo_input_policy::input_policy::Policy::resolve(&Default::default()).unwrap(),
        Default::default(),
    )
    .unwrap();
    pads.profile = 0;
    pads
}
