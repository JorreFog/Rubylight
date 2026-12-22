//! The tray icon as a StatusNotifierItem with its menu, and desktop notifications, on the
//! signed-in user's session bus.
use anyhow::{Context, Result, bail};
use butterpollo_session::tray::Icon;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};
use zbus::{
    blocking::Connection,
    zvariant::{ObjectPath, OwnedValue, Value},
};

mod notices;
#[path = "../../../windows/io/src/tray/status.rs"]
pub mod status;
pub use notices::{
    guest_join_ended, launch_error, notices_due, notify, notify_guest_join, notify_pairing,
    pairing_request_ended, release_overdue_notices, try_notify,
};
pub use status::WorkStatus;
use status::{Item, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    EnterPin,
    PairDevice,
    StopSessions,
    /// Cut off Workstation Mode's remote access.
    DisconnectWork,
    QuitApp,
    SetBitrateKbps(u32),
    AdjustBitrateKbps(i32),
    CheckUpdates,
    /// Open the console where the newer release the menu names is installed.
    ShowUpdate,
    /// Open the console at what the menu says needs a look.
    ShowProblem,
    BackupSettings,
    RestoreSettings,
    Restart,
    Quit,
}

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";

#[derive(Default)]
struct Shown {
    icon: Icon,
    app: Option<String>,
    summary: Option<String>,
    failed: Option<String>,
    bitrate: Option<status::LiveBitrate>,
    work: Option<WorkStatus>,
    /// The newer release a check found.
    update: Option<String>,
    /// What needs a look, in a sentence.
    problem: Option<String>,
}
impl Shown {
    fn status(&self) -> Status {
        Status::from_icon(self.icon, self.failed.is_some() && self.failed == self.app)
    }
    /// What runs, without what needs a look.
    fn activity(&self) -> Status {
        status::badge_status(self.status(), self.work)
    }
    fn badge(&self) -> Status {
        match self.activity() {
            Status::Idle if self.problem.is_some() => Status::Attention,
            activity => activity,
        }
    }
    fn tooltip(&self) -> String {
        let status = self.status();
        let app = self.app.as_deref();
        let line = match &self.summary {
            Some(summary) => summary.clone(),
            None => status::header(status, app),
        };
        let text = match self.work {
            None => format!("Rubylight — {line}"),
            Some(work) if self.summary.is_none() && status == Status::Idle => {
                format!("Rubylight — {}", status::work_header(work))
            }
            Some(work) => format!("Rubylight — {line} · {}", status::work_header(work)),
        };
        // Only at rest: what runs matters more.
        if self.summary.is_some() || self.activity() != Status::Idle {
            return text;
        }
        match (&self.problem, &self.update) {
            (Some(problem), _) if self.work.is_none() => format!("Rubylight — {problem}"),
            (Some(problem), _) => format!("{text} · {problem}"),
            (None, Some(version)) => format!("{text} · version {version} is available"),
            (None, None) => text,
        }
    }
    fn menu(&self, hide_controls: bool) -> Vec<Item> {
        let mut items = status::menu_with_work(
            self.status(),
            self.app.as_deref(),
            hide_controls,
            self.bitrate,
            self.work,
        );
        if let Some(version) = &self.update {
            status::name_update(&mut items, version);
        }
        if let Some(problem) = &self.problem {
            status::name_problem(&mut items, problem);
        }
        items
    }
}
static APP: Mutex<Option<Shown>> = Mutex::new(None);
/// The connection the item is registered on while it is shown, and the menu's revision.
static ITEM: Mutex<Option<Connection>> = Mutex::new(None);
static REVISION: AtomicU32 = AtomicU32::new(1);
/// Where actions of the menu and of notifications go.
static ACTIONS: Mutex<Option<mpsc::Sender<Action>>> = Mutex::new(None);

fn with_app<T>(change: impl FnOnce(&mut Shown) -> T) -> T {
    let mut app = APP.lock().unwrap_or_else(PoisonError::into_inner);
    change(app.get_or_insert_with(Shown::default))
}
/// Show the running app (None when none runs) in the tray: the icon's state, the tooltip and
/// the menu's item that quits it.
pub fn show_app(icon: Icon, app: Option<&str>, summary: Option<&str>) {
    let (changed, repaint) = with_app(|shown| {
        let changed = shown.app.as_deref() != app;
        if changed {
            shown.failed = None;
        }
        if icon != Icon::Streaming {
            shown.bitrate = None;
        }
        let repaint = changed || shown.icon != icon || shown.summary.as_deref() != summary;
        shown.icon = icon;
        shown.app = app.map(str::to_owned);
        shown.summary = summary.map(str::to_owned);
        (changed, repaint)
    });
    if changed {
        notices::app_changed();
    }
    if repaint {
        refresh();
    }
}
/// Show Workstation Mode status (`None` when absent) in the icon, tooltip and menu.
pub fn show_workstation(work: Option<WorkStatus>) {
    if with_app(|shown| std::mem::replace(&mut shown.work, work) != work) {
        refresh();
    }
}
/// Name the release a check found, `None` once there is none.
pub fn show_update(version: Option<&str>) {
    show(|shown| &mut shown.update, version);
}
/// Say `problem`, a sentence on what needs a look, instead of "Ready"; `None` once nothing does.
pub fn show_problem(problem: Option<&str>) {
    show(|shown| &mut shown.problem, problem);
}
fn show(field: impl FnOnce(&mut Shown) -> &mut Option<String>, text: Option<&str>) {
    let changed = with_app(|shown| {
        let field = field(shown);
        let changed = field.as_deref() != text;
        if changed {
            *field = text.map(str::to_owned);
        }
        changed
    });
    if changed {
        refresh();
    }
}
/// Update the live stream bitrate the menu shows when it opens.
pub fn set_live_bitrate(bitrate: Option<status::LiveBitrate>) {
    with_app(|shown| shown.bitrate = bitrate);
}
fn launch_failed(app: &str) {
    with_app(|shown| shown.failed = Some(app.to_owned()));
    refresh();
}
/// Tell the desktop that the icon, the tooltip and the menu changed.
fn refresh() {
    let Some(bus) = ITEM.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
        return;
    };
    let revision = REVISION.fetch_add(1, Ordering::Relaxed) + 1;
    const NONE: Option<&str> = None;
    const INTERFACE: &str = "org.kde.StatusNotifierItem";
    for signal in ["NewIcon", "NewToolTip", "NewTitle"] {
        let _ = bus.emit_signal(NONE, ITEM_PATH, INTERFACE, signal, &());
    }
    let status = item_status();
    let _ = bus.emit_signal(NONE, ITEM_PATH, INTERFACE, "NewStatus", &(status,));
    let _ = bus.emit_signal(
        NONE,
        MENU_PATH,
        "com.canonical.dbusmenu",
        "LayoutUpdated",
        &(revision, 0i32),
    );
}
fn item_status() -> &'static str {
    match with_app(|shown| shown.badge()) {
        Status::Error => "NeedsAttention",
        _ => "Active",
    }
}

/// Straight-alpha BGRA images out of an .ico file, by width.
fn icon_images(path: &Path) -> Vec<(usize, Vec<u8>)> {
    let Ok(file) = std::fs::read(path) else {
        return vec![];
    };
    let word = |at: usize| {
        file.get(at..at + 2)
            .map_or(0, |b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    let long = |at: usize| {
        file.get(at..at + 4)
            .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let mut out = vec![];
    for index in 0..word(4).min(32) {
        let entry = 6 + index * 16;
        let Some(image) = long(entry + 12)
            .checked_add(long(entry + 8))
            .and_then(|end| file.get(long(entry + 12)..end))
        else {
            continue;
        };
        if image.starts_with(b"\x89PNG") {
            if let Some(decoded) = decode_png(image) {
                out.push(decoded);
            }
            continue;
        }
        // A BITMAPINFOHEADER with a doubled height, rows bottom up.
        let field = |at: usize| {
            image
                .get(at..at + 4)
                .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        };
        let (header, width, bits) = (field(0), field(4), field(12) >> 16);
        if bits != 32 || width == 0 || width > 256 {
            continue;
        }
        let Some(pixels) = image.get(header..header + width * width * 4) else {
            continue;
        };
        let mut upright = Vec::with_capacity(pixels.len());
        for row in pixels.chunks_exact(width * 4).rev() {
            upright.extend_from_slice(row);
        }
        out.push((width, upright));
    }
    out.sort_by_key(|(width, _)| *width);
    out
}
fn decode_png(bytes: &[u8]) -> Option<(usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut out = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut out).ok()?;
    if info.width != info.height
        || info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
    {
        return None;
    }
    for pixel in out.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some((info.width as usize, out))
}

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
struct NotifierItem {
    images: Vec<(usize, Vec<u8>)>,
    actions: mpsc::Sender<Action>,
}
impl NotifierItem {
    fn pixmaps(&self) -> Pixmaps {
        let status = with_app(|shown| shown.badge());
        self.images
            .iter()
            .filter(|(width, _)| (16..=64).contains(width))
            .map(|(width, pixels)| {
                let mut pixels = pixels.clone();
                status::composite(&mut pixels, *width, *width, status);
                // BGRA to ARGB in network order.
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel.reverse();
                }
                (*width as i32, *width as i32, pixels)
            })
            .collect()
    }
}
#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl NotifierItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "rubylight"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Rubylight"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        item_status()
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        self.pixmaps()
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Pixmaps {
        self.pixmaps()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        (
            String::new(),
            vec![],
            with_app(|shown| shown.tooltip()),
            String::new(),
        )
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }
    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.actions.send(Action::Open);
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.actions.send(Action::Open);
    }
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

/// The menu's lines flattened: an entry's id is its position plus one, 0 is the root.
struct Line {
    parent: i32,
    properties: HashMap<&'static str, Value<'static>>,
    action: Option<Action>,
    submenu: bool,
}
fn flatten(items: &[Item], parent: i32, out: &mut Vec<Line>) {
    for item in items {
        let mut properties = HashMap::new();
        let mut action = None;
        let mut children = None;
        // An underscore would underline the next letter.
        let text = |label: &str| {
            let label = label.split('\t').next().unwrap_or(label);
            Value::from(label.replace('_', "__"))
        };
        match item {
            Item::Separator => {
                properties.insert("type", Value::from("separator"));
            }
            Item::Header(label) => {
                properties.insert("label", text(label));
                properties.insert("enabled", Value::from(false));
            }
            Item::Entry {
                action: chosen,
                label,
                enabled,
                checked,
            } => {
                properties.insert("label", text(label));
                properties.insert("enabled", Value::from(*enabled));
                if *checked {
                    properties.insert("toggle-type", Value::from("radio"));
                    properties.insert("toggle-state", Value::from(1i32));
                }
                action = enabled.then_some(*chosen);
            }
            Item::Submenu { label, items } => {
                properties.insert("label", text(label));
                properties.insert("children-display", Value::from("submenu"));
                children = Some(items);
            }
        }
        out.push(Line {
            parent,
            properties,
            action,
            submenu: children.is_some(),
        });
        let id = out.len() as i32;
        if let Some(children) = children {
            flatten(children, id, out);
        }
    }
}

type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
struct Menu {
    hide_controls: bool,
    actions: mpsc::Sender<Action>,
    /// The lines last given out, which the ids of a click refer to.
    lines: Mutex<Vec<Line>>,
}
fn wanted(
    properties: &HashMap<&'static str, Value<'static>>,
    names: &[String],
) -> HashMap<String, OwnedValue> {
    properties
        .iter()
        .filter(|(name, _)| names.is_empty() || names.iter().any(|n| n == *name))
        .filter_map(|(name, value)| Some(((*name).to_owned(), value.try_to_owned().ok()?)))
        .collect()
}
fn layout(lines: &[Line], id: i32, depth: i32, names: &[String]) -> Layout {
    let mut properties = match id {
        0 => HashMap::new(),
        id => lines
            .get(id as usize - 1)
            .map(|line| wanted(&line.properties, names))
            .unwrap_or_default(),
    };
    if id == 0 {
        properties.insert(
            "children-display".into(),
            Value::from("submenu").try_into().unwrap(),
        );
    }
    let children = if depth == 0 {
        vec![]
    } else {
        (1..=lines.len() as i32)
            .filter(|&child| lines[child as usize - 1].parent == id)
            .filter_map(|child| {
                let (id, properties, children) = layout(lines, child, depth - 1, names);
                let children: Vec<Value> = children.into_iter().map(Value::from).collect();
                Value::from((id, properties, children)).try_into().ok()
            })
            .collect()
    };
    (id, properties, children)
}
impl Menu {
    fn renew(&self) {
        let mut lines = vec![];
        flatten(
            &with_app(|shown| shown.menu(self.hide_controls)),
            0,
            &mut lines,
        );
        *self.lines.lock().unwrap() = lines;
    }
    fn click(&self, id: i32) {
        let action = usize::try_from(id - 1)
            .ok()
            .and_then(|index| self.lines.lock().unwrap().get(index)?.action);
        if let Some(action) = action {
            notices::confirm_then(action, &self.actions);
        }
    }
}
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        vec![]
    }
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, Layout) {
        self.renew();
        let lines = self.lines.lock().unwrap();
        (
            REVISION.load(Ordering::Relaxed),
            layout(&lines, parent_id, recursion_depth, &property_names),
        )
    }
    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let lines = self.lines.lock().unwrap();
        (1..=lines.len() as i32)
            .filter(|id| ids.is_empty() || ids.contains(id))
            .map(|id| {
                (
                    id,
                    wanted(&lines[id as usize - 1].properties, &property_names),
                )
            })
            .collect()
    }
    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        let lines = self.lines.lock().unwrap();
        usize::try_from(id - 1)
            .ok()
            .and_then(|index| lines.get(index)?.properties.get(name)?.try_to_owned().ok())
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no property {name}")))
    }
    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked" {
            self.click(id);
        }
    }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event, _, _) in events {
            if event == "clicked" {
                self.click(id);
            }
        }
        vec![]
    }
    fn about_to_show(&self, id: i32) -> bool {
        // The live bitrate is read when the menu opens.
        id == 0
            || self
                .lines
                .lock()
                .unwrap()
                .get(id as usize - 1)
                .is_some_and(|line| line.submenu)
    }
    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (vec![0], vec![])
    }
}

pub struct Tray {
    stop: Option<Connection>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Tray {
    pub fn new(icon: PathBuf, port: u16) -> Result<(Self, mpsc::Receiver<Action>)> {
        Self::new_options(icon, port, false)
    }
    pub fn new_options(
        icon: PathBuf,
        _port: u16,
        hide_controls: bool,
    ) -> Result<(Self, mpsc::Receiver<Action>)> {
        let (actions, events) = mpsc::channel();
        // A connection of its own: the item goes when it closes.
        let bus = Connection::session().context("the desktop session bus cannot be reached")?;
        bus.object_server()
            .at(
                ITEM_PATH,
                NotifierItem {
                    images: icon_images(&icon),
                    actions: actions.clone(),
                },
            )
            .context("exporting the tray icon")?;
        bus.object_server()
            .at(
                MENU_PATH,
                Menu {
                    hide_controls,
                    actions: actions.clone(),
                    lines: Mutex::new(vec![]),
                },
            )
            .context("exporting the tray menu")?;
        *ACTIONS.lock().unwrap() = Some(actions);
        *ITEM.lock().unwrap() = Some(bus.clone());
        let watched = bus.clone();
        let worker = thread::Builder::new()
            .name("tray".into())
            .spawn(move || register_on_watcher(&watched))?;
        Ok((
            Self {
                stop: Some(bus),
                worker: Some(worker),
            },
            events,
        ))
    }
}
/// Registers the item with the desktop's watcher now and each time a new watcher starts, until
/// the connection closes.
fn register_on_watcher(bus: &Connection) {
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(bus) else {
        return;
    };
    let Ok(mut changes) = dbus.receive_name_owner_changed_with_args(&[(0, WATCHER)]) else {
        return;
    };
    let register = || {
        let name = bus.unique_name().map(|n| n.to_string()).unwrap_or_default();
        bus.call_method(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            Some(WATCHER),
            "RegisterStatusNotifierItem",
            &(name,),
        )
    };
    match register() {
        Ok(_) => tracing::info!("tray icon shown"),
        Err(error) => tracing::info!(
            %error,
            "this desktop shows no tray icons (GNOME needs the AppIndicator extension); the icon appears if a tray starts"
        ),
    }
    for change in &mut changes {
        if change.args().is_ok_and(|args| args.new_owner().is_some()) {
            let _ = register();
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        *ITEM.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *ACTIONS.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(bus) = self.stop.take() {
            let _ = bus.close();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The console's Devices page with a waiting device's PIN field focused.
pub const PAGE_ENTER_PIN: &str = "/devices?pair=pin";
/// The console's Devices page at the QR code that pairs a device.
pub const PAGE_PAIR_QR: &str = "/devices?pair=qr";
/// The console's Troubleshoot page at the settings backup.
pub const PAGE_BACKUP: &str = "/troubleshoot#backup";
/// The console's Home, which leads with what needs a look.
pub const PAGE_HOME: &str = "/";
/// The console's Settings page at Updates: what a check found, and installing it.
pub const PAGE_UPDATES: &str = "/settings/pc#updates";

fn console_url(port: u16, page: &str) -> String {
    format!("https://localhost:{port}{page}")
}
pub fn open_web(port: u16) -> Result<()> {
    open_web_page(port, PAGE_HOME)
}
/// Open a page of the console in the signed-in user's browser. `page` is one of the `PAGE_`
/// paths.
pub fn open_web_page(port: u16, page: &str) -> Result<()> {
    let pages = [
        PAGE_HOME,
        PAGE_ENTER_PIN,
        PAGE_PAIR_QR,
        PAGE_BACKUP,
        PAGE_UPDATES,
    ];
    if !pages.contains(&page) {
        bail!("not a console page: {page}");
    }
    let program = crate::process::find_program("xdg-open")
        .context("xdg-open is needed to open the web interface")?;
    crate::process::Process::spawn_detached(
        &program,
        &[console_url(port, page).into()],
        crate::process::Target::User { elevated: false },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_name_the_lines_shown() {
        let items = status::menu_with_bitrate(
            Status::Streaming,
            Some("Portal_2"),
            false,
            Some(status::LiveBitrate {
                current_kbps: 20_000,
                ceiling_kbps: 50_000,
            }),
        );
        let mut lines = vec![];
        flatten(&items, 0, &mut lines);
        assert!(lines.iter().any(|line| line.action == Some(Action::Quit)));
        let submenu = lines.iter().position(|line| line.submenu).unwrap() as i32 + 1;
        assert!(lines.iter().any(|line| line.parent == submenu
            && matches!(line.action, Some(Action::SetBitrateKbps(20_000)))));
        let (id, _, children) = layout(&lines, 0, -1, &[]);
        assert_eq!(id, 0);
        assert_eq!(
            children.len(),
            lines.iter().filter(|line| line.parent == 0).count()
        );
    }
    #[test]
    fn the_shipped_icon_has_tray_sizes() {
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/butterpollo.ico");
        let images = icon_images(&icon);
        assert!(images.iter().any(|(width, _)| (16..=64).contains(width)));
        for (width, pixels) in images {
            assert_eq!(pixels.len(), width * width * 4);
        }
    }
}
