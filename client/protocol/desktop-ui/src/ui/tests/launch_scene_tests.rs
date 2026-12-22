//! Headless checks of stream startup, interruption, cancellation and recovery on the same PC.

use super::super::launch_scene::{CardTest, Failure};
use super::*;
use crate::conn_test::Outcome;

fn interrupted() -> (Frames, ConnectingView) {
    let (mut f, mut launch) = launching();
    f.ctx.enable_accesskit();
    f.l.reconnecting = true;
    launch.stage = "Starting the app on the PC".into();
    f.connecting = Some(launch.clone());
    f.settle();
    (f, launch)
}

/// The player lets go: longer than the presses meant for the game keep the reconnect.
fn rest(f: &mut Frames) {
    for _ in 0..22 {
        assert!(f.frame(Vec::new()).is_empty());
    }
}

#[test]
fn presses_meant_for_the_dropped_game_do_not_stop_the_reconnect() {
    let (mut f, launch) = interrupted();
    for key in [Key::Enter, Key::Escape, Key::Space, Key::Enter] {
        assert!(f.press(key).is_empty(), "{key:?} was for the game");
    }
    rest(&mut f);
    assert!(matches!(
        f.press(Key::Enter).as_slice(),
        [Command::CancelConnect]
    ));

    // The stream came back and dropped again much later, with no frame of the launcher between.
    f.time += 600.0;
    f.connecting = Some(launch);
    assert!(f.press(Key::Escape).is_empty());
    rest(&mut f);
    assert!(matches!(
        f.press(Key::Escape).as_slice(),
        [Command::CancelConnect]
    ));
}

#[test]
fn a_player_who_keeps_pressing_gets_out_of_the_reconnect_after_five_seconds() {
    let (mut f, _) = interrupted();
    let dropped = f.time;
    // A press every 0.4 seconds.
    let press = |f: &mut Frames| {
        let commands = f.frame(tap_key(Key::Escape).to_vec());
        for _ in 0..7 {
            assert!(f.frame(Vec::new()).is_empty());
        }
        commands
    };
    while f.time - dropped < 4.0 {
        assert!(press(&mut f).is_empty());
    }
    let stopped = (0..4).any(|_| matches!(press(&mut f).as_slice(), [Command::CancelConnect]));
    assert!(stopped, "still in the scene {} s later", f.time - dropped);
}

#[test]
fn a_dialog_that_ends_the_reconnect_outlasts_the_presses_meant_for_the_game() {
    let (mut f, launch) = interrupted();
    // Long after the last press, too: the dialog comes up under the next one.
    rest(&mut f);
    f.connecting = None;
    f.l.reconnecting = false;
    f.l.ask_after(Dialog::NowPlaying {
        host: launch.host_id,
        app: launch.app_id,
        device: "Phone".into(),
    });
    f.settle();
    for key in [Key::Enter, Key::Escape, Key::Enter] {
        f.press(key);
        assert!(matches!(f.l.dialog, Dialog::NowPlaying { .. }), "{key:?}");
    }
    for _ in 0..22 {
        f.frame(Vec::new());
    }
    f.press(Key::Enter);
    assert!(f.no_dialog(), "OK has the focus and closes it");

    // A dialog of the launcher's own takes the first press.
    f.l.ask(Dialog::NowPlaying {
        host: launch.host_id,
        app: launch.app_id,
        device: "Phone".into(),
    });
    f.settle();
    f.press(Key::Enter);
    assert!(f.no_dialog());
}

#[test]
fn a_click_stops_the_reconnect_at_once() {
    let (mut f, _) = interrupted();
    let commands = click_in_dialog(&mut f, "Stop reconnecting");
    assert!(matches!(commands.as_slice(), [Command::CancelConnect]));
}

#[test]
fn the_interruption_survives_the_workers_stage_changes_until_cancelled() {
    let (mut f, mut launch) = interrupted();
    assert!(shows(&f, "Reconnecting…") && !shows(&f, "Starting the app on the PC"));
    for stage in ["Reconnecting · attempt 2 of 5", "Starting video"] {
        launch.stage = stage.into();
        f.connecting = Some(launch.clone());
        f.settle();
        for word in [
            "Connection interrupted",
            "Stop reconnecting",
            "Racing Game",
            "Living Room PC",
            stage,
        ] {
            assert!(shows(&f, word), "{word}: {:?}", f.drawn);
        }
        let speech = format!("Racing Game, Living Room PC, Connection interrupted, {stage}");
        assert!(
            f.access
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .any(|(_, n)| n.label().or(n.value()) == Some(speech.as_str()))
        );
        assert!(unnamed(&f).is_empty());
        assert_eq!(
            f.ctx.memory(|m| m.focused()),
            Some(Id::unique("launch-cancel"))
        );
    }
    for key in [Key::Enter, Key::Escape] {
        rest(&mut f);
        let events = f.l.controller_key(&f.ctx, key);
        assert!(matches!(
            f.frame(events).as_slice(),
            [Command::CancelConnect]
        ));
        f.settle();
    }
}

/// Until the Control Center was opened once, a start says how to open it, to a screen reader too.
/// A reconnect and a window with no room to spare leave the line out, and nothing else.
#[test]
fn a_start_says_how_to_open_the_control_center() {
    let (mut f, mut launch) = launching();
    f.ctx.enable_accesskit();
    let hint = "Start+Back opens the Control Center";
    launch.hint = Some(hint.into());
    f.connecting = Some(launch);
    f.settle();
    let hint = "In the game: Start+Back opens the Control Center";
    assert!(shows(&f, hint), "{:?}", f.drawn);
    let speech = format!("Racing Game, Living Room PC, Checking network profile, {hint}");
    let said = |f: &Frames| {
        let nodes = &f.access.as_ref().unwrap().nodes;
        nodes
            .iter()
            .any(|(_, n)| n.label().or(n.value()) == Some(speech.as_str()))
    };
    assert!(said(&f));
    f.l.reconnecting = true;
    f.settle();
    assert!(!shows(&f, hint), "{:?}", f.drawn);
    f.l.reconnecting = false;
    f.size = vec2(640.0, 190.0);
    f.settle();
    assert!(!shows(&f, hint), "{:?}", f.drawn);
    for word in ["Racing Game", "Checking network profile", "Cancel"] {
        assert!(shows(&f, word), "{word}: {:?}", f.drawn);
    }
}

#[test]
fn reconnect_failure_does_not_offer_to_start_another_game_or_quit() {
    let (mut f, launch) = interrupted();
    f.connecting = None;
    f.l.reconnecting = false;
    f.l.connection_failed(
        launch,
        "The PC could not be reached.".into(),
        None,
        Failure::Reconnect,
    );
    f.settle();
    assert!(shows(&f, "Connection interrupted") && shows(&f, "Reconnect"));
    assert!(!shows(&f, "Try again") && !shows(&f, "The stream could not start"));
    assert_eq!(
        f.l.message_shown().as_deref(),
        Some("Connection interrupted: The PC could not be reached.")
    );
    assert_eq!(
        f.ctx.memory(|m| m.focused()),
        Some(Id::unique("launch-retry"))
    );
    let access = f.access.as_ref().unwrap();
    let focused = access.nodes.iter().find(|(id, _)| *id == access.focus);
    assert_eq!(
        focused.unwrap().1.description(),
        Some("Connection interrupted. The PC could not be reached."),
        "a screen reader hears why on the focused button"
    );
    // A press still meant for the game leaves the card up.
    assert!(f.press(Key::Escape).is_empty());
    assert!(!f.no_dialog());
    rest(&mut f);
    assert!(matches!(
        f.frame(tap_key(Key::Enter).to_vec()).as_slice(),
        [Command::RetryLaunch]
    ));
    assert!(f.no_dialog());
}

#[test]
fn a_stream_that_ended_with_an_error_offers_the_way_back_to_it() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.connection_failed(
        launch,
        "The connection to the PC was lost.".into(),
        Some(settings_line((1920, 1080, 60, 20_000))),
        Failure::Stream,
    );
    f.settle();
    for word in [
        "The stream ended",
        "The connection to the PC was lost.",
        "Reconnect",
        "Stream settings",
        "Test the network",
        "Back",
    ] {
        assert!(shows(&f, word), "{word}: {:?}", f.drawn);
    }
    assert!(!shows(&f, "Try again") && !shows(&f, "The stream could not start"));
    assert!(matches!(
        f.frame(tap_key(Key::Enter).to_vec()).as_slice(),
        [Command::RetryLaunch]
    ));
    assert!(f.no_dialog());
}

#[test]
fn backing_out_wins_if_an_activation_arrives_in_the_same_frame() {
    let (mut f, launch) = interrupted();
    rest(&mut f);
    let both = || [tap_key(Key::Escape), tap_key(Key::Enter)].concat();
    assert!(matches!(
        f.frame(both()).as_slice(),
        [Command::CancelConnect]
    ));
    f.connecting = None;
    f.l.start_failed(launch, "The PC could not be reached.", None);
    f.settle();
    rest(&mut f);
    assert!(f.frame(both()).is_empty());
    assert!(f.no_dialog(), "Back closed the card");
    assert!(f.no_dialog());
}

#[test]
fn a_new_app_is_chosen_only_on_the_original_pc() {
    for reason in [
        nightjar_policy::continue_here::APP_GONE,
        "The PC’s app list has no entry for this game.",
    ] {
        let (mut f, launch) = launching();
        let host = launch.host_id;
        f.connecting = None;
        f.l.start_failed(launch, reason, None);
        f.settle();
        assert!(
            shows(&f, "Choose an app") && !shows(&f, "Try again") && !shows(&f, "Test the network")
        );
        let commands = f.frame(tap_key(Key::Enter).to_vec());
        assert!(matches!(commands.as_slice(), [Command::OpenApps(id)] if *id == host));
    }
}

#[test]
fn a_removed_or_unpaired_pc_cannot_be_retried_from_a_stale_card() {
    for removed in [true, false] {
        let (mut f, launch) = launching();
        f.connecting = None;
        f.l.connection_failed(
            launch,
            "The PC could not be reached.".into(),
            None,
            Failure::Reconnect,
        );
        f.settle();
        if removed {
            // A different PC occupies the first position now.
            f.hosts.list[0].id += 1;
        } else {
            f.hosts.list[0].record.server_certificate = None;
        }
        f.settle();
        assert!(shows(
            &f,
            if removed {
                "This PC is no longer in your list."
            } else {
                "Pair with this PC first"
            }
        ));
        assert!(!shows(&f, "Reconnect") && !shows(&f, "Test the network"));
        let focus = if removed {
            "launch-back"
        } else {
            "launch-pair"
        };
        assert_eq!(f.ctx.memory(|m| m.focused()), Some(Id::unique(focus)));
        let host = f.hosts.list[0].id;
        let commands = f.frame(tap_key(Key::Enter).to_vec());
        // An unpaired PC is paired from here; a removed one leaves only the way back.
        assert!(match commands.as_slice() {
            [] => removed,
            [Command::Pair(id)] => !removed && *id == host,
            _ => false,
        });
        assert!(f.no_dialog());
    }
}

#[test]
fn why_a_stream_ended_outlasts_a_late_notice_and_what_blocks_going_back() {
    for failure in [Failure::Stream, Failure::Start] {
        let (mut f, launch) = launching();
        f.connecting = None;
        let why = "The connection to the PC was lost.";
        f.l.connection_failed(launch, why.into(), None, failure);
        f.settle();
        f.hosts.list[0].record.server_certificate = None;
        f.settle();
        assert!(shows(&f, "Pair"), "{:?}", f.drawn);
        let both = f
            .drawn
            .iter()
            .any(|t| t.contains(why) && t.contains("Pair with this PC first"));
        assert_eq!(both, failure == Failure::Stream, "{:?}", f.drawn);
        // The notice of a controller, say, waits behind the end of a stream.
        f.l.notify(
            "Controller not connected",
            "Unplug it and plug it in again.",
        );
        f.settle();
        let stays = matches!(f.l.dialog, Dialog::ConnectFailed { .. });
        assert_eq!(stays, failure == Failure::Stream);
        f.press(Key::Escape);
        f.settle();
        assert_eq!(
            shows(&f, "Controller not connected"),
            stays,
            "{:?}",
            f.drawn
        );
    }
}

/// Changing the main settings would not help where the game or its PC has its own.
#[test]
fn stream_settings_opens_the_layer_that_decides() {
    let own = || serde_json::from_str::<crate::config::Overrides>(r#"{"hdr":true}"#).unwrap();
    for layer in ["main", "pc", "game"] {
        let (mut f, launch) = launching();
        f.connecting = None;
        let (host, app) = (launch.host_id, launch.app_id);
        let Apps::Loaded(apps) = &f.hosts.list[0].apps else {
            panic!("the PC's games are loaded");
        };
        let game = apps.iter().find(|a| a.id == app).unwrap().clone();
        let record = &mut f.hosts.list[0].record;
        if layer != "main" {
            record.settings = Some(own());
        }
        if layer == "game" {
            record.save_app_settings(&game.uuid, game.id, own());
        }
        let line = Some(settings_line((1920, 1080, 60, 20_000)));
        f.l.start_failed(launch, "HDR output unavailable", line);
        f.settle();
        let at = f
            .ctx
            .read_response(Id::unique("launch-settings"))
            .unwrap()
            .rect
            .center();
        f.click_at(at, egui::PointerButton::Primary);
        let expected = match layer {
            "main" => Screen::Settings,
            "pc" => Screen::HostSettings(host),
            _ => Screen::AppSettings(host),
        };
        assert_eq!(f.l.screen, expected, "{layer}");
        assert!(f.no_dialog());
    }
}

#[test]
fn a_decoder_blocker_points_to_stream_settings() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.start_failed(launch, "No video decoder on this device can play this stream. Choose another Video codec in Settings, then start the stream again.", None);
    f.settle();
    assert!(
        shows(&f, "Stream settings") && !shows(&f, "Test the network") && !shows(&f, "Try again")
    );
    assert!(f.frame(tap_key(Key::Enter).to_vec()).is_empty());
    assert_eq!(f.l.screen, Screen::Settings);
}

#[test]
fn a_failed_start_on_a_tv_offers_the_network_test() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.tv = true;
    f.l.start_failed(
        launch,
        "The PC did not answer.",
        Some(settings_line((1920, 1080, 60, 20_000))),
    );
    f.settle();
    assert!(shows(&f, "Try again") && shows(&f, "Stream settings"));
    let row = f.ctx.read_response(Id::unique("launch-test")).unwrap();
    let commands = f.click_at(row.rect.center(), egui::PointerButton::Primary);
    assert!(matches!(commands[..], [Command::TestConnection]));
}

#[test]
fn a_pending_port_check_is_neither_a_success_nor_a_second_request() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.start_failed(
        launch,
        "The PC did not answer.",
        Some(settings_line((1920, 1080, 60, 20_000))),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let Dialog::ConnectFailed { test, .. } = &mut f.l.dialog else {
        unreachable!()
    };
    *test = CardTest::Running(rx);
    f.settle();
    let row = f.ctx.read_response(Id::unique("launch-test")).unwrap();
    let clear =
        "This network lets streams out. If the stream still fails, check the firewall on the PC.";
    assert!(shows(&f, "Testing…") && !shows(&f, clear));
    assert!(
        f.click_at(row.rect.center(), egui::PointerButton::Primary)
            .is_empty()
    );
    tx.send(Outcome::Clear).unwrap();
    f.settle();
    assert!(shows(&f, clear) && !shows(&f, "Testing…"));
    let (_, rect, clip) = f.placed.iter().find(|(t, ..)| t == "Back").unwrap();
    assert!(
        clip.contains_rect(*rect),
        "a new detail must not push Back outside the card"
    );
}

#[test]
fn a_short_window_keeps_stop_visible_with_an_advisory_and_long_names() {
    let (mut f, mut launch) = interrupted();
    f.size = vec2(480.0, 320.0);
    f.l.settings.language = Language::German;
    launch.app = "A game with a very long edition and expansion title".repeat(2);
    launch.host = "A gaming computer with a very long name".repeat(2);
    launch.stage = "Verbindung wird wiederhergestellt · Versuch 2 von 5".into();
    launch.notice = Some("Steam Performance Overlay is off. ".repeat(10));
    f.connecting = Some(launch);
    f.settle();
    let cancel = f.ctx.read_response(Id::unique("launch-cancel")).unwrap();
    assert!(cancel.has_focus());
    assert!(
        f.ctx.content_rect().contains_rect(cancel.rect.expand(5.0)),
        "{:?}",
        cancel.rect
    );
}

#[test]
fn wheel_scrolling_can_reveal_the_whole_diagnostic_without_moving_focus() {
    let (mut f, launch) = launching();
    f.size = vec2(720.0, 480.0);
    f.l.settings.reduce_motion = ReduceMotion::Reduce;
    f.connecting = None;
    f.l.start_failed(launch, "The PC did not answer. ".repeat(120), None);
    f.settle();
    assert!(
        f.ctx
            .read_response(Id::unique("launch-retry"))
            .unwrap()
            .has_focus()
    );
    f.frame(vec![egui::Event::PointerMoved(pos2(360.0, 120.0))]);
    f.frame(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, 1000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    }]);
    for _ in 0..10 {
        f.settle();
    }
    let (_, rect, clip) = f
        .placed
        .iter()
        .find(|(t, ..)| t == "The stream could not start")
        .unwrap();
    assert!(
        clip.contains_rect(*rect),
        "the start of the message should stay on screen"
    );
    f.press(Key::Tab);
    let test = f.ctx.read_response(Id::unique("launch-test")).unwrap();
    assert!(test.has_focus() && f.ctx.content_rect().contains_rect(test.rect));
}

#[test]
fn the_actions_fit_small_windows_and_scroll_to_keyboard_focus() {
    let (mut f, launch) = launching();
    f.size = vec2(720.0, 480.0);
    f.l.settings.language = Language::German;
    f.l.settings.reduce_motion = ReduceMotion::Reduce;
    f.connecting = None;
    f.l.connection_failed(
        launch,
        "The PC did not answer. ".repeat(30),
        Some(settings_line((3840, 2160, 120, 45_000))),
        Failure::Reconnect,
    );
    for id in [
        "launch-retry",
        "launch-settings",
        "launch-test",
        "launch-back",
    ] {
        f.settle();
        let response = f.ctx.read_response(Id::unique(id)).expect(id);
        assert!(
            response.has_focus(),
            "{id} in {:?}",
            f.ctx.memory(|m| m.focused())
        );
        assert!(response.rect.height() >= 48.0);
        assert!(
            f.ctx.content_rect().contains_rect(response.rect),
            "{id}: {:?}",
            response.rect
        );
        f.press(Key::Tab);
    }
}

#[test]
#[ignore = "writes PNGs with NIGHTJAR_SHOTS"]
fn launch_scene_screenshots() {
    use crate::config::Theme;
    let dir = std::path::PathBuf::from(std::env::var_os("NIGHTJAR_SHOTS").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    for (name, width, height, scale, theme, language, failure) in [
        (
            "start",
            1280.,
            800.,
            1.,
            Theme::Dark,
            Language::English,
            false,
        ),
        (
            "start-tv-de",
            960.,
            540.,
            2.,
            Theme::Dark,
            Language::German,
            false,
        ),
        (
            "start-phone-de",
            390.,
            844.,
            2.,
            Theme::Dark,
            Language::German,
            false,
        ),
        (
            "start-phone-wide-de",
            844.,
            390.,
            2.,
            Theme::Light,
            Language::German,
            false,
        ),
        (
            "start-short-de",
            720.,
            300.,
            1.,
            Theme::Dark,
            Language::German,
            false,
        ),
        (
            "retry",
            1280.,
            720.,
            1.,
            Theme::Dark,
            Language::English,
            false,
        ),
        (
            "retry-de",
            720.,
            480.,
            1.,
            Theme::Light,
            Language::German,
            false,
        ),
        (
            "failed-de",
            1280.,
            720.,
            1.,
            Theme::Light,
            Language::German,
            true,
        ),
        (
            "failed-ja",
            720.,
            480.,
            1.,
            Theme::Oled,
            Language::Japanese,
            true,
        ),
        (
            "failed-4k",
            1920.,
            1080.,
            2.,
            Theme::Dark,
            Language::English,
            true,
        ),
        (
            "failed-hc",
            840.,
            480.,
            1.,
            Theme::Dark,
            Language::German,
            true,
        ),
        (
            "failed-small",
            390.,
            695.,
            1.,
            Theme::Dark,
            Language::English,
            true,
        ),
    ] {
        let (mut f, mut launch) = launching();
        f.size = vec2(width, height);
        f.native_ppp = scale;
        f.l.settings.ui_zoom = 100;
        f.l.settings.language = language;
        f.l.settings.theme = theme;
        f.l.settings.reduce_motion = ReduceMotion::Reduce;
        f.l.settings.high_contrast = name == "failed-hc";
        f.settle();
        if language == Language::Japanese {
            let Some(path) = std::env::var_os("NIGHTJAR_SHOTS_JA_FONT") else {
                continue;
            };
            let font = egui::FontData::from_owned(std::fs::read(path).unwrap());
            f.ctx
                .data_mut(|d| d.insert_temp(crate::theme::fonts_key(), crate::strings::Lang::Ja));
            f.ctx
                .set_fonts(crate::theme::definitions(crate::theme::SystemFonts {
                    regular: Some(font.clone()),
                    semibold: Some(font),
                    ..Default::default()
                }));
        }
        if failure {
            f.connecting = None;
            let (body, failure) = if matches!(name, "failed-de" | "failed-small") {
                // The longest body: a stream a firewall blocks, with the ports to allow.
                let body = format!(
                    "{}\n\n{}\nTCP 48010\nUDP 47998\nUDP 47999\nUDP 48000",
                    tr(
                        "The PC answered, but the stream could not connect to it. A firewall is probably blocking the stream."
                    ),
                    tr(
                        "Ports to allow in the PC’s firewall, and to forward on the router if you play over the internet:"
                    ),
                );
                (body, Failure::Stream)
            } else {
                let body = format!(
                    "{}\n\n{}",
                    tr("The PC did not answer in time."),
                    tr(
                        "Automatic reconnecting stopped. Your game was not quit; check the connection and try again."
                    )
                );
                (body, Failure::Reconnect)
            };
            f.l.connection_failed(
                launch,
                body,
                Some(settings_line((1920, 1080, 60, 20_000))),
                failure,
            );
            if let Dialog::ConnectFailed { test, .. } = &mut f.l.dialog {
                *test = CardTest::Done(Outcome::Clear);
            }
        } else {
            f.l.reconnecting = name.starts_with("retry");
            // The longest of the hints: the TV's with a controller.
            launch.hint = Some(
                "Hold BACK on the remote, or Start + Back on the controller, opens the Control Center."
                    .into(),
            );
            launch.stage = if f.l.reconnecting {
                trf(
                    "Reconnecting · attempt {} of {}",
                    &[&2, &nightjar_policy::recovery::MAX_ATTEMPTS],
                )
            } else {
                "Starting video".into()
            };
            f.connecting = Some(launch);
        }
        f.settle();
        f.settle();
        f.shoot(&dir, &format!("launch-{name}"));
    }
}
