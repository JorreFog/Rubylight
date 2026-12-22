//! The settings page as people use it: sections and their folds, search, reset to default and the
//! PC and game layers, driven through whole frames like the launcher's other tests.

use super::*;
use crate::config::FramePacing;
use crate::ui::settings::{simple_apply, simple_caps, simple_state};
use nightjar_policy::choices::LowerBitrate;
use nightjar_policy::presets::{self, Preset};
use nightjar_policy::simple_profile as simple;

/// Main settings at their defaults but `changed`, on a tall window where a section never scrolls,
/// with "More settings" chosen and Video open: the whole list of sections and the rows most of
/// these tests are about. `fresh_settings` is the page as a first visit finds it.
fn settings_with(changed: Settings) -> Frames {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    f.l.settings = changed;
    f.l.settings_view.rail_more = true;
    f.l.settings_view.section = "Video";
    f.l.go(Screen::Settings);
    f.settle();
    f
}

/// Main settings as a first visit finds them, at `width`.
fn fresh_settings(width: f32) -> Frames {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(width, 4000.0);
    f.l.go(Screen::Settings);
    f.settle();
    f
}

/// The entries of the list beside the rows (chips on a narrow window), top to bottom and left to
/// right: the sections, Profiles and "More settings". The page's own title is not one of them.
fn rail_entries(f: &Frames) -> Vec<&str> {
    let named = |t: &str| {
        SETTINGS_SECTIONS.contains(&t)
            || t == "Essentials"
            || t == "Profiles"
            || t == "More settings"
    };
    let small = f
        .placed
        .iter()
        .filter(|(t, ..)| named(t))
        .map(|p| p.1.height())
        .fold(f32::MAX, f32::min);
    // The title is the open section's name again, in the page title's size.
    let mut entries: Vec<(&str, Rect)> = f
        .placed
        .iter()
        .filter(|(t, r, _)| named(t) && r.height() < small * 1.3)
        .map(|(t, r, _)| (t.as_str(), *r))
        .collect();
    entries.sort_by(|a, b| {
        (a.1.top(), a.1.left())
            .partial_cmp(&(b.1.top(), b.1.left()))
            .unwrap()
    });
    entries.dedup_by(|a, b| a.0 == b.0);
    entries.into_iter().map(|e| e.0).collect()
}

const RAIL_SIMPLE: [&str; 7] = [
    "Essentials",
    "Recommended",
    "Controller",
    "Mouse & keyboard",
    "Audio",
    "App",
    "More settings",
];
/// The list unfolded at the defaults: Debug is listed only on request
/// (`debug_is_listed_on_request_or_while_a_debug_setting_is_changed`).
const RAIL_ALL: [&str; 12] = [
    "Essentials",
    "Recommended",
    "Controller",
    "Mouse & keyboard",
    "Audio",
    "App",
    "More settings",
    "Profiles",
    "Video",
    "Display & image",
    "Streaming",
    "Advanced",
];

/// A first visit opens Essentials and lists the four sections most people need;
/// More settings unfolds Profiles and the sections of detail under them, and folds them again.
#[test]
fn the_list_is_simple_first_and_more_settings_unfolds_the_rest() {
    for width in [1280.0, 800.0] {
        let mut f = fresh_settings(width);
        assert_eq!(f.l.settings_view.section, "Essentials", "at {width}");
        assert!(
            shows(&f, "Essentials") && shows(&f, "Applies to every PC and game unless overridden")
        );
        assert!(!shows(&f, "Manage profiles") && !shows(&f, "Stream smoothness"));
        assert_eq!(
            setting_keys(&f),
            [
                "width",
                "fps",
                "bitrate_kbps",
                "hdr",
                "lower_bitrate",
                "codec",
                "frame_pacing",
                "controllers",
                "audio"
            ]
        );
        assert_eq!(rail_entries(&f), RAIL_SIMPLE, "at {width}");
        click_text(&mut f, "More settings");
        assert_eq!(rail_entries(&f), RAIL_ALL, "at {width}");
        click_text(&mut f, "Display & image");
        assert!(
            f.l.settings_view.section == "Display & image" && !shows(&f, "Stream smoothness"),
            "{:?}",
            f.drawn
        );
        // Folding while a section behind the fold is open goes back to the first section: the list
        // never hides what the rows show.
        click_text(&mut f, "More settings");
        assert_eq!(rail_entries(&f), RAIL_SIMPLE, "at {width}");
        assert_eq!(f.l.settings_view.section, "Essentials", "at {width}");
    }
}

/// Changing a default uses the same stored setting as Video. Opening a PC or game edits a layer.
#[test]
fn essentials_keep_defaults_separate_from_pc_and_game_edits() {
    for game_scope in [false, true] {
        let mut f = Frames::with(
            record("Den PC", true, false),
            Reach::Online,
            Some(answer(true, 7)),
            vec![game(7)],
        );
        f.size = vec2(1280.0, 1200.0);
        f.l.go(Screen::Settings);
        f.settle();
        for _ in 0..2 {
            f.press(Key::ArrowDown);
        }
        let toggle = f
            .ctx
            .memory(|m| m.focused())
            .and_then(|id| f.ctx.read_response(id))
            .expect("bitrate switch");
        assert!(
            toggle.rect.height() >= 48.,
            "touch target {:?}",
            toggle.rect
        );
        f.press(Key::Enter);
        assert!(f.l.settings.bitrate_kbps > 0 && shows(&f, "Bitrate"));
        let defaults = f.l.settings.clone();
        click_text(&mut f, "Customize for one PC or game");
        assert!(shows(&f, "Overrides & profiles"));
        click_text(
            &mut f,
            if game_scope {
                "Game settings"
            } else {
                "PC settings"
            },
        );
        f.settle();
        let name = if game_scope {
            "Den PC · Game"
        } else {
            "Den PC"
        };
        let item = f
            .placed
            .iter()
            .filter(|(label, ..)| label == name)
            .map(|p| p.1)
            .max_by(|a, b| a.top().total_cmp(&b.top()))
            .expect("paired PC or game in the picker");
        f.click_at(item.center(), egui::PointerButton::Primary);
        f.settle();
        let pc = f.hosts.list[0].id;
        assert_eq!(
            f.l.screen,
            if game_scope {
                Screen::AppSettings(pc)
            } else {
                Screen::HostSettings(pc)
            }
        );
        assert!(shows(
            &f,
            "Only settings you change here override your defaults."
        ));
        assert!(f.l.edit_overrides.is_empty() && f.l.settings == defaults);
    }
}

/// More settings stays as the user left it across restarts, as on Android: choosing it saves the
/// choice and a launcher started from the saved settings opens with it unfolded. A section behind
/// the fold that a link or a search shows unfolds it for that visit and saves nothing.
#[test]
fn more_settings_is_remembered_but_a_link_or_search_unfold_is_not() {
    let mut f = fresh_settings(1280.0);
    let commands = click_text(&mut f, "More settings");
    assert!(
        f.l.settings.settings_more_open,
        "the choice is kept in settings.json"
    );
    assert!(
        commands.iter().any(|c| matches!(c, Command::SaveSettings)),
        "and saved"
    );
    let saved = serde_json::to_string(&f.l.settings).unwrap();
    let mut again = Frames::new(record("PC", true, false), Reach::Online);
    again.size = vec2(1280.0, 4000.0);
    again.l = launcher(false, false);
    again.l.settings = serde_json::from_str(&saved).unwrap();
    again.l.settings_view = crate::ui::settings::SettingsView::remembered(
        again.l.settings.settings_more_open,
        &again.l.settings.settings_more_sections,
    );
    again.l.go(Screen::Settings);
    again.settle();
    assert_eq!(
        rail_entries(&again),
        RAIL_ALL,
        "a new start opens with it unfolded"
    );
    assert!(
        Launcher::new(
            again.l.settings.clone(),
            Profiles::default(),
            crate::shortcuts::Shortcuts::default(),
            again.l.display
        )
        .settings_view
        .rail_more,
        "Launcher::new reads it"
    );
    // Folding it again is remembered too.
    click_text(&mut again, "More settings");
    assert!(!again.l.settings.settings_more_open);
    assert_eq!(rail_entries(&again), RAIL_SIMPLE);

    // A link to a section behind the fold, and a search: shown for the visit, nothing saved.
    let mut f = fresh_settings(1280.0);
    f.l.settings_view.section = "Streaming";
    let mut commands = f.settle();
    assert_eq!(rail_entries(&f), RAIL_ALL);
    f.l.settings_view.query = "bitrate".into();
    commands.extend(f.settle());
    f.l.settings_view.query.clear();
    commands.extend(f.settle());
    assert!(
        !f.l.settings.settings_more_open && !f.l.settings_view.rail_more,
        "an unfold for a visit is not the user's choice"
    );
    assert!(
        !commands.iter().any(|c| matches!(c, Command::SaveSettings)),
        "nothing is saved for it"
    );
    // Reset all leaves it as it is: it is no setting.
    let kept = Settings {
        settings_more_open: true,
        settings_more_sections: vec!["Video".into()],
        setup_card_host: Some(7),
        setup_card_seen: true,
        control_center_opened: true,
        fps: 120,
        ..Settings::default()
    };
    let reset = crate::ui::settings::reset_to_defaults(&kept);
    assert_eq!(
        (
            reset.fps,
            reset.settings_more_open,
            reset.settings_more_sections,
            reset.setup_card_host,
            reset.setup_card_seen
        ),
        (
            Settings::default().fps,
            true,
            vec!["Video".into()],
            Some(7),
            true
        )
    );
    assert!(reset.control_center_opened);
}

#[test]
fn per_section_more_fold_is_remembered_and_customized_folded_rows_stay_visible() {
    let mut f = fresh_settings(1280.0);
    f.l.settings_view.section = "Video";
    f.settle();
    // With default settings, folded Video rows sit behind "More Video settings".
    assert!(
        !shows(&f, "Frame Warp"),
        "default folded row starts hidden behind More Video settings"
    );
    let more_label = fold_words(&f).expect("More Video settings fold row");
    assert!(
        more_label.starts_with("More Video settings"),
        "{more_label}"
    );
    let commands = click_text(&mut f, &more_label);
    assert!(
        f.l.settings
            .settings_more_sections
            .iter()
            .any(|s| s == "Video"),
        "expanded section fold is recorded in settings_more_sections"
    );
    assert!(
        commands.iter().any(|c| matches!(c, Command::SaveSettings)),
        "toggling a section fold saves settings"
    );
    assert!(shows(&f, "Frame Warp"));

    // A fresh launcher restored from saved settings opens Video with its fold already expanded.
    let saved = serde_json::to_string(&f.l.settings).unwrap();
    let restored: Settings = serde_json::from_str(&saved).unwrap();
    let mut again = Frames::new(record("PC", true, false), Reach::Online);
    again.size = vec2(1280.0, 4000.0);
    again.l = Launcher::new(
        restored,
        Profiles::default(),
        crate::shortcuts::Shortcuts::default(),
        again.l.display,
    );
    again.l.go(Screen::Settings);
    again.l.settings_view.section = "Video";
    again.settle();
    assert!(
        shows(&again, "Frame Warp"),
        "remembered section fold stays open across restarts"
    );

    // Even with the section fold closed, a customized folded setting stays surfaced (#422).
    let mut custom = fresh_settings(1280.0);
    custom.l.settings.frame_warp = true;
    custom.l.settings_view.section = "Video";
    custom.settle();
    assert!(
        !custom.l.settings_view.more[1],
        "Video section fold remains closed"
    );
    assert!(
        shows(&custom, "Frame Warp"),
        "customized folded row stays surfaced outside More Video settings"
    );
    assert!(
        !shows(&custom, "Native hardware decoders"),
        "uncustomized folded rows remain behind More Video settings"
    );

    // Customized MCP rows in Advanced stay surfaced above the fold while uncustomized MCP rows
    // remain behind "More Advanced settings" when Advanced has structural main rows (#422).
    let mut adv = fresh_settings(1280.0);
    adv.l.settings.mcp_computer_use_enabled = true;
    adv.l.settings.mcp_require_session_approval = false;
    adv.l.settings_view.section = "Advanced";
    adv.settle();
    assert!(
        shows(&adv, "Enable MCP computer use") && shows(&adv, "Require session approval"),
        "customized rows in Advanced stay surfaced: {:?}",
        adv.drawn
    );
    if let Some(more_adv) = fold_words(&adv) {
        assert!(more_adv.starts_with("More Advanced settings"), "{more_adv}");
        click_text(&mut adv, &more_adv);
        assert!(
            shows(&adv, "Human takeover cooldown") && shows(&adv, "Max agent actions per second"),
            "expanding More Advanced settings reveals the remaining default rows: {:?}",
            adv.drawn
        );
    } else {
        assert!(
            shows(&adv, "Human takeover cooldown") && shows(&adv, "Max agent actions per second"),
            "when Advanced has no structural main rows, later defaults remain visible: {:?}",
            adv.drawn
        );
    }
}

/// Nothing is out of reach behind the fold: a section opened from elsewhere shows with its entry,
/// a search lists every section with its count, and a controller walks into the fold.
#[test]
fn a_section_behind_more_settings_shows_with_its_entry() {
    let mut f = fresh_settings(1280.0);
    f.l.settings_view.section = "Streaming";
    f.settle();
    assert_eq!(rail_entries(&f), RAIL_ALL);
    let mut f = fresh_settings(1280.0);
    f.l.settings_view.query = "bitrate".into();
    f.settle();
    let listed = rail_entries(&f);
    assert!(
        listed.contains(&"Video") && !listed.contains(&"More settings"),
        "a search looks in every section: {listed:?}"
    );
    f.l.settings_view.query.clear();
    f.settle();
    assert_eq!(
        rail_entries(&f),
        RAIL_SIMPLE,
        "the search over, the list is as it was"
    );
    // The D-pad: from the rows left to the list, down to More settings, A unfolds it, down again
    // reaches Profiles.
    let mut f = fresh_settings(1280.0);
    f.press(Key::ArrowLeft);
    assert!(
        focus_to(&mut f, Key::ArrowDown, "More settings"),
        "Down reaches More settings"
    );
    f.press(Key::Enter);
    assert_eq!(rail_entries(&f), RAIL_ALL);
    assert!(
        focus_to(&mut f, Key::ArrowDown, "Profiles"),
        "Down walks into what it unfolded"
    );
}

/// A PC's settings open on Video; the main settings, opened after them, are simple again.
#[test]
fn a_pcs_settings_do_not_unfold_the_main_list() {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    let id = f.hosts.list[0].id;
    f.l.open_host_settings(id, &f.hosts.list[0]);
    f.settle();
    assert_eq!(f.l.settings_view.section, "Video");
    f.l.go(Screen::Settings);
    f.settle();
    assert_eq!(f.l.settings_view.section, "Essentials");
    assert_eq!(rail_entries(&f), RAIL_SIMPLE);
    // The fold stays open but a new visit goes back to the defaults.
    click_text(&mut f, "More settings");
    click_text(&mut f, "Video");
    f.l.go(Screen::Home);
    f.settle();
    f.l.go(Screen::Settings);
    f.settle();
    assert_eq!(f.l.settings_view.section, "Essentials");
    assert_eq!(rail_entries(&f), RAIL_ALL);
}

/// A PC's, game's or profile's settings are the detail already: every section they have, no fold.
#[test]
fn a_pcs_settings_list_every_section_without_a_fold() {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    let id = f.hosts.list[0].id;
    f.l.open_host_settings(id, &f.hosts.list[0]);
    f.settle();
    // Debug by the same rule as Settings (`a_pcs_settings_list_debug_by_the_same_rule`); Advanced only holds app-global keys.
    assert_eq!(
        rail_entries(&f),
        [
            "Video",
            "Display & image",
            "Controller",
            "Mouse & keyboard",
            "Audio",
            "Streaming"
        ]
    );
}

/// Opens every section's fold, as its "More … settings" row does.
fn open_folds(f: &mut Frames) {
    f.l.settings_view.more = [true; crate::ui::settings::SECTION_COUNT];
    f.settle();
}

/// An open section's rows stay in the card under its main rows, and the fold row is its last line:
/// "Fewer … settings" sits under every row it opened.
#[test]
fn an_open_sections_fold_row_is_its_last_line() {
    let mut f = settings_with(Settings::default());
    open_folds(&mut f);
    let words = fold_words(&f).expect("Video has a fold");
    assert!(words.starts_with("Fewer "), "{words}");
    let fold = f
        .placed
        .iter()
        .find(|(t, ..)| *t == words)
        .map(|p| p.1)
        .unwrap();
    let below: Vec<&String> = f
        .placed
        .iter()
        .filter(|(t, r, _)| {
            *t != words && (r.left() - fold.left()).abs() < 30.0 && r.top() > fold.bottom()
        })
        .map(|p| &p.0)
        .collect();
    assert!(
        below.is_empty(),
        "nothing of the section under its fold row: {below:?}"
    );
    assert!(
        f.l.settings_view.drawn.iter().any(|(_, folded)| *folded),
        "the opened rows are drawn"
    );
}

/// The open section's fold row as the last frame wrote it, if it has one.
fn fold_words(f: &Frames) -> Option<String> {
    f.drawn
        .iter()
        .find(|t| {
            (t.starts_with("More ") || t.starts_with("Fewer "))
                && t.contains(" settings")
                && *t != "More settings"
        })
        .cloned()
}

/// The rows the last frame drew that hold a setting, by their first key (action rows left out).
fn setting_keys(f: &Frames) -> Vec<&'static str> {
    f.l.settings_view
        .drawn
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| !ACTION_ROWS.contains(key))
        .collect()
}

/// The words right of the row labelled `label`: its control's, and nothing of another row.
/// The words drawn to the right of the setting row labelled `label` (its control value / Reset).
/// Picks the last matching label that carries controls to its right so visual preview chips above
/// the rows (such as `HDR`) do not shadow the setting row underneath.
fn row_words<'f>(f: &'f Frames, label: &str) -> Vec<&'f str> {
    let words_for = |at: Rect| -> Vec<&'f str> {
        f.placed
            .iter()
            .filter(|(t, r, _)| {
                t != label && r.left() > at.right() && (r.center().y - at.center().y).abs() < 24.0
            })
            .map(|(t, ..)| t.as_str())
            .collect()
    };
    let matches: Vec<Rect> = f
        .placed
        .iter()
        .filter(|(t, ..)| t == label)
        .map(|(_, r, _)| *r)
        .collect();
    assert!(!matches.is_empty(), "{label} is not drawn: {:?}", f.drawn);
    matches
        .iter()
        .rev()
        .map(|&at| words_for(at))
        .find(|w| !w.is_empty())
        .unwrap_or_default()
}

/// Clicks `text` in the row labelled `label`: its value, which opens its list.
fn click_value(f: &mut Frames, label: &str, text: &str) -> Vec<Command> {
    let rows: Vec<Rect> = f
        .placed
        .iter()
        .filter(|(t, ..)| t == label)
        .map(|(_, r, _)| *r)
        .collect();
    assert!(!rows.is_empty(), "{label} is not drawn: {:?}", f.drawn);
    let at = rows
        .iter()
        .rev()
        .find_map(|row| {
            f.placed
                .iter()
                .find(|(t, r, _)| {
                    t == text
                        && r.left() > row.right()
                        && (r.center().y - row.center().y).abs() < 24.0
                })
                .map(|(_, r, _)| r.center())
        })
        .unwrap_or_else(|| panic!("{text:?} is not in {label}: {:?}", row_words(f, label)));
    f.click_at(at, egui::PointerButton::Primary)
}

/// Clicks the last `text` drawn: an open list's entry rather than a row's value.
fn click_last(f: &mut Frames, text: &str) -> Vec<Command> {
    let at = f
        .placed
        .iter()
        .rev()
        .find(|(t, ..)| t == text)
        .unwrap_or_else(|| panic!("{text:?} is not drawn: {:?}", f.drawn))
        .1
        .center();
    f.click_at(at, egui::PointerButton::Primary)
}

/// Presses `key` until focus lands on the widget drawn with `text`. False when it never does.
fn focus_to(f: &mut Frames, key: Key, text: &str) -> bool {
    for _ in 0..16 {
        f.press(key);
        let focused = f
            .ctx
            .memory(|m| m.focused())
            .and_then(|id| f.ctx.read_response(id))
            .map(|r| r.rect);
        let at = f
            .placed
            .iter()
            .find(|(t, ..)| t == text)
            .map(|p| p.1.center());
        if focused.zip(at).is_some_and(|(r, at)| r.contains(at)) {
            return true;
        }
    }
    false
}

#[test]
fn the_d_pad_scrolls_each_row_it_reaches_into_view() {
    // The main settings and a PC's own, on a window too short for a section. Video, the first, is
    // short at its defaults (its developer rows sit in Debug, its dependent rows hide), so its fold
    // is open and Automatic quality shows the two rows that follow it.
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 600.0);
    f.l.settings = Settings {
        adaptive_quality: crate::config::QualityMode::Motion,
        ..Settings::default()
    };
    f.l.settings_view.more = [true; crate::ui::settings::SECTION_COUNT];
    let id = f.hosts.list[0].id;
    for page in [Screen::Settings, Screen::HostSettings(id)] {
        if page == Screen::Settings {
            f.l.go(page)
        } else {
            f.l.open_host_settings(id, &f.hosts.list[0])
        }
        // Video is behind More settings on the main settings; a PC's own open on it.
        (f.l.settings_view.rail_more, f.l.settings_view.section) = (true, "Video");
        f.settle();
        let first = f
            .ctx
            .memory(|m| m.focused())
            .expect("the first row has focus");
        let top = f.ctx.read_response(first).expect("laid out").rect.top();
        let mut reached = std::collections::HashSet::new();
        for _ in 0..24 {
            f.press(Key::ArrowDown);
            // The scroll animates.
            f.settle();
            f.settle();
            let focused = f.ctx.memory(|m| m.focused()).expect("a row has focus");
            reached.insert(focused);
            let rect = f.ctx.read_response(focused).expect("laid out").rect;
            assert!(
                rect.top() >= 0.0 && rect.bottom() <= f.size.y,
                "{page:?}: the focused row {rect:?} is in the window"
            );
        }
        let moved = top - f.ctx.read_response(first).expect("laid out").rect.top();
        assert!(
            reached.len() > 6 && moved > 100.0,
            "{page:?}: Down went past the window's edge and the page scrolled ({} rows, {moved})",
            reached.len()
        );
    }
}

#[test]
fn the_search_finds_rows_in_every_section_and_says_when_nothing_matches() {
    let mut f = settings_with(Settings {
        microphone: true,
        ..Settings::default()
    });
    f.l.settings_view.query = "microphone".into();
    f.settle();
    // Rows behind a closed fold too.
    for text in [
        "Results for “microphone”",
        "Audio",
        "Microphone forwarding",
        "Echo cancellation",
        "Microphone gain",
        "Controller",
        "USB DualSense audio and haptics",
    ] {
        assert!(shows(&f, text), "{text} is found: {:?}", f.drawn);
    }
    assert!(
        !shows(&f, "Resolution") && !shows(&f, "Audio channels"),
        "rows without the word hide: {:?}",
        f.drawn
    );
    assert_eq!(fold_words(&f), None, "a search draws no fold");
    // A section's name finds its rows; every word must match somewhere.
    f.l.settings_view.query = "audio channels".into();
    f.settle();
    assert!(
        shows(&f, "Audio channels") && !shows(&f, "Microphone forwarding"),
        "{:?}",
        f.drawn
    );
    f.l.settings_view.query = "zzzz".into();
    f.settle();
    assert!(
        shows(&f, "No settings match “zzzz”") && !shows(&f, "Audio channels"),
        "{:?}",
        f.drawn
    );
    click_text(&mut f, "Clear search");
    assert!(
        f.l.settings_view.query.is_empty() && shows(&f, "Resolution"),
        "Clear search goes back to the section: {:?}",
        f.drawn
    );
}

/// The Ctrl+F hint shows only where the empty field's placeholder leaves it room, in every language.
#[test]
fn the_ctrl_f_hint_never_covers_the_search_placeholder() {
    let mut f = settings_with(Settings::default());
    for language in crate::config::Language::ALL
        .into_iter()
        .filter(|l| *l != crate::config::Language::System)
    {
        f.l.settings.language = language;
        for width in [640.0, 800.0, 1024.0, 1280.0] {
            f.size = vec2(width, 4000.0);
            f.settle();
            let at = |text: &str| {
                f.placed
                    .iter()
                    .find(|(t, ..)| t == text)
                    .map(|(_, r, _)| *r)
            };
            let hint = at(tr("Search settings")).unwrap_or_else(|| {
                panic!("{language:?} at {width}: no placeholder in {:?}", f.drawn)
            });
            if let Some(key) = at(tr("Ctrl+F")) {
                assert!(
                    hint.right() + 8.0 <= key.left(),
                    "{language:?} at {width}: the placeholder {hint:?} runs into Ctrl+F {key:?}"
                );
            }
        }
    }
}

#[test]
fn ctrl_f_reaches_the_search_and_escape_leaves_it_before_the_page() {
    let mut f = settings_with(Settings::default());
    f.press_with(Key::F, egui::Modifiers::COMMAND);
    assert_eq!(
        f.ctx.memory(|m| m.focused()),
        Some(Id::unique("settings-search")),
        "Ctrl+F focuses the search"
    );
    f.frame(vec![egui::Event::Text("hdr".into())]);
    f.settle();
    assert_eq!(f.l.settings_view.query, "hdr");
    assert!(
        shows(&f, "HDR") && !shows(&f, "Resolution"),
        "{:?}",
        f.drawn
    );
    // Escape leaves the field, then clears the search, then leaves the page.
    let commands = f.press(Key::Escape);
    assert!(
        f.l.screen == Screen::Settings && commands.is_empty() && f.l.settings_view.query == "hdr",
        "{}",
        commands.len()
    );
    let commands = f.press(Key::Escape);
    assert!(
        f.l.screen == Screen::Settings && commands.is_empty() && f.l.settings_view.query.is_empty(),
        "{}",
        commands.len()
    );
    let commands = f.press(Key::Escape);
    assert!(
        commands.iter().any(|c| matches!(c, Command::SaveSettings)),
        "then Escape leaves"
    );
}

#[test]
fn a_section_opens_from_its_entry_by_mouse_and_by_controller() {
    let mut f = settings_with(Settings::default());
    assert!(shows(&f, "Resolution") && !shows(&f, "Audio channels"));
    click_text(&mut f, "Audio");
    assert!(
        shows(&f, "Audio channels") && !shows(&f, "Resolution"),
        "{:?}",
        f.drawn
    );
    // The D-pad: from the rows left to the list, down to Streaming, A opens it.
    f.l.go(Screen::Settings);
    f.l.settings_view.section = "Video";
    f.settle();
    f.press(Key::ArrowLeft);
    let focused = f
        .ctx
        .memory(|m| m.focused())
        .and_then(|id| f.ctx.read_response(id))
        .map(|r| r.rect);
    let rows = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Resolution")
        .expect("the first row")
        .1;
    assert!(
        focused.is_some_and(|r| r.right() < rows.left()),
        "Left reaches the search or the list: {focused:?}"
    );
    assert!(
        focus_to(&mut f, Key::ArrowDown, "Streaming"),
        "Down walks the list"
    );
    f.press(Key::Enter);
    assert!(
        shows(&f, "Performance overlay") && !shows(&f, "Resolution"),
        "{:?}",
        f.drawn
    );
    // Opening a section during a search ends the search.
    f.l.settings_view.query = "bitrate".into();
    f.settle();
    click_text(&mut f, "Audio");
    assert!(
        f.l.settings_view.query.is_empty() && shows(&f, "Audio channels"),
        "{:?}",
        f.drawn
    );
}

/// Each section shows its main rows (Android's `settings_tiers.xml`), then one row that says how
/// many more it holds and opens them; it closes them again. A search finds folded rows anyway.
#[test]
fn a_sections_fold_counts_its_rows_and_opens_and_closes() {
    let mut f = settings_with(Settings::default());
    let video = SETTINGS_SECTIONS
        .iter()
        .position(|s| *s == "Video")
        .unwrap();
    assert_eq!(
        f.l.settings_view.more,
        [false; crate::ui::settings::SECTION_COUNT]
    );
    assert!(
        f.l.settings_view.drawn.iter().all(|(_, folded)| !folded),
        "only main rows: {:?}",
        f.l.settings_view.drawn
    );
    assert!(!shows(&f, "4:4:4 full color"), "{:?}", f.drawn);
    let more = fold_words(&f).expect("Video has a fold");
    click_text(&mut f, &more);
    assert!(
        f.l.settings_view.more[video]
            && shows(&f, "Fewer Video settings")
            && shows(&f, "4:4:4 full color"),
        "{:?}",
        f.drawn
    );
    let drawn = f.l.settings_view.drawn.clone();
    let folded = drawn.iter().filter(|(_, folded)| *folded).count();
    assert_eq!(
        more,
        format!("More Video settings ({folded})"),
        "the count is the rows it opens: {drawn:?}"
    );
    let first = drawn
        .iter()
        .position(|(_, folded)| *folded)
        .expect("a folded row");
    assert!(
        drawn[first..].iter().all(|(_, folded)| *folded),
        "the main rows come first: {drawn:?}"
    );
    // A fold is the section's own: Audio's stays closed.
    click_text(&mut f, "Audio");
    assert!(
        shows(&f, "Audio channels")
            && !shows(&f, "Mute audio")
            && fold_words(&f).is_some_and(|w| w.starts_with("More Audio settings")),
        "{:?}",
        f.drawn
    );
    click_text(&mut f, "Video");
    click_text(&mut f, "Fewer Video settings");
    assert!(
        !f.l.settings_view.more[video] && !shows(&f, "4:4:4 full color"),
        "{:?}",
        f.drawn
    );
    // The search finds a folded row, and draws no fold.
    f.l.settings_view.query = "colored text".into();
    f.settle();
    assert!(
        shows(&f, "4:4:4 full color") && fold_words(&f).is_none(),
        "{:?}",
        f.drawn
    );
}

/// A row shows its label and value; its one-line hint comes while the pointer is over it or focus
/// is in it, without moving the rows below.
#[test]
fn a_rows_hint_shows_on_hover_and_focus_only() {
    let mut f = settings_with(Settings::default());
    let (size_hint, rate_hint) = (
        "Video resolution sent by the PC. Higher looks sharper but needs more bandwidth and decoding power.",
        "Stream frame rate (FPS). Higher looks smoother but needs more bandwidth and decoding power.",
    );
    // Resolution has focus on arrival.
    assert!(
        shows(&f, size_hint) && !shows(&f, rate_hint),
        "{:?}",
        f.drawn
    );
    let y = |f: &Frames, text: &str| {
        f.placed
            .iter()
            .find(|(t, ..)| t == text)
            .unwrap_or_else(|| panic!("{text}"))
            .1
            .top()
    };
    let below = y(&f, "HDR");
    let rate = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Frame rate")
        .expect("the row")
        .1;
    f.frame(vec![egui::Event::PointerMoved(rate.center())]);
    f.settle();
    assert!(shows(&f, rate_hint), "{:?}", f.drawn);
    assert!(y(&f, "HDR") >= below - 0.5, "the rows below never move up");
    // Under the pointer no row changes size, however narrow the room: the hint keeps one line,
    // cut (its whole text is the tooltip), and the rows below stay where they are.
    f.size = vec2(740.0, 4000.0);
    f.settle();
    let below = y(&f, "HDR");
    let rate = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Frame rate")
        .expect("the row")
        .1;
    f.frame(vec![egui::Event::PointerMoved(rate.center())]);
    f.settle();
    let hint = f
        .placed
        .iter()
        .find(|(t, ..)| t == rate_hint)
        .expect("the hint")
        .1;
    assert!(hint.height() < 24.0, "one line: {hint:?}");
    assert!(hint_elided(&f, rate_hint), "cut under a pointer");
    assert!(
        (y(&f, "HDR") - below).abs() < 0.5,
        "no row moves under the pointer"
    );
}

/// Whether the galley of `text` the last frame drew was cut short with "…".
fn hint_elided(f: &Frames, text: &str) -> bool {
    fn walk(shape: &egui::Shape, text: &str, out: &mut Option<bool>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, text, out)),
            egui::Shape::Text(t) if t.galley.job.text == text => *out = Some(t.galley.elided),
            _ => {}
        }
    }
    let mut out = None;
    f.shapes.iter().for_each(|c| walk(&c.shape, text, &mut out));
    out.unwrap_or_else(|| panic!("{text} is not drawn"))
}

/// At 1280 x 800, as the screenshots were taken, the focused Resolution row shows its whole hint,
/// the "when to change it" clause included.
#[test]
fn the_focused_rows_hint_is_drawn_whole_at_1280_by_800() {
    let mut f = settings_with(Settings::default());
    // Keys in the hand: under a pointer the row keeps its size and the hint one line.
    f.l.input_source = crate::input_source::InputSource::Keyboard;
    f.size = vec2(1280.0, 800.0);
    f.settle();
    let size_hint = "Video resolution sent by the PC. Higher looks sharper but needs more bandwidth and decoding power.";
    assert!(
        shows(&f, size_hint),
        "Resolution has focus on arrival: {:?}",
        f.drawn
    );
    assert!(!hint_elided(&f, size_hint));
    let hint = f.placed.iter().find(|(t, ..)| t == size_hint).unwrap().1;
    let label = f.placed.iter().find(|(t, ..)| t == "Resolution").unwrap().1;
    assert!(
        hint.top() >= label.bottom() - 0.5,
        "under the label: {hint:?} {label:?}"
    );
}

#[test]
fn a_changed_row_offers_its_default_back() {
    let mut f = settings_with(Settings {
        fps: 120,
        ..Settings::default()
    });
    let resets: Vec<_> = f.placed.iter().filter(|(t, ..)| t == "Reset").collect();
    assert_eq!(
        resets.len(),
        1,
        "only the changed row has a Reset: {:?}",
        f.drawn
    );
    click_text(&mut f, "Reset");
    assert_eq!(f.l.settings.fps, Settings::default().fps);
    assert!(!shows(&f, "Reset") && f.l.settings_dirty, "{:?}", f.drawn);
}

#[test]
fn keyboard_space_accepts_a_choice_and_returns_to_the_row() {
    let mut f = settings_with(Settings {
        fps: 120,
        ..Settings::default()
    });
    f.l.input_source = crate::input_source::InputSource::Keyboard;
    f.press(Key::ArrowDown);
    assert!(focus_shows(&f, "120 fps"));
    for key in [Key::Space, Key::ArrowDown, Key::ArrowDown, Key::Space] {
        f.press(key);
    }
    assert_eq!(f.l.settings.fps, 60);
    assert!(!egui::Popup::is_any_open(&f.ctx));
    assert!(focus_shows(&f, "60 fps"));
}

#[test]
fn keyboard_reset_returns_to_the_value_when_reset_disappears() {
    let mut f = settings_with(Settings {
        fps: 120,
        ..Settings::default()
    });
    f.l.input_source = crate::input_source::InputSource::Keyboard;
    f.press(Key::ArrowDown);
    assert!(focus_shows(&f, "120 fps"));
    let value = f.ctx.memory(|m| m.focused());
    f.press(Key::ArrowLeft);
    assert!(focus_shows(&f, "Reset"));
    f.press(Key::Enter);
    assert_eq!(f.l.settings.fps, Settings::default().fps);
    assert!(!shows(&f, "Reset"));
    assert_eq!(f.ctx.memory(|m| m.focused()), value);
}

#[test]
fn keyboard_cancel_keeps_the_reset_result_and_its_focus() {
    let mut f = settings_with(Settings {
        fps: 120,
        ..Settings::default()
    });
    f.l.input_source = crate::input_source::InputSource::Keyboard;
    f.press_with(Key::F, egui::Modifiers::COMMAND);
    f.frame(vec![egui::Event::Text("reset all settings".into())]);
    f.settle();
    f.press(Key::Escape);
    assert!(focus_shows(&f, "Reset all…"), "{:?}", f.drawn);
    for cancel in [Key::Enter, Key::Escape] {
        f.press(Key::Enter);
        assert!(focus_shows(&f, "Cancel"), "{:?}", f.drawn);
        f.press(cancel);
        assert_eq!(f.l.settings.fps, 120);
        assert_eq!(f.l.settings_view.query, "reset all settings");
        assert!(focus_shows(&f, "Reset all…"));
    }
}

#[test]
fn reset_all_asks_first_and_keeps_the_language() {
    let mut f = settings_with(Settings {
        fps: 120,
        hdr: true,
        language: Language::English,
        ..Settings::default()
    });
    click_text(&mut f, "App");
    let more = fold_words(&f).expect("App has a fold");
    click_text(&mut f, &more);
    click_text(&mut f, "Reset all…");
    assert!(
        shows(&f, "Reset all settings?") && shows(&f, "Cancel"),
        "{:?}",
        f.drawn
    );
    // The question says what stays.
    assert!(
        shows(
            &f,
            "Every setting on this page goes back to its default. Your language, PCs, games, profiles, PIN lock, controller buttons, shortcuts and anything not on this page stay as they are. This can’t be undone."
        ),
        "{:?}",
        f.drawn
    );
    click_text(&mut f, "Cancel");
    assert!(
        f.l.settings.fps == 120 && shows(&f, "Reset all…"),
        "Cancel changes nothing"
    );
    click_text(&mut f, "Reset all…");
    click_text(&mut f, "Reset all");
    assert_eq!(
        (f.l.settings.fps, f.l.settings.hdr, f.l.settings.language),
        (0, false, Language::English)
    );
    assert!(
        f.l.settings_dirty && shows(&f, "Reset all…"),
        "{:?}",
        f.drawn
    );
}

#[test]
fn a_pcs_row_says_whether_it_follows_the_main_settings_or_its_own() {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    f.hosts.list[0].record.settings = Some(serde_json::from_str(r#"{"fps":120}"#).unwrap());
    let id = f.hosts.list[0].id;
    f.l.open_host_settings(id, &f.hosts.list[0]);
    f.settle();
    let main_fps = value_text(
        "fps",
        &f.l.inherited_settings,
        &f.l.display,
        crate::glyphs::Style::Xbox,
    );
    for text in [
        "1 setting is set here.",
        "Only settings you change here override your defaults.",
        "From main settings",
        "For this PC",
        &format!("Otherwise {main_fps}"),
        "Reset",
    ] {
        assert!(shows(&f, text), "{text}: {:?}", f.drawn);
    }
    // Resetting Frame rate gives the row back to the main settings without leaving the PC scope.
    click_value(&mut f, "Frame rate", "Reset");
    assert!(
        f.l.edit_overrides.is_empty()
            && shows(&f, "Using main settings")
            && shows(&f, "Only settings you change here override your defaults.")
            && !shows(&f, "Reset overrides"),
        "{:?}",
        f.drawn
    );
    assert_eq!(
        f.l.screen,
        Screen::HostSettings(id),
        "restoring keeps PC scope"
    );
    // A PC's settings have no App section and no Profiles.
    assert!(!shows(&f, "App") && !shows(&f, "Profiles"), "{:?}", f.drawn);
}

/// A search set from code (or typed) after scrolling a long section shows its heading, not the
/// section's old scroll position.
#[test]
fn a_new_search_shows_its_results_from_the_top() {
    let mut f = settings_with(Settings::default());
    f.size = vec2(1280.0, 720.0);
    f.l.settings_view.section = "Mouse & keyboard";
    open_folds(&mut f);
    f.scroll_to_end();
    let seen = |f: &Frames, text: &str| {
        f.placed
            .iter()
            .find(|(t, ..)| t == text)
            .is_some_and(|(_, r, clip)| r.top() >= clip.top())
    };
    assert!(
        !seen(&f, "Mouse mode"),
        "the section scrolled: {:?}",
        f.drawn
    );
    f.l.settings_view.query = "bitrate".into();
    f.settle();
    assert!(
        seen(&f, "Results for “bitrate”"),
        "the results start at the top: {:?}",
        f.placed.iter().find(|(t, ..)| t.starts_with("Results"))
    );
}

/// While searching, a section without matches shows no count, and its entry still opens it.
#[test]
fn a_section_without_matches_shows_no_count_and_opens_from_its_entry() {
    let mut f = settings_with(Settings::default());
    f.l.settings_view.query = "bitrate".into();
    f.settle();
    let found = f.l.settings_view.found;
    assert!(
        found.contains(&0) && found.iter().any(|&n| n > 0),
        "{found:?}"
    );
    let rows_left = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Results for “bitrate”")
        .expect("the results")
        .1
        .left();
    let counts: Vec<&str> = f
        .placed
        .iter()
        .filter(|(t, r, _)| r.right() < rows_left && t.parse::<usize>().is_ok())
        .map(|(t, ..)| t.as_str())
        .collect();
    let expected: Vec<String> = found
        .iter()
        .filter(|&&n| n > 0)
        .map(usize::to_string)
        .collect();
    assert_eq!(
        counts, expected,
        "only the sections with matches show a count"
    );
    click_text(&mut f, "Display & image");
    assert!(
        f.l.settings_view.query.is_empty() && f.l.settings_view.section == "Display & image",
        "{:?}",
        f.l.settings_view.query
    );
    assert!(
        shows(&f, "Video scaling") && !shows(&f, "Automatic bitrate"),
        "{:?}",
        f.drawn
    );
}

/// Profiles sit above the sections, a page of their own as on Android; a PC's settings have none.
#[test]
fn profiles_sit_above_the_sections_and_open_their_page() {
    let mut f = settings_with(Settings::default());
    // Above the sections of detail, under More settings.
    assert_eq!(
        rail_entries(&f)[6..9],
        ["More settings", "Profiles", "Video"],
        "{:?}",
        f.drawn
    );
    let commands = click_text(&mut f, "Profiles");
    assert_eq!(f.l.screen, Screen::Profiles);
    assert!(
        commands.iter().any(|c| matches!(c, Command::SaveSettings)),
        "{} commands",
        commands.len()
    );
    // A narrow window has its chip first.
    f.l.go(Screen::Settings);
    f.size = vec2(800.0, 4000.0);
    f.settle();
    assert_eq!(rail_entries(&f), RAIL_ALL, "{:?}", f.drawn);
}

/// Editing a setting on a PC's page captures an override immediately, marks it "For this PC",
/// exposes a screen-reader-labeled Reset button, and clicking Reset restores the inherited value.
#[test]
fn a_pcs_row_captures_on_edit_and_resets_with_a_named_button() {
    use egui::accesskit::Role;
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    f.ctx.enable_accesskit();
    let id = f.hosts.list[0].id;
    f.l.open_host_settings(id, &f.hosts.list[0]);
    f.settle();
    assert!(
        shows(&f, "Using main settings") && !shows(&f, "Reset"),
        "{:?}",
        f.drawn
    );
    click_value(&mut f, "Frame rate", "Display (60 Hz)");
    click_last(&mut f, "120 fps");
    f.settle();
    assert!(
        f.l.edit_overrides.has(&["fps"]),
        "editing Frame rate captures it for this PC"
    );
    assert!(
        shows(&f, "For this PC") && shows(&f, "Otherwise Display (60 Hz)"),
        "{:?}",
        f.drawn
    );
    let reset_bounds = f
        .access
        .as_ref()
        .expect("AccessKit is on")
        .nodes
        .iter()
        .find(|(_, n)| {
            n.role() == Role::Button
                && n.label() == Some("Reset Frame rate to its default, Display (60 Hz)")
        })
        .map(|(_, n)| n.bounds().expect("laid out"))
        .expect("the Frame rate row's Reset button");
    assert!(
        reset_bounds.y1 - reset_bounds.y0 >= 24.0,
        "easy to hit: {reset_bounds:?}"
    );
    let at = Pos2::new(
        ((reset_bounds.x0 + reset_bounds.x1) / 2.0) as f32,
        ((reset_bounds.y0 + reset_bounds.y1) / 2.0) as f32,
    );
    f.click_at(at, egui::PointerButton::Primary);
    assert!(
        f.l.edit_overrides.is_empty() && shows(&f, "Using main settings"),
        "Reset gives the row back to main settings: {:?}",
        f.drawn
    );
}

/// Scoped inherited rows stay compact without a gaping gap between label and provenance, and a
/// customized row aligns its Reset button cleanly beside its control.
#[test]
fn a_pcs_rows_stay_compact_and_align_provenance_under_each_label() {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(1280.0, 4000.0);
    f.hosts.list[0].record.settings = Some(serde_json::from_str(r#"{"fps":120}"#).unwrap());
    let id = f.hosts.list[0].id;
    f.l.open_host_settings(id, &f.hosts.list[0]);
    f.settle();
    // Unfocused inherited row: "From main settings" sits closely beneath its label.
    let bitrate = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Automatic bitrate")
        .expect("row")
        .1;
    let from = f
        .placed
        .iter()
        .filter(|(t, r, _)| t == "From main settings" && r.top() >= bitrate.bottom() - 1.0)
        .map(|p| p.1)
        .min_by(|a, b| a.top().total_cmp(&b.top()))
        .expect("From main settings under Automatic bitrate");
    assert!(
        (from.left() - bitrate.left()).abs() < 2.0 && from.top() - bitrate.bottom() < 12.0,
        "provenance aligns tightly under label: label={bitrate:?} from={from:?}"
    );
    // Customized row: "Reset" aligns vertically beside "120 fps".
    let value = f
        .placed
        .iter()
        .find(|(t, ..)| t == "120 fps")
        .expect("120 fps")
        .1;
    let reset = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Reset")
        .expect("Reset")
        .1;
    assert!(
        (value.center().y - reset.center().y).abs() < 4.0 && reset.right() < value.left(),
        "Reset sits left of the value on the same line: reset={reset:?} value={value:?}"
    );
}

/// Game, PC, and Profile settings explain their scope clearly, show override badges on narrow
/// section chips, and search results offer a direct Clear search button.
#[test]
fn scoped_headers_explain_scope_narrow_chips_show_override_counts_and_search_has_clear() {
    let mut f = Frames::new(record("PC", true, false), Reach::Online);
    f.size = vec2(740.0, 4000.0);
    let id = f.hosts.list[0].id;
    // Game settings scope explanation + override count badge on narrow chip.
    f.l.open_app_settings(id, &f.hosts.list[0], game(7));
    f.settle();
    assert!(
        shows(&f, "Using main settings")
            && shows(&f, "Only settings you change here override your defaults."),
        "{:?}",
        f.drawn
    );
    click_value(&mut f, "Frame rate", "Display (60 Hz)");
    click_last(&mut f, "120 fps");
    f.settle();
    assert!(
        shows(&f, "1 setting is set here.")
            && shows(&f, "For this game")
            && shows(&f, "Clear all for this game"),
        "{:?}",
        f.drawn
    );
    let video_chip = f
        .placed
        .iter()
        .filter(|(t, ..)| t == "Video")
        .map(|p| p.1)
        .min_by(|a, b| a.height().total_cmp(&b.height()))
        .expect("narrow Video chip");
    assert!(
        f.placed
            .iter()
            .any(|(t, r, _)| t == "1" && (r.center().y - video_chip.center().y).abs() < 8.0),
        "narrow chip shows override count badge: {:?}",
        f.placed
    );
    // Search results show a direct Clear search action when results exist.
    f.l.settings_view.query = "bitrate".into();
    f.settle();
    assert!(
        shows(&f, "Results for “bitrate”") && shows(&f, "Clear search"),
        "{:?}",
        f.drawn
    );
    click_text(&mut f, "Clear search");
    assert!(
        f.l.settings_view.query.is_empty(),
        "Clear search exits search"
    );
    assert_eq!(
        f.l.screen,
        Screen::AppSettings(id),
        "still inside game settings scope"
    );
    // Profile settings scope explanation.
    let pid = f.l.profiles.create("Couch", Overrides::default()).unwrap();
    f.l.edit_overrides = Overrides::default();
    f.l.inherited_settings = f.l.settings.clone();
    f.l.edit_settings = f.l.settings.clone();
    f.l.go(Screen::ProfileSettings(pid));
    f.settle();
    assert!(
        shows(&f, "Using main settings")
            && shows(&f, "Only settings you change here override your defaults."),
        "{:?}",
        f.drawn
    );
}

/// Left from a row's control lands on the open section's entry (or chip), not on the widget
/// egui finds nearest to the left: on a wide window that is the search or the top of the list,
/// on a narrow one the chip nearest the rows.
#[test]
fn left_from_the_rows_goes_to_the_open_sections_entry() {
    for (width, section) in [
        (1280.0, "Advanced"),
        (1280.0, "Audio"),
        (900.0, "Video"),
        (900.0, "Audio"),
    ] {
        let mut f = settings_with(Settings::default());
        f.size = vec2(width, 4000.0);
        f.l.go(Screen::Settings);
        f.l.settings_view.section = section;
        f.settle();
        let focused = |f: &Frames| {
            f.ctx
                .memory(|m| m.focused())
                .and_then(|id| f.ctx.read_response(id))
                .map(|r| r.rect)
        };
        let first = focused(&f).expect("the first row's control has focus");
        f.press(Key::ArrowLeft);
        // The entry or chip, in smaller type than the section's heading over the rows.
        let entry = f
            .placed
            .iter()
            .filter(|(t, ..)| t == section)
            .map(|p| p.1)
            .min_by(|a, b| a.height().total_cmp(&b.height()))
            .expect("the entry");
        assert!(
            entry.right() < first.left() || entry.bottom() < first.top(),
            "{width}: {entry:?} is the entry"
        );
        assert!(
            focused(&f).is_some_and(|r| r.contains(entry.center())),
            "{width} {section}: Left lands on {:?}, not the entry {entry:?}",
            focused(&f)
        );
        if width < 940.0 {
            continue;
        }
        // Right from the list goes back into the rows.
        f.press(Key::ArrowRight);
        assert!(
            focused(&f).is_some_and(|r| r.left() > entry.right()),
            "{width} {section}: Right leaves the entry: {:?}",
            focused(&f)
        );
    }
}

/// On a narrow window the sections are chips over the rows, where egui's own search finds no row
/// under a chip at the left nor a chip over a row's control at the right: Up from the first row
/// lands on a chip, not past them, and Down from a chip goes to the first row.
#[test]
fn up_and_down_cross_between_the_chips_and_the_rows() {
    for section in ["Audio", "Streaming", "App"] {
        let mut f = settings_with(Settings::default());
        f.size = vec2(700.0, 4000.0);
        f.l.go(Screen::Settings);
        f.l.settings_view.section = section;
        f.settle();
        let focused = |f: &Frames| {
            f.ctx
                .memory(|m| m.focused())
                .and_then(|id| f.ctx.read_response(id))
                .map(|r| r.rect)
        };
        let first = focused(&f).expect("the first row's control has focus");
        let on_chip = |f: &Frames| {
            let chips = rail_entries(f);
            focused(f).is_some_and(|r| {
                r.bottom() <= first.top()
                    && f.placed
                        .iter()
                        .any(|(t, at, _)| chips.contains(&t.as_str()) && r.contains(at.center()))
            })
        };
        f.press(Key::ArrowUp);
        assert!(
            on_chip(&f),
            "{section}: Up lands on {:?}, not a chip",
            focused(&f)
        );
        f.press(Key::ArrowDown);
        assert_eq!(
            focused(&f),
            Some(first),
            "{section}: Down from the chip goes back to the first row"
        );
        // From the open section's own chip too, at the left where no row is under it: Left from
        // the rows reaches it (`left_from_the_rows_goes_to_the_open_sections_entry`).
        f.press(Key::ArrowLeft);
        let own = f
            .placed
            .iter()
            .filter(|(t, ..)| t == section)
            .map(|p| p.1)
            .min_by(|a, b| a.height().total_cmp(&b.height()))
            .expect("the chip");
        assert!(
            focused(&f).is_some_and(|r| r.contains(own.center())),
            "{section}: Left lands on {:?}, not the chip {own:?}",
            focused(&f)
        );
        // Down goes through the lines of chips under it, then to the first row, never past it.
        let mut reached = false;
        for _ in 0..4 {
            f.press(Key::ArrowDown);
            if focused(&f) == Some(first) {
                reached = true;
                break;
            }
            assert!(
                on_chip(&f),
                "{section}: Down from a chip lands on {:?}, neither a chip nor the first row",
                focused(&f)
            );
        }
        assert!(
            reached,
            "{section}: Down from its chip never reaches the first row"
        );
    }
}

/// On a TV (`Launcher::tv`, the webOS app) Settings leaves out what only the desktop app does with
/// a stream: Advanced and Debug have no entry, Display & image keeps only the PC's display, Mouse &
/// keyboard what a TV stream follows, and a section the TV keeps draws its rows without the
/// desktop's own (Streaming without Seamless network roaming).
#[test]
fn a_tv_leaves_out_the_settings_only_the_desktop_uses() {
    let mut f = settings_with(Settings::default());
    in_section(&mut f, "Streaming");
    open_folds(&mut f);
    assert!(
        setting_keys(&f).contains(&"auto_reconnect"),
        "{:?}",
        setting_keys(&f)
    );
    f.l.tv = true;
    f.settle();
    let entries = rail_entries(&f);
    for gone in ["Advanced", "Debug"] {
        assert!(!entries.contains(&gone), "{gone} is listed: {entries:?}");
    }
    assert!(
        entries.contains(&"Mouse & keyboard")
            && entries.contains(&"Controller")
            && entries.contains(&"Streaming"),
        "{entries:?}"
    );
    let keys = setting_keys(&f);
    assert!(
        !keys.contains(&"client_roaming")
            && keys.contains(&"network_grace_ms")
            && keys.contains(&"auto_reconnect")
            && keys.contains(&"overlay")
            && keys.contains(&"hide_connection_warnings"),
        "{keys:?}"
    );
    in_section(&mut f, "Controller");
    open_folds(&mut f);
    let pad_keys = setting_keys(&f);
    assert!(
        pad_keys.contains(&"emulated_controller") && !pad_keys.contains(&"usb_forwarding"),
        "{pad_keys:?}"
    );
    in_section(&mut f, "Display & image");
    open_folds(&mut f);
    let display_keys = setting_keys(&f);
    assert!(
        display_keys.contains(&"host_display") && display_keys.contains(&"virtual_display_dpi"),
        "{display_keys:?}"
    );
    for key in display_keys {
        assert!(
            matches!(
                key,
                "host_display" | "virtual_display_scale" | "virtual_display_dpi"
            ),
            "{key} does nothing on a TV"
        );
    }
    in_section(&mut f, "Mouse & keyboard");
    open_folds(&mut f);
    let mk_keys = setting_keys(&f);
    for kept in [
        "mouse_mode",
        "mouse_speed",
        "mouse_nav_buttons",
        "capture_system_keys",
    ] {
        assert!(mk_keys.contains(&kept), "{kept} is missing: {mk_keys:?}");
    }
    for desktop_only in [
        "clipboard_sync",
        "right_alt_as_meta",
        "swap_macos_modifiers",
    ] {
        assert!(
            !mk_keys.contains(&desktop_only),
            "{desktop_only} should stay hidden on TV: {mk_keys:?}"
        );
    }
}

/// On a TV (webOS), Mouse mode hides Automatic, maps stored Automatic to Captured for display,
/// and offers only Captured and Desktop pointer (matching runtime fallback).
#[test]
fn tv_mouse_mode_hides_automatic_and_displays_captured() {
    use crate::config::MouseMode;
    let mut f = settings_with(Settings {
        mouse_mode: MouseMode::Automatic,
        ..Settings::default()
    });
    in_section(&mut f, "Mouse & keyboard");
    assert!(
        shows(&f, "Automatic"),
        "desktop shows Automatic: {:?}",
        f.drawn
    );

    f.l.tv = true;
    f.settle();
    assert!(
        shows(&f, "Captured"),
        "TV maps stored Automatic to Captured: {:?}",
        f.drawn
    );
    assert!(
        !shows(&f, "Automatic"),
        "TV must not show Automatic as selected: {:?}",
        f.drawn
    );
    assert_eq!(
        f.l.settings.mouse_mode,
        MouseMode::Automatic,
        "display mapping alone does not overwrite stored setting"
    );

    // Opening the Mouse mode combo on TV lists only Captured and Desktop pointer.
    click_text(&mut f, "Captured");
    assert!(
        shows(&f, "Desktop pointer"),
        "TV combo offers Desktop pointer: {:?}",
        f.drawn
    );
    assert!(
        !shows(&f, "Automatic"),
        "TV combo must not offer Automatic: {:?}",
        f.drawn
    );

    // Selecting Desktop pointer persists MouseMode::Absolute.
    click_text(&mut f, "Desktop pointer");
    assert_eq!(f.l.settings.mouse_mode, MouseMode::Absolute);
    assert!(
        shows(&f, "Reset"),
        "non-default Absolute shows Reset on TV: {:?}",
        f.drawn
    );

    // Selecting Captured on TV matches the effective TV default (no bogus Reset button).
    click_text(&mut f, "Desktop pointer");
    click_text(&mut f, "Captured");
    assert_eq!(f.l.settings.mouse_mode, MouseMode::Capture);
    assert!(
        !shows(&f, "Reset"),
        "Captured matches TV effective default without Reset: {:?}",
        f.drawn
    );
}

/// Main settings like `settings_with`, with the AccessKit tree on.
fn settings_read_with(changed: Settings) -> Frames {
    let mut f = settings_with(changed);
    f.ctx.enable_accesskit();
    f.settle();
    f
}

/// These PCs, each paired or not and answering or not, every one with both network tests.
fn network_test_pcs(pcs: &[(&str, bool, Reach)]) -> Hosts {
    let answer = nightjar_policy::http::ServerInfo::parse("<root status_code=\"200\"><uniqueid>uid</uniqueid><state>SUNSHINE_SERVER_FREE</state>\
        <PairStatus>1</PairStatus><RustHostVersion>3.0.0</RustHostVersion><MaxVideoPacket>8192</MaxVideoPacket><PyroWaveBandwidthProbeBytes>33554432</PyroWaveBandwidthProbeBytes>\
        <PyroWaveUdpProbeVersion>1</PyroWaveUdpProbeVersion><PyroWaveUdpHandshakeVersion>1</PyroWaveUdpHandshakeVersion>\
        <PyroWaveUdpProbeBurstVersion>1</PyroWaveUdpProbeBurstVersion><PyroWaveWireBudgetVersion>1</PyroWaveWireBudgetVersion></root>", 47989).expect("the answer parses");
    let mut hosts = Hosts::without_discovery(
        pcs.iter()
            .map(|(name, paired, _)| record(name, *paired, false))
            .collect(),
        Arc::new(|| {}),
    );
    for (host, (.., reach)) in hosts.list.iter_mut().zip(pcs) {
        (host.reach, host.info) = (*reach, Some(answer.clone()));
    }
    hosts
}

/// The main settings with `pcs` (see `network_test_pcs`), every fold open, on a tall window.
fn settings_with_pcs(pcs: &[(&str, bool, Reach)]) -> Frames {
    let mut f = settings_read_with(Settings::default());
    f.hosts = network_test_pcs(pcs);
    open_folds(&mut f);
    f
}

fn in_section(f: &mut Frames, section: &'static str) {
    f.l.settings_view.section = section;
    f.settle();
}

/// The Graphics card row is drawn only on a Windows PC with two GPUs.
fn graphics_card_here() -> bool {
    #[cfg(windows)]
    {
        (crate::platform_hooks::hooks().gpu_pair)().is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[path = "settings_tests/network_and_layout_tests.rs"]
mod network_and_layout_tests;
#[path = "settings_tests/overrides_and_vrr_tests.rs"]
mod overrides_and_vrr_tests;
#[path = "settings_tests/presets_and_display_tests.rs"]
mod presets_and_display_tests;
#[path = "settings_tests/preview_tests.rs"]
mod preview_tests;
#[path = "settings_tests/scoped_profiles_tests.rs"]
mod scoped_profiles_tests;
#[path = "settings_tests/simple_and_debug_tests.rs"]
mod simple_and_debug_tests;

/// Whole-page settings captures, including the keyboard focus and the narrower handheld height.
#[test]
#[ignore = "writes PNGs; set NIGHTJAR_SHOTS"]
fn settings_scope_screenshots() {
    use crate::config::{Language, Theme};
    let Some(dir) = std::env::var_os("NIGHTJAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (name, theme, language, height) in [
        ("night", Theme::Dark, Language::English, 800.),
        ("day", Theme::Light, Language::English, 720.),
        ("oled", Theme::Oled, Language::English, 800.),
        ("hc", Theme::Dark, Language::English, 720.),
        ("de", Theme::Dark, Language::German, 720.),
        ("ja", Theme::Light, Language::Japanese, 800.),
        ("pc", Theme::Dark, Language::English, 800.),
        ("customize", Theme::Dark, Language::English, 800.),
        ("manual", Theme::Light, Language::German, 800.),
        ("4k", Theme::Dark, Language::English, 1080.),
    ] {
        if std::env::var("NIGHTJAR_SHOTS_ONLY")
            .is_ok_and(|only| !only.split(',').any(|s| s == name))
        {
            continue;
        }
        let mut f = if name == "customize" {
            Frames::with(
                record("Living Room PC", true, false),
                Reach::Online,
                Some(answer(true, 7)),
                vec![game(7)],
            )
        } else {
            Frames::new(record("Living Room PC", true, false), Reach::Online)
        };
        f.size = vec2(1280., height);
        if name == "4k" {
            f.size.x = 1920.;
            f.native_ppp = 2.;
        }
        f.l.settings.ui_zoom = 100;
        f.l.settings.theme = theme;
        f.l.settings.language = language;
        f.l.settings.high_contrast = name == "hc";
        f.l.go(Screen::Settings);
        if name == "pc" {
            f.hosts.list[0].record.settings = Some(serde_json::from_str(r#"{"fps":120}"#).unwrap());
            f.l.open_host_settings(f.hosts.list[0].id, &f.hosts.list[0]);
        }
        f.settle();
        if name == "customize" {
            // Below the rows at this height; a PC's menu and a game's page lead there too.
            f.scroll_to_end();
            click_text(&mut f, "Customize for one PC or game");
        } else if name == "manual" {
            f.l.settings.bitrate_kbps = 40_000;
        }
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
        if name == "hc" {
            f.press(Key::ArrowDown);
        }
        for _ in 0..6 {
            f.settle();
        }
        f.shoot(&dir, name);
    }
}

#[test]
fn mcp_computer_use_subsection_warns_when_enabled_and_disables_subcontrols_when_off() {
    let mut f = settings_with(Settings::default());
    open_folds(&mut f);
    in_section(&mut f, "Advanced");
    assert!(shows(&f, "MCP Computer Use"), "{:?}", f.drawn);
    assert!(shows(&f, "Enable MCP computer use"), "{:?}", f.drawn);
    assert!(shows(&f, "Require session approval"), "{:?}", f.drawn);
    assert!(shows(&f, "Human takeover cooldown"), "{:?}", f.drawn);
    assert!(shows(&f, "Max agent actions per second"), "{:?}", f.drawn);
    assert!(shows(&f, "Use spectator virtual display"), "{:?}", f.drawn);
    assert!(!shows(
        &f,
        "Local AI agents can view frames and send input while enabled. Press Ctrl+Alt+Esc to stop immediately."
    ));
    assert!(shows(&f, "Not used without Enable MCP computer use"));

    f.l.settings.mcp_computer_use_enabled = true;
    f.settle();
    assert!(shows(
        &f,
        "Local AI agents can view frames and send input while enabled. Press Ctrl+Alt+Esc to stop immediately."
    ));
    assert!(!shows(&f, "Not used without Enable MCP computer use"));
}

#[test]
fn work_shortcut_routing_row_appears_under_mouse_and_keyboard() {
    let mut f = settings_with(Settings::default());
    open_folds(&mut f);
    in_section(&mut f, "Mouse & keyboard");
    assert!(shows(&f, "Work shortcut routing"), "{:?}", f.drawn);
    assert!(
        setting_keys(&f).contains(&"work_shortcut_mode"),
        "{:?}",
        setting_keys(&f)
    );
}
