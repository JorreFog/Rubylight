//! The Wayland compositor's outputs, kept current by its events.
use crate::{Output, RECT, Shared};
use anyhow::{Context, Result};
use std::{
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

/// The compositor's socket: the one the environment names, else the only one in the runtime
/// folder, for a host started before the session's environment reached its service.
pub(crate) fn display_socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    if let Some(name) = std::env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty()) {
        // An absolute name replaces the folder.
        let path = runtime.join(name);
        return path.exists().then_some(path);
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(runtime)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("wayland-"))
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty())
        })
        .filter(|path| UnixStream::connect(path).is_ok())
        .collect();
    if found.len() == 1 { found.pop() } else { None }
}
/// A new connection to the desktop's compositor.
pub fn connect() -> Result<Connection> {
    let path = display_socket().context("no Wayland compositor is running for this user")?;
    let stream = UnixStream::connect(&path)
        .with_context(|| format!("connecting to the compositor at {}", path.display()))?;
    Connection::from_socket(stream).context("connecting to the compositor")
}

struct Known {
    global: u32,
    output: WlOutput,
    xdg: Option<ZxdgOutputV1>,
    pending: Output,
    logical: Option<(i32, i32, i32, i32)>,
    position: (i32, i32),
    ready: bool,
}
struct Watcher {
    shared: Arc<Shared>,
    manager: Option<ZxdgOutputManagerV1>,
    known: Vec<Known>,
}
impl Watcher {
    fn known(&mut self, global: u32) -> Option<&mut Known> {
        self.known.iter_mut().find(|known| known.global == global)
    }
    fn publish(&self) {
        let outputs = self
            .known
            .iter()
            .filter(|known| known.ready)
            .map(|known| {
                let mut output = known.pending.clone();
                let (x, y, width, height) = known
                    .logical
                    .filter(|(_, _, width, height)| *width > 0 && *height > 0)
                    .unwrap_or_else(|| {
                        let (width, height) = output.pixels();
                        let scale = output.scale.max(1);
                        (
                            known.position.0,
                            known.position.1,
                            width as i32 / scale,
                            height as i32 / scale,
                        )
                    });
                output.rect = RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                };
                if output.name.is_empty() {
                    output.name = format!("output-{}", known.global);
                }
                output
            })
            .collect();
        self.shared.publish(outputs);
    }
    fn add_xdg(&mut self, queue: &QueueHandle<Self>) {
        let Some(manager) = &self.manager else {
            return;
        };
        for known in &mut self.known {
            if known.xdg.is_none() {
                known.xdg = Some(manager.get_xdg_output(&known.output, queue, known.global));
            }
        }
    }
}
impl Dispatch<WlRegistry, ()> for Watcher {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_output" => {
                    let output = registry.bind::<WlOutput, _, _>(name, version.min(4), queue, name);
                    state.known.push(Known {
                        global: name,
                        output,
                        xdg: None,
                        pending: Output {
                            scale: 1,
                            global: name,
                            ..Default::default()
                        },
                        logical: None,
                        position: (0, 0),
                        ready: false,
                    });
                    state.add_xdg(queue);
                }
                "zxdg_output_manager_v1" => {
                    state.manager = Some(registry.bind(name, version.min(3), queue, ()));
                    state.add_xdg(queue);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(at) = state.known.iter().position(|known| known.global == name) {
                    let known = state.known.remove(at);
                    if let Some(xdg) = known.xdg {
                        xdg.destroy();
                    }
                    if known.output.version() >= 3 {
                        known.output.release();
                    }
                    state.publish();
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<WlOutput, u32> for Watcher {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let version = output.version();
        let Some(known) = state.known(*global) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x,
                y,
                make,
                model,
                transform,
                ..
            } => {
                known.position = (x, y);
                known.pending.make = make;
                known.pending.model = model;
                known.pending.transform = match transform {
                    WEnum::Value(value) => value as u32,
                    WEnum::Unknown(value) => value,
                };
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let current = match flags {
                    WEnum::Value(flags) => flags.contains(wl_output::Mode::Current),
                    WEnum::Unknown(_) => true,
                };
                if current {
                    known.pending.mode = (width.max(0) as u32, height.max(0) as u32);
                    known.pending.refresh_mhz = refresh.max(0) as u32;
                }
                if version < 2 {
                    known.ready = true;
                    state.publish();
                }
            }
            wl_output::Event::Scale { factor } => known.pending.scale = factor,
            wl_output::Event::Name { name } => known.pending.name = name,
            wl_output::Event::Description { description } => {
                known.pending.description = description;
            }
            wl_output::Event::Done => {
                known.ready = true;
                state.publish();
            }
            _ => {}
        }
    }
}
impl Dispatch<ZxdgOutputV1, u32> for Watcher {
    fn event(
        state: &mut Self,
        xdg: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let version = xdg.version();
        let Some(known) = state.known(*global) else {
            return;
        };
        let logical = known.logical.get_or_insert((0, 0, 0, 0));
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => (logical.0, logical.1) = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                (logical.2, logical.3) = (width, height);
            }
            zxdg_output_v1::Event::Name { name } if known.pending.name.is_empty() => {
                known.pending.name = name;
            }
            zxdg_output_v1::Event::Description { description }
                if known.pending.description.is_empty() =>
            {
                known.pending.description = description;
            }
            zxdg_output_v1::Event::Done if version < 3 => state.publish(),
            _ => {}
        }
    }
}
delegate_noop!(Watcher: ignore ZxdgOutputManagerV1);

pub(crate) fn watch(shared: &Arc<Shared>) -> Result<()> {
    let connection = connect()?;
    let (ready, first) = mpsc::channel();
    let watched = shared.clone();
    std::thread::Builder::new()
        .name("outputs".into())
        .spawn(move || {
            let mut events = connection.new_event_queue();
            let queue = events.handle();
            connection.display().get_registry(&queue, ());
            let mut watcher = Watcher {
                shared: watched.clone(),
                manager: None,
                known: vec![],
            };
            // Globals, then the outputs' own events, then those of their xdg_output.
            let mut result = Ok(0);
            for _ in 0..3 {
                result = result.and_then(|_| events.roundtrip(&mut watcher));
            }
            let started = result.is_ok();
            let _ = ready.send(result.map(|_| ()));
            if started {
                while events.blocking_dispatch(&mut watcher).is_ok() {}
                tracing::info!("the compositor's connection for outputs ended");
            }
            watched.close();
        })?;
    first
        .recv_timeout(Duration::from_secs(5))
        .context("the compositor does not answer")?
        .context("the compositor refused the connection")
}
