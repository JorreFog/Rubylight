//! The screen for a start that cannot open Nightjar's own files: why, and the ways on. Without it
//! the app closed again before its first screen, and only the log said why.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use egui::{Key, Modifiers, PointerButton, Pos2, Rect, vec2};
use nightjar_core::hosts::IdentityStore;
use nightjar_desktop_config::strings::{current, en, tr, trf};
use nightjar_desktop_ui::{gui, menu_style, theme};

use crate::app::{App, background_after};
use crate::gfx::Gfx;
use crate::input;
use crate::logf;
use crate::pads::Pads;
use crate::sdl::{self, Event as SdlEvent, Sdl};
use crate::{APP_ID, locale, paths};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    TryAgain,
    /// Put the unreadable pairing key aside and start with a new one.
    PairAgain,
    Close,
}

/// Why the start failed, and what the player can do about it.
pub struct Trouble {
    title: &'static str,
    text: String,
    choices: &'static [(Choice, &'static str)],
}

const KEY_CHOICES: &[(Choice, &str)] = &[
    (Choice::TryAgain, en("Try again")),
    (Choice::PairAgain, en("Pair again")),
    (Choice::Close, en("Close")),
];
const DATA_CHOICES: &[(Choice, &str)] = &[
    (Choice::TryAgain, en("Try again")),
    (Choice::Close, en("Close")),
];

/// What stopped the start in `dir`. A pairing key that is there but cannot be read is never
/// replaced by itself: only the player says that every PC is to be paired again.
pub fn of(dir: &Path, error: &str) -> Trouble {
    match IdentityStore::open(dir).load_existing_client() {
        Err(_) => Trouble {
            title: tr("This TV’s pairing key cannot be read"),
            text: format!(
                "{}\n\n{error}",
                tr(
                    "Your PCs know this TV by its pairing key. Try again first. Pair again gives the TV a new key: every PC then has to be paired once more. The old key is kept in the same folder."
                )
            ),
            choices: KEY_CHOICES,
        },
        Ok(_) => Trouble {
            title: tr("Nightjar cannot open its data"),
            text: format!(
                "{}\n\n{}\n{error}",
                tr("Restarting the TV or freeing storage often helps."),
                dir.display()
            ),
            choices: DATA_CHOICES,
        },
    }
}

/// Says that Nightjar found no window, which leaves it no screen to say it on: in the log, and with
/// a message of the TV's own. LG doesn't say whether an app like this one may show such a message,
/// so the TV's answer goes to the log too.
pub fn without_a_window(error: &str) {
    logf!("Nightjar could not start: {error}");
    crate::log::flush();
    locale::speak();
    let log = paths::data_dir().join("nightjar.log");
    let request = no_window_message(&log);
    match locale::ask_webos("luna://com.webos.notification/createToast", &request) {
        Some(answer) => logf!(
            "asked the TV to say so: {}",
            String::from_utf8_lossy(&answer).trim()
        ),
        None => logf!("the TV could not be asked to say so"),
    }
    crate::log::flush();
}

fn no_window_message(log: &Path) -> String {
    let text = trf(
        "Nightjar could not open its window. Restart the TV, then try again. The reason is in {}.",
        &[&log.display()],
    );
    serde_json::json!({ "sourceId": APP_ID, "message": text }).to_string()
}

/// Moves the unreadable `identity.json` to a free name beside it, so the next start makes a new
/// one. The old key is never overwritten or deleted.
pub fn put_key_aside(dir: &Path) -> io::Result<()> {
    let key = dir.join("identity.json");
    let aside = (1u32..)
        .map(|n| dir.join(format!("identity.json.old{n}")))
        .find(|path| path.symlink_metadata().is_err())
        .ok_or_else(|| io::Error::other("no free name for the old pairing key"))?;
    std::fs::rename(&key, &aside)?;
    logf!("the unreadable pairing key is now {}", aside.display());
    Ok(())
}

/// Shows `trouble` until the player chooses. Controllers plugged in meanwhile go to `controllers`:
/// SDL reports each only once, and the app has to hear of them when it starts after all.
pub fn ask(sdl: &Sdl, gfx: &mut Gfx, trouble: &Trouble, controllers: &mut Vec<SdlEvent>) -> Choice {
    gfx.egui
        .set_zoom_factor(crate::settings::tv_zoom_percent() as f32 / 100.0);
    let mut pads = Pads::default();
    for event in controllers.iter() {
        let _ = pads.added(sdl, event.controller_which());
    }
    let mut background = false;
    let mut chosen = None;
    let mut events = Vec::new();
    let mut draw_at = Instant::now();
    while chosen.is_none() {
        let mut next = sdl.wait(200);
        while let Some(event) = next {
            draw_at = Instant::now();
            background = background_after(background, &event);
            match event.kind() {
                sdl::QUIT | sdl::APP_TERMINATING => chosen = Some(Choice::Close),
                sdl::WINDOWEVENT if event.window_event() == sdl::WINDOWEVENT_CLOSE => {
                    chosen = Some(Choice::Close);
                }
                sdl::CONTROLLERDEVICEADDED => {
                    let _ = pads.added(sdl, event.controller_which());
                    controllers.push(event);
                }
                _ => {
                    // A controller plays the app in front while another one covers Nightjar.
                    if !background && let Some(key) = pressed(&mut pads, &event) {
                        if key == Key::Escape {
                            chosen = Some(Choice::Close);
                        }
                        events.extend(gui::tap(key));
                    }
                    events.extend(pointer(&event, gfx.egui.pixels_per_point()));
                }
            }
            next = sdl.poll();
        }
        if chosen.is_none() && Instant::now() >= draw_at {
            let outcome = gfx.frame(sdl, false, std::mem::take(&mut events), |ui| {
                chosen = draw(ui, trouble).or(chosen);
            });
            draw_at = Instant::now() + outcome.repaint_delay.min(Duration::from_secs(3600));
        }
    }
    pads.close_all(sdl);
    chosen.unwrap_or(Choice::Close)
}

/// The key a press on the remote, a keyboard or a controller stands for on this screen.
fn pressed(pads: &mut Pads, event: &SdlEvent) -> Option<Key> {
    let nav = match event.kind() {
        sdl::KEYDOWN if !event.key().repeat => input::nav_for_key(&event.key()),
        sdl::CONTROLLERBUTTONDOWN => input::nav_for_button(event.controller_button(), false),
        sdl::CONTROLLERAXISMOTION => {
            let (axis, value) = event.controller_axis();
            pads.stick_nav(event.controller_which(), axis, value)
        }
        _ => None,
    };
    nav.and_then(App::nav_key)
}

fn pointer(event: &SdlEvent, pixels_per_point: f32) -> Option<egui::Event> {
    let at = |x: i32, y: i32| Pos2::new(x as f32, y as f32) / pixels_per_point.max(0.01);
    match event.kind() {
        sdl::MOUSEMOTION => {
            let (x, y, _, _) = event.motion();
            Some(egui::Event::PointerMoved(at(x, y)))
        }
        kind @ (sdl::MOUSEBUTTONDOWN | sdl::MOUSEBUTTONUP) => {
            let (_, x, y) = event.mouse_button();
            Some(egui::Event::PointerButton {
                pos: at(x, y),
                button: PointerButton::Primary,
                pressed: kind == sdl::MOUSEBUTTONDOWN,
                modifiers: Modifiers::NONE,
            })
        }
        _ => None,
    }
}

fn draw(ui: &mut egui::Ui, trouble: &Trouble) -> Option<Choice> {
    // Letters Nightjar's own font does not have, like Japanese ones, come from the TV's.
    theme::fonts_for(ui.ctx(), current());
    let mut chosen = None;
    let screen = ui.max_rect();
    let size = vec2(
        (screen.width() * 0.8).min(620.0),
        (screen.height() * 0.8).min(420.0),
    );
    let area = Rect::from_center_size(screen.center(), size);
    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(trouble.title)
                    .font(theme::semibold(theme::text::TITLE))
                    .color(*theme::ON_SURFACE),
            )
            .wrap(),
        );
        ui.add_space(theme::space::M);
        menu_style::text_block(ui, &trouble.text);
        ui.add_space(theme::space::XL);
        for (at, (choice, label)) in trouble.choices.iter().enumerate() {
            let button = menu_style::button(ui, tr(label));
            // The remote's OK always has a button to press.
            if at == 0 && ui.memory(|m| m.focused().is_none()) {
                button.request_focus();
            }
            if button.clicked() {
                chosen = Some(*choice);
            }
            ui.add_space(theme::space::S);
        }
    });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_without_a_window_names_the_file_that_says_why() {
        let request = no_window_message(Path::new("/media/a \"b\"/nightjar.log"));
        let request: serde_json::Value = serde_json::from_str(&request).expect("JSON");
        assert_eq!(request["sourceId"], APP_ID);
        let message = request["message"].as_str().expect("text");
        assert!(message.contains("/media/a \"b\"/nightjar.log"), "{message}");
    }

    #[test]
    fn an_unreadable_pairing_key_is_said_and_only_moved_when_the_player_asks() {
        let dir =
            std::env::temp_dir().join(format!("nightjar-webos-trouble-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let offers = |trouble: &Trouble| -> Vec<Choice> {
            trouble.choices.iter().map(|&(choice, _)| choice).collect()
        };

        // Another reason: the pairing key is not the player's problem.
        let other = of(&dir, "No space left on device");
        assert_eq!(offers(&other), [Choice::TryAgain, Choice::Close]);
        assert!(other.text.contains("No space left on device"));

        let key = dir.join("identity.json");
        for (at, damaged) in ["{\"unique_id\": ", "also damaged"].into_iter().enumerate() {
            std::fs::write(&key, damaged).expect("write key");
            let trouble = of(&dir, "expected a string at line 1");
            assert!(trouble.text.contains("expected a string at line 1"));
            assert_eq!(
                offers(&trouble),
                [Choice::TryAgain, Choice::PairAgain, Choice::Close]
            );
            assert_eq!(std::fs::read_to_string(&key).expect("kept"), damaged);

            put_key_aside(&dir).expect("moved");
            assert!(!key.exists());
            let old = dir.join(format!("identity.json.old{}", at + 1));
            assert_eq!(std::fs::read_to_string(old).expect("old key"), damaged);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
