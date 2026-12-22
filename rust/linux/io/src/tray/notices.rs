//! Desktop notifications in place of Windows' balloons, with the same held-notice policy.
use super::Action;
use anyhow::{Context, Result};
use butterpollo_session::tray::{NoticeAction, Notices, Post, QueuedNotice};
use std::{
    collections::HashMap,
    sync::{Mutex, Once, PoisonError, mpsc},
    time::Instant,
};
use zbus::{blocking::Connection, zvariant::Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

static NOTICES: Mutex<Notices> = Mutex::new(Notices::new());
/// Keeps notices in the order they reach the desktop. [`NOTICES`] is only ever held briefly.
static SHOWING: Mutex<()> = Mutex::new(());
/// The notification that is up, and the questions waiting for an answer.
static UP: Mutex<Option<u32>> = Mutex::new(None);
static QUESTIONS: Mutex<Vec<(u32, Action, mpsc::Sender<Action>)>> = Mutex::new(vec![]);

fn notice(title: &str, text: &str, action: Option<NoticeAction>) -> QueuedNotice {
    QueuedNotice {
        title: title.to_owned(),
        text: text.to_owned(),
        action,
        request: None,
    }
}
/// Show a notification, if the desktop shows any.
pub fn notify(title: &str, text: &str) {
    let _ = post_notice(&notice(title, text, None));
}
/// Show pairing request `request`'s notification; clicking it opens the console at the PIN.
pub fn notify_pairing(request: &str, title: &str, text: &str) {
    let notice = QueuedNotice {
        request: Some(request.to_owned()),
        ..notice(title, text, Some(NoticeAction::EnterPin))
    };
    if let Err(error) = post_notice(&notice) {
        tracing::debug!(%error, "no notification for a pairing request");
    }
}
/// Pairing request `request` ended, so a notification still waiting about it goes.
pub fn pairing_request_ended(request: &str) {
    NOTICES.lock().unwrap().request_ended(request);
}
/// Show guest join request `request`'s notification; clicking it opens the console.
pub fn notify_guest_join(request: &str, title: &str, text: &str) {
    let notice = QueuedNotice {
        request: Some(request.to_owned()),
        ..notice(title, text, Some(NoticeAction::GuestJoin))
    };
    if let Err(error) = post_notice(&notice) {
        tracing::debug!(%error, "no notification for a guest join request");
    }
}
/// Guest join request `request` ended, so a notification still waiting about it goes.
pub fn guest_join_ended(request: &str) {
    NOTICES.lock().unwrap().request_ended(request);
}
/// Called from the host's loop: a launch error nobody answered lets others go up.
pub fn release_overdue_notices() {
    let held = NOTICES.lock().unwrap().tick(Instant::now());
    show_held(held);
}
/// When [`release_overdue_notices`] next has something to release.
pub fn notices_due() -> Option<Instant> {
    NOTICES.lock().unwrap().due()
}
/// Show a notification, or say why it could not be shown.
pub fn try_notify(title: &str, text: &str) -> Result<()> {
    post_notice(&notice(title, text, None))
}
/// Keep the detached stream open until the user chooses to end it.
pub fn launch_error(app: &str, code: u32) {
    super::launch_failed(app);
    let text = format!(
        "{app} closed right after it started (exit code {}). Open the tray menu to end the stream.",
        code as i32
    );
    if let Err(error) = post_notice(&notice("Launch failed", &text, Some(NoticeAction::QuitApp))) {
        tracing::warn!(%error, "no notification for a launch error");
    }
}
pub(super) fn app_changed() {
    let held = NOTICES.lock().unwrap().app_changed();
    show_held(held);
}
/// Put up notices that waited for a launch error's notification to go, on a thread of their own.
fn show_held(held: Vec<QueuedNotice>) {
    if held.is_empty() {
        return;
    }
    let shown = std::thread::Builder::new()
        .name("tray-notices".into())
        .spawn(move || {
            for notice in &held {
                if let Err(error) = post_notice(notice) {
                    tracing::warn!(%error, title = %notice.title, "no notification for a held notice");
                }
            }
        });
    if let Err(error) = shown {
        tracing::warn!(%error, "no thread for held notifications");
    }
}
fn post_notice(notice: &QueuedNotice) -> Result<()> {
    let bus = crate::dbus::session()?;
    listen(&bus);
    let showing = SHOWING.lock().unwrap_or_else(PoisonError::into_inner);
    let post = NOTICES.lock().unwrap().post(notice, Instant::now());
    if post == Post::Held {
        tracing::info!(title = %notice.title, "notification waits for the launch error's");
        return Ok(());
    }
    let actions: &[&str] = match notice.action {
        Some(NoticeAction::EnterPin) => &["default", "Enter PIN", "open", "Enter PIN"],
        Some(NoticeAction::GuestJoin) => &["default", "Open", "open", "Open"],
        Some(NoticeAction::QuitApp) => &["default", "End the stream", "open", "End the stream"],
        None => &[],
    };
    // One notification at a time, as the tray balloon is: a new one takes the old one's place.
    let replaced = UP.lock().unwrap().unwrap_or(0);
    match show(&bus, replaced, &notice.title, &notice.text, actions, 1) {
        Ok(id) => {
            *UP.lock().unwrap() = Some(id);
            Ok(())
        }
        Err(error) => {
            let held = NOTICES.lock().unwrap().not_shown();
            drop(showing);
            show_held(held);
            Err(error)
        }
    }
}
fn show(
    bus: &Connection,
    replaces: u32,
    title: &str,
    text: &str,
    actions: &[&str],
    urgency: u8,
) -> Result<u32> {
    let mut hints: HashMap<&str, Value> = HashMap::new();
    hints.insert("urgency", Value::from(urgency));
    hints.insert("desktop-entry", Value::from("rubylight"));
    // Device and app names reach the text, and the body may be read as markup.
    let text = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let reply = bus
        .call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "Notify",
            &(
                "Rubylight",
                replaces,
                "rubylight",
                title,
                text.as_str(),
                actions,
                hints,
                -1i32,
            ),
        )
        .context("the desktop did not show the notification")?;
    Ok(reply.body().deserialize::<u32>()?)
}
/// Listens for clicks and closed notifications, once.
fn listen(bus: &Connection) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let bus = bus.clone();
        let spawned = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                if let Err(error) = answers(&bus) {
                    tracing::debug!(%error, "notification clicks are not heard");
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "no thread for notification clicks");
        }
    });
}
fn answers(bus: &Connection) -> Result<()> {
    let proxy = zbus::blocking::Proxy::new(bus, SERVICE, PATH, SERVICE)?;
    for message in proxy.receive_all_signals()? {
        let header = message.header();
        let member = header.member().map(|m| m.as_str().to_owned());
        match member.as_deref() {
            Some("ActionInvoked") => {
                let (id, key): (u32, String) = message.body().deserialize()?;
                invoked(id, &key);
            }
            Some("NotificationClosed") => {
                let (id, _reason): (u32, u32) = message.body().deserialize()?;
                QUESTIONS.lock().unwrap().retain(|(up, ..)| *up != id);
                let mut up = UP.lock().unwrap();
                if *up == Some(id) {
                    *up = None;
                    drop(up);
                    let held = NOTICES.lock().unwrap().timed_out(Instant::now());
                    show_held(held);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
fn invoked(id: u32, key: &str) {
    let question = {
        let mut questions = QUESTIONS.lock().unwrap();
        let at = questions.iter().position(|(up, ..)| *up == id);
        at.map(|at| questions.remove(at))
    };
    if let Some((_, action, sender)) = question {
        // Only the button named for the action confirms; a click on the text does not.
        if key == "confirm" {
            let _ = sender.send(action);
        }
        return;
    }
    if *UP.lock().unwrap() != Some(id) {
        return;
    }
    let (action, held) = NOTICES.lock().unwrap().clicked(Instant::now());
    show_held(held);
    let action = match action {
        Some(NoticeAction::EnterPin) => Action::EnterPin,
        Some(NoticeAction::GuestJoin) => Action::Open,
        Some(NoticeAction::QuitApp) => Action::QuitApp,
        None => return,
    };
    if let Some(sender) = super::ACTIONS.lock().unwrap().as_ref() {
        let _ = sender.send(action);
    }
}
/// Sends `action`, after asking in a notification when it ends something. Without a notification
/// service it is sent at once: the user picked it from the menu.
pub(super) fn confirm_then(action: Action, sender: &mpsc::Sender<Action>) {
    let (text, button) = match action {
        Action::StopSessions => (
            "Stop all streams and restore the displays?".to_owned(),
            "Stop streams",
        ),
        Action::QuitApp => (
            super::with_app(|shown| match shown.app.as_deref() {
                Some(app) => format!("Quit {app}?"),
                None => "Quit the running app?".to_owned(),
            }),
            "Quit app",
        ),
        Action::Restart => (
            "Restart Rubylight? Running streams will end.".to_owned(),
            "Restart",
        ),
        Action::Quit => (
            "Quit Rubylight? Running streams will end.".to_owned(),
            "Quit",
        ),
        _ => {
            let _ = sender.send(action);
            return;
        }
    };
    let sender = sender.clone();
    // The menu's caller waits for the D-Bus reply, so the question is asked elsewhere.
    let asked = std::thread::Builder::new()
        .name("tray-confirm".into())
        .spawn(move || {
            let shown = crate::dbus::session().and_then(|bus| {
                listen(&bus);
                let actions = ["confirm", button, "cancel", "Cancel"];
                show(&bus, 0, "Rubylight", &text, &actions, 2)
            });
            match shown {
                Ok(id) => QUESTIONS.lock().unwrap().push((id, action, sender)),
                Err(_) => {
                    let _ = sender.send(action);
                }
            }
        });
    if let Err(error) = asked {
        tracing::warn!(%error, "the tray action could not be confirmed");
    }
}
