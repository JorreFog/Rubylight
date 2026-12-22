//! Captures an output of a Wayland compositor: through `ext-image-copy-capture-v1`, else through
//! `wlr-screencopy-unstable-v1`, into shared memory or a GPU buffer.
//!
//! Outside [`Capture::next`] one copy is always on its way: it is requested before the previous
//! picture is handed over, so the compositor fills it in the very refresh that shows something
//! new, and an idle desktop causes no copies.
#![cfg(target_os = "linux")]

mod buffer;
mod share;
mod state;

use buffer::{Buffer, Gbm, Returns};
pub use share::{Share, plan, shared_layouts};
use state::{Session, State};
use std::{
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use wayland_client::{Connection, DispatchError, EventQueue, backend::WaylandError};

/// Pictures in rotation: one being filled, the others with the consumer or free.
/// The encoder may hold two, the stream one to repeat and the newest one waits.
const BUFFERS: usize = 6;
/// How long a compositor may take to describe an output or answer the first request.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No Wayland compositor can be reached.
    Connect(String),
    /// The compositor offers neither capture protocol (GNOME and KDE: use the portal).
    Unsupported,
    /// There is no output of this name, or none at all.
    NoOutput(String),
    /// The output has another size or pixel format now. Open the capture again.
    Changed,
    /// The output is gone.
    OutputGone,
    /// No buffer could be made: the format or the GPU is not usable.
    Buffer(String),
    /// The compositor refused to copy the picture several times in a row.
    Refused,
    /// The connection broke.
    Lost(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(why) => write!(f, "no Wayland compositor: {why}"),
            Self::Unsupported => f.write_str(
                "the compositor supports neither ext-image-copy-capture nor wlr-screencopy",
            ),
            Self::NoOutput(name) if name.is_empty() => f.write_str("the compositor has no output"),
            Self::NoOutput(name) => write!(f, "the compositor has no output {name}"),
            Self::Changed => f.write_str("the output's mode or format changed"),
            Self::OutputGone => f.write_str("the output was removed"),
            Self::Buffer(why) => write!(f, "no capture buffer: {why}"),
            Self::Refused => f.write_str("the compositor refused to copy the output"),
            Self::Lost(why) => write!(f, "the compositor closed the connection: {why}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<WaylandError> for Error {
    fn from(error: WaylandError) -> Self {
        Self::Lost(error.to_string())
    }
}
impl From<DispatchError> for Error {
    fn from(error: DispatchError) -> Self {
        Self::Lost(error.to_string())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The connector's name, such as `DP-1`. The first output when `None`.
    pub output: Option<String>,
    /// Draw the cursor into the picture.
    pub cursor: bool,
    /// Prefer a format with 10 bits per colour where the compositor offers one.
    pub ten_bit: bool,
    /// Capture into GPU buffers; shared memory when `None`.
    pub dmabuf: Option<DmaBuf>,
}
#[derive(Clone, Debug, Default)]
pub struct DmaBuf {
    /// The render node of the GPU that reads the pictures. The compositor's own when `None`.
    /// When it is another one the buffers are made so that both can use them.
    pub node: Option<PathBuf>,
    /// The (fourcc, modifier) pairs the encoder can import. Everything the compositor offers
    /// when empty.
    pub accepted: Vec<(u32, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub description: String,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    /// `wl_output.transform`: 0 is upright.
    pub transform: i32,
    pub scale: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneLayout {
    pub offset: u32,
    pub stride: u32,
}

/// A captured picture. Its buffer returns to the capture when this is dropped, on any thread.
pub struct Frame {
    buffer: Arc<Buffer>,
    returns: Arc<Returns>,
    /// When the compositor showed the picture, `CLOCK_MONOTONIC`. 0 if it did not say.
    pub presented_ns: u64,
    /// When this process learned of the picture, `CLOCK_MONOTONIC`.
    pub arrived_ns: u64,
    /// What changed since the picture before. Empty: unknown, take everything as changed.
    pub damage: Vec<Rect>,
    /// `wl_output.transform` of the picture
    pub transform: u32,
    /// The first row in memory is the bottom one.
    pub upside_down: bool,
}
impl Frame {
    pub fn width(&self) -> u32 {
        self.buffer.width
    }
    pub fn height(&self) -> u32 {
        self.buffer.height
    }
    /// A DRM fourcc
    pub fn fourcc(&self) -> u32 {
        self.buffer.fourcc
    }
    /// The bytes of a row of the first plane
    pub fn stride(&self) -> u32 {
        self.buffer.planes[0].stride
    }
    /// A DRM format modifier; linear for shared memory.
    pub fn modifier(&self) -> u64 {
        self.buffer.modifier
    }
    /// The picture's bytes when it is in shared memory.
    pub fn bytes(&self) -> Option<&[u8]> {
        self.buffer.bytes()
    }
    /// Its planes when it is in a GPU buffer. The descriptors stay the frame's.
    pub fn dmabuf(&self) -> Option<impl Iterator<Item = (BorrowedFd<'_>, PlaneLayout)>> {
        let fds = self.buffer.fds();
        (!fds.is_empty()).then(|| {
            fds.iter()
                .map(AsFd::as_fd)
                .zip(self.buffer.planes.iter().copied())
        })
    }
    /// Names the buffer: imports of it can be kept by this, as long as the capture lives.
    pub fn buffer_id(&self) -> u64 {
        self.buffer.id
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        self.returns.give(&self.buffer.busy);
    }
}

pub fn monotonic_ns() -> u64 {
    // SAFETY: an all-zero timespec is valid and live.
    unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now);
        now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
    }
}

pub struct Capture {
    state: State,
    queue: EventQueue<State>,
    connection: Connection,
    /// The connection and the return of a buffer it waits for
    events: OwnedFd,
    failures: u32,
}

impl Capture {
    /// The outputs of the compositor this process is in.
    pub fn list() -> Result<Vec<Output>, Error> {
        let (_, _, state) = connect(&Options::default())?;
        Ok(state.outputs())
    }

    pub fn open(options: &Options) -> Result<Self, Error> {
        let (connection, mut queue, mut state) = connect(options)?;
        let handle = queue.handle();
        state.choose_output(options.output.as_deref().unwrap_or(""))?;
        state.start(&handle)?;
        let events = watch(&[connection.as_fd(), state.returns.fd().as_fd()])
            .map_err(|e| Error::Buffer(e.to_string()))?;
        let end = Instant::now() + PATIENCE;
        while !state.described() {
            state.check()?;
            if !wait(&connection, &events, &mut queue, &mut state, Some(end))? {
                return Err(Error::Refused);
            }
        }
        state.make_buffers(&handle, options)?;
        if options.dmabuf.is_some() {
            // A compositor ends the connection over a buffer its GPU refuses; memory still works.
            queue
                .roundtrip(&mut state)
                .map_err(|e| Error::Buffer(format!("the compositor refused a GPU buffer: {e}")))?;
        }
        let mut capture = Self {
            state,
            queue,
            connection,
            events,
            failures: 0,
        };
        capture.request();
        capture.connection.flush()?;
        Ok(capture)
    }
    pub fn outputs(&self) -> Vec<Output> {
        self.state.outputs()
    }
    /// Which protocol is in use, for the log.
    pub fn protocol(&self) -> &'static str {
        match self.state.session {
            Session::Ext { .. } => "ext-image-copy-capture-v1",
            _ => "wlr-screencopy-v1",
        }
    }
    /// How GPU buffers are shared with the GPU that reads them; `None` with shared memory.
    pub fn share(&self) -> Option<Share> {
        self.state.share
    }

    fn request(&mut self) {
        let handle = self.queue.handle();
        self.state.request(&handle);
    }

    /// The next picture that shows something new, or `None` when there is none by `deadline`.
    /// The first one comes at once.
    pub fn next(&mut self, deadline: Option<Instant>) -> Result<Option<Frame>, Error> {
        // The consumer may have returned the buffer this was waiting for.
        self.request();
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            self.state.check()?;
            if let Some(frame) = self.state.ready.take() {
                self.failures = 0;
                self.request();
                self.connection.flush()?;
                return Ok(Some(frame));
            }
            if std::mem::take(&mut self.state.failed) {
                self.failures += 1;
                if self.failures > 10 {
                    return Err(Error::Refused);
                }
                // An output that is just being set up refuses copies for a moment.
                std::thread::sleep(Duration::from_millis(u64::from(self.failures) * 2));
            }
            self.request();
            if !wait(
                &self.connection,
                &self.events,
                &mut self.queue,
                &mut self.state,
                deadline,
            )? {
                return Ok(None);
            }
        }
    }

    /// Readable when [`Self::next`] has something to do.
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        self.events.as_fd()
    }
}

fn connect(options: &Options) -> Result<(Connection, EventQueue<State>, State), Error> {
    let connection = Connection::connect_to_env().map_err(|e| Error::Connect(e.to_string()))?;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    let mut state = State::new(options.cursor).map_err(|e| Error::Connect(e.to_string()))?;
    connection.display().get_registry(&handle, ());
    // The globals, then what the outputs say about themselves.
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    Ok((connection, queue, state))
}

/// A descriptor that is readable while one of `fds` is.
fn watch(fds: &[BorrowedFd<'_>]) -> std::io::Result<OwnedFd> {
    // SAFETY: a new descriptor, owned here alone, and live events for the calls that read them.
    unsafe {
        let all = libc::epoll_create1(libc::EPOLL_CLOEXEC);
        if all < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let all = OwnedFd::from_raw_fd(all);
        for fd in fds {
            let mut event = libc::epoll_event {
                events: libc::EPOLLIN as u32,
                u64: 0,
            };
            if libc::epoll_ctl(
                all.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                fd.as_raw_fd(),
                &mut event,
            ) < 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(all)
    }
}

/// Sends requests, waits for the compositor and handles what it sent. False at the deadline.
fn wait(
    connection: &Connection,
    events: &OwnedFd,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Option<Instant>,
) -> Result<bool, Error> {
    if queue.dispatch_pending(state)? > 0 {
        return Ok(true);
    }
    connection.flush()?;
    let Some(guard) = queue.prepare_read() else {
        return Ok(true);
    };
    loop {
        let timeout = deadline.map(|end| end.saturating_duration_since(Instant::now()));
        let limit = timeout.map(|left| libc::timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos().into(),
        });
        let mut poll = libc::pollfd {
            fd: events.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live pollfd, and a live timespec or null.
        let ready = unsafe {
            libc::ppoll(
                &mut poll,
                1,
                limit.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                std::ptr::null(),
            )
        };
        if ready == 0 {
            return Ok(false);
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Error::Lost(error.to_string()));
        }
        break;
    }
    // The caller looks for a free buffer after this, so nothing is missed.
    state.returns.seen();
    match guard.read() {
        Ok(_) => {}
        // Another reader was faster.
        Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(error.into()),
    }
    queue.dispatch_pending(state)?;
    Ok(true)
}

/// Whether GPU buffers can be made on `node`, or on any GPU.
pub fn gpu_buffers(node: Option<&std::path::Path>) -> Result<(), Error> {
    Gbm::open(node).map(|_| ())
}
