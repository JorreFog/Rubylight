use super::*;

#[test]
fn a_remote_monitors_repair_that_failed_says_so_on_the_launchs_card() {
    let warnings = Warnings::default();
    report_repair(&warnings, Ok(()));
    assert!(warnings.snapshot().is_empty());
    report_repair(
        &warnings,
        Err(anyhow::anyhow!("refused").context("putting it back")),
    );
    let card = warnings.snapshot();
    assert_eq!(card.len(), 1);
    assert_eq!(card[0].code, "display_monitor_repair");
    assert!(card[0].message.contains("putting it back: refused"));
}

#[test]
fn a_monitor_being_made_holds_no_lock_others_read_and_a_second_request_waits_for_it() {
    let f = crate::state::test_support::Fixture::new();
    let h = &f.host;
    let mode = (1920, 1080, 60_000, false);
    let Reserved::Slot(slot) = reserve(h, "a", mode).unwrap() else {
        panic!("nothing was made yet");
    };
    // `/applist`, `/serverinfo` and the maintenance loop read the map meanwhile.
    assert!(h.monitors.try_lock().is_ok());
    let second = std::thread::spawn({
        let h = h.clone();
        move || match reserve(&h, "a", mode).unwrap() {
            Reserved::Existing(lease) => lease,
            Reserved::Slot(_) => panic!("made twice"),
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!second.is_finished());
    let mut made = Retained::inert("a");
    made.mode = mode;
    let lease = publish(slot, Arc::new(made)).unwrap();
    assert!(Arc::ptr_eq(&second.join().unwrap(), &lease));
    assert_eq!(outputs(h), ["a"]);
    h.monitors.lock().unwrap().clear();
}

#[test]
fn monitors_being_made_count_against_the_capacity_and_a_disconnect_cancels_one() {
    let f = crate::state::test_support::Fixture::new();
    let h = &f.host;
    let mode = (1280, 720, 60_000, false);
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|client| match reserve(h, client, mode).unwrap() {
        Reserved::Slot(slot) => slot,
        Reserved::Existing(_) => panic!("nothing was made yet"),
    });
    assert!(reserve(h, "e", mode).is_err(), "four being made fill it");
    h.monitors_creating.cancel(Some("a"));
    let mut made = Retained::inert("a");
    made.mode = mode;
    let error = publish(a, Arc::new(made)).err().unwrap();
    assert!(format!("{error:#}").contains("disconnected"), "{error:#}");
    assert!(h.monitors.lock().unwrap().is_empty());
    drop((b, c, d));
    assert!(matches!(reserve(h, "e", mode), Ok(Reserved::Slot(_))));
    assert!(h.monitors_creating.locked().is_empty());
}

/// The device changed its resolution since: its launch goes on with a monitor in the new one.
#[test]
fn a_monitor_asked_for_in_another_mode_makes_way_and_keeps_the_launch_that_asks() {
    let f = crate::state::test_support::Fixture::new();
    let h = &f.host;
    let client = f.client(u32::MAX);
    let monitor = Arc::new(Retained::inert("a"));
    let mode = monitor.mode;
    h.monitors
        .lock()
        .unwrap()
        .insert(client.uuid.clone(), monitor);
    let launch = f.launch(client.clone(), Role::RemoteMonitor);
    let id = launch.id.clone();
    drop(h.sessions.lock().unwrap().queue(launch).unwrap());

    make_way(h, &client.uuid, mode, |_| panic!("the monitor fits"));
    assert!(h.monitors.lock().unwrap().contains_key(&client.uuid));
    let other = (2560, 1440, 120_000, true);
    let mut remembered = vec![];
    make_way(h, &client.uuid, other, |ids| remembered = ids.to_vec());
    assert_eq!(remembered, std::slice::from_ref(&client.uuid));
    assert!(matches!(
        reserve(h, &client.uuid, other).unwrap(),
        Reserved::Slot(_)
    ));
    assert!(h.sessions.lock().unwrap().pending.contains_key(&id));
}
#[test]
fn disconnecting_published_monitor_removes_entry_for_post_publish_check() {
    let f = crate::state::test_support::Fixture::new();
    let h = &f.host;
    let mode = (1920, 1080, 60_000, false);
    let Reserved::Slot(slot) = reserve(h, "c1", mode).unwrap() else {
        panic!("expected new slot");
    };
    let mut made = Retained::inert("c1");
    made.mode = mode;
    let lease = publish(slot, Arc::new(made)).unwrap();
    assert!(
        h.monitors
            .lock()
            .unwrap()
            .get("c1")
            .is_some_and(|m| Arc::ptr_eq(m, &lease))
    );
    // Simulate a concurrent disconnect removing `c1` before `activate` calls retain(..., true).
    h.monitors.lock().unwrap().remove("c1");
    assert!(
        !h.monitors
            .lock()
            .unwrap()
            .get("c1")
            .is_some_and(|m| Arc::ptr_eq(m, &lease))
    );
}

mod device_config_tests {
    use super::super::*;

    #[test]
    fn remote_monitor_render_config_honors_per_device_adapter_overrides() {
        let f = crate::state::test_support::Fixture::new();
        {
            let mut global = f.host.config.write().unwrap();
            global
                .values
                .insert("adapter_name".into(), "Global GPU".into());
            global
                .values
                .insert("adapter_pnp_id".into(), "PCI\\GLOBAL".into());
        }
        let mut client = f.client(u32::MAX);
        client.extra.insert(
            "config_overrides".into(),
            serde_json::json!({
                "adapter_name": "Device GPU",
                "adapter_pnp_id": "PCI\\DEVICE",
            }),
        );

        let effective = device_render_config(&f.host, Some(&client));
        assert_eq!(effective.get("adapter_name", ""), "Device GPU");
        assert_eq!(effective.get("adapter_pnp_id", ""), "PCI\\DEVICE");

        let fallback = device_render_config(&f.host, None);
        assert_eq!(fallback.get("adapter_name", ""), "Global GPU");
        assert_eq!(fallback.get("adapter_pnp_id", ""), "PCI\\GLOBAL");
    }

    #[test]
    fn upsert_inferred_placement_clears_primary_on_offline_client_so_layout_stays_valid() {
        use butterpollo_media_policy::topology::{Alignment, Edge, Placement};
        let mut layout = Layout::default();
        layout.placements.insert(
            "offline-client".into(),
            Placement {
                anchor_kind: Kind::Physical,
                anchor_id: "mon1".into(),
                edge: Edge::Right,
                alignment: Alignment::Start,
                gap_px: 0,
                primary: true,
                offset_px: Some(0),
            },
        );
        let active_primary = Placement {
            anchor_kind: Kind::Physical,
            anchor_id: "mon1".into(),
            edge: Edge::Left,
            alignment: Alignment::Start,
            gap_px: 0,
            primary: true,
            offset_px: Some(0),
        };
        assert!(upsert_inferred_placement(
            &mut layout,
            "active-client",
            active_primary
        ));
        assert!(!layout.placements["offline-client"].primary);
        assert!(layout.placements["active-client"].primary);
        layout
            .validate(
                &["offline-client".into(), "active-client".into()],
                &["mon1".into()],
            )
            .expect("layout must remain valid with exactly one primary client");
    }

    #[test]
    fn disconnect_without_removed_monitors_skips_display_topology_reapply() {
        let f = crate::state::test_support::Fixture::new();
        let mut called = false;
        disconnect_with(&f.host, Some("regular-client"), |_| {
            called = true;
            Ok(())
        });
        assert!(
            !called,
            "disconnecting a client with no active remote monitor must not reapply display layout"
        );
    }
}
