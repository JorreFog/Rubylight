use super::fake::{FakeDriver, FakeFrame};
use super::*;
use std::fmt::Write as _;
use std::process::Command;

fn config(id: u8) -> DisplayConfig {
    DisplayConfig::for_client([id; 16], "Test client", Mode::new(64, 32, 60_000))
}

fn readable(display: &Display) -> bool {
    map::poll(display.poll_fd(), libc::POLLIN, Some(Duration::ZERO)).unwrap() != 0
}

#[test]
fn rounded_ntsc_rates_become_exact() {
    for (mhz, num, den) in [
        (60_000, 60_000, 1000),
        (59_940, 60_000, 1001),
        (59_941, 60_000, 1001),
        (23_976, 24_000, 1001),
        (119_880, 120_000, 1001),
        (143_860, 144_000, 1001),
        (143_856, 144_000, 1001),
        (239_760, 240_000, 1001),
        (59_500, 59_500, 1000),
        (74_973, 74_973, 1000),
        (1_000_000, 1_000_000, 1000),
    ] {
        let mode = Mode::new(1920, 1080, mhz);
        assert_eq!((mode.refresh_num, mode.refresh_den), (num, den), "{mhz}");
        assert!(mode.refresh_mhz().abs_diff(mhz) <= 4, "{mhz}");
    }
}

#[test]
fn a_frame_travels_from_the_compositor_to_the_consumer() {
    let fake = FakeDriver::new();
    let display = fake.driver().create(&config(1)).unwrap();
    let compositor = fake.next_created().unwrap();
    assert_eq!(display.id().connector, "Virtual-1");
    assert!(display.acquire().unwrap().is_none());
    assert!(!readable(&display));

    compositor
        .show(&FakeFrame::solid(64, 32, [255, 0, 0]))
        .unwrap();
    compositor
        .show(&FakeFrame::solid(64, 32, [1, 2, 3]))
        .unwrap();
    assert!(readable(&display));
    assert!(display.wait(Some(Duration::ZERO)).unwrap().frame);
    let frame = display.acquire().unwrap().unwrap();
    assert_eq!((frame.info().sequence, frame.info().dropped), (2, 1));
    assert!(frame.info().full_damage && frame.info().after_modeset);
    let image = frame.map().unwrap();
    assert_eq!(&image.row(31)[63 * 4..], [3, 2, 1, 255]);
    drop(image);
    assert!(
        display.acquire().unwrap().is_none(),
        "the newest was taken already"
    );
    assert!(display.acquire_latest().unwrap().unwrap().info().repeated);

    compositor.show(&FakeFrame::solid(64, 32, [0; 3])).unwrap();
    assert!(frame.release(None).unwrap().overrun);
    display.state().unwrap();
    display.acquire().unwrap().unwrap();
    assert!(!readable(&display));
}

#[test]
fn a_display_lives_as_long_as_its_owner_or_its_grace() {
    let fake = FakeDriver::new();
    let driver = fake.driver();
    let display = driver.create(&config(1)).unwrap();
    assert!(matches!(
        driver.create(&config(1)),
        Err(Error::IdentityInUse)
    ));
    drop(display);
    assert!(driver.list().unwrap().is_empty());

    let mut graceful = config(2);
    graceful.grace = Duration::from_secs(5);
    let first = driver.create(&graceful).unwrap().id().clone();
    assert!(!driver.list().unwrap()[0].owned);
    let again = driver.create(&graceful).unwrap();
    assert!(again.id().reattached);
    assert_eq!(again.id().generation, first.generation);
    again.remove().unwrap();
    assert!(driver.list().unwrap().is_empty());
}

#[test]
fn standby_keeps_the_display_and_silences_its_frames() {
    let fake = FakeDriver::new();
    let display = fake.driver().create(&config(1)).unwrap();
    let compositor = fake.next_created().unwrap();
    display.set_standby(true).unwrap();
    compositor.show(&FakeFrame::solid(64, 32, [9; 3])).unwrap();
    display.state().unwrap();
    assert!(!display.wait(Some(Duration::ZERO)).unwrap().any());
    display.set_standby(false).unwrap();
    assert!(display.wait(Some(Duration::ZERO)).unwrap().frame);
}

#[test]
fn unplugging_wakes_and_fails_the_consumer() {
    let fake = FakeDriver::new();
    let display = fake.driver().create(&config(1)).unwrap();
    fake.next_created().unwrap().unplug();
    assert!(display.wait(None).unwrap().gone);
    assert!(matches!(display.acquire(), Err(Error::Gone)));
}

#[test]
fn cursor_images_come_once() {
    let fake = FakeDriver::new();
    let display = fake.driver().create(&config(1)).unwrap();
    let image = CursorImage {
        width: 1,
        height: 1,
        stride: 4,
        pixels: vec![1, 2, 3, 4],
    };
    let compositor = fake.next_created().unwrap();
    compositor.set_cursor(true, 5, -6, Some(image.clone()));
    assert!(display.wait(Some(Duration::ZERO)).unwrap().state);
    let cursor = display.cursor(0).unwrap();
    assert_eq!((cursor.x, cursor.y, cursor.image), (5, -6, Some(image)));
    assert!(display.cursor(cursor.image_serial).unwrap().image.is_none());
}

#[test]
fn edids_are_stable_and_valid() {
    for (mode, blocks) in [
        (Mode::new(1920, 1080, 59_940), 2),
        (Mode::new(1170, 2532, 60_000), 2),
        (Mode::new(1920, 1080, 480_000), 3),
        (Mode::new(3840, 2160, 239_760), 3),
        (Mode::new(3840, 2160, 1_000_000), 3),
        (Mode::new(7680, 4320, 60_000), 3),
    ] {
        let build = |id| {
            let max = mode.refresh_mhz().div_ceil(1000);
            edid::Edid::for_client([id; 16], "Phone", mode)
                .with_hdr(edid::HdrCaps::default())
                .with_refresh_range(48, max)
                .build()
        };
        let edid = build(1);
        assert_eq!(edid, build(1));
        assert_ne!(edid[12..16], build(2)[12..16], "serials tell clients apart");
        assert_eq!(edid.len(), blocks * 128, "{mode:?}");
        for block in edid.chunks(128) {
            let sum = block.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
            assert_eq!(sum, 0);
        }
        let name = format!("rvd-{}-{}.edid", std::process::id(), mode.height);
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, &edid).unwrap();
        let output = Command::new("edid-decode")
            .arg("--check")
            .arg(&path)
            .output();
        let _ = std::fs::remove_file(&path);
        match output {
            Ok(output) => {
                let report = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success(), "{mode:?}: {report}");
            }
            Err(error) => eprintln!("edid-decode not run: {error}"),
        }
    }
}

/// The contract between two languages: every size, offset and request number of the header.
#[test]
fn the_wire_structures_match_the_kernel_header() {
    let include = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../kernel/rubylight-vdisplay/include/uapi"
    );
    let mut program = String::from(
        "#include <stdio.h>\n#include <stddef.h>\n#include \"rubylight_vdisplay.h\"\nint main(void){\n",
    );
    let mut expected = String::new();
    macro_rules! layouts {
        ($($c:ident $rust:ident { $($field:ident)* })*) => {$(
            let c = stringify!($c);
            writeln!(program, "printf(\"{c} %zu\\n\", sizeof(struct {c}));").unwrap();
            writeln!(expected, "{c} {}", size_of::<uapi::$rust>()).unwrap();
            $(
                let field = stringify!($field);
                writeln!(program, "printf(\"{field} %zu\\n\", offsetof(struct {c}, {field}));").unwrap();
                writeln!(expected, "{field} {}", std::mem::offset_of!(uapi::$rust, $field)).unwrap();
            )*
        )*};
    }
    layouts! {
        rvd_info Info { features max_displays drm_major driver_version reserved }
        rvd_mode Mode { refresh_den flags }
        rvd_create Create { modes_ptr edid_ptr identity name slot fd connector generation reserved }
        rvd_list_entry ListEntry { uid name connector identity }
        rvd_list List { entries_ptr count entry_size reserved }
        rvd_configure Configure { modes_ptr edid_ptr mode_count flags max_bpc reserved }
        rvd_hdr_metadata HdrMetadata { eotf primaries white_point max_fall }
        rvd_rect Rect { y2 }
        rvd_acquire Acquire { frame_id buffer_id modifier pitches fds fence_fd src_x dst_x damage hdr color_serial generation reserved }
        rvd_export Export { fds num_planes reserved }
        rvd_release Release { fence_fd status reserved }
        rvd_cursor Cursor { image_ptr image_len serial update_ns x visible fourcc reserved }
        rvd_state State { hdr color_serial cursor_serial generation on_ns first_acquire_ns reserved }
        rvd_color Color { degamma_ptr gamma_len ctm reserved }
        rvd_phase Phase { anchor_ns shift_ns last_vblank_ns period_ps pending_ns reserved }
        rvd_stats Stats { vblanks held_now reserved }
    }
    macro_rules! numbers {
        ($($name:ident)*) => {$(
            let name = stringify!($name);
            writeln!(program, "printf(\"{name} %llu\\n\", (unsigned long long)RVD_{name});").unwrap();
            writeln!(expected, "{name} {}", u64::from(uapi::$name)).unwrap();
        )*};
    }
    numbers! {
        IOC_INFO IOC_CREATE IOC_LIST IOC_DESTROY IOC_CONFIGURE IOC_STATE IOC_ACQUIRE IOC_EXPORT
        IOC_RELEASE IOC_CURSOR IOC_COLOR IOC_STATS IOC_PHASE FEATURE_PHASE DISPLAY_HDR
        DISPLAY_STANDBY CREATE_NO_REATTACH LIST_ACTIVE CONFIGURE_MAX_BPC CONFIGURE_REPLUG
        ACQUIRE_REPEAT FRAME_REPEATED RELEASE_OVERRUN STATE_VRR PHASE_RATE
    }
    program.push_str("return 0;}\n");
    let dir = std::env::temp_dir().join(format!("rvd-abi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (source, binary) = (dir.join("abi.c"), dir.join("abi"));
    std::fs::write(&source, program).unwrap();
    let mut compiler = Command::new("cc");
    compiler
        .arg("-I")
        .arg(include)
        .arg(&source)
        .arg("-o")
        .arg(&binary);
    let Ok(compiled) = compiler.output() else {
        eprintln!("not run: no C compiler");
        return;
    };
    let errors = String::from_utf8_lossy(&compiled.stderr);
    assert!(compiled.status.success(), "{errors}");
    let output = Command::new(&binary).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}
