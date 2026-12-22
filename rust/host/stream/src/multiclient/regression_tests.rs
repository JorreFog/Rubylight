//! Regression tests for `DeviceGuests` lock ordering (`STR-01`), owner KBM release fast-path
//! restoration & cleanup (`STR-04`), and eager guest expiration (`STR-09`).

use super::*;
use butterpollo_session::session::Role;

#[test]
fn sweep_unplugs_guest_pads_outside_state_lock() {
    let f = crate::state::test_support::Fixture::new();
    let guests = &f.host.device_guests;
    {
        let mut state = locked(&guests.state);
        let _ = state.follow_game(Some(("gen-1", "owner")));
        let Admission::Granted { id, .. } = state.admit(
            "guest-dev",
            "Guest",
            JoinPolicy::Allow,
            Permission::View,
            unix_now(),
            Instant::now(),
        ) else {
            panic!("expected immediate grant");
        };
        assert!(state.joined(id, "ended-guest-launch"));
        locked(&guests.pads).insert(id, "guest-pad-key".into());
    }

    // Stream is no longer in `h.sessions`, so `sweep` marks it left and unplugs its pad key.
    sweep(&f.host);
    assert!(locked(&guests.pads).is_empty());

    // Structural regression guard: `controller_sessions.evict` must happen after the
    // `guests.state` lock scope ends in `sweep`.
    let source = include_str!("../multiclient.rs").replace("\r\n", "\n");
    let sweep_fn = &source[source.find("pub(crate) fn sweep(").unwrap()..];
    let sweep_end = sweep_fn.find("\n/// Watches the PC's own").unwrap();
    let body = &sweep_fn[..sweep_end];
    let state_lock = body.find("locked(&guests.state)").unwrap();
    let reconcile = body.find("guests.reconcile_releases(").unwrap();
    let unplug = body.find("h.controller_sessions.evict(").unwrap();
    assert!(
        state_lock < reconcile && reconcile < unplug,
        "sweep must drop guests.state before calling controller_sessions.evict"
    );
}

#[test]
fn owner_release_restores_atomic_fast_path_prunes_seen_and_preserves_concurrent_handoff() {
    let f = crate::state::test_support::Fixture::new();
    let guests = &f.host.device_guests;
    let owner1 = f.session(f.client(u32::MAX), Role::Stream);

    // Owner loses pointer ownership to a guest: releasing becomes true, owner1 receives one release.
    guests.release_later(Source::Owner, ReleaseKind::Mouse);
    assert!(guests.releasing.load(Ordering::Acquire));
    assert_eq!(guests.take_release(&owner1), Some(ReleaseKind::Mouse));
    assert_eq!(guests.take_release(&owner1), None);

    // Sweep reconciles active owners, clears pending + seen, and restores the atomic fast path.
    sweep(&f.host);
    assert!(!guests.releasing.load(Ordering::Acquire));
    assert!(locked(&guests.owner_release).seen.is_empty());

    // A later solo owner session hits the lock-free fast path and never gets a stale release.
    let owner2 = f.session(f.client(u32::MAX), Role::Stream);
    assert_eq!(guests.take_release(&owner2), None);

    // Concurrent KBM handoff race: if a new `release_later(Source::Owner, ...)` arrives after
    // `sweep` snapshotted `owner_gen_before` while guests are still streaming, `reconcile_releases`
    // must NOT clear `owner.pending` or `releasing`.
    guests.release_later(Source::Owner, ReleaseKind::Mouse);
    let gen_before = locked(&guests.owner_release).generation;
    assert_eq!(guests.take_release(&owner1), Some(ReleaseKind::Mouse));
    assert_eq!(guests.take_release(&owner2), Some(ReleaseKind::Mouse));
    // Simulate a second concurrent KBM handoff bumping generation past `gen_before`.
    guests.release_later(Source::Owner, ReleaseKind::Mouse);
    let live_guests: BTreeSet<u32> = [1].into_iter().collect();
    let live_owners: BTreeSet<String> = [owner1.launch.id.clone(), owner2.launch.id.clone()]
        .into_iter()
        .collect();
    guests.reconcile_releases(&live_guests, &live_owners, true, gen_before);
    assert!(guests.releasing.load(Ordering::Acquire));
    assert!(locked(&guests.owner_release).pending);
    assert_eq!(guests.take_release(&owner1), Some(ReleaseKind::Mouse));
    assert_eq!(guests.take_release(&owner2), Some(ReleaseKind::Mouse));

    // Once reconciled at the latest generation with all live owners accounted for, fast path returns.
    let gen_latest = locked(&guests.owner_release).generation;
    guests.reconcile_releases(&live_guests, &live_owners, true, gen_latest);
    assert!(!guests.releasing.load(Ordering::Acquire));
    assert!(locked(&guests.owner_release).seen.is_empty());
}

#[test]
fn expired_guests_are_evicted_before_approve_and_stopped_by_guest_live() {
    let f = crate::state::test_support::Fixture::new();
    let guests = &f.host.device_guests;
    let now = Instant::now();
    let old_unix = 1_000_000;
    let lifetime = Some(policy::MIN_LIFETIME);

    let guest_session = f.session(f.client(u32::MAX), Role::Stream);
    let expired_id = {
        let mut state = locked(&guests.state);
        let _ = state.follow_game(Some(("gen-1", "owner")));
        let Admission::Waiting { id } = state.admit(
            "guest-0",
            "Guest 0",
            JoinPolicy::Ask,
            Permission::Controller,
            old_unix,
            now,
        ) else {
            panic!("expected waiting");
        };
        assert!(state.approve(id, Permission::Controller, lifetime, old_unix));
        let _ = state.outcome(id, now);
        assert!(state.joined(id, &guest_session.launch.id));
        id
    };

    // `guest_live` expires the timed-out guest and stops its active stream outside the lock.
    assert!(!guests.guest_live(&f.host, expired_id));
    assert!(guest_session.stopping());

    // Fill MAX_GUESTS with already-expired entries and verify `DeviceGuests::approve` succeeds
    // for a waiting request without needing `sweep` to run first.
    let waiter_id = {
        let mut state = locked(&guests.state);
        let _ = state.follow_game(Some(("gen-2", "owner")));
        let Admission::Waiting { id: waiter } = state.admit(
            "waiter",
            "Waiter",
            JoinPolicy::Ask,
            Permission::View,
            unix_now(),
            now,
        ) else {
            panic!("expected waiting");
        };
        for i in 0..policy::MAX_GUESTS {
            let dev = format!("expired-{i}");
            let Admission::Waiting { id } =
                state.admit(&dev, &dev, JoinPolicy::Ask, Permission::View, old_unix, now)
            else {
                panic!("expected waiting");
            };
            assert!(state.approve(id, Permission::View, lifetime, old_unix));
            assert!(state.joined(id, &format!("expired-launch-{i}")));
        }
        waiter
    };

    assert_eq!(guests.approve(waiter_id, Permission::View, None), Ok(()));
    assert_eq!(locked(&guests.state).guests().len(), 1);
}

#[test]
fn admits_denies_removed_and_expired_guests_even_when_streaming_is_false() {
    let f = crate::state::test_support::Fixture::new();
    let guests = &f.host.device_guests;
    let owner_session = f.session(f.client(u32::MAX), Role::Stream);

    let gamepad_perm = 1 << 8;
    let kbm_perm = butterpollo_input_policy::input::required_permission(
        &butterpollo_input_policy::input::Input::Relative { x: 1, y: 1 },
    );

    // A removed/unknown guest session must be denied even when `guests.streaming` is false.
    let mut removed_client = f.client(u32::MAX);
    removed_client.uuid = "removed-guest".into();
    let mut removed_launch = f.launch(removed_client, Role::Stream);
    removed_launch
        .options
        .insert(policy::LAUNCH_OPTION.into(), "999".into());
    let removed_session = Session::new(removed_launch, Default::default());
    assert!(!guests.streaming.load(Ordering::Acquire));
    assert!(!guests.admits(&removed_session, gamepad_perm));
    assert!(!guests.admits(&removed_session, kbm_perm));
    assert!(guests.admits(&owner_session, gamepad_perm));
    assert!(guests.admits(&owner_session, kbm_perm));

    // An expired guest still present in `state` before `sweep` must also be denied.
    let old_unix = 1_000_000;
    let expired_id = {
        let mut state = locked(&guests.state);
        let _ = state.follow_game(Some(("gen-exp", "owner")));
        let Admission::Waiting { id } = state.admit(
            "expired-guest",
            "Expired",
            JoinPolicy::Ask,
            Permission::ControllerKeyboardMouse,
            old_unix,
            Instant::now(),
        ) else {
            panic!("expected waiting");
        };
        assert!(state.approve(
            id,
            Permission::ControllerKeyboardMouse,
            Some(policy::MIN_LIFETIME),
            old_unix,
        ));
        let _ = state.outcome(id, Instant::now());
        id
    };
    let mut exp_client = f.client(u32::MAX);
    exp_client.uuid = "expired-guest".into();
    let mut exp_launch = f.launch(exp_client, Role::Stream);
    exp_launch
        .options
        .insert(policy::LAUNCH_OPTION.into(), expired_id.to_string());
    let exp_session = Session::new(exp_launch, Default::default());
    assert!(!guests.admits(&exp_session, gamepad_perm));
    assert!(!guests.admits(&exp_session, kbm_perm));
    assert!(!guests.full_access(&exp_session));
    assert!(!guests.gamepads_allowed(&exp_session.launch));
}

#[test]
fn kick_revoke_and_sweep_stop_guest_streams_before_clearing_streaming_flag() {
    let f = crate::state::test_support::Fixture::new();
    let guests = &f.host.device_guests;
    let gamepad_perm = 1 << 8;

    let spawn_guest = |device: &str, game_gen: &str| {
        let mut client = f.client(u32::MAX);
        client.uuid = device.into();
        let mut launch = f.launch(client, Role::Stream);
        let Admission::Granted { id, .. } = ({
            let mut state = locked(&guests.state);
            let _ = state.follow_game(Some((game_gen, "owner")));
            state.admit(
                device,
                device,
                JoinPolicy::Allow,
                Permission::Controller,
                unix_now(),
                Instant::now(),
            )
        }) else {
            panic!("expected immediate grant");
        };
        launch
            .options
            .insert(policy::LAUNCH_OPTION.into(), id.to_string());
        assert!(guests.joined(id, &launch));
        let canceled = f
            .host
            .sessions
            .lock()
            .unwrap()
            .queue(launch.clone())
            .unwrap();
        drop(canceled);
        let session = f
            .host
            .sessions
            .lock()
            .unwrap()
            .start(launch, Default::default())
            .unwrap();
        (id, session)
    };

    let (kick_id, kick_session) = spawn_guest("guest-kick", "gen-1");
    assert!(guests.streaming.load(Ordering::Acquire));
    assert!(guests.admits(&kick_session, gamepad_perm));
    guests.kick(&f.host, kick_id).unwrap();
    assert!(kick_session.stopping());
    assert!(!guests.streaming.load(Ordering::Acquire));
    assert!(!guests.admits(&kick_session, gamepad_perm));

    let (revoke_id, revoke_session) = spawn_guest("guest-revoke", "gen-1");
    assert!(guests.streaming.load(Ordering::Acquire));
    guests.revoke(&f.host, revoke_id).unwrap();
    assert!(revoke_session.stopping());
    assert!(!guests.streaming.load(Ordering::Acquire));
    assert!(!guests.admits(&revoke_session, gamepad_perm));

    let (_sweep_id, sweep_session) = spawn_guest("guest-sweep", "gen-1");
    assert!(guests.streaming.load(Ordering::Acquire));
    // No running game in `h.current_app`, so `sweep` ends the guest stream and clears `streaming`.
    sweep(&f.host);
    assert!(sweep_session.stopping());
    assert!(!guests.streaming.load(Ordering::Acquire));
    assert!(!guests.admits(&sweep_session, gamepad_perm));
}

#[test]
fn gate_does_not_let_third_device_bypass_via_continue_here_claim() {
    let f = crate::state::test_support::Fixture::new();
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert(policy::JOIN_SETTING.into(), "allow".into());
    let app = serde_json::from_value(serde_json::json!({"name": "Desktop"})).unwrap();
    let mut running = crate::process::launch(&f.host, &app, &Default::default()).unwrap();
    let mut device_a = f.client(u32::MAX);
    device_a.uuid = "device-a".into();
    device_a.name = "Device A".into();
    running.owner = device_a.uuid.clone();
    *f.host.current_app.lock().unwrap() = Some(running);
    let _stream_a = f.session(device_a.clone(), Role::Stream);

    let mut device_b = device_a.clone();
    device_b.uuid = "device-b".into();
    device_b.name = "Device B".into();
    let mut device_c = device_a.clone();
    device_c.uuid = "device-c".into();
    device_c.name = "Device C".into();

    // Device B presses Continue here: claim is live for Device B only.
    f.host.continue_here(&device_b).unwrap();
    assert!(f.host.claim_live());
    assert!(f.host.claimed_by(&device_b.uuid));
    assert!(!f.host.claimed_by(&device_c.uuid));
    assert!(f.host.claimed_by_other(&device_c.uuid));
    assert!(!f.host.claimed_by_other(&device_b.uuid));

    // Device B itself is not a guest; Device C must be gated as a guest and never bypass.
    let gate_b = f.host.device_guests.gate(
        &f.host,
        &Join {
            client: &device_b,
            joins_game: true,
            plain: true,
        },
    );
    assert_eq!(gate_b, Ok(Gate::NotGuest));
    assert!(!f.host.device_guests.requires_guest_gate(&f.host, &device_b));

    assert!(f.host.device_guests.requires_guest_gate(&f.host, &device_c));
    let gate_c = f.host.device_guests.gate(
        &f.host,
        &Join {
            client: &device_c,
            joins_game: true,
            plain: true,
        },
    );
    assert!(
        matches!(gate_c, Ok(Gate::Guest { .. })),
        "third device must be gated as a guest during another device's Continue Here claim, got {gate_c:?}"
    );
}

#[test]
fn another_start_ends_the_join_the_device_waits_for() {
    let f = crate::state::test_support::Fixture::new();
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert(policy::JOIN_SETTING.into(), "ask".into());
    let app = serde_json::from_value(serde_json::json!({"name": "Desktop"})).unwrap();
    let mut running = crate::process::launch(&f.host, &app, &Default::default()).unwrap();
    running.owner = "owner".into();
    *f.host.current_app.lock().unwrap() = Some(running);
    let mut phone = f.client(u32::MAX);
    phone.uuid = "phone".into();
    let guests = &f.host.device_guests;
    let gate = |joins_game, plain| {
        let join = Join {
            client: &phone,
            joins_game,
            plain,
        };
        guests.gate(&f.host, &join)
    };

    std::thread::scope(|scope| {
        let join = scope.spawn(|| gate(true, true));
        let deadline = Instant::now() + Duration::from_secs(10);
        while guests.view(&f.host).waiting.is_empty() {
            assert!(!join.is_finished(), "the join waits for the owner");
            assert!(Instant::now() < deadline, "the owner is asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Input only runs beside a game: the device still wants to join.
        assert_eq!(gate(false, false), Ok(Gate::NotGuest));
        assert_eq!(guests.view(&f.host).waiting.len(), 1);
        // The PC hears nothing of a cancelled join. The device's next start tells it.
        assert_eq!(gate(false, true), Ok(Gate::NotGuest));
        assert!(guests.view(&f.host).waiting.is_empty());
        assert_eq!(join.join().unwrap(), Err(Refusal::Unanswered));
    });
}
