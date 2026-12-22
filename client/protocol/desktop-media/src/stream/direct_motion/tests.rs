//! Tests for direct mouse motion, event-ordering marks and adaptive controller polling.

use super::*;

#[test]
fn speed_scales_and_fractions_carry_over() {
    let mut rest = (0.0, 0.0);
    assert_eq!(scale(&mut rest, 1.0, -1.0, 1.5), Some((1, -1)));
    assert_eq!(
        scale(&mut rest, 1.0, -1.0, 1.5),
        Some((2, -2)),
        "the halves add up"
    );
    assert_eq!(scale(&mut rest, 1.0, 0.0, 0.25), None);
    assert_eq!(rest, (0.25, 0.0));
    assert_eq!(speed_factor(10), 0.25);
    assert_eq!(speed_factor(1000), 4.0);
}

#[test]
fn non_finite_relative_motion_never_poisons_remainder() {
    let mut rest = (0.0, 0.0);
    assert_eq!(scale(&mut rest, 1.0, -1.0, 1.5), Some((1, -1)));
    assert_eq!(rest, (0.5, -0.5));

    // NaN, +/-Infinity, overflowed scaled delta, and non-finite speed must all be ignored
    // without mutating or poisoning the carried sub-pixel remainder.
    for (xrel, yrel, speed) in [
        (f32::NAN, 0.0, 1.0),
        (0.0, f32::NAN, 1.0),
        (f32::INFINITY, 0.0, 1.0),
        (0.0, f32::NEG_INFINITY, 1.0),
        (f32::NAN, f32::INFINITY, 1.0),
        (f32::MAX, 0.0, 2.0),
        (1.0, -1.0, f32::NAN),
        (1.0, -1.0, f32::INFINITY),
    ] {
        assert_eq!(scale(&mut rest, xrel, yrel, speed), None);
        assert_eq!(rest, (0.5, -0.5));
    }

    // Subsequent finite motion uses the exact unpoisoned remainder (`1.5 + 0.5 = 2.0`).
    assert_eq!(scale(&mut rest, 1.0, -1.0, 1.5), Some((2, -2)));
    assert_eq!(rest, (0.0, 0.0));

    // Pre-poisoned remainder passed in defensively resets to 0.0 before scaling finite input.
    let mut poisoned = (f32::NAN, f32::INFINITY);
    assert_eq!(scale(&mut poisoned, 2.25, -3.75, 1.0), Some((2, -3)));
    assert_eq!(poisoned, (0.25, -0.75));
}

#[test]
fn motion_leaves_at_once_unless_a_click_waits() {
    let mouse = SDL_MouseID(7);
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, mouse, true, 0, false, false),
        Verdict::Sent
    );
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, mouse, true, 1, false, false),
        Verdict::Pass,
        "behind a click"
    );
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, mouse, false, 0, false, false),
        Verdict::Pass,
        "not captured"
    );
    for kind in [
        SDL_EVENT_MOUSE_BUTTON_DOWN,
        SDL_EVENT_MOUSE_BUTTON_UP,
        SDL_EVENT_MOUSE_WHEEL,
    ] {
        assert_eq!(
            verdict(kind, mouse, true, 0, false, false),
            Verdict::Ordered
        );
        assert_eq!(
            verdict(kind, mouse, false, 0, false, false),
            Verdict::Ordered,
            "queued before the capture"
        );
    }
    assert_eq!(
        verdict(SDL_EVENT_KEY_DOWN, mouse, true, 0, false, false),
        Verdict::Pass
    );
}

#[test]
fn touch_and_pen_stay_on_the_main_loop_with_touch_on() {
    for which in [SDL_TOUCH_MOUSEID, SDL_PEN_MOUSEID] {
        assert_eq!(
            verdict(SDL_EVENT_MOUSE_MOTION, which, true, 0, true, false),
            Verdict::Pass
        );
        assert_eq!(
            verdict(SDL_EVENT_MOUSE_MOTION, which, true, 0, false, false),
            Verdict::Sent
        );
    }
}

fn event(kind: SDL_EventType) -> SDL_Event {
    // SAFETY: SDL_Event is plain data; all zero is a valid value.
    let mut event: SDL_Event = unsafe { std::mem::zeroed() };
    event.r#type = kind.0;
    event
}

/// Button down, then a motion SDL built where the marked down was, then button up: the stale
/// mark is cleared, so the queued button up still holds motion back after the down went out.
#[test]
fn a_stale_mark_does_not_let_motion_pass_a_queued_release() {
    let (ordered, queued, queued_pads) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0));
    let mut down = event(SDL_EVENT_MOUSE_BUTTON_DOWN);
    mark(&mut down, ORDERED, Some(&ordered));
    let mut motion = down;
    motion.r#type = SDL_EVENT_MOUSE_MOTION.0;
    mark(&mut motion, 0, None);
    let mut up = down;
    up.r#type = SDL_EVENT_MOUSE_BUTTON_UP.0;
    mark(&mut up, ORDERED, Some(&ordered));
    assert_eq!(ordered.load(Ordering::Acquire), 2);
    release(&ordered, &queued, &queued_pads, &down);
    release(&ordered, &queued, &queued_pads, &motion);
    assert_eq!(
        ordered.load(Ordering::Acquire),
        1,
        "the release still waits"
    );
    release(&ordered, &queued, &queued_pads, &up);
    release(&ordered, &queued, &queued_pads, &up);
    assert_eq!(ordered.load(Ordering::Acquire), 0, "and never below zero");
}

/// The main loop swallows the touchpad's pointer moves while its contacts go to the PC: on
/// Windows SDL's global mouse, where a mouse of its own still goes straight out; elsewhere
/// the system does not say which mouse moved, so every mouse's moves stay on the main loop.
#[test]
fn the_touchpads_pointer_stays_on_the_main_loop_while_contacts_go_out() {
    let global = SDL_MouseID(0);
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, global, true, 0, false, true),
        Verdict::Pass
    );
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, global, true, 0, false, false),
        Verdict::Sent
    );
    let other = if cfg!(windows) {
        Verdict::Sent
    } else {
        Verdict::Pass
    };
    assert_eq!(
        verdict(SDL_EVENT_MOUSE_MOTION, SDL_MouseID(7), true, 0, false, true),
        other
    );
    assert_eq!(
        verdict(
            SDL_EVENT_MOUSE_MOTION,
            SDL_MouseID(7),
            true,
            0,
            false,
            false
        ),
        Verdict::Sent
    );
}

const KEYS: KeyRules = KeyRules {
    system_keys: false,
    right_alt_as_meta: false,
    swap_macos_modifiers: false,
};
const PRESENTING: Rules = Rules {
    keys: Some(KEYS),
    clicks: Some(ClickRules { nav_buttons: true }),
    pads: true,
    pads_local_actions: true,
};

/// Outside the present the main loop reads its events itself and may change what they do, so
/// nothing leaves from the filter then.
#[test]
fn keys_clicks_and_controllers_leave_from_the_filter_only_during_the_present() {
    let a = direct_key(
        Some(PRESENTING),
        (0, 0),
        SDL_SCANCODE_A,
        SDL_KMOD_NONE,
        true,
    )
    .expect("A while presenting");
    assert_eq!(
        Some(a),
        key_input(SDL_SCANCODE_A, SDL_KMOD_NONE, false, false, false),
        "mapped as the main loop maps it"
    );
    assert!(direct_click(Some(PRESENTING), (0, 0), true, false).is_some());
    assert!(
        direct_click(Some(PRESENTING), (0, 0), true, true).is_none(),
        "MCP agent banner isolation must prevent direct clicks from bypassing the main loop"
    );
    assert!(direct_pad(Some(PRESENTING), (0, 0)));
    assert_eq!(
        direct_key(None, (0, 0), SDL_SCANCODE_A, SDL_KMOD_NONE, true),
        None
    );
    assert_eq!(direct_click(None, (0, 0), true, false), None);
    assert!(!direct_pad(None, (0, 0)));
    let menu = Rules {
        keys: None,
        clicks: None,
        pads: false,
        pads_local_actions: false,
    };
    assert_eq!(
        direct_key(Some(menu), (0, 0), SDL_SCANCODE_A, SDL_KMOD_NONE, true),
        None,
        "the menu's"
    );
    assert_eq!(direct_click(Some(menu), (0, 0), true, false), None);
    assert!(!direct_pad(Some(menu), (0, 0)));
}

/// Shift held through the main loop, then a click during the present: the click waits, or the
/// PC would get it before Shift. A queued key or controller event holds keys, clicks and
/// controller events back; motion only waits for clicks.
#[test]
fn anything_queued_holds_the_direct_events_after_it() {
    for held in [(1, 0), (0, 1), (2, 3)] {
        assert_eq!(
            direct_key(Some(PRESENTING), held, SDL_SCANCODE_A, SDL_KMOD_NONE, false),
            None,
            "{held:?}"
        );
        assert_eq!(
            direct_click(Some(PRESENTING), held, true, false),
            None,
            "{held:?}"
        );
        assert!(!direct_pad(Some(PRESENTING), held), "{held:?}");
    }
    assert_eq!(
        verdict(
            SDL_EVENT_MOUSE_MOTION,
            SDL_MouseID(7),
            true,
            0,
            false,
            false
        ),
        Verdict::Sent,
        "behind a key"
    );
}

/// Nightjar's own chords and F12 (a screenshot) stay with the main loop, and their release
/// goes out as the main loop sends it; a key without a Windows code is the loop's to drop.
#[test]
fn shortcuts_and_keys_without_a_code_stay_on_the_main_loop() {
    let chord = SDL_Keymod(SDL_KMOD_CTRL.0 | SDL_KMOD_ALT.0 | SDL_KMOD_SHIFT.0);
    assert_eq!(
        direct_key(Some(PRESENTING), (0, 0), SDL_SCANCODE_TAB, chord, true),
        None,
        "stream controls"
    );
    assert!(
        direct_key(
            Some(PRESENTING),
            (0, 0),
            SDL_SCANCODE_F12,
            SDL_KMOD_NONE,
            true
        )
        .is_some(),
        "plain F12 reaches the host mid-stream"
    );
    assert!(
        direct_key(Some(PRESENTING), (0, 0), SDL_SCANCODE_TAB, chord, false).is_some(),
        "the chord's release"
    );
    assert!(
        direct_key(
            Some(PRESENTING),
            (0, 0),
            SDL_SCANCODE_TAB,
            SDL_KMOD_NONE,
            true
        )
        .is_some(),
        "Tab alone"
    );
    assert_eq!(
        direct_key(
            Some(PRESENTING),
            (0, 0),
            SDL_SCANCODE_UNKNOWN,
            SDL_KMOD_NONE,
            true
        ),
        None
    );
    let with_system_keys = Rules {
        keys: Some(KeyRules {
            system_keys: true,
            right_alt_as_meta: false,
            swap_macos_modifiers: false,
        }),
        ..PRESENTING
    };
    for volume in [
        SDL_SCANCODE_MUTE,
        SDL_SCANCODE_VOLUMEDOWN,
        SDL_SCANCODE_VOLUMEUP,
    ] {
        assert_eq!(key_input(volume, SDL_KMOD_NONE, true, false, false), None);
        assert_eq!(
            direct_key(Some(with_system_keys), (0, 0), volume, SDL_KMOD_NONE, true),
            None
        );
    }
}

#[test]
fn touch_pen_and_touchpad_clicks_stay_on_the_main_loop() {
    assert_eq!(direct_click(Some(PRESENTING), (0, 0), false, false), None);
}

/// A sent key or click is the main loop's to keep track of, never to send again, and holds
/// nothing back; queued keys, controller events and applied actions hold until handled.
#[test]
fn marks_tell_the_main_loop_what_was_sent_and_what_still_holds() {
    let (ordered, queued, queued_pads) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0));
    let mut key = event(SDL_EVENT_KEY_DOWN);
    mark(&mut key, SENT, None);
    assert!(sent(&key));
    assert_eq!(acted(&key), None);
    release(&ordered, &queued, &queued_pads, &key);
    assert_eq!(
        (
            ordered.load(Ordering::Acquire),
            queued.load(Ordering::Acquire),
            queued_pads.load(Ordering::Acquire)
        ),
        (0, 0, 0)
    );
    mark(&mut key, QUEUED, Some(&queued));
    assert!(!sent(&key));
    let mut pad = event(SDL_EVENT_GAMEPAD_BUTTON_DOWN);
    for action in ACTIONS {
        mark(&mut pad, acted_mark(action), Some(&queued_pads));
        assert_eq!(acted(&pad), Some(action));
        assert!(!sent(&pad));
        release(&ordered, &queued, &queued_pads, &pad);
    }
    mark(&mut pad, QUEUED_PAD, Some(&queued_pads));
    assert_eq!(queued_pads.load(Ordering::Acquire), 1);
    // Simulates SDL_FlushEvents discarding gamepad events without losing the queued key count.
    queued_pads.store(0, Ordering::Release);
    assert_eq!(
        queued.load(Ordering::Acquire),
        1,
        "the queued key still holds"
    );
    release(&ordered, &queued, &queued_pads, &key);
    assert_eq!(queued.load(Ordering::Acquire), 0);
    for other in [0, ORDERED, QUEUED, QUEUED_PAD, SENT] {
        assert_eq!(action_of(other), None, "{other:#x}");
    }
}

#[test]
fn sdls_grab_steps_aside_while_the_hook_takes_the_shells_keys() {
    // SDL's hook on the main thread answers only between the present's waits.
    assert!(
        !sdl_grab(true, true),
        "the hook's thread answers Windows instead"
    );
    assert!(sdl_grab(true, false), "no hook: SDL's grab as before");
    assert!(!sdl_grab(false, false));
}

#[test]
fn controller_input_goes_to_the_lent_controllers_and_devices_stay_on_the_main_loop() {
    for kind in [
        SDL_EVENT_GAMEPAD_BUTTON_DOWN,
        SDL_EVENT_GAMEPAD_BUTTON_UP,
        SDL_EVENT_GAMEPAD_AXIS_MOTION,
        SDL_EVENT_GAMEPAD_SENSOR_UPDATE,
    ] {
        assert!(applies_to_pads(kind), "{:#x}", kind.0);
    }
    for kind in [
        SDL_EVENT_GAMEPAD_ADDED,
        SDL_EVENT_GAMEPAD_REMOVED,
        SDL_EVENT_JOYSTICK_BUTTON_DOWN,
        SDL_EVENT_KEY_DOWN,
    ] {
        assert!(!applies_to_pads(kind), "{:#x}", kind.0);
    }
}

/// The controllers go to the filter for the present and come back unchanged; the loop draws
/// with them meanwhile, and nothing is read without a controller or once the present returns.
#[test]
fn lent_controllers_come_back_and_are_read_only_during_the_present() {
    let frozen = Arc::new(Mutex::new(Frozen::default()));
    let mut pads = Gamepads::default();
    pads.swap_face_buttons = true;
    lock(&frozen).pads = Some(Lent(pads));
    let loan = Loan(frozen.clone());
    assert!(
        loan.pads().swap_face_buttons,
        "the loop draws with its own controllers"
    );
    assert!(!freeze(&frozen, Some(PRESENTING)), "no controller to read");
    assert_eq!(lock(&frozen).rules, Some(PRESENTING));
    assert!(!freeze(&frozen, None));
    assert_eq!(lock(&frozen).rules, None);
    assert!(loan.take_back().swap_face_buttons);
    assert!(lock(&frozen).pads.is_none());
}

#[test]
fn take_sent_down_does_not_deadlock_while_loan_pads_is_held() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let frozen = Arc::new(Mutex::new(Frozen::default()));
        lock(&frozen).pads = Some(Lent(Gamepads::default()));
        let sent_down = Mutex::new(SentDown {
            keys: HashSet::from([0x57u16]),
            buttons: HashSet::from([1u8]),
        });
        let loan = Loan(frozen.clone());
        // Mirrors `draw_overlay(..., &mut pads.pads(), ...)`: `Frozen` is locked while
        // `toggle_menu` -> `raise_all_keys` -> `take_sent_down` runs on the same thread.
        let _pads = loan.pads();
        let (keys, buttons) = take_sent_down_from(&sent_down);
        drop(_pads);
        let _ = loan.take_back();
        let _ = tx.send((keys, buttons));
    });
    let (keys, buttons) = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("take_sent_down deadlocked while Loan::pads held Frozen");
    assert_eq!(keys, HashSet::from([0x57u16]));
    assert_eq!(buttons, HashSet::from([1u8]));
}

#[test]
fn focus_lost_barrier_blocks_direct_input_until_dispatched() {
    for kind in [
        SDL_EVENT_WINDOW_FOCUS_LOST,
        SDL_EVENT_WINDOW_MINIMIZED,
        SDL_EVENT_WINDOW_HIDDEN,
    ] {
        assert!(is_barrier(kind), "{:#x}", kind.0);
    }
    assert!(!is_barrier(SDL_EVENT_WINDOW_FOCUS_GAINED));
    let (ordered, queued, queued_pads) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0));
    let mut focus_lost = event(SDL_EVENT_WINDOW_FOCUS_LOST);
    mark_barrier(&mut focus_lost, &ordered, &queued);
    let held = (
        ordered.load(Ordering::Acquire),
        queued.load(Ordering::Acquire),
    );
    assert_eq!(held, (1, 1));
    assert_eq!(
        verdict(
            SDL_EVENT_MOUSE_MOTION,
            SDL_MouseID(7),
            true,
            held.0,
            false,
            false
        ),
        Verdict::Pass
    );
    assert_eq!(
        direct_key(Some(PRESENTING), held, SDL_SCANCODE_A, SDL_KMOD_NONE, true),
        None
    );
    assert_eq!(direct_click(Some(PRESENTING), held, true, false), None);
    assert!(!direct_pad(Some(PRESENTING), held));
    release(&ordered, &queued, &queued_pads, &focus_lost);
    let held = (
        ordered.load(Ordering::Acquire),
        queued.load(Ordering::Acquire),
    );
    assert_eq!(held, (0, 0));
    assert_eq!(
        verdict(
            SDL_EVENT_MOUSE_MOTION,
            SDL_MouseID(7),
            true,
            held.0,
            false,
            false
        ),
        Verdict::Sent
    );
    assert!(direct_key(Some(PRESENTING), held, SDL_SCANCODE_A, SDL_KMOD_NONE, true).is_some());
    assert!(direct_click(Some(PRESENTING), held, true, false).is_some());
    assert!(direct_pad(Some(PRESENTING), held));
}

#[test]
fn controller_poller_relaxes_when_idle_and_speeds_up_on_input() {
    assert_eq!(POLL_ACTIVE_NS, 1_000_000, "1000 Hz in use, as SDL polls");
    assert_eq!(POLL_IDLE_NS, 4_000_000, "idle controller relaxes to 250 Hz");
    const {
        assert!(
            POLL_IDLE_NS <= 4_000_000,
            "the first input after a pause waits at most 4 ms"
        )
    };
    assert_eq!(
        poller_sleep_ns(500_000, 0),
        POLL_IDLE_NS,
        "no controller input seen yet"
    );
    assert_eq!(
        poller_sleep_ns(1_000_000, 900_000),
        POLL_ACTIVE_NS,
        "recent input stays on 1000 Hz"
    );
    assert_eq!(
        poller_sleep_ns(2_000_000, 1_000_001),
        POLL_ACTIVE_NS,
        "just inside the 1 s hold"
    );
    assert_eq!(
        poller_sleep_ns(2_000_000, 1_000_000),
        POLL_IDLE_NS,
        "idle after 1 s relaxes to 250 Hz"
    );
    assert_eq!(
        poller_sleep_ns_with_mouse(2_000_000, 1_000_000, None),
        POLL_IDLE_NS,
        "inactive controller mouse keeps normal idle sleep"
    );
    assert_eq!(
        poller_sleep_ns_with_mouse(
            2_000_000,
            1_000_000,
            Some(std::time::Duration::from_micros(1_500))
        ),
        1_500_000,
        "active controller mouse clamps idle sleep to its next 250 Hz tick"
    );
    assert_eq!(
        poller_sleep_ns_with_mouse(2_000_000, 1_000_000, Some(std::time::Duration::ZERO)),
        MOUSE_TICK_SLEEP_FLOOR_NS,
        "due mouse tick respects the minimum sleep floor without busy-spinning"
    );
    assert_eq!(
        poller_sleep_ns_with_mouse(
            1_000_000,
            900_000,
            Some(std::time::Duration::from_millis(3))
        ),
        POLL_ACTIVE_NS,
        "active joystick polling never sleeps longer than 1 ms even if the next mouse tick is further out"
    );
}

#[test]
fn a_controller_held_still_stays_on_the_pace_in_use_until_a_second_after_its_release() {
    let shared = test_shared(true);
    let last = || shared.last_pad_activity_us.load(Ordering::Relaxed);
    let sleep = |now_us: u64| poller_sleep_ns(now_us, last());
    // A press at 1 s, then nothing: the trigger stays where it is for a minute.
    shared
        .last_pad_activity_us
        .store(1_000_000, Ordering::Relaxed);
    let mut now_us = 1_000_000;
    while now_us < 61_000_000 {
        now_us += 16_667;
        shared.keep_pads_in_use(now_us, || true);
        assert_eq!(sleep(now_us), POLL_ACTIVE_NS, "held for {now_us} us");
    }
    // Let go: idle after the usual second.
    let released = last();
    shared.keep_pads_in_use(now_us + 900_000, || false);
    assert_eq!(last(), released);
    assert_eq!(sleep(released + POLL_ACTIVE_HOLD_US - 1), POLL_ACTIVE_NS);
    assert_eq!(sleep(released + POLL_ACTIVE_HOLD_US), POLL_IDLE_NS);
    // Input just now: the controllers are not asked.
    shared
        .last_pad_activity_us
        .store(90_000_000, Ordering::Relaxed);
    shared.keep_pads_in_use(90_100_000, || panic!("asked for nothing"));
    assert_eq!(last(), 90_000_000);
    // One lying on the table since the stream began is never in use.
    shared.last_pad_activity_us.store(0, Ordering::Relaxed);
    shared.keep_pads_in_use(95_000_000, || false);
    assert_eq!(sleep(95_000_000), POLL_IDLE_NS);
}

mod pad_jitter_tests {
    use super::super::*;

    fn ev(kind: SDL_EventType) -> SDL_Event {
        let mut e: SDL_Event = unsafe { std::mem::zeroed() };
        e.r#type = kind.0;
        e
    }

    fn axis_ev(pad: u32, axis: u8, value: i16) -> SDL_Event {
        let mut e = ev(SDL_EVENT_GAMEPAD_AXIS_MOTION);
        (e.gaxis.which, e.gaxis.axis, e.gaxis.value) = (SDL_JoystickID(pad), axis, value);
        e
    }

    fn sensor_ev(sensor: SDL_SensorType, data: [f32; 3]) -> SDL_Event {
        let mut e = ev(SDL_EVENT_GAMEPAD_SENSOR_UPDATE);
        e.gsensor.sensor = sensor.0;
        e.gsensor.data = data;
        e
    }

    #[test]
    fn sub_threshold_stick_drift_and_sensors_do_not_keep_poller_hot() {
        let mut act = PadActivity::default();
        for drift in [1, -1, 64, -128, 256, -256, 0] {
            assert!(!act.is_active(&axis_ev(1, 0, drift)));
        }
        assert!(!act.is_active(&ev(SDL_EVENT_GAMEPAD_SENSOR_UPDATE)));
        assert!(!act.is_active(&sensor_ev(SDL_SENSOR_ACCEL, [0.0, 9.81, 0.0])));
        assert!(
            !act.is_active(&sensor_ev(SDL_SENSOR_GYRO, [0.008, -0.012, 0.005])),
            "resting noise and bias"
        );
        // 2 deg/s, split evenly over the three axes: the smallest peak such a turn can show.
        let slow = 2.0_f32.to_radians() / 3.0_f32.sqrt();
        assert!(
            act.is_active(&sensor_ev(SDL_SENSOR_GYRO, [slow, -slow, slow])),
            "slow aiming"
        );
        assert!(!act.is_active(&sensor_ev(SDL_SENSOR_GYRO, [f32::NAN, 0.5, 0.0])));
        assert!(!act.is_active(&sensor_ev(SDL_SENSOR_GYRO, [f32::INFINITY, 0.0, 0.0])));
        assert!(act.is_active(&sensor_ev(SDL_SENSOR_GYRO, [0.0, -0.05, 0.0])));
        assert!(!act.is_active(&ev(SDL_EVENT_JOYSTICK_BATTERY_UPDATED)));
        assert!(act.is_active(&axis_ev(1, 0, 4000)));
        for drift in [3900, 4150, 3750, 4250] {
            assert!(!act.is_active(&axis_ev(1, 0, drift)));
        }
        assert!(act.is_active(&axis_ev(1, 0, 0)));
        assert!(act.is_active(&ev(SDL_EVENT_GAMEPAD_BUTTON_DOWN)));
        act.remove_pad(1);
        assert_eq!(act.entries, 0);
        assert_eq!(act.pad_count, 0);
        assert!(act.overflow.is_empty());
    }

    #[test]
    fn overflow_ninth_pad_migrates_baselines_when_inline_slot_frees() {
        let mut act = PadActivity::default();
        // Fill all 8 inline pad slots (pads 0..8).
        for pad in 0..8u32 {
            assert!(act.is_active(&axis_ev(pad, 0, 4000)));
        }
        assert_eq!(act.pad_count, 8);
        assert_eq!(act.entries, 8);
        assert!(act.overflow.is_empty());

        // 9th pad (id 8) spills into `overflow` across two standard axes (0, 1) and exotic axis 8.
        assert!(act.is_active(&axis_ev(8, 0, 4000)));
        assert!(act.is_active(&axis_ev(8, 1, -6000)));
        assert!(act.is_active(&axis_ev(8, 8, 5000)));
        assert_eq!(act.pad_count, 8);
        assert_eq!(act.overflow.len(), 3);
        assert_eq!(act.entries, 11);

        // Removing pad 0 frees one inline slot while pad 8's baselines still live in `overflow`.
        act.remove_pad(0);
        assert_eq!(act.pad_count, 7);
        assert_eq!(act.entries, 10);

        // Jitter near pad 8's overflow baseline must migrate pad 8's standard axes cleanly into
        // the freed inline slot with zero false activity.
        for jitter in [4050, 3950, 4200, 3800] {
            assert!(
                !act.is_active(&axis_ev(8, 0, jitter)),
                "overflow baseline must suppress jitter ({jitter}) after inline slot opens"
            );
        }
        assert_eq!(act.pad_count, 8);
        assert_eq!(
            act.overflow.len(),
            1,
            "only exotic axis >= 8 should remain in overflow after migration"
        );
        assert_eq!(act.entries, 10);

        // Second migrated standard axis (axis 1 = -6000) also suppresses jitter and detects center.
        assert!(!act.is_active(&axis_ev(8, 1, -5950)));
        assert!(!act.is_active(&axis_ev(8, 1, -6050)));

        // Return-to-zero on both migrated axes must register as intentional activity.
        assert!(
            act.is_active(&axis_ev(8, 0, 0)),
            "return-to-zero on migrated axis 0 must be active"
        );
        assert!(
            act.is_active(&axis_ev(8, 1, 0)),
            "return-to-zero on migrated axis 1 must be active"
        );
        // Exotic axis 8 in overflow still suppresses jitter and detects return-to-zero.
        assert!(!act.is_active(&axis_ev(8, 8, 5050)));
        assert!(act.is_active(&axis_ev(8, 8, 0)));

        for pad in 1..=8u32 {
            act.remove_pad(pad);
        }
        assert_eq!(act.entries, 0);
        assert_eq!(act.pad_count, 0);
        assert!(act.overflow.is_empty());
    }
}

#[test]
fn poll_barrier_waits_for_inflight_update_and_blocks_reentry() {
    use std::sync::mpsc;
    use std::time::Duration;

    let state = Arc::new((
        Mutex::new(PollState {
            polling: true,
            quit: false,
        }),
        Condvar::new(),
    ));
    let last_pad_us = Arc::new(AtomicU64::new(0));
    let barrier = Arc::new(PollBarrier::new());
    let updates = Arc::new(AtomicU32::new(0));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let t_state = state.clone();
    let t_last = last_pad_us.clone();
    let t_barrier = barrier.clone();
    let t_updates = updates.clone();
    let worker = std::thread::spawn(move || {
        let mut first = true;
        poll_loop(
            &t_state,
            &t_last,
            &t_barrier,
            || {
                t_updates.fetch_add(1, Ordering::AcqRel);
                if first {
                    first = false;
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                }
                None
            },
            |_| std::thread::sleep(Duration::from_millis(1)),
        );
    });

    // Wait until the poller thread is inside its update callback.
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("poller entered update");

    // `begin_suspend()` must block until the in-flight update finishes.
    let (paused_tx, paused_rx) = mpsc::channel();
    let p_barrier = barrier.clone();
    let pauser = std::thread::spawn(move || {
        p_barrier.begin_suspend();
        let _ = paused_tx.send(());
    });
    assert!(
        paused_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "suspend must wait while poller is inside update"
    );

    // Let the in-flight update return: suspend must now unblock immediately.
    release_tx.send(()).unwrap();
    paused_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("suspend completed once update exited");
    pauser.join().unwrap();

    // While suspended, no further updates may run.
    let count_while_suspended = updates.load(Ordering::Acquire);
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        updates.load(Ordering::Acquire),
        count_while_suspended,
        "no updates while suspended"
    );

    // Scoped `pause()` also holds updates out until dropped.
    let pause_guard = barrier.pause();
    barrier.end_suspend();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        updates.load(Ordering::Acquire),
        count_while_suspended,
        "no updates while scoped pause guard held"
    );

    // Dropping the pause guard allows polling to resume.
    drop(pause_guard);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while updates.load(Ordering::Acquire) <= count_while_suspended
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        updates.load(Ordering::Acquire) > count_while_suspended,
        "updates resume after unpause"
    );

    // Clean shutdown.
    {
        let (m, cv) = &*state;
        lock(m).quit = true;
        cv.notify_one();
    }
    worker.join().unwrap();
}

#[test]
fn direct_key_swaps_macos_modifiers_while_keeping_raw_stream_hotkeys() {
    use nightjar_core::input::packets::modifier;
    let swapped = Rules {
        keys: Some(KeyRules {
            system_keys: true,
            right_alt_as_meta: true,
            swap_macos_modifiers: true,
        }),
        ..PRESENTING
    };
    assert_eq!(
        direct_key(
            Some(swapped),
            (0, 0),
            SDL_SCANCODE_LGUI,
            SDL_KMOD_LGUI,
            true
        ),
        Some(KeyInput {
            code: 0xA4,
            modifiers: modifier::ALT,
            flags: 0
        })
    );
    assert_eq!(
        direct_key(
            Some(swapped),
            (0, 0),
            SDL_SCANCODE_RGUI,
            SDL_KMOD_RGUI,
            true
        ),
        Some(KeyInput {
            code: 0xA5,
            modifiers: modifier::ALT,
            flags: 0
        }),
        "right_alt_as_meta is skipped when swap_macos_modifiers is on"
    );
    assert_eq!(
        direct_key(
            Some(swapped),
            (0, 0),
            SDL_SCANCODE_LALT,
            SDL_KMOD_LALT,
            true
        ),
        Some(KeyInput {
            code: 0x5B,
            modifiers: modifier::META,
            flags: 0
        })
    );
    // Stream hotkeys still match raw physical Control+Option+Shift and stay on the main loop.
    let raw_chord = SDL_Keymod(SDL_KMOD_LCTRL.0 | SDL_KMOD_LALT.0 | SDL_KMOD_LSHIFT.0);
    assert_eq!(
        direct_key(Some(swapped), (0, 0), SDL_SCANCODE_TAB, raw_chord, true),
        None
    );
    assert_eq!(
        direct_key(Some(swapped), (0, 0), SDL_SCANCODE_S, raw_chord, true),
        None
    );

    // With system_keys = false, Command still sends Alt and Option drops symmetrically.
    let swapped_no_sys = Rules {
        keys: Some(KeyRules {
            system_keys: false,
            right_alt_as_meta: false,
            swap_macos_modifiers: true,
        }),
        ..PRESENTING
    };
    assert_eq!(
        direct_key(
            Some(swapped_no_sys),
            (0, 0),
            SDL_SCANCODE_LGUI,
            SDL_KMOD_LGUI,
            true
        ),
        Some(KeyInput {
            code: 0xA4,
            modifiers: modifier::ALT,
            flags: 0
        })
    );
    assert_eq!(
        direct_key(
            Some(swapped_no_sys),
            (0, 0),
            SDL_SCANCODE_LALT,
            SDL_KMOD_LALT,
            true
        ),
        None
    );
    assert_eq!(
        direct_key(
            Some(swapped_no_sys),
            (0, 0),
            SDL_SCANCODE_LALT,
            SDL_KMOD_NONE,
            false
        ),
        None
    );

    // `take_sent_win_keys_from` extracts only VK_LWIN/VK_RWIN and leaves other held keys intact.
    let sent = Mutex::new(SentDown {
        keys: HashSet::from([0xA2, 0xA0, 0x5B, 0x5C]),
        buttons: HashSet::from([1]),
    });
    assert_eq!(take_sent_win_keys_from(&sent), [Some(0x5B), Some(0x5C)]);
    assert_eq!(lock(&sent).keys, HashSet::from([0xA2, 0xA0]));
    assert_eq!(lock(&sent).buttons, HashSet::from([1]));
}

#[test]
fn lent_controller_mouse_ticks_on_poller_only_when_presenting_unblocked() {
    use nightjar_core::control::HostCapabilities;
    use nightjar_core::input::InputQueue;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    let frozen = Arc::new(Mutex::new(Frozen::default()));
    let mut pads = Gamepads::default();
    pads.push_test_mouse_pad((16_000, -8_000), (0, 0));
    lock(&frozen).pads = Some(Lent(pads));

    let mut queue = InputQueue::new(&HostCapabilities::default());
    let mut packets = Vec::new();
    // Drain the initial `EnableHaptics` event `InputQueue::new` enqueues on creation.
    queue.drain(Instant::now(), false, &mut packets);
    packets.clear();
    let t0 = Instant::now();

    // Outside present (rules == None): never ticks.
    assert_eq!(
        tick_frozen_controller_mouse(&frozen, || (0, 0), t0, |run| run(&mut queue)),
        None
    );
    queue.drain(t0, false, &mut packets);
    assert!(packets.is_empty());

    // Menu visible / pads disabled (rules.pads == false): never ticks.
    let menu_rules = Rules {
        keys: None,
        clicks: None,
        pads: false,
        pads_local_actions: false,
    };
    lock(&frozen).rules = Some(menu_rules);
    assert_eq!(
        tick_frozen_controller_mouse(&frozen, || (0, 0), t0, |run| run(&mut queue)),
        None
    );
    queue.drain(t0, false, &mut packets);
    assert!(packets.is_empty());

    // Presenting with pads allowed, but queued events ahead (held != (0, 0)): never ticks.
    lock(&frozen).rules = Some(PRESENTING);
    assert_eq!(
        tick_frozen_controller_mouse(&frozen, || (1, 0), t0, |run| run(&mut queue)),
        None
    );
    assert_eq!(
        tick_frozen_controller_mouse(&frozen, || (0, 1), t0, |run| run(&mut queue)),
        None
    );
    queue.drain(t0, false, &mut packets);
    assert!(packets.is_empty());

    // A barrier published after the fast pre-check is caught by the locked recheck before send.
    let calls = Cell::new(0u32);
    assert_eq!(
        tick_frozen_controller_mouse(
            &frozen,
            || {
                let n = calls.get();
                calls.set(n + 1);
                if n == 0 { (0, 0) } else { (1, 1) }
            },
            t0,
            |run| run(&mut queue),
        ),
        None
    );
    queue.drain(t0, false, &mut packets);
    assert!(
        packets.is_empty(),
        "concurrent barrier must suppress controller-mouse send"
    );

    // A focus barrier or queued key arriving while waiting for the input queue lock is caught by
    // the post-lock recheck inside `with_input` before mouse state advances.
    let barrier = Cell::new((0u32, 0u32));
    assert_eq!(
        tick_frozen_controller_mouse(
            &frozen,
            || barrier.get(),
            t0,
            |run| {
                barrier.set((1, 1));
                run(&mut queue);
            },
        ),
        None
    );
    queue.drain(t0, false, &mut packets);
    assert!(
        packets.is_empty(),
        "barrier arriving while waiting on the input queue lock must suppress mouse advance"
    );

    // Main thread holds `Frozen` (e.g. `Loan::pads()` during overlay draw): non-blocking skip.
    {
        let _main_guard = lock(&frozen);
        assert_eq!(
            tick_frozen_controller_mouse(&frozen, || (0, 0), t0, |run| run(&mut queue)),
            None
        );
    }

    // Presenting, unblocked, due tick at t0: sends relative mouse motion and returns full 4 ms.
    let next = tick_frozen_controller_mouse(&frozen, || (0, 0), t0, |run| run(&mut queue))
        .expect("active controller mouse returns next tick delay");
    assert_eq!(next, crate::controller_mouse::TICK_PERIOD);
    queue.drain(t0, false, &mut packets);
    assert!(
        !packets.is_empty(),
        "due controller-mouse tick during blocking present emitted relative mouse motion"
    );
    packets.clear();

    // Deterministic +1 ms later (strictly before TICK_PERIOD): no send, returns 3 ms remaining.
    let t1 = t0 + Duration::from_millis(1);
    let mut called_t1 = false;
    let rem = tick_frozen_controller_mouse(
        &frozen,
        || (0, 0),
        t1,
        |run| {
            called_t1 = true;
            run(&mut queue);
        },
    );
    assert!(
        !called_t1,
        "must not double-tick before TICK_PERIOD elapses"
    );
    assert_eq!(
        rem,
        Some(crate::controller_mouse::TICK_PERIOD - Duration::from_millis(1))
    );
    queue.drain(t1, false, &mut packets);
    assert!(packets.is_empty());

    // Deterministic +TICK_PERIOD + 1 ms later: ticks again AND emits a second relative mouse packet.
    let t2 = t0 + crate::controller_mouse::TICK_PERIOD + Duration::from_millis(1);
    let next2 = tick_frozen_controller_mouse(&frozen, || (0, 0), t2, |run| run(&mut queue));
    assert_eq!(next2, Some(crate::controller_mouse::TICK_PERIOD));
    queue.drain(t2, false, &mut packets);
    assert!(
        !packets.is_empty(),
        "second due tick at t2 must emit a fresh relative mouse motion packet"
    );
}
