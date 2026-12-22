//! KWin's windows. KWin answers no questions about them, but runs scripts: a small one reports the
//! windows to an object of this process on the session bus whenever something about them changes.
use anyhow::{Context, Result, ensure};
use rubylight_linux_desktop::{
    RECT,
    windows::{self, Window},
};
use rubylight_linux_io::dbus;
use serde::Deserialize;
use std::sync::{Mutex, Once, PoisonError};
use zbus::blocking::Connection;

const KWIN: &str = "org.kde.KWin";
const PATH: &str = "/org/rubylight/Windows";
const INTERFACE: &str = "org.rubylight.Windows";

#[derive(Deserialize)]
struct Told {
    pid: u32,
    class: String,
    title: String,
    rect: [f64; 4],
    active: bool,
    full: bool,
    min: bool,
}
static TOLD: Mutex<Option<Vec<Window>>> = Mutex::new(None);

fn parse(report: &str) -> Result<Vec<Window>> {
    let told: Vec<Told> = serde_json::from_str(report)?;
    Ok(told
        .into_iter()
        .map(|w| {
            let [left, top, width, height] = w.rect;
            Window {
                pid: w.pid,
                app_id: w.class,
                title: w.title,
                rect: RECT {
                    left: left.round() as i32,
                    top: top.round() as i32,
                    right: (left + width).round() as i32,
                    bottom: (top + height).round() as i32,
                },
                focused: w.active,
                fullscreen: w.full,
                minimized: w.min,
            }
        })
        .collect())
}

struct Object {
    /// KWin's own bus name; no other program's reports are taken.
    kwin: String,
}
#[zbus::interface(name = "org.rubylight.Windows")]
impl Object {
    fn report(&self, #[zbus(header)] header: zbus::message::Header<'_>, windows: String) {
        if header
            .sender()
            .is_none_or(|sender| sender.as_str() != self.kwin)
        {
            return;
        }
        match parse(&windows) {
            Ok(windows) => {
                *TOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(windows);
            }
            Err(error) => tracing::debug!(%error, "KWin's window report cannot be read"),
        }
    }
}

/// Plasma 6 and 5 name the same things differently.
const SCRIPT: &str = r#"
const all = () => workspace.stackingOrder || workspace.clientList();
const active = () => workspace.activeWindow !== undefined ? workspace.activeWindow : workspace.activeClient;
const shown = w => w.onAllDesktops || !w.desktops || w.desktops.indexOf(workspace.currentDesktop) >= 0;
function report() {
    const front = active();
    const list = Array.from(all()).filter(w => (w.normalWindow || w.dialog) && shown(w)).reverse().map(w => ({
        pid: w.pid, class: String(w.resourceClass), title: String(w.caption),
        rect: [w.frameGeometry.x, w.frameGeometry.y, w.frameGeometry.width, w.frameGeometry.height],
        active: w === front, full: w.fullScreen, min: w.minimized }));
    list.sort((a, b) => b.active - a.active);
    callDBus("SERVICE", "PATH", "INTERFACE", "Report", JSON.stringify(list));
}
function watch(w) {
    for (const name of ["frameGeometryChanged", "fullScreenChanged", "minimizedChanged"])
        if (w[name]) w[name].connect(report);
}
for (const w of all()) watch(w);
const added = workspace.windowAdded || workspace.clientAdded;
added.connect(w => { watch(w); report(); });
for (const signal of [workspace.windowRemoved || workspace.clientRemoved,
                      workspace.windowActivated || workspace.clientActivated,
                      workspace.currentDesktopChanged])
    signal.connect(report);
report();
"#;
const ACTIVATE: &str = r#"
for (const w of (workspace.stackingOrder || workspace.clientList()))
    if (w.pid === PID && w.normalWindow) {
        w.minimized = false;
        if (workspace.activeWindow !== undefined) workspace.activeWindow = w; else workspace.activeClient = w;
    }
"#;

/// Runs a script under `name`, in the place of the last one of that name.
fn run(bus: &Connection, name: &str, script: &str) -> Result<()> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    // The runtime directory is the user's alone, so nobody else can put another script there.
    let path = std::path::Path::new(&runtime).join(format!("{name}.js"));
    std::fs::write(&path, script)?;
    let scripting = |method: &str, body: &[&str]| {
        let (at, on) = ("/Scripting", Some("org.kde.kwin.Scripting"));
        match body {
            [one] => bus.call_method(Some(KWIN), at, on, method, &(one,)),
            [one, two] => bus.call_method(Some(KWIN), at, on, method, &(one, two)),
            _ => bus.call_method(Some(KWIN), at, on, method, &()),
        }
    };
    let result = (|| {
        scripting("unloadScript", &[name])?;
        let id: i32 = scripting("loadScript", &[&path.to_string_lossy(), name])?
            .body()
            .deserialize()?;
        ensure!(id >= 0, "KWin did not load the script");
        // `start` runs every loaded script that does not run yet, in all versions.
        scripting("start", &[])?;
        Ok(())
    })();
    // KWin has read the file by the time `start` returns; a failed one is no use either.
    let _ = std::fs::remove_file(&path);
    result
}
fn start() -> Result<()> {
    let bus = dbus::session()?;
    ensure!(dbus::running(&bus, KWIN), "KWin is not running");
    let kwin = zbus::blocking::fdo::DBusProxy::new(&bus)?.get_name_owner(KWIN.try_into()?)?;
    let service = bus.unique_name().context("no name on the bus")?.to_string();
    bus.object_server().at(
        PATH,
        Object {
            kwin: kwin.to_string(),
        },
    )?;
    let script = SCRIPT
        .replace("SERVICE", &service)
        .replace("PATH", PATH)
        .replace("INTERFACE", INTERFACE);
    run(&bus, "rubylight-windows", &script)?;
    windows::set_source(|| TOLD.lock().unwrap_or_else(PoisonError::into_inner).clone());
    Ok(())
}
/// Starts the reports once, on a KDE desktop.
pub(crate) fn watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if rubylight_linux_desktop::is_wayland()
            && rubylight_linux_desktop::desktop_names()
                .iter()
                .any(|name| name == "kde")
            && let Err(error) = start()
        {
            tracing::warn!(error = %format!("{error:#}"), "KWin does not report its windows");
        }
    });
}
/// Gives a process' window the focus.
pub fn activate(pid: u32) -> Result<()> {
    let bus = dbus::session()?;
    run(
        &bus,
        "rubylight-activate",
        &ACTIVATE.replace("PID", &pid.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_becomes_windows() {
        let windows = parse(
            r#"[{"pid":5,"class":"steam_app_1","title":"Game","rect":[0,0,1536.4,864],"active":true,"full":true,"min":false}]"#,
        )
        .unwrap();
        assert_eq!(windows[0].rect.right, 1536);
        assert!(windows[0].focused && windows[0].fullscreen);
        assert!(parse("{}").is_err());
    }
}
