//! The windows on the desktop. Wayland tells programs nothing of each other's windows, so each
//! compositor is asked in its own way: sway, i3 and Hyprland over their sockets, X11 through the
//! window manager's properties. KWin's scripts report to the host's own D-Bus object (`kwin`).
use crate::RECT;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// A window that is on some output now, or minimized.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub pid: u32,
    /// The Wayland app id or X11 class.
    pub app_id: String,
    pub title: String,
    /// In the desktop's logical coordinates.
    pub rect: RECT,
    pub focused: bool,
    pub fullscreen: bool,
    pub minimized: bool,
}

/// How long a compositor may take to answer.
const PATIENCE: Duration = Duration::from_millis(500);
/// Several callers ask within one frame; the compositor is asked once.
const FRESH: Duration = Duration::from_millis(50);
/// What a compositor without this information is asked again after.
const RETRY: Duration = Duration::from_secs(5);

type Pushed = Box<dyn Fn() -> Option<Vec<Window>> + Send>;
static PUSHED: Mutex<Option<Pushed>> = Mutex::new(None);
/// Sets where windows come from on a compositor that must be told to report them.
pub fn set_source(source: impl Fn() -> Option<Vec<Window>> + Send + 'static) {
    *PUSHED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(source));
}

/// The windows of the workspaces shown now, topmost first; none where the desktop does not tell.
pub fn windows() -> Vec<Window> {
    static CACHE: Mutex<Option<(Instant, bool, Vec<Window>)>> = Mutex::new(None);
    if let Some(source) = &*PUSHED.lock().unwrap_or_else(PoisonError::into_inner)
        && let Some(windows) = source()
    {
        return windows;
    }
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, known, windows)) = &*cache
        && at.elapsed() < if *known { FRESH } else { RETRY }
    {
        return windows.clone();
    }
    let read = read();
    if let Err(error) = &read {
        tracing::debug!(%error, "the desktop does not tell its windows");
    }
    let (known, windows) = (read.is_ok(), read.unwrap_or_default());
    *cache = Some((Instant::now(), known, windows.clone()));
    windows
}
/// The window with the keyboard focus.
pub fn focused() -> Option<Window> {
    windows().into_iter().find(|window| window.focused)
}
/// Gives a process' window the focus. False when it has none or the desktop does not allow it.
pub fn activate(pid: u32) -> bool {
    let done = if let Some(path) = i3_socket() {
        i3(&path, 0, &format!("[pid={pid}] focus")).is_ok_and(|reply| {
            reply
                .as_array()
                .is_some_and(|r| r.iter().any(|r| r["success"] == true))
        })
    } else if let Some(path) = hyprland_socket() {
        hyprland(&path, &format!("dispatch focuswindow pid:{pid}")).is_ok_and(|reply| reply == "ok")
    } else if !crate::is_wayland() {
        x11(|x| x.activate(pid)).unwrap_or(false)
    } else {
        false
    };
    if done {
        tracing::debug!(pid, "focused the window");
    }
    done
}
fn read() -> Result<Vec<Window>> {
    if let Some(path) = i3_socket() {
        return Ok(i3_windows(&i3(&path, 4, "")?));
    }
    if let Some(path) = hyprland_socket() {
        let ask = |what| -> Result<Value> { Ok(serde_json::from_str(&hyprland(&path, what)?)?) };
        return Ok(hyprland_windows(&ask("j/clients")?, &ask("j/monitors")?));
    }
    // XWayland knows only some of the windows, and would call one of them the focused one.
    ensure!(
        !crate::is_wayland(),
        "no way to ask this Wayland compositor"
    );
    x11(X11::windows)
}

fn connect(path: &PathBuf) -> Result<UnixStream> {
    let socket = UnixStream::connect(path).with_context(|| format!("{}", path.display()))?;
    socket.set_read_timeout(Some(PATIENCE))?;
    socket.set_write_timeout(Some(PATIENCE))?;
    Ok(socket)
}
fn i3_socket() -> Option<PathBuf> {
    ["SWAYSOCK", "I3SOCK"]
        .iter()
        .find_map(std::env::var_os)
        .map(PathBuf::from)
}
fn i3(path: &PathBuf, kind: u32, body: &str) -> Result<Value> {
    const MAGIC: &[u8] = b"i3-ipc";
    let mut socket = connect(path)?;
    let mut message = MAGIC.to_vec();
    message.extend((body.len() as u32).to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend(body.as_bytes());
    socket.write_all(&message)?;
    let mut header = [0; 14];
    socket.read_exact(&mut header)?;
    ensure!(header.starts_with(MAGIC), "not an i3 socket");
    let length = u32::from_ne_bytes(header[6..10].try_into().expect("four bytes"));
    ensure!(length < 64 << 20, "an answer of {length} bytes");
    let mut reply = vec![0; length as usize];
    socket.read_exact(&mut reply)?;
    Ok(serde_json::from_slice(&reply)?)
}
fn number(value: &Value) -> i32 {
    value.as_f64().unwrap_or(0.) as i32
}
fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}
fn i3_windows(tree: &Value) -> Vec<Window> {
    fn visit(node: &Value, shown: bool, found: &mut Vec<Window>) {
        // sway says of each window whether it is visible; i3 of none, but it does not list the
        // containers of hidden workspaces as their output's current ones.
        let children = |name: &str| node[name].as_array().cloned().unwrap_or_default();
        let is_window = node["pid"].as_u64().is_some_and(|pid| pid > 0)
            && children("nodes").is_empty()
            && matches!(node["type"].as_str(), Some("con" | "floating_con"));
        if is_window {
            let rect = &node["rect"];
            let (left, top) = (number(&rect["x"]), number(&rect["y"]));
            if node["visible"].as_bool().unwrap_or(shown) {
                found.push(Window {
                    pid: node["pid"].as_u64().unwrap_or(0) as u32,
                    app_id: match node["app_id"].as_str() {
                        Some(id) => id.to_owned(),
                        None => text(&node["window_properties"]["class"]),
                    },
                    title: text(&node["name"]),
                    rect: RECT {
                        left,
                        top,
                        right: left + number(&rect["width"]),
                        bottom: top + number(&rect["height"]),
                    },
                    focused: node["focused"] == true,
                    fullscreen: node["fullscreen_mode"].as_i64().unwrap_or(0) > 0,
                    minimized: false,
                });
            }
            return;
        }
        if node["name"] == "__i3" {
            return;
        }
        for child in children("floating_nodes")
            .iter()
            .rev()
            .chain(&children("nodes"))
        {
            visit(child, shown, found);
        }
    }
    let mut found = vec![];
    visit(tree, true, &mut found);
    // A stable sort: what is on top of the rest first.
    found.sort_by_key(|window| (!window.focused, !window.fullscreen));
    found
}

fn hyprland_socket() -> Option<PathBuf> {
    let instance = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(instance)
            .join(".socket.sock"),
    )
}
fn hyprland(path: &PathBuf, command: &str) -> Result<String> {
    let mut socket = connect(path)?;
    socket.write_all(command.as_bytes())?;
    let mut reply = String::new();
    socket.read_to_string(&mut reply)?;
    Ok(reply)
}
fn hyprland_windows(clients: &Value, monitors: &Value) -> Vec<Window> {
    let shown: Vec<i64> = monitors
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| [&m["activeWorkspace"]["id"], &m["specialWorkspace"]["id"]])
        .filter_map(Value::as_i64)
        .filter(|id| *id != 0)
        .collect();
    let mut found: Vec<(i64, Window)> = clients
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["mapped"] != false && c["hidden"] != true)
        .filter(|c| {
            c["pinned"] == true
                || c["workspace"]["id"]
                    .as_i64()
                    .is_some_and(|id| shown.contains(&id))
        })
        .map(|c| {
            let (left, top) = (number(&c["at"][0]), number(&c["at"][1]));
            // 0 is the focused one, the others follow in the order they had the focus.
            let order = c["focusHistoryID"].as_i64().unwrap_or(i64::MAX);
            // 1 is maximized; older versions say only yes or no.
            let fullscreen = c["fullscreen"]
                .as_i64()
                .map_or(c["fullscreen"] == true, |m| m & 2 != 0);
            (
                order,
                Window {
                    pid: c["pid"].as_u64().unwrap_or(0) as u32,
                    app_id: text(&c["class"]),
                    title: text(&c["title"]),
                    rect: RECT {
                        left,
                        top,
                        right: left + number(&c["size"][0]),
                        bottom: top + number(&c["size"][1]),
                    },
                    focused: order == 0,
                    fullscreen,
                    minimized: false,
                },
            )
        })
        .collect();
    found.sort_by_key(|(order, window)| (*order, !window.fullscreen));
    found.into_iter().map(|(_, window)| window).collect()
}

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST_STACKING,
        _NET_WM_PID,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_DESKTOP,
        _NET_CURRENT_DESKTOP,
    }
}
struct X11 {
    connection: x11rb::rust_connection::RustConnection,
    root: u32,
    atoms: Atoms,
}
/// Runs `ask` on a connection kept for the process, and drops it when it fails.
fn x11<T>(ask: impl FnOnce(&X11) -> Result<T>) -> Result<T> {
    use x11rb::connection::Connection;
    static X: Mutex<Option<X11>> = Mutex::new(None);
    let mut slot = X.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_none() {
        ensure!(std::env::var_os("DISPLAY").is_some(), "no display server");
        let (connection, screen) = x11rb::connect(None)?;
        let atoms = Atoms::new(&connection)?.reply()?;
        let root = connection.setup().roots[screen].root;
        *slot = Some(X11 {
            connection,
            root,
            atoms,
        });
    }
    let Some(x) = slot.as_ref() else {
        bail!("no X connection")
    };
    let result = ask(x);
    if result.is_err() {
        *slot = None;
    }
    result
}
impl X11 {
    fn property(&self, window: u32, name: u32) -> Result<Vec<u32>> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        let reply = self
            .connection
            .get_property(false, window, name, AtomEnum::ANY, 0, 4096)?
            .reply();
        Ok(match reply {
            Ok(reply) => reply.value32().map(Iterator::collect).unwrap_or_default(),
            // The window closed meanwhile.
            Err(x11rb::errors::ReplyError::X11Error(_)) => vec![],
            Err(error) => return Err(error.into()),
        })
    }
    fn bytes(&self, window: u32, name: u32) -> Vec<u8> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        self.connection
            .get_property(false, window, name, AtomEnum::ANY, 0, 1024)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.value)
            .unwrap_or_default()
    }
    fn windows(&self) -> Result<Vec<Window>> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        let atoms = &self.atoms;
        let active = self
            .property(self.root, atoms._NET_ACTIVE_WINDOW)?
            .first()
            .copied();
        let desktop = self
            .property(self.root, atoms._NET_CURRENT_DESKTOP)?
            .first()
            .copied();
        let mut found = vec![];
        for window in self
            .property(self.root, atoms._NET_CLIENT_LIST_STACKING)?
            .into_iter()
            .rev()
        {
            let on = self
                .property(window, atoms._NET_WM_DESKTOP)?
                .first()
                .copied();
            if on.is_some_and(|on| on != u32::MAX && Some(on) != desktop) {
                continue;
            }
            let geometry = self.connection.get_geometry(window)?.reply();
            let place = self
                .connection
                .translate_coordinates(window, self.root, 0, 0)?
                .reply();
            let (Ok(geometry), Ok(place)) = (geometry, place) else {
                continue;
            };
            let state = self.property(window, atoms._NET_WM_STATE)?;
            let (left, top) = (i32::from(place.dst_x), i32::from(place.dst_y));
            // Two texts, each ended by a zero: the instance and the class.
            let class = self.bytes(window, AtomEnum::WM_CLASS.into());
            let class = class.split(|b| *b == 0).nth(1).unwrap_or_default();
            found.push(Window {
                pid: self
                    .property(window, atoms._NET_WM_PID)?
                    .first()
                    .copied()
                    .unwrap_or(0),
                app_id: String::from_utf8_lossy(class).into_owned(),
                title: String::from_utf8_lossy(&self.bytes(window, atoms._NET_WM_NAME))
                    .into_owned(),
                rect: RECT {
                    left,
                    top,
                    right: left + i32::from(geometry.width),
                    bottom: top + i32::from(geometry.height),
                },
                focused: Some(window) == active,
                fullscreen: state.contains(&atoms._NET_WM_STATE_FULLSCREEN),
                minimized: state.contains(&atoms._NET_WM_STATE_HIDDEN),
            });
        }
        Ok(found)
    }
    fn activate(&self, pid: u32) -> Result<bool> {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask},
        };
        for window in self
            .property(self.root, self.atoms._NET_CLIENT_LIST_STACKING)?
            .into_iter()
            .rev()
        {
            if self.property(window, self.atoms._NET_WM_PID)?.first() == Some(&pid) {
                // 2: asked by a pager, which window managers obey.
                let event = ClientMessageEvent::new(
                    32,
                    window,
                    self.atoms._NET_ACTIVE_WINDOW,
                    [2, 0, 0, 0, 0],
                );
                self.connection.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )?;
                self.connection.flush()?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sways_tree_gives_the_visible_windows_focused_first() {
        let window = |pid: u32, focused: bool, visible: bool, fullscreen: u32| {
            json!({"type":"con","pid":pid,"name":format!("w{pid}"),"app_id":"app","focused":focused,
                "visible":visible,"fullscreen_mode":fullscreen,"nodes":[],"floating_nodes":[],
                "rect":{"x":10,"y":20,"width":300,"height":200}})
        };
        let tree = json!({"type":"root","name":"root","nodes":[
            {"type":"output","name":"__i3","nodes":[window(9, false, true, 0)]},
            {"type":"output","name":"DP-1","nodes":[{"type":"workspace","name":"1","nodes":[
                window(1, false, true, 0), window(2, false, false, 0), window(3, false, true, 1)],
                "floating_nodes":[window(4, true, true, 0)]}]}]});
        let found = i3_windows(&tree);
        assert_eq!(found.iter().map(|w| w.pid).collect::<Vec<_>>(), [4, 3, 1]);
        assert!(found[0].focused && found[1].fullscreen);
        assert_eq!(
            found[2].rect,
            RECT {
                left: 10,
                top: 20,
                right: 310,
                bottom: 220
            }
        );
    }
    #[test]
    fn hyprlands_clients_are_those_of_the_shown_workspaces() {
        let client = |pid: u32, workspace: i64, order: i64, fullscreen: Value| {
            json!({"pid":pid,"class":"c","title":"t","at":[0,0],"size":[1920,1080],"mapped":true,
                "hidden":false,"workspace":{"id":workspace},"focusHistoryID":order,"fullscreen":fullscreen})
        };
        let clients = json!([
            client(1, 1, 2, json!(1)),
            client(2, 5, 1, json!(0)),
            client(3, 1, 0, json!(2))
        ]);
        let monitors = json!([{"activeWorkspace":{"id":1},"specialWorkspace":{"id":0}}]);
        let found = hyprland_windows(&clients, &monitors);
        assert_eq!(found.iter().map(|w| w.pid).collect::<Vec<_>>(), [3, 1]);
        assert!(found[0].focused && found[0].fullscreen && !found[1].fullscreen);
    }
}
