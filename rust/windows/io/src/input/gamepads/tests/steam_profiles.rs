//! Slot allocation, ViGEm/Switch fallbacks, and Steam controls tests.

use super::*;

#[test]
fn a_pad_that_will_not_unplug_at_session_end_keeps_its_slot_until_it_does() {
    let _stranded = stranded_slots();
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    // The pad owns the slot now, as `ensure` leaves it.
    std::mem::forget(slot);
    let mut pads = broken_pads();
    pads.active.insert(0, global);
    drop(pads);
    assert!(SLOTS.lock().unwrap()[global as usize], "still reserved");
    assert!(STRANDED.lock().unwrap().contains(&global));
    // Still refused: it stays reserved.
    let test_slots = std::sync::Mutex::new(*SLOTS.lock().unwrap());
    reclaim(&test_slots, |_| anyhow::bail!("busy"));
    assert!(test_slots.lock().unwrap()[global as usize]);
    assert!(STRANDED.lock().unwrap().contains(&global));
    // Unplugged at last: free again.
    let mut tried = Vec::new();
    reclaim(&SLOTS, |g| {
        tried.push(g);
        if g == u32::from(global) {
            Ok(())
        } else {
            anyhow::bail!("another test's")
        }
    });
    assert!(tried.contains(&u32::from(global)));
    assert!(!SLOTS.lock().unwrap()[global as usize]);
    assert!(!STRANDED.lock().unwrap().contains(&global));
}

/// #74: a Deck client gets the pad chosen by name, whatever a Deck may get
/// otherwise, and hears nothing about one.
#[test]
fn a_chosen_vigem_pad_is_never_replaced_by_a_steam_deck_pad() {
    use butterpollo_input_policy::input_policy::{
        CTYPE_STEAM, DeckPad, VIGEM_DS4, VIGEM_PROFILES, VIGEM_X360,
    };
    for profile in [VIGEM_X360, VIGEM_DS4] {
        let mut pads = broken_pads();
        pads.profile = profile;
        pads.available = VIGEM_PROFILES;
        pads.policy.steam_deck = DeckPad::SteamDeck;
        pads.arrivals.insert(0, (CTYPE_STEAM, 0));
        assert!(!pads.ensure_deck(0).unwrap());
        assert!(pads.deck_failed.is_empty(), "it never tried");
        assert!(pads.warnings.snapshot().is_empty());
    }
}

/// #108: the ViGEmBus DualShock 4 takes touch, motion and battery like the
/// VHF PlayStation pads, its contacts with their driver slot and position.
#[test]
fn a_vigem_ds4_takes_touch_motion_and_battery() {
    use butterpollo_input_policy::input_policy::{VIGEM_DS4, VIGEM_X360};
    let pointers = BTreeMap::new();
    let update = gamepad_touch_request(&pointers, VIGEM_DS4, 3, &touch(0, 0, 1, 17), false)
        .expect("a DS4 touch");
    assert_eq!(
        (update.global, update.slot, update.event, update.position),
        (3, 0, 1, [0.25, 0.5])
    );
    // A client's second touchpad lands on the right half, as on the VHF pads.
    let update = gamepad_touch_request(&pointers, VIGEM_DS4, 3, &touch(0, 1, 1, 18), true)
        .expect("a second touchpad");
    assert_eq!(update.position, [0.625, 0.5]);
    assert!(gamepad_touch_request(&pointers, VIGEM_X360, 3, &touch(0, 0, 1, 17), false).is_none());
    let mut pads = broken_pads();
    pads.profiles.insert(0, VIGEM_DS4);
    pads.profiles.insert(1, VIGEM_X360);
    assert!(pads.motion_supported(0));
    assert!(!pads.motion_supported(1));
}

/// Vibepollo's manual DS4: Back also clicks the touchpad, for controllers
/// without a touchpad button, unless the setting is off; no other pad's
/// Back changes.
#[test]
fn back_clicks_a_vigem_ds4_touchpad_unless_turned_off() {
    use butterpollo_input_policy::input_policy::{VHF_DS4, VIGEM_DS4};
    let mut pads = broken_pads();
    pads.profiles.insert(0, VIGEM_DS4);
    pads.profiles.insert(1, VHF_DS4);
    assert_eq!(pads.profile_buttons(0, 0x1020), 0x10_1020);
    assert_eq!(pads.profile_buttons(0, 0x1000), 0x1000);
    assert_eq!(pads.profile_buttons(1, 0x20), 0x20);
    pads.policy.ds4_back_as_touchpad_click = false;
    assert_eq!(pads.profile_buttons(0, 0x20), 0x20);
}

/// The Steam Controller chosen by name is every client's pad, a Deck
/// without a Steam Controller's capabilities included.
#[test]
fn a_chosen_steam_controller_is_never_replaced_by_a_steam_deck_pad() {
    use butterpollo_input_policy::input_policy::{CTYPE_STEAM, DeckPad, VHF_STEAM_CONTROLLER};
    let mut pads = broken_pads();
    pads.profile = VHF_STEAM_CONTROLLER;
    pads.policy.steam_deck = DeckPad::SteamDeck;
    pads.arrivals.insert(0, (CTYPE_STEAM, 0));
    assert!(!pads.ensure_deck(0).unwrap());
    assert!(pads.deck_failed.is_empty(), "it never tried");
    assert!(pads.warnings.snapshot().is_empty());
}

#[test]
fn a_plug_keeps_the_slots_free_and_stops_where_the_driver_says_so() {
    let slots = std::sync::Mutex::new([false; 16]);
    slots.lock().unwrap()[0] = true;
    // Not held while the driver works, and the slot is taken by then.
    let plugged = plug_in_free_slot(&slots, true, |global| {
        assert_eq!(global, 1);
        assert!(slots.try_lock().unwrap()[1], "reserved during the plug");
        Ok(())
    });
    assert_eq!(plugged.unwrap(), Some(1));
    assert!(slots.lock().unwrap()[1]);
    // A driver for which the slot doesn't matter is asked once and the slot
    // comes back; one for which it does, in every free slot.
    let mut tried = vec![];
    let refused = plug_in_free_slot(&slots, false, |global| {
        tried.push(global);
        anyhow::bail!("refused")
    });
    assert_eq!(refused.unwrap_err().to_string(), "refused");
    assert_eq!(tried, [2]);
    assert!(!slots.lock().unwrap()[2]);
    let mut tried = vec![];
    let refused = plug_in_free_slot(&slots, true, |global| {
        tried.push(global);
        anyhow::bail!("refused {global}")
    });
    assert_eq!(refused.unwrap_err().to_string(), "refused 15");
    assert_eq!(tried, (2..16).collect::<Vec<_>>());
    assert_eq!(
        slots.lock().unwrap().iter().filter(|used| **used).count(),
        2
    );
    // No free slot is not a refusal.
    *slots.lock().unwrap() = [true; 16];
    assert_eq!(
        plug_in_free_slot(&slots, true, |_| unreachable!()).unwrap(),
        None
    );
}

/// A ViGEmBus pad goes with its client's handle: its slot isn't reserved for
/// a later unplug no other client could do.
#[cfg(windows)]
#[test]
fn a_vigem_pad_that_will_not_unplug_frees_its_slot_with_its_client() {
    let _stranded = stranded_slots();
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    std::mem::forget(slot);
    let mut pads = broken_pads();
    pads.backend = gamepad_backend::Backend::Vigem(vigem::Client::detached().unwrap());
    pads.active.insert(0, global);
    drop(pads);
    assert!(!STRANDED.lock().unwrap().contains(&global));
    assert!(!SLOTS.lock().unwrap()[global as usize]);
}

#[test]
fn a_nintendo_controller_without_the_switch_profile_is_warned_about() {
    use butterpollo_input_policy::input_policy::{
        VHF_DS4, VHF_DUALSENSE, VHF_SWITCH, VHF_SWITCH_JOYCON_LEFT, VHF_SWITCH_JOYCON_RIGHT,
        VHF_XBOX_SERIES,
    };
    assert_eq!(switch_fallback(0, 3, 0x30, VHF_SWITCH), None);
    assert_eq!(switch_fallback(0, 3, 0x30, VHF_SWITCH_JOYCON_LEFT), None);
    assert_eq!(switch_fallback(0, 3, 0x30, VHF_SWITCH_JOYCON_RIGHT), None);
    assert_eq!(
        switch_fallback(0, 1, 0x30, VHF_DUALSENSE),
        None,
        "not Nintendo"
    );
    assert_eq!(
        switch_fallback(VHF_DS4, 3, 0x30, VHF_DS4),
        None,
        "a profile chosen in the settings"
    );
    let kept = switch_fallback(0, 3, 0x30, VHF_DUALSENSE).unwrap();
    assert!(kept.contains("a DualSense, which keeps its gyro"), "{kept}");
    let lost = switch_fallback(0, 3, 0x30, VHF_XBOX_SERIES).unwrap();
    assert!(
        lost.contains("an Xbox controller, without its gyro"),
        "{lost}"
    );
    let plain = switch_fallback(0, 3, 0, VHF_XBOX_SERIES).unwrap();
    assert!(plain.contains("an Xbox controller."), "{plain}");
}

/// Automatic pads with Steam's driver profile, and the arrival of a controller carrying
/// on-screen Steam Controller controls (or not).
fn steam_controls_pads(steam_app: bool, running: fn() -> bool) -> Gamepads {
    let mut pads = scripted_pads();
    pads.profile = 0;
    pads.available |= 1 << (butterpollo_input_policy::input_policy::VHF_STEAM_CONTROLLER - 1);
    pads.policy.steam_app = steam_app;
    pads.steam_running = running;
    pads
}

fn steam_controls_arrival(id: u8, capabilities: u16) -> Event {
    Event::Arrival {
        id,
        kind: 1,
        capabilities,
        buttons: 0x0f_0000,
    }
}

/// On-screen Steam Controller controls under Automatic in an app started through Steam:
/// without Steam running an Xbox pad and the warning; whether Steam runs is asked once per
/// connection, so Steam starting mid-stream never swaps the pad. Arriving again asks again (a
/// Steam Controller now), leaving forgets the answer, and pads without the controls never ask.
#[test]
fn steam_controls_keep_the_pad_steam_gave_them_until_they_arrive_again() {
    use butterpollo_input_policy::input_policy::{VHF_STEAM_CONTROLLER, VHF_XBOX_SERIES};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn running() -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        RUNNING.load(Ordering::SeqCst)
    }
    // Its pads plug through `ensure`, whose reclaim would free another test's stranded slot.
    let _stranded = stranded_slots();
    let mut pads = steam_controls_pads(true, running);
    let arrival = steam_controls_arrival;
    pads.apply(&arrival(0, 0x600)).unwrap();
    assert_eq!(pads.profiles[&0], VHF_XBOX_SERIES);
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    let warnings = pads.warnings.snapshot();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, "input_steam_controls");
    assert!(
        warnings[0].message.contains("Steam was not running"),
        "{}",
        warnings[0].message
    );
    // Steam starts mid-stream: the pad stays in its slot, and its states ask nothing.
    let slot = pads.active[&0];
    RUNNING.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        pads.apply(&state(0, 1)).unwrap();
    }
    assert_eq!(pads.profiles[&0], VHF_XBOX_SERIES);
    assert_eq!(pads.active[&0], slot);
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    let unplugged = format!("unplug {slot}");
    assert!(
        !script(&mut pads).calls.contains(&unplugged),
        "{:?}",
        script(&mut pads).calls
    );
    // Arriving again, as a reconnect does, asks again: a Steam Controller, the warning gone.
    pads.apply(&arrival(0, 0x600)).unwrap();
    assert_eq!(pads.profiles[&0], VHF_STEAM_CONTROLLER);
    assert_eq!(pads.steam_pads(), 1);
    assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    assert!(pads.warnings.snapshot().is_empty());
    // Leaving forgets the answer.
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.steam_at_arrival.is_empty());
    assert_eq!(pads.steam_pads(), 0);
    // A touchpad without the controls, and a type chosen by name, never ask.
    pads.apply(&arrival(1, 8)).unwrap();
    pads.profile = VHF_XBOX_SERIES;
    pads.apply(&arrival(2, 0x600)).unwrap();
    assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    assert!(pads.steam_at_arrival.is_empty());
}

/// #138: pads opened after the driver refused the last ones' handle get each arrival
/// replayed. It keeps the answer the pads before had, so Steam starting meanwhile never makes
/// the pad a Steam Controller mid-stream; the client's own next arrival asks again.
#[test]
fn a_replayed_arrival_keeps_the_steam_answer_of_the_refused_pads() {
    use butterpollo_input_policy::input_policy::{VHF_STEAM_CONTROLLER, VHF_XBOX_SERIES};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn running() -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        RUNNING.load(Ordering::SeqCst)
    }
    let _stranded = stranded_slots();
    let mut before = steam_controls_pads(true, running);
    before.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    assert_eq!(before.profiles[&0], VHF_XBOX_SERIES);
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    let memory = before.memory();
    let warnings = before.warnings.clone();
    drop(before);
    RUNNING.store(true, Ordering::SeqCst);
    let mut pads = steam_controls_pads(true, running);
    pads.warnings = warnings;
    pads.remember(memory);
    pads.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    assert_eq!(
        pads.profiles[&0], VHF_XBOX_SERIES,
        "no Steam Controller mid-stream"
    );
    assert_eq!(ASKED.load(Ordering::SeqCst), 1, "not asked again");
    pads.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    assert_eq!(pads.profiles[&0], VHF_STEAM_CONTROLLER);
    assert_eq!(ASKED.load(Ordering::SeqCst), 2);
}

/// #138: the refused pads raised the warning for a controller whose on-screen Steam
/// Controller controls got another pad, and it left before its arrival was replayed. The pads
/// opened next still clear the warning.
#[test]
fn a_steam_controls_warning_from_refused_pads_clears_when_its_controller_leaves() {
    fn not_running() -> bool {
        false
    }
    let _stranded = stranded_slots();
    let mut before = steam_controls_pads(true, not_running);
    before.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    assert_eq!(before.warnings.snapshot()[0].code, "input_steam_controls");
    let memory = before.memory();
    let warnings = before.warnings.clone();
    drop(before);
    let mut pads = steam_controls_pads(true, not_running);
    pads.warnings = warnings.clone();
    pads.remember(memory);
    pads.apply(&state(0, 0)).unwrap();
    assert!(warnings.snapshot().is_empty(), "{:?}", warnings.snapshot());
}

/// #138: pads refused again before every carried arrival was replayed hand on the answers
/// not yet replayed beside their own, their own winning.
#[test]
fn memory_keeps_carried_steam_answers_not_yet_replayed() {
    fn running() -> bool {
        true
    }
    let _stranded = stranded_slots();
    let mut pads = steam_controls_pads(true, running);
    pads.remember(PadMemory {
        steam_at_arrival: [(0, false)].into(),
        ..Default::default()
    });
    pads.apply(&steam_controls_arrival(1, 0x600)).unwrap();
    assert_eq!(
        pads.memory().steam_at_arrival,
        [(0, false), (1, true)].into()
    );
    // The pads' own answer wins over a carried one.
    pads.carried_steam.insert(1, false);
    assert!(pads.memory().steam_at_arrival[&1]);
}

/// The Desktop or an app that starts a program itself: Steam would give such a program its
/// desktop layout, so the controls keep an Xbox-type pad, though Steam runs, and nobody is
/// warned or asks whether Steam runs.
#[test]
fn steam_controls_outside_a_steam_app_keep_an_xbox_pad() {
    use butterpollo_input_policy::input_policy::VHF_XBOX_SERIES;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn running() -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        true
    }
    let _stranded = stranded_slots();
    let mut pads = steam_controls_pads(false, running);
    pads.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    pads.apply(&steam_controls_arrival(1, 0x608)).unwrap();
    assert_eq!(pads.profiles[&0], VHF_XBOX_SERIES);
    assert_eq!(pads.profiles[&1], VHF_XBOX_SERIES);
    assert_eq!(ASKED.load(Ordering::SeqCst), 0);
    assert!(pads.warnings.snapshot().is_empty());
}

/// The warning lasts while any controller's controls lack their Steam Controller: one leaving
/// keeps it for the other, an arrival without the controls clears it though its pad stays,
/// and the last one leaving clears it too.
#[test]
fn the_steam_controls_warning_lasts_while_a_controller_has_it() {
    let _stranded = stranded_slots();
    let mut pads = steam_controls_pads(true, || false);
    let warned = |pads: &Gamepads| {
        pads.warnings
            .snapshot()
            .iter()
            .any(|warning| warning.code == "input_steam_controls")
    };
    pads.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    pads.apply(&steam_controls_arrival(1, 0x600)).unwrap();
    assert!(warned(&pads));
    let xbox = butterpollo_input_policy::input_policy::VHF_XBOX_SERIES;
    assert_eq!((pads.profiles[&0], pads.profiles[&1]), (xbox, xbox));
    pads.apply(&state(0, 0b01)).unwrap();
    assert!(warned(&pads), "controller 0 still lacks it");
    let slot = pads.active[&0];
    pads.apply(&steam_controls_arrival(0, 0)).unwrap();
    assert_eq!(pads.active[&0], slot, "the same Xbox pad");
    assert!(!warned(&pads), "no controls, no warning");
    pads.apply(&steam_controls_arrival(0, 0x600)).unwrap();
    assert!(warned(&pads));
    pads.apply(&state(0, 0)).unwrap();
    assert!(!warned(&pads), "the last one left");
    assert!(pads.steam_fallbacks.is_empty());
}

#[test]
fn steam_controls_say_why_they_got_no_steam_controller() {
    use butterpollo_input_policy::input_policy::{
        CTYPE_STEAM, VHF_DUALSENSE, VHF_STEAM_CONTROLLER, VHF_XBOX_SERIES,
    };
    let driver = (1 << (VHF_XBOX_SERIES - 1)) | (1 << (VHF_DUALSENSE - 1));
    let with_steam = driver | (1 << (VHF_STEAM_CONTROLLER - 1));
    // The Desktop or a program started directly: an Xbox pad, as meant, without a warning.
    assert_eq!(
        steam_controls_fallback(0, 1, 0x600, false, with_steam, VHF_XBOX_SERIES),
        None
    );
    let no_steam = steam_controls_fallback(0, 1, 0x600, true, with_steam, VHF_XBOX_SERIES).unwrap();
    assert!(no_steam.contains("Steam was not running"), "{no_steam}");
    assert!(no_steam.contains("an Xbox controller"), "{no_steam}");
    assert!(
        no_steam.contains("Start Steam, then reconnect."),
        "{no_steam}"
    );
    let old_driver = steam_controls_fallback(0, 0, 0x608, true, driver, VHF_XBOX_SERIES).unwrap();
    assert!(
        old_driver.contains("no Steam Controller profile"),
        "{old_driver}"
    );
    assert!(
        old_driver.contains("Run Rubylight setup again"),
        "{old_driver}"
    );
    // Motion kept a DualSense: the warning names the pad it got.
    let gyro = steam_controls_fallback(0, 1, 0x630, true, with_steam, VHF_DUALSENSE).unwrap();
    assert!(gyro.contains("a DualSense"), "{gyro}");
    // A Steam Controller, a type chosen by name, other kinds and other pads say nothing.
    for (configured, kind, caps, profile) in [
        (0, 1, 0x600, VHF_STEAM_CONTROLLER),
        (VHF_XBOX_SERIES, 1, 0x600, VHF_XBOX_SERIES),
        (0, CTYPE_STEAM, 0x608, VHF_DUALSENSE),
        (0, 2, 0x608, VHF_DUALSENSE),
        (0, 1, 8, VHF_DUALSENSE),
    ] {
        assert_eq!(
            steam_controls_fallback(configured, kind, caps, true, with_steam, profile),
            None
        );
    }
}

#[test]
fn a_failed_plug_reports_the_drivers_error_not_full_slots() {
    let _stranded = stranded_slots();
    let mut pads = broken_pads();
    pads.available = !0;
    let error = format!("{:#}", pads.ensure(0).unwrap_err());
    assert!(error.contains("could not plug"), "{error}");
    assert!(!error.contains("no free"), "{error}");
    assert!(pads.active.is_empty());
}

#[test]
fn usbip_attach_offloads_off_calling_thread_and_strands_unpluggable_temporary_pad() {
    use butterpollo_input_policy::input_policy::CTYPE_STEAM;
    use std::sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    let _stranded = stranded_slots();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let woke = Arc::new(AtomicBool::new(false));

    let mut pads = scripted_pads();
    pads.profile = 0;
    pads.set_wake({
        let woke = Arc::clone(&woke);
        Arc::new(move || woke.store(true, Ordering::SeqCst))
    });
    pads.test_attach_hook = Some({
        let gate = Arc::clone(&gate);
        Arc::new(move |_kind, _id| {
            let (lock, cvar) = &*gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
            Ok(())
        })
    });

    // `ensure_deck` returns immediately without blocking on the slow attach hook.
    let arrival = Event::Arrival {
        id: 0,
        kind: CTYPE_STEAM,
        capabilities: 0x608,
        buttons: 0x0f_0000,
    };
    pads.apply(&arrival).unwrap();
    assert!(
        pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)),
        "USB/IP attach should run in background while apply returns immediately"
    );
    assert!(!pads.attach_ready());
    assert!(!woke.load(Ordering::SeqCst));

    // Unblock background attach and wait for completion + wake.
    {
        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !pads.attach_ready() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(pads.attach_ready());
    assert!(woke.load(Ordering::SeqCst));
    pads.finish_attaches().unwrap();
    assert!(!pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)));
    assert!(pads.deck_failed.contains(&0));
    let temp_global = pads.active.get(&0).copied();
    drop(pads);
    if let Some(temp_global) = temp_global {
        assert!(!SLOTS.lock().unwrap()[temp_global as usize]);
    }

    // When a temporary VHF pad cannot be unplugged while switching to USB/IP,
    // `retire_vhf_for_usbip` retires it from `active` and strands its slot instead of failing.
    let slot = Slot::reserve().unwrap();
    let global = slot.id();
    std::mem::forget(slot);
    let mut broken = broken_pads();
    broken.active.insert(0, global);
    broken.profiles.insert(0, 6);
    broken.retire_vhf_for_usbip(0);
    assert!(!broken.active.contains_key(&0));
    assert!(SLOTS.lock().unwrap()[global as usize]);
    assert!(STRANDED.lock().unwrap().contains(&global));
    STRANDED.lock().unwrap().remove(&global);
    SLOTS.lock().unwrap()[global as usize] = false;
}

#[test]
fn async_attach_motion_requests_drain_once_and_clear_on_disconnect() {
    let mut pads = scripted_pads();
    // Motion-capable arrival queues a request when async attach completes.
    pads.arrivals.insert(0, (3, 0x30));
    pads.queue_motion_request(0);
    pads.queue_motion_request(0);
    // Arrival without motion flags (0x30) queues nothing.
    pads.arrivals.insert(1, (1, 0x0f));
    pads.queue_motion_request(1);

    assert_eq!(pads.motion_requests(), vec![(0, 0x30)]);
    assert!(pads.motion_requests().is_empty(), "drained once");

    // Disconnecting the controller before the worker drains drops its queued request.
    pads.queue_motion_request(0);
    pads.apply(&state(0, 0)).unwrap();
    assert!(pads.motion_requests().is_empty());
}

#[test]
fn explicit_steam_deck_mode_attaches_even_when_client_announces_xbox() {
    let mut pads = scripted_pads();
    pads.policy.steam_deck = butterpollo_input_policy::input_policy::DeckPad::SteamDeck;
    pads.test_attach_hook = Some(std::sync::Arc::new(|_kind, _id| Ok(())));
    let arrival = Event::Arrival {
        id: 0,
        kind: 1,
        capabilities: 0,
        buttons: 0xFFFF,
    };
    pads.apply(&arrival).unwrap();
    assert!(
        pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)),
        "explicit steam_deck_controller = steam_deck should attach even when client announces Xbox"
    );
}

#[test]
fn attached_steam_deck_requests_motion_at_250hz_even_without_arrival_motion_caps() {
    let mut pads = scripted_pads();
    let slot = Slot::reserve().unwrap();
    pads.decks.insert(0, steam_deck_pad::DeckPad::stub(slot));
    // Game Mode Nightjar omits ACCEL/GYRO (0x30) on arrival under Automatic to preserve Xbox
    // fallback when usbip-win2 is absent (#221). Once DeckPad attaches, the host must still
    // request both sensors at 250 Hz so the client activates direct Steam Deck hidraw forwarding.
    pads.arrivals.insert(
        0,
        (butterpollo_input_policy::input_policy::CTYPE_STEAM, 0x07),
    );

    assert!(pads.motion_supported(0));
    assert_eq!(pads.motion_capabilities(0, 0x07), 0x37);
    assert_eq!(pads.motion_rate_hz(0), VHF_STEAM_MOTION_RATE_HZ);

    pads.queue_motion_request(0);
    assert_eq!(pads.motion_requests(), vec![(0, 0x37)]);

    // Non-Deck slots keep their arrival capabilities and default 200 Hz rate.
    assert_eq!(pads.motion_capabilities(1, 0x07), 0x07);
    assert_eq!(pads.motion_rate_hz(1), DEFAULT_MOTION_RATE_HZ);
}

/// nightjar#395: A physical Steam Controller (2026) under Automatic must never trigger
/// Steam Deck USB/IP attachment, must select `VHF_STEAM_CONTROLLER` whenever Steam is
/// running (on Desktop as well as Steam apps), and must report clear fallback warnings
/// when Steam is not running or the installed driver predates profile 9.
#[test]
fn physical_steam_controller_2026_selects_vhf_steam_instead_of_steam_deck_on_desktop() {
    use butterpollo_input_policy::input_policy::{
        CTYPE_STEAM, VHF_DUALSENSE, VHF_STEAM_CONTROLLER,
    };
    use rubylight_protocol::controller_identity::{
        ControllerIdentity, STEAM_CONTROLLER_2026_PUCK, VALVE,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn running() -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        RUNNING.load(Ordering::SeqCst)
    }

    let _stranded = stranded_slots();
    // Desktop stream (`steam_app = false`), Automatic profile, Steam Deck Auto mode.
    let mut pads = steam_controls_pads(false, running);
    pads.available |= 1 << (VHF_DUALSENSE - 1);
    pads.test_attach_hook = Some(std::sync::Arc::new(|_kind, _id| Ok(())));
    let identity = Event::ControllerIdentity(ControllerIdentity {
        controller: 0,
        vendor: VALVE,
        product: STEAM_CONTROLLER_2026_PUCK,
    });
    let arrival = Event::Arrival {
        id: 0,
        kind: CTYPE_STEAM,
        capabilities: 0x7f7b,
        buttons: 0x3fff_ffff,
    };

    // 1. Steam not running: no Steam Deck attach attempt; falls back to DualSense with warning.
    pads.apply(&identity).unwrap();
    pads.apply(&arrival).unwrap();
    assert!(
        !pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)),
        "physical SC26 must never attach as Steam Deck under Auto"
    );
    assert_eq!(pads.profiles[&0], VHF_DUALSENSE);
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    let warnings = pads.warnings.snapshot();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, "input_steam_controls");
    assert!(
        warnings[0]
            .message
            .contains("Steam was not running when the Steam Controller connected"),
        "{}",
        warnings[0].message
    );

    // 2. Steam starts and controller reconnects: selects VHF_STEAM_CONTROLLER, clears warning.
    RUNNING.store(true, Ordering::SeqCst);
    pads.apply(&identity).unwrap();
    pads.apply(&arrival).unwrap();
    assert!(!pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)));
    assert_eq!(pads.profiles[&0], VHF_STEAM_CONTROLLER);
    assert_eq!(pads.steam_pads(), 1);
    assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    assert!(pads.warnings.snapshot().is_empty());

    // 3. Disconnecting SC26 clears its stored identity so a subsequent Steam Deck arrival
    //    without ControllerIdentity attaches as Steam Deck as expected.
    pads.apply(&state(0, 0)).unwrap();
    assert!(!pads.identities.contains_key(&0));
    pads.apply(&Event::Arrival {
        id: 0,
        kind: CTYPE_STEAM,
        capabilities: 0x0138,
        buttons: 0x0f_0000,
    })
    .unwrap();
    assert!(
        pads.attaching.contains_key(&(attach::AttachKind::Deck, 0)),
        "Steam Deck arrival after SC26 disconnect must still attach as Steam Deck"
    );

    // 4. Pre-arrival identity for slot 1 survives an active-controller state packet for slot 0.
    pads.apply(&Event::ControllerIdentity(ControllerIdentity {
        controller: 1,
        vendor: VALVE,
        product: STEAM_CONTROLLER_2026_PUCK,
    }))
    .unwrap();
    pads.apply(&state(0, 0b01)).unwrap();
    assert_eq!(
        pads.identities.get(&1),
        Some(&(VALVE, STEAM_CONTROLLER_2026_PUCK))
    );

    // 5. Fallback warning helper distinguishes physical SC26 (even on Desktop) from Steam Deck.
    let driver_no_steam = 1 << (VHF_DUALSENSE - 1);
    let old_driver = steam_controller_fallback(
        0,
        CTYPE_STEAM,
        0x7f7b,
        Some((VALVE, STEAM_CONTROLLER_2026_PUCK)),
        false,
        driver_no_steam,
        VHF_DUALSENSE,
    )
    .unwrap();
    assert!(
        old_driver.contains("so the Steam Controller plays as a DualSense"),
        "{old_driver}"
    );
    assert_eq!(
        steam_controller_fallback(
            0,
            CTYPE_STEAM,
            0x0138,
            None,
            false,
            driver_no_steam,
            VHF_DUALSENSE,
        ),
        None
    );

    // 6. Late SC26 identity arriving after a sparse Steam arrival cancels the pending Deck
    //    attach and immediately re-evaluates the profile and Steam-unavailable warning.
    //    Gate the async attach hook so finish_attaches cannot race ahead of identity handling.
    let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    struct OpenOnDrop(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
    impl Drop for OpenOnDrop {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.0;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        }
    }
    let _open_gate = OpenOnDrop(std::sync::Arc::clone(&gate));
    let gated_hook: TestAttachHook = {
        let gate = std::sync::Arc::clone(&gate);
        std::sync::Arc::new(move |_kind, _id| {
            let (lock, cvar) = &*gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
            Ok(())
        })
    };
    RUNNING.store(false, Ordering::SeqCst);
    let mut late = steam_controls_pads(false, running);
    late.available |= 1 << (VHF_DUALSENSE - 1);
    late.test_attach_hook = Some(std::sync::Arc::clone(&gated_hook));
    late.apply(&Event::Arrival {
        id: 0,
        kind: CTYPE_STEAM,
        capabilities: 0x0138,
        buttons: 0x0f_0000,
    })
    .unwrap();
    assert!(late.attaching.contains_key(&(attach::AttachKind::Deck, 0)));
    late.apply(&identity).unwrap();
    assert!(!late.attaching.contains_key(&(attach::AttachKind::Deck, 0)));
    assert_eq!(late.profiles.get(&0), Some(&VHF_DUALSENSE));
    assert_eq!(late.warnings.snapshot().len(), 1);
    assert_eq!(late.warnings.snapshot()[0].code, "input_steam_controls");

    // 7. Replayed sparse Arrival -> late SC26 identity after #138 recovery preserves the
    //    carried Steam answer even if Steam started meanwhile.
    RUNNING.store(true, Ordering::SeqCst);
    let mut replay = steam_controls_pads(false, running);
    replay.available |= 1 << (VHF_DUALSENSE - 1);
    replay.test_attach_hook = Some(gated_hook);
    replay.remember(PadMemory {
        steam_at_arrival: [(0, false)].into(),
        ..Default::default()
    });
    let asked_before = ASKED.load(Ordering::SeqCst);
    replay
        .apply(&Event::Arrival {
            id: 0,
            kind: CTYPE_STEAM,
            capabilities: 0x0138,
            buttons: 0x0f_0000,
        })
        .unwrap();
    assert!(
        replay
            .attaching
            .contains_key(&(attach::AttachKind::Deck, 0))
    );
    replay.apply(&identity).unwrap();
    assert!(
        !replay
            .attaching
            .contains_key(&(attach::AttachKind::Deck, 0))
    );
    assert_eq!(
        replay.profiles.get(&0),
        Some(&VHF_DUALSENSE),
        "carried Steam=false must prevent mid-stream profile swap"
    );
    assert_eq!(ASKED.load(Ordering::SeqCst), asked_before);

    drop(_open_gate);
}

/// nightjar#395: Identical unchanged `Event::Controller` reports on `VHF_STEAM_CONTROLLER`
/// must not invoke `backend.submit`, preventing stale-coordinate HID reports ~50 us before
/// trackpad move/release events while still submitting initial, changed, recreated, and
/// `release_all` states immediately.
#[test]
fn vhf_steam_controller_suppresses_unchanged_controller_submits_during_trackpad_use() {
    use butterpollo_input_policy::input_policy::{CTYPE_STEAM, VHF_STEAM_CONTROLLER};

    let _stranded = stranded_slots();
    let mut pads = scripted_pads();
    pads.profile = VHF_STEAM_CONTROLLER;
    pads.available |= 1 << (VHF_STEAM_CONTROLLER - 1);

    pads.apply(&Event::Arrival {
        id: 0,
        kind: CTYPE_STEAM,
        capabilities: 0x7f7b,
        buttons: 0x3fff_ffff,
    })
    .unwrap();
    let slot = pads.active[&0];
    script(&mut pads).calls.clear();

    let submit_call = format!("submit {slot}");
    let neutral = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    };

    // First report after arrival submits (primes driver have_last_input + keepalive).
    pads.apply(&neutral).unwrap();
    assert_eq!(script(&mut pads).calls, [submit_call.as_str()]);

    // Touch DOWN + repeated unchanged Controller + Touch MOVE + unchanged Controller + Touch UP:
    // touches update `pointers` while zero duplicate `submit` calls interrupt the trackpad stream.
    pads.apply(&touch(0, 1, 1, 1)).unwrap();
    assert_eq!(pads.pointers.len(), 1);
    pads.apply(&neutral).unwrap();
    pads.apply(&touch(0, 1, 3, 1)).unwrap();
    pads.apply(&neutral).unwrap();
    pads.apply(&touch(0, 1, 2, 1)).unwrap();
    assert!(pads.pointers.is_empty());
    assert_eq!(script(&mut pads).calls, [submit_call.as_str()]);

    // Any real button, pad click, trigger, or stick change submits immediately.
    script(&mut pads).calls.clear();
    let clicked = Event::Controller {
        id: 0,
        active: 1,
        buttons: 0x0800_0000, // RIGHT_PAD_CLICK
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    };
    pads.apply(&clicked).unwrap();
    pads.apply(&clicked).unwrap();
    pads.apply(&neutral).unwrap();
    assert_eq!(
        script(&mut pads).calls,
        [submit_call.as_str(), submit_call.as_str()]
    );

    // After recreate (e.g. sleep resume) or release_all, neutral state submits again explicitly.
    script(&mut pads).calls.clear();
    pads.recreate(0).unwrap();
    pads.apply(&neutral).unwrap();
    assert!(
        script(&mut pads)
            .calls
            .iter()
            .any(|call| call == &submit_call),
        "recreate must clear last_submitted_state: {:?}",
        script(&mut pads).calls
    );

    script(&mut pads).calls.clear();
    pads.release_all().unwrap();
    assert!(
        script(&mut pads)
            .calls
            .iter()
            .any(|call| call == &submit_call),
        "release_all must always submit neutral report: {:?}",
        script(&mut pads).calls
    );
}

#[test]
fn individual_joycon_supports_motion_battery_and_preserves_sl_sr_paddles() {
    let _stranded = stranded_slots();
    use butterpollo_input_policy::input_policy::{
        GripTarget, PADDLES, VHF_SWITCH, VHF_SWITCH_JOYCON_LEFT, VHF_SWITCH_JOYCON_RIGHT,
    };
    use rubylight_protocol::controller_identity::{
        ControllerIdentity, NINTENDO, SWITCH_JOYCON_LEFT, SWITCH_JOYCON_PAIR, SWITCH_JOYCON_RIGHT,
    };

    let mut pads = scripted_pads();
    pads.profile = 0;
    pads.available |= (1 << (VHF_SWITCH - 1))
        | (1 << (VHF_SWITCH_JOYCON_LEFT - 1))
        | (1 << (VHF_SWITCH_JOYCON_RIGHT - 1));
    // Even if Steam Deck back_grip_* settings remap paddles, individual Joy-Con SL/SR survive.
    pads.policy.back_grips = [Some(GripTarget::Buttons(0x1000)); 4];

    pads.apply(&Event::ControllerIdentity(ControllerIdentity {
        controller: 0,
        vendor: NINTENDO,
        product: SWITCH_JOYCON_RIGHT,
    }))
    .unwrap();
    pads.apply(&Event::Arrival {
        id: 0,
        kind: 3,
        capabilities: 0x30,
        buttons: 0x05_0200 | 0xF000,
    })
    .unwrap();
    assert_eq!(pads.profiles.get(&0), Some(&VHF_SWITCH_JOYCON_RIGHT));
    assert!(pads.motion_supported(0));

    // Motion and battery events forward to the driver rather than dropping.
    script(&mut pads).motion_calls.clear();
    script(&mut pads).battery_calls.clear();
    pads.apply(&Event::Motion {
        id: 0,
        kind: 2,
        xyz: [10.0, -5.0, 2.0],
    })
    .unwrap();
    pads.apply(&Event::Battery {
        id: 0,
        state: 2,
        percent: 80,
    })
    .unwrap();
    assert_eq!(script(&mut pads).motion_calls.len(), 1);
    assert_eq!(script(&mut pads).motion_calls[0].1, 2);
    assert_eq!(script(&mut pads).battery_calls.len(), 1);
    assert_eq!(
        (
            script(&mut pads).battery_calls[0].1,
            script(&mut pads).battery_calls[0].2
        ),
        (2, 80)
    );

    // SL/SR paddle bits on Joy-Con (R) are NOT stripped by back_grip_* mapping.
    pads.apply(&Event::Controller {
        id: 0,
        active: 1,
        buttons: PADDLES[0] | PADDLES[2],
        left_trigger: 0,
        right_trigger: 255,
        sticks: [0; 4],
    })
    .unwrap();
    assert_eq!(
        script(&mut pads).last_buttons,
        Some(PADDLES[0] | PADDLES[2])
    );

    // Pairing updates identity to SWITCH_JOYCON_PAIR -> switches slot to Switch Pro AND seeds
    // held state immediately onto the replacement pad.
    script(&mut pads).last_buttons = None;
    pads.apply(&Event::ControllerIdentity(ControllerIdentity {
        controller: 0,
        vendor: NINTENDO,
        product: SWITCH_JOYCON_PAIR,
    }))
    .unwrap();
    assert_eq!(pads.profiles.get(&0), Some(&VHF_SWITCH));
    // On Switch Pro (with back_grips mapped to A=0x1000), seeded held paddles map to A.
    assert_eq!(script(&mut pads).last_buttons, Some(0x1000));

    // Unpairing to Joy-Con (L) switches slot to VHF_SWITCH_JOYCON_LEFT and seeds native paddles.
    script(&mut pads).last_buttons = None;
    pads.apply(&Event::ControllerIdentity(ControllerIdentity {
        controller: 0,
        vendor: NINTENDO,
        product: SWITCH_JOYCON_LEFT,
    }))
    .unwrap();
    assert_eq!(pads.profiles.get(&0), Some(&VHF_SWITCH_JOYCON_LEFT));
    assert!(pads.motion_supported(0));
    assert_eq!(
        script(&mut pads).last_buttons,
        Some(PADDLES[0] | PADDLES[2])
    );
}
