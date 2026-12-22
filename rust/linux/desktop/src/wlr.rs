//! Displays through `wlr-output-management`: sway, Hyprland, niri, river, COSMIC and others.
use crate::heads::{APPLY, Change, Head, Mode, name_primary, nearest};
use anyhow::{Context, Result, bail};
use std::{
    sync::{Arc, Condvar, Mutex, PoisonError, mpsc},
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_noop, event_created_child,
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

struct KnownHead {
    proxy: ZwlrOutputHeadV1,
    head: Head,
    modes: Vec<ZwlrOutputModeV1>,
    current: Option<ObjectId>,
}
struct KnownMode {
    proxy: ZwlrOutputModeV1,
    mode: Mode,
    preferred: bool,
}
/// What the compositor said last, complete as of `serial`.
#[derive(Default)]
struct State {
    manager: Option<ZwlrOutputManagerV1>,
    heads: Vec<KnownHead>,
    modes: Vec<KnownMode>,
    serial: u32,
    published: Vec<Head>,
    closed: bool,
}
impl State {
    fn read(&self) -> Vec<Head> {
        let mode = |id: &ObjectId| self.modes.iter().find(|mode| mode.proxy.id() == *id);
        let mut heads: Vec<Head> = self
            .heads
            .iter()
            .map(|known| {
                let own: Vec<_> = known.modes.iter().filter_map(|m| mode(&m.id())).collect();
                let current = known.current.as_ref().and_then(mode).map(|mode| mode.mode);
                Head {
                    modes: own.iter().map(|mode| mode.mode).collect(),
                    preferred: own.iter().find(|m| m.preferred).map(|m| m.mode),
                    // A custom mode is not among the head's own.
                    mode: current.filter(|_| known.head.enabled),
                    ..known.head.clone()
                }
            })
            .collect();
        name_primary(&mut heads);
        heads
    }
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}
struct Watcher(Arc<Shared>);
impl Watcher {
    fn with<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        change(&mut self.0.state.lock().unwrap_or_else(PoisonError::into_inner))
    }
    fn head(&self, proxy: &ZwlrOutputHeadV1, change: impl FnOnce(&mut KnownHead)) {
        self.with(|state| {
            if let Some(known) = state.heads.iter_mut().find(|k| k.proxy == *proxy) {
                change(known);
            }
        });
    }
}
impl Dispatch<WlRegistry, ()> for Watcher {
    fn event(
        this: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            let manager = registry.bind(name, version.min(4), queue, ());
            this.with(|state| state.manager = Some(manager));
        }
    }
}
impl Dispatch<ZwlrOutputManagerV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => this.with(|state| {
                state.heads.push(KnownHead {
                    proxy: head,
                    head: Head {
                        scale: 1.,
                        ..Default::default()
                    },
                    modes: vec![],
                    current: None,
                });
            }),
            zwlr_output_manager_v1::Event::Done { serial } => {
                this.with(|state| {
                    state.serial = serial;
                    state.published = state.read();
                });
                this.0.changed.notify_all();
            }
            zwlr_output_manager_v1::Event::Finished => this.with(|state| state.closed = true),
            _ => {}
        }
    }
    event_created_child!(Watcher, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}
impl Dispatch<ZwlrOutputHeadV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_output_head_v1::Event;
        if matches!(event, Event::Finished) {
            this.with(|state| state.heads.retain(|known| known.proxy != *proxy));
            if proxy.version() >= 3 {
                proxy.release();
            }
            return;
        }
        this.head(proxy, |known| match event {
            Event::Name { name } => known.head.name = name,
            Event::Description { description } => known.head.description = description,
            Event::Make { make } => known.head.make = make,
            Event::Model { model } => known.head.model = model,
            Event::SerialNumber { serial_number } => known.head.serial = serial_number,
            Event::Mode { mode } => known.modes.push(mode),
            Event::Enabled { enabled } => known.head.enabled = enabled != 0,
            Event::CurrentMode { mode } => known.current = Some(mode.id()),
            Event::Position { x, y } => known.head.position = (x, y),
            Event::Transform { transform } => {
                known.head.transform = match transform {
                    WEnum::Value(value) => value as u32,
                    WEnum::Unknown(value) => value,
                }
            }
            Event::Scale { scale } => known.head.scale = scale,
            _ => {}
        });
    }
    event_created_child!(Watcher, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}
impl Dispatch<ZwlrOutputModeV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_output_mode_v1::Event;
        this.with(|state| {
            if matches!(event, Event::Finished) {
                state.modes.retain(|known| known.proxy != *proxy);
                for head in &mut state.heads {
                    head.modes.retain(|mode| mode != proxy);
                }
                if proxy.version() >= 3 {
                    proxy.release();
                }
                return;
            }
            let at = state.modes.iter().position(|known| known.proxy == *proxy);
            let at = at.unwrap_or_else(|| {
                state.modes.push(KnownMode {
                    proxy: proxy.clone(),
                    mode: Mode::default(),
                    preferred: false,
                });
                state.modes.len() - 1
            });
            let known = &mut state.modes[at];
            match event {
                Event::Size { width, height } => {
                    (known.mode.width, known.mode.height) = (width as u32, height as u32);
                }
                Event::Refresh { refresh } => known.mode.refresh_mhz = refresh as u32,
                Event::Preferred => known.preferred = true,
                _ => {}
            }
        });
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Taken,
    Refused,
    Outdated,
}
impl Dispatch<ZwlrOutputConfigurationV1, mpsc::Sender<Outcome>> for Watcher {
    fn event(
        _: &mut Self,
        proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        done: &mpsc::Sender<Outcome>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let outcome = match event {
            zwlr_output_configuration_v1::Event::Succeeded => Outcome::Taken,
            zwlr_output_configuration_v1::Event::Cancelled => Outcome::Outdated,
            _ => Outcome::Refused,
        };
        proxy.destroy();
        let _ = done.send(outcome);
    }
}
delegate_noop!(Watcher: ignore ZwlrOutputConfigurationHeadV1);

struct Link {
    shared: Arc<Shared>,
    connection: Connection,
    queue: QueueHandle<Watcher>,
}
static LINK: Mutex<Option<Arc<Link>>> = Mutex::new(None);

fn link() -> Result<Arc<Link>> {
    let mut slot = LINK.lock().unwrap_or_else(PoisonError::into_inner);
    let open = |link: &&Arc<Link>| {
        let state = link.shared.state.lock();
        !state.unwrap_or_else(PoisonError::into_inner).closed
    };
    if let Some(link) = slot.as_ref().filter(open) {
        return Ok(link.clone());
    }
    *slot = None;
    let connection = crate::connect()?;
    let mut events = connection.new_event_queue();
    let queue = events.handle();
    connection.display().get_registry(&queue, ());
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        changed: Condvar::new(),
    });
    let mut watcher = Watcher(shared.clone());
    // Globals, then the heads with their modes.
    events.roundtrip(&mut watcher)?;
    if watcher.with(|state| state.manager.is_none()) {
        bail!("the compositor has no wlr-output-management");
    }
    events.roundtrip(&mut watcher)?;
    let link = Arc::new(Link {
        shared: shared.clone(),
        connection,
        queue,
    });
    std::thread::Builder::new()
        .name("displays".into())
        .spawn(move || {
            while events.blocking_dispatch(&mut watcher).is_ok() {}
            watcher.with(|state| state.closed = true);
            shared.changed.notify_all();
        })?;
    *slot = Some(link.clone());
    Ok(link)
}
pub(crate) fn available() -> bool {
    link().is_ok()
}
pub(crate) fn heads() -> Result<Vec<Head>> {
    let link = link()?;
    let state = link.shared.state.lock();
    Ok(state
        .unwrap_or_else(PoisonError::into_inner)
        .published
        .clone())
}
pub(crate) fn apply(changes: &[Change]) -> Result<()> {
    let link = link()?;
    // A display that comes or goes meanwhile outdates the configuration.
    for _ in 0..4 {
        let (done, outcome) = mpsc::channel();
        let serial = {
            let state = link.shared.state.lock();
            let state = state.unwrap_or_else(PoisonError::into_inner);
            let manager = state.manager.as_ref().context("the compositor left")?;
            let configuration = manager.create_configuration(state.serial, &link.queue, done);
            for known in &state.heads {
                let change = changes.iter().find(|c| c.name == known.head.name);
                configure(&link, &state, &configuration, known, change)?;
            }
            configuration.apply();
            state.serial
        };
        link.connection.flush()?;
        match outcome
            .recv_timeout(APPLY)
            .context("the compositor did not answer a display change")?
        {
            Outcome::Taken => {
                // The change is reported as events of its own; what follows reads them.
                wait(&link, Duration::from_millis(500), |heads| {
                    changes.iter().all(|change| {
                        heads
                            .iter()
                            .find(|head| head.name == change.name)
                            .is_none_or(|head| change.enabled.is_none_or(|on| on == head.enabled))
                    })
                });
                return Ok(());
            }
            Outcome::Refused => bail!("the compositor refused the display layout"),
            Outcome::Outdated => {
                let state = link.shared.state.lock();
                let state = state.unwrap_or_else(PoisonError::into_inner);
                let _ = link.shared.changed.wait_timeout_while(
                    state,
                    Duration::from_millis(500),
                    |state| state.serial == serial && !state.closed,
                );
            }
        }
    }
    bail!("the displays kept changing while the layout was applied")
}
fn wait(link: &Link, timeout: Duration, met: impl Fn(&[Head]) -> bool) {
    let state = link.shared.state.lock();
    let state = state.unwrap_or_else(PoisonError::into_inner);
    let _ = link
        .shared
        .changed
        .wait_timeout_while(state, timeout, |state| {
            !state.closed && !met(&state.published)
        });
}
fn configure(
    link: &Link,
    state: &State,
    configuration: &ZwlrOutputConfigurationV1,
    known: &KnownHead,
    change: Option<&Change>,
) -> Result<()> {
    if !change
        .and_then(|change| change.enabled)
        .unwrap_or(known.head.enabled)
    {
        configuration.disable_head(&known.proxy);
        return Ok(());
    }
    let head = configuration.enable_head(&known.proxy, &link.queue, ());
    let Some(change) = change else {
        return Ok(());
    };
    if let Some(wanted) = change.mode {
        let own: Vec<_> = known
            .modes
            .iter()
            .filter_map(|mode| state.modes.iter().find(|known| known.proxy == *mode))
            .collect();
        let listed: Vec<Mode> = own.iter().map(|mode| mode.mode).collect();
        let near = nearest(&listed, wanted)
            .filter(|mode| mode.refresh_mhz.abs_diff(wanted.refresh_mhz) <= 500);
        match near.and_then(|near| own.iter().find(|mode| mode.mode == near)) {
            Some(mode) => head.set_mode(&mode.proxy),
            None => head.set_custom_mode(
                wanted.width as i32,
                wanted.height as i32,
                wanted.refresh_mhz as i32,
            ),
        }
    }
    if let Some((x, y)) = change.position {
        head.set_position(x, y);
    }
    if let Some(scale) = change.scale {
        head.set_scale(scale);
    }
    if let Some(turn) = change
        .transform
        .and_then(|turn| wayland_client::protocol::wl_output::Transform::try_from(turn).ok())
    {
        head.set_transform(turn);
    }
    Ok(())
}
