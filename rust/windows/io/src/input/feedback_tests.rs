use super::*;

/// #74: without ViGEmBus the chosen pad fails and says what to do; no VHF pad
/// stands in, which the tool it was chosen for wouldn't see either.
#[cfg(windows)]
#[test]
fn a_chosen_vigem_pad_without_its_driver_says_what_to_install() {
    let Err(error) = Backend::vigem(
        Err(anyhow::anyhow!("ViGEmBus is not installed")),
        VIGEM_X360,
    ) else {
        panic!("a backend without its driver");
    };
    let message = unavailable(&error);
    assert!(message.starts_with("Xbox 360 (ViGEmBus)"), "{message}");
    assert!(message.contains("ViGEmBus is not installed"), "{message}");
    assert!(message.contains("nefarius/ViGEmBus/releases"), "{message}");
    assert!(
        message.contains("choose another controller type"),
        "{message}"
    );
    assert!(!message.contains("Rubylight setup"), "{message}");
    // #108: the DualShock 4 names itself.
    let Err(error) = Backend::vigem(Err(anyhow::anyhow!("no bus")), VIGEM_DS4) else {
        panic!("a backend without its driver");
    };
    let message = unavailable(&error);
    assert!(message.starts_with("DualShock 4 (ViGEmBus)"), "{message}");
    assert!(message.contains("nefarius/ViGEmBus/releases"), "{message}");
    // Setup does bring the other driver.
    let message = unavailable(&anyhow::anyhow!("no interface"));
    assert!(message.contains("no interface"), "{message}");
    assert!(message.contains("Rubylight setup"), "{message}");
    // A recorded installation problem takes precedence for VHF, while ViGEmBus keeps its own text.
    assert_eq!(
        unavailable_text(
            &anyhow::anyhow!("no interface"),
            Some("Smart App Control is on".into())
        ),
        "Smart App Control is on"
    );
    assert!(
        unavailable_text(&error, Some("Smart App Control is on".into()))
            .starts_with("DualShock 4 (ViGEmBus)")
    );
}

#[test]
fn only_an_empty_feedback_queue_is_not_a_poll_failure() {
    assert!(
        decode_feedback(Err(ERROR_NO_MORE_ITEMS.into()))
            .unwrap()
            .is_none()
    );
    for code in [
        ERROR_ACCESS_DENIED,
        ERROR_NOT_READY,
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_INVALID_PARAMETER,
        ERROR_INSUFFICIENT_BUFFER,
        ERROR_NOT_SUPPORTED,
    ] {
        let error = decode_feedback(Err(code.into())).unwrap_err();
        assert_eq!(
            error.downcast_ref::<windows::core::Error>().unwrap().code(),
            code.to_hresult()
        );
    }
}

/// #138: ERROR_INVALID_HANDLE from the VHF driver means it refused the host's
/// handle, so the USB/IP profiles' placeholder, which has none, answers with
/// another error and never makes the gamepad thread reopen the driver.
#[test]
fn only_the_driver_refusing_its_handle_is_a_lost_driver() {
    let mut placeholder = Backend::Vhf(None);
    let error = placeholder.ioctl(0x803, &[], 0).unwrap_err();
    assert_ne!(error.code(), E_HANDLE);
    assert_eq!(error.code(), ERROR_NOT_SUPPORTED.to_hresult());
    let error = placeholder.submit(0, 0, 0, 0, &[0; 4]).unwrap_err();
    assert!(!driver_lost(&error), "{error:#}");
    let error = placeholder.plug(0, 4).unwrap_err();
    assert!(!driver_lost(&error), "{error:#}");
    // The driver's own answer to a poll on a handle it no longer knows.
    let error = decode_feedback(Err(E_HANDLE.into())).unwrap_err();
    assert!(driver_lost(&error), "{error:#}");
    assert_eq!(
        error.downcast_ref::<windows::core::Error>().unwrap().code(),
        E_HANDLE
    );
    // #138: create_controller (0x801) returning ERROR_NO_MORE_ITEMS (0x80070103) also marks
    // the handle lost so the thread closes it and reopens cleanly without hammering all slots.
    let no_more_plug = plug_error(ERROR_NO_MORE_ITEMS.into());
    assert!(driver_lost(&no_more_plug), "{no_more_plug:#}");
    assert_eq!(
        no_more_plug
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_NO_MORE_ITEMS.to_hresult()
    );
    assert!(driver_lost(&plug_error(E_HANDLE.into())));
    // #310: ERROR_DRIVER_PROCESS_TERMINATED (0x8007050B) means WUDFHost.exe crashed;
    // both regular IOCTLs and create_controller must treat it as a lost driver handle.
    let crashed = driver_error(ERROR_DRIVER_PROCESS_TERMINATED.into());
    assert!(driver_lost(&crashed), "{crashed:#}");
    assert_eq!(
        crashed
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
    );
    let crashed_feedback =
        decode_feedback(Err(ERROR_DRIVER_PROCESS_TERMINATED.into())).unwrap_err();
    assert!(driver_lost(&crashed_feedback), "{crashed_feedback:#}");
    let crashed_plug = plug_error(ERROR_DRIVER_PROCESS_TERMINATED.into());
    assert!(driver_lost(&crashed_plug), "{crashed_plug:#}");
    assert_eq!(
        crashed_plug
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
    );
    assert!(!driver_lost(&plug_error(ERROR_DEVICE_REMOVED.into())));
}

#[test]
fn vhf_battery_state_translates_moonlight_not_charging_and_full_codes() {
    use rubylight_vgamepad_proto::protocol::BatteryState;
    for (moonlight, expected) in [
        (0u8, BatteryState::Unknown),
        (1, BatteryState::NotPresent),
        (2, BatteryState::Discharging),
        (3, BatteryState::Charging),
        (4, BatteryState::NotCharging),
        (5, BatteryState::Full),
        (6, BatteryState::Unknown),
    ] {
        let translated = vhf_battery_state(moonlight);
        assert_eq!(
            BatteryState::from_raw(translated),
            expected,
            "moonlight state {moonlight} -> {translated}"
        );
    }
    assert_eq!(vhf_battery_state(4), 5);
    assert_eq!(vhf_battery_state(5), 4);
}

#[test]
fn pending_feedback_preserves_the_driver_kind_and_strengths() {
    for (kind, size) in [(4u16, 8u16), (5, 32)] {
        let mut packet = request(48, Some(15));
        packet.extend_from_slice(&kind.to_le_bytes());
        packet.extend_from_slice(&size.to_le_bytes());
        packet.extend_from_slice(&[0x00, 0x80, 0x00, 0x40]);
        packet.resize(48, 0);
        let expected = packet[16..16 + usize::from(size)].to_vec();
        assert_eq!(decode_feedback(Ok(packet)).unwrap(), Some((kind, expected)));
    }
    assert_eq!(decode_feedback(Ok(vec![0; 48])).unwrap(), None);
}

#[test]
fn stack_built_vhf_packets_match_wire_layout() {
    assert_eq!(header_with_slot(12, 7).as_slice(), request(12, Some(7)));

    let mut expected_plug = request(16, Some(3));
    expected_plug.extend_from_slice(&6u16.to_le_bytes());
    expected_plug.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(plug_packet(3, 6).as_slice(), expected_plug);

    let sticks = [i16::MIN, i16::MAX, -1234, 5678];
    let mut expected_submit = request(28, Some(2));
    expected_submit.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    for stick in &sticks {
        expected_submit.extend_from_slice(&stick.to_le_bytes());
    }
    expected_submit.extend_from_slice(&[0xaa, 0x55, 0, 0]);
    assert_eq!(
        submit_packet(2, 0x1234_5678, 0xaa, 0x55, &sticks).as_slice(),
        expected_submit
    );

    let xyz = [1.5f32, -9.80665, 1e12];
    let mut expected_motion = request(28, Some(4));
    expected_motion.extend_from_slice(&[2, 0, 0, 0]);
    for f in &xyz {
        expected_motion.extend_from_slice(
            &((*f as f64 * 1000.).clamp(i32::MIN as f64, i32::MAX as f64) as i32).to_le_bytes(),
        );
    }
    assert_eq!(motion_packet(4, 2, &xyz).as_slice(), expected_motion);

    let mut expected_battery = request(16, Some(5));
    expected_battery.extend_from_slice(&[85, vhf_battery_state(4), 0, 0]);
    assert_eq!(battery_packet(5, 4, 85).as_slice(), expected_battery);
}

#[cfg(windows)]
#[path = "feedback_tests/hardware.rs"]
mod hardware;
