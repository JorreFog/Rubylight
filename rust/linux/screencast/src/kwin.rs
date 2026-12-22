//! KDE: KWin's own protocol, for its displays and for virtual ones it makes. KWin offers it
//! only to programs whose installed desktop entry asks for `zkde_screencast_unstable_v1`, which
//! Rubylight's does, and asks nobody then.
use crate::{Cast, Error, Options, stream::wait};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self as stream, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::{Pointer, ZkdeScreencastUnstableV1},
};

#[derive(Default)]
struct State {
    manager: Option<ZkdeScreencastUnstableV1>,
    outputs: Vec<Output>,
    node: Option<Result<u32, String>>,
}
struct Output {
    proxy: WlOutput,
    name: String,
    mode: (u32, u32),
    turned: bool,
}
struct Session {
    stream: ZkdeScreencastStreamUnstableV1,
    connection: Connection,
    _events: EventQueue<State>,
}
impl Session {
    fn close(&self) {
        if self.stream.is_alive() {
            self.stream.close();
        }
        let _ = self.connection.flush();
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}
impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        if interface == ZkdeScreencastUnstableV1::interface().name {
            state.manager = Some(registry.bind(name, version.min(4), queue, ()));
        } else if interface == WlOutput::interface().name {
            state.outputs.push(Output {
                proxy: registry.bind(name, version.min(4), queue, state.outputs.len()),
                name: String::new(),
                mode: (0, 0),
                turned: false,
            });
        }
    }
}
impl Dispatch<WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[*index];
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => {
                output.mode = (width.max(0) as u32, height.max(0) as u32);
            }
            wl_output::Event::Geometry {
                transform: WEnum::Value(turn),
                ..
            } => output.turned = turn as u32 & 1 == 1,
            _ => {}
        }
    }
}
impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: stream::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            stream::Event::Created { node } => state.node = Some(Ok(node)),
            stream::Event::Failed { error } => state.node = Some(Err(error)),
            stream::Event::Closed => {
                state.node = Some(Err("KWin ended the screen cast".into()));
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ignore ZkdeScreencastUnstableV1);

/// How long KWin may take to start a stream.
const PATIENCE: Duration = Duration::from_secs(20);
/// What KWin puts before the names of virtual displays.
const VIRTUAL: &str = "Virtual-";

struct Client {
    connection: Connection,
    events: EventQueue<State>,
    state: State,
    manager: ZkdeScreencastUnstableV1,
}
fn lost(error: impl std::fmt::Display) -> Error {
    Error::Refused(error.to_string())
}
impl Client {
    fn open(connection: Connection) -> Result<Self, Error> {
        let mut events = connection.new_event_queue();
        connection.display().get_registry(&events.handle(), ());
        let mut state = State::default();
        events.roundtrip(&mut state).map_err(lost)?;
        let manager = state.manager.clone().ok_or(Error::Unsupported)?;
        events.roundtrip(&mut state).map_err(lost)?;
        Ok(Self {
            connection,
            events,
            state,
            manager,
        })
    }
    /// Waits for the stream's node.
    fn start(mut self, stream: ZkdeScreencastStreamUnstableV1) -> Result<(u32, Session), Error> {
        let end = Instant::now() + PATIENCE;
        let answer = loop {
            if let Some(answer) = self.state.node.take() {
                break answer;
            }
            self.events
                .dispatch_pending(&mut self.state)
                .map_err(lost)?;
            if self.state.node.is_some() {
                continue;
            }
            self.connection.flush().map_err(lost)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err("KWin started no stream".into());
            }
            if let Some(guard) = self.events.prepare_read() {
                wait(guard.connection_fd(), left.as_millis().max(1) as i32);
                // Nothing to read is no error; a lost connection shows in the next dispatch.
                let _ = guard.read();
            }
        };
        let session = Session {
            stream,
            connection: self.connection,
            _events: self.events,
        };
        Ok((answer.map_err(Error::Refused)?, session))
    }
}

pub(crate) fn cast(options: &Options) -> Result<Cast, Error> {
    let client = Client::open(options.connection.clone().ok_or(Error::Unsupported)?)?;
    let wanted = options.output.as_deref();
    let output = client
        .state
        .outputs
        .iter()
        .find(|output| wanted.is_none_or(|wanted| wanted == output.name))
        .ok_or_else(|| Error::Refused("KWin does not show that display".into()))?;
    let (width, height) = output.mode;
    let size = if output.turned {
        (height, width)
    } else {
        (width, height)
    };
    let size = (output.name.starts_with(VIRTUAL) && width > 0).then_some(size);
    let output = output.proxy.clone();
    let pointer = if options.cursor {
        Pointer::Embedded
    } else {
        Pointer::Hidden
    };
    let queue = client.events.handle();
    let stream = client
        .manager
        .stream_output(&output, pointer.into(), &queue, ());
    let (node, session) = client.start(stream)?;
    Ok(Cast {
        remote: None,
        node,
        size,
        _session: Box::new(session),
    })
}

/// A display KWin makes without hardware. Dropping it takes it away.
///
/// It comes with a stream of its own, which nobody plays: that one never offers more than the
/// 60 Hz the display starts with. A capture opens another by the display's name.
pub struct VirtualOutput {
    name: String,
    session: Session,
}
impl VirtualOutput {
    /// Whether KWin lets this program have one.
    pub fn available(connection: &Connection) -> bool {
        Client::open(connection.clone()).is_ok_and(|client| client.manager.version() >= 2)
    }
    /// `name` is unique among the user's displays: KWin remembers a display's place by it.
    pub fn create(
        connection: &Connection,
        name: &str,
        description: &str,
        size: (u32, u32),
    ) -> Result<Self, Error> {
        let client = Client::open(connection.clone())?;
        let (width, height) = (size.0 as i32, size.1 as i32);
        let queue = client.events.handle();
        let pointer = Pointer::Hidden.into();
        let stream = match client.manager.version() {
            4.. => client.manager.stream_virtual_output_with_description(
                name.into(),
                description.into(),
                width,
                height,
                1.,
                pointer,
                &queue,
                (),
            ),
            2.. => client.manager.stream_virtual_output(
                name.into(),
                width,
                height,
                1.,
                pointer,
                &queue,
                (),
            ),
            _ => return Err(Error::Unsupported),
        };
        let (_, session) = client.start(stream)?;
        Ok(Self {
            name: format!("{VIRTUAL}{name}"),
            session,
        })
    }
    /// Takes the display away now.
    pub fn close(&self) {
        self.session.close();
    }
    /// The connector's name.
    pub fn name(&self) -> &str {
        &self.name
    }
}
