//! This process's PipeWire connection: the graph's devices and program streams, the default
//! devices, and audio streams of 32-bit float samples.
use anyhow::{Context, Result, bail};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::NonNull,
    sync::{Arc, Mutex, PoisonError, Weak},
};

#[repr(C)]
struct RawNode {
    id: u32,
    serial: u64,
    pid: i32,
    channels: u32,
    running: i32,
    name: *const c_char,
    description: *const c_char,
    class: *const c_char,
    position: *const c_char,
    binary: *const c_char,
    app: *const c_char,
    driver: *const c_char,
}
type Changed = unsafe extern "C" fn(*mut c_void);
type Data = unsafe extern "C" fn(*mut c_void, *mut f32, u32, u32);
type State = unsafe extern "C" fn(*mut c_void, c_int, *const c_char);
unsafe extern "C" {
    fn rl_pw_open(changed: Changed, user: *mut c_void, error: *mut c_int) -> *mut c_void;
    fn rl_pw_close(pw: *mut c_void);
    fn rl_pw_broken(pw: *mut c_void) -> c_int;
    fn rl_pw_nodes(
        pw: *mut c_void,
        each: unsafe extern "C" fn(*mut c_void, *const RawNode),
        user: *mut c_void,
    );
    fn rl_pw_default(pw: *mut c_void, which: c_int) -> *mut c_char;
    fn rl_pw_set_metadata(
        pw: *mut c_void,
        subject: u32,
        key: *const c_char,
        kind: *const c_char,
        value: *const c_char,
    ) -> c_int;
    fn rl_pw_sync(pw: *mut c_void) -> c_int;
    fn rl_pw_create_sink(
        pw: *mut c_void,
        name: *const c_char,
        description: *const c_char,
        channels: u32,
        position: *const c_char,
        rate: u32,
        quantum: u32,
        error: *mut c_int,
    ) -> *mut c_void;
    fn rl_pw_destroy_proxy(pw: *mut c_void, proxy: *mut c_void);
    fn rl_pw_stream(
        pw: *mut c_void,
        kind: c_int,
        target: *const c_char,
        name: *const c_char,
        rate: u32,
        channels: u32,
        positions: *const u32,
        latency_frames: u32,
        data: Data,
        state: State,
        user: *mut c_void,
        error: *mut c_int,
    ) -> *mut c_void;
    fn rl_pw_stream_close(stream: *mut c_void);
}

/// One 5 ms packet at 48 kHz per cycle of the host's own sinks. PipeWire rounds what a stream asks
/// for down to a power of two, and with 256 frames up to a packet waited for the next cycle and
/// packets left 5.3 and 0 ms apart. Only a forced quantum may be another number.
const SINK_QUANTUM: u32 = 240;

/// A device or a program's stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Node {
    pub(crate) id: u32,
    pub(crate) serial: u64,
    pub(crate) pid: Option<u32>,
    pub(crate) channels: u32,
    pub(crate) running: bool,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) class: String,
    pub(crate) position: String,
    pub(crate) binary: String,
    pub(crate) app: String,
    pub(crate) driver: String,
}
impl Node {
    pub(crate) fn is_sink(&self) -> bool {
        matches!(self.class.as_str(), "Audio/Sink" | "Audio/Duplex")
    }
    pub(crate) fn plays(&self) -> bool {
        self.class == "Stream/Output/Audio"
    }
    /// The channel order as SPA channel numbers.
    pub(crate) fn positions(&self) -> Vec<u32> {
        let named: Vec<u32> = self
            .position
            .trim_matches(['[', ']', ' '])
            .split([',', ' '])
            .filter(|name| !name.is_empty())
            .map(channel_number)
            .collect();
        let count = if self.channels > 0 {
            self.channels as usize
        } else if named.is_empty() {
            2
        } else {
            named.len()
        };
        if named.len() == count {
            named
        } else {
            positions(count)
        }
    }
}
/// The SPA numbers of the channels Windows' speaker masks can name, by mask bit.
const CHANNELS: [(&str, u32); 11] = [
    ("FL", 3),
    ("FR", 4),
    ("FC", 5),
    ("LFE", 6),
    ("RL", 12),
    ("RR", 13),
    ("FLC", 14),
    ("FRC", 15),
    ("RC", 11),
    ("SL", 7),
    ("SR", 8),
];
fn channel_number(name: &str) -> u32 {
    if name == "MONO" {
        return 2;
    }
    CHANNELS
        .iter()
        .find(|(known, _)| *known == name)
        .map_or(0, |(_, number)| *number)
}
/// The Windows speaker mask of a channel order, 0 when a channel has no place in one.
pub(crate) fn mask(positions: &[u32]) -> u32 {
    let mut mask = 0;
    let mut last = -1;
    for position in positions {
        let Some(bit) = CHANNELS.iter().position(|(_, number)| number == position) else {
            return 0;
        };
        // The mask's order is the samples' order only when the bits rise.
        if bit as i32 <= last {
            return 0;
        }
        last = bit as i32;
        mask |= 1 << bit;
    }
    mask
}
/// Moonlight's and WAVE's channel order for `channels`: L R C LFE, back, side.
pub(crate) fn positions(channels: usize) -> Vec<u32> {
    let names: &[&str] = match channels {
        1 => return vec![2],
        2 => &["FL", "FR"],
        4 => &["FL", "FR", "RL", "RR"],
        6 => &["FL", "FR", "FC", "LFE", "RL", "RR"],
        8 => &["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"],
        _ => return vec![0; channels],
    };
    names.iter().map(|name| channel_number(name)).collect()
}
fn position_text(channels: usize) -> String {
    let names: Vec<_> = positions(channels)
        .iter()
        .filter_map(|number| CHANNELS.iter().find(|(_, known)| known == number))
        .map(|(name, _)| *name)
        .collect();
    names.join(",")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Default {
    Sink = 0,
    Source = 1,
    ConfiguredSink = 2,
    ConfiguredSource = 3,
}

type Listener = Arc<dyn Fn() + Send + Sync>;
static LISTENERS: Mutex<Vec<(u64, Listener)>> = Mutex::new(Vec::new());
static NEXT_LISTENER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Calls back on any change of the devices, program streams or defaults while it lives.
pub(crate) struct Watch(u64);
pub(crate) fn watch(listener: Listener) -> Watch {
    let id = NEXT_LISTENER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    listeners().push((id, listener));
    Watch(id)
}
fn listeners() -> std::sync::MutexGuard<'static, Vec<(u64, Listener)>> {
    LISTENERS.lock().unwrap_or_else(PoisonError::into_inner)
}
impl Drop for Watch {
    fn drop(&mut self) {
        listeners().retain(|(id, _)| *id != self.0);
    }
}
unsafe extern "C" fn changed(_user: *mut c_void) {
    let all: Vec<_> = listeners().iter().map(|(_, l)| l.clone()).collect();
    for listener in all {
        listener();
    }
}

pub(crate) struct Connection(NonNull<c_void>);
// SAFETY: every call takes the connection's own loop lock.
unsafe impl Send for Connection {}
// SAFETY: as above.
unsafe impl Sync for Connection {}
impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once; streams and sinks hold the connection.
        unsafe { rl_pw_close(self.0.as_ptr()) };
    }
}

static CONNECTION: Mutex<Option<Arc<Connection>>> = Mutex::new(None);

/// The process's connection, opened again when the server restarted.
pub(crate) fn connect() -> Result<Arc<Connection>> {
    let mut slot = CONNECTION.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(connection) = slot.as_ref().filter(|connection| !connection.broken()) {
        return Ok(connection.clone());
    }
    let mut error = 0;
    // SAFETY: `changed` ignores its argument; the error is written before the call returns.
    let raw = unsafe { rl_pw_open(changed, std::ptr::null_mut(), &mut error) };
    let raw = NonNull::new(raw)
        .ok_or_else(|| std::io::Error::from_raw_os_error(-error))
        .context("connecting to PipeWire; audio needs a running PipeWire session")?;
    let connection = Arc::new(Connection(raw));
    *slot = Some(connection.clone());
    Ok(connection)
}

fn text(value: &str) -> Result<CString> {
    CString::new(value).context("a device name with a NUL")
}
fn check(what: &str, result: c_int) -> Result<()> {
    if result < 0 {
        return Err(std::io::Error::from_raw_os_error(-result)).with_context(|| what.to_owned());
    }
    Ok(())
}

impl Connection {
    pub(crate) fn broken(&self) -> bool {
        // SAFETY: the connection is open.
        unsafe { rl_pw_broken(self.0.as_ptr()) != 0 }
    }
    pub(crate) fn nodes(&self) -> Vec<Node> {
        unsafe extern "C" fn each(user: *mut c_void, node: *const RawNode) {
            // SAFETY: `user` is the vector below; the node and its strings live for the call.
            unsafe {
                let text = |s: *const c_char| {
                    if s.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(s).to_string_lossy().into_owned()
                    }
                };
                let node = &*node;
                (*user.cast::<Vec<Node>>()).push(Node {
                    id: node.id,
                    serial: node.serial,
                    pid: u32::try_from(node.pid).ok().filter(|pid| *pid != 0),
                    channels: node.channels,
                    running: node.running != 0,
                    name: text(node.name),
                    description: text(node.description),
                    class: text(node.class),
                    position: text(node.position),
                    binary: text(node.binary),
                    app: text(node.app),
                    driver: text(node.driver),
                });
            }
        }
        let mut nodes = Vec::<Node>::new();
        // SAFETY: `each` runs only during the call.
        unsafe { rl_pw_nodes(self.0.as_ptr(), each, (&raw mut nodes).cast()) };
        nodes
    }
    pub(crate) fn default(&self, which: Default) -> Option<String> {
        // SAFETY: the returned text is ours to free.
        unsafe {
            let raw = rl_pw_default(self.0.as_ptr(), which as c_int);
            if raw.is_null() {
                return None;
            }
            let name = CStr::from_ptr(raw).to_string_lossy().into_owned();
            libc::free(raw.cast());
            Some(name).filter(|name| !name.is_empty())
        }
    }
    fn metadata(
        &self,
        subject: u32,
        key: &str,
        kind: Option<&str>,
        value: Option<&str>,
    ) -> Result<()> {
        let (key, kind, value) = (
            text(key)?,
            kind.map(text).transpose()?,
            value.map(text).transpose()?,
        );
        let raw = |value: &Option<CString>| value.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        // SAFETY: the texts live through the call; null removes the key.
        check("setting PipeWire's defaults", unsafe {
            rl_pw_set_metadata(
                self.0.as_ptr(),
                subject,
                key.as_ptr(),
                raw(&kind),
                raw(&value),
            )
        })?;
        // SAFETY: the connection is open.
        check("PipeWire", unsafe { rl_pw_sync(self.0.as_ptr()) })
    }
    /// Chooses the default device as the desktop's sound settings do; `None` lets the session
    /// manager pick.
    pub(crate) fn set_default(&self, source: bool, name: Option<&str>) -> Result<()> {
        let key = if source {
            "default.configured.audio.source"
        } else {
            "default.configured.audio.sink"
        };
        let value = name.map(|name| serde_json::json!({ "name": name }).to_string());
        self.metadata(
            0,
            key,
            value.as_ref().map(|_| "Spa:String:JSON"),
            value.as_deref(),
        )
    }
    /// Moves a program's stream to the sink with `serial`, or back to where it would go.
    pub(crate) fn move_stream(&self, node: u32, serial: Option<u64>) -> Result<()> {
        let value = serial.map(|serial| serial.to_string());
        self.metadata(
            node,
            "target.object",
            value.as_ref().map(|_| "Spa:Id"),
            value.as_deref(),
        )
    }
    /// A sink that plays nowhere, gone with the value or this process. Programs on it play
    /// [`SINK_QUANTUM`] frames per cycle.
    pub(crate) fn create_sink(
        self: &Arc<Self>,
        name: &str,
        description: &str,
        channels: usize,
    ) -> Result<VirtualSink> {
        let (c_name, description, position) = (
            text(name)?,
            text(description)?,
            text(&position_text(channels))?,
        );
        let mut error = 0;
        // SAFETY: the texts live through the call.
        let proxy = unsafe {
            rl_pw_create_sink(
                self.0.as_ptr(),
                c_name.as_ptr(),
                description.as_ptr(),
                channels as u32,
                position.as_ptr(),
                48_000,
                SINK_QUANTUM,
                &mut error,
            )
        };
        let proxy = NonNull::new(proxy)
            .ok_or_else(|| std::io::Error::from_raw_os_error(-error))
            .context("creating a virtual sink")?;
        Ok(VirtualSink {
            proxy,
            connection: self.clone(),
        })
    }
    pub(crate) fn stream(
        self: &Arc<Self>,
        open: Open<'_>,
        sink: Arc<dyn Samples>,
    ) -> Result<Stream> {
        let target = open.target.map(text).transpose()?;
        let name = text(open.name)?;
        let user = Box::new(User {
            samples: sink,
            failed: Mutex::new(None),
        });
        thread_local! {
            // A cycle this thread misses is sound the stream misses. Not every PipeWire version
            // raises a client's data thread itself.
            static RAISED: crate::sched::Raised = crate::sched::Raised::realtime(20);
        }
        unsafe extern "C" fn data(
            user: *mut c_void,
            samples: *mut f32,
            frames: u32,
            channels: u32,
        ) {
            RAISED.with(|_| ());
            // SAFETY: the user data outlives the stream; the buffer holds that many samples.
            unsafe {
                let samples =
                    std::slice::from_raw_parts_mut(samples, frames as usize * channels as usize);
                (*user.cast::<User>())
                    .samples
                    .process(samples, channels as usize);
            }
        }
        unsafe extern "C" fn state(user: *mut c_void, state: c_int, error: *const c_char) {
            // PW_STREAM_STATE_ERROR, and PW_STREAM_STATE_UNCONNECTED: the target went.
            if state > 0 {
                return;
            }
            // SAFETY: as above; the error text lives for the call.
            unsafe {
                let user = &*user.cast::<User>();
                let error = if error.is_null() {
                    "the audio device went away".to_owned()
                } else {
                    CStr::from_ptr(error).to_string_lossy().into_owned()
                };
                *user.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                user.samples.ended();
            }
        }
        let mut error = 0;
        // SAFETY: every pointer lives through the call, and `user` until the stream is closed.
        let raw = unsafe {
            rl_pw_stream(
                self.0.as_ptr(),
                open.kind as c_int,
                target.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()),
                name.as_ptr(),
                open.rate,
                open.positions.len() as u32,
                open.positions.as_ptr(),
                open.latency_frames,
                data,
                state,
                (&raw const *user).cast_mut().cast(),
                &mut error,
            )
        };
        let Some(raw) = NonNull::new(raw) else {
            let said = user
                .failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let error = std::io::Error::from_raw_os_error(-error);
            bail!(
                "opening an audio stream: {}",
                said.unwrap_or_else(|| error.to_string())
            );
        };
        Ok(Stream {
            raw,
            user,
            connection: self.clone(),
        })
    }
}

pub(crate) struct VirtualSink {
    proxy: NonNull<c_void>,
    connection: Arc<Connection>,
}
// SAFETY: used only through the connection's lock.
unsafe impl Send for VirtualSink {}
// SAFETY: as above.
unsafe impl Sync for VirtualSink {}
impl VirtualSink {
    pub(crate) fn alive(&self) -> bool {
        !self.connection.broken()
    }
}
impl Drop for VirtualSink {
    fn drop(&mut self) {
        // SAFETY: the proxy belongs to the open connection and is destroyed once.
        unsafe { rl_pw_destroy_proxy(self.connection.0.as_ptr(), self.proxy.as_ptr()) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// What plays on the sink `target`, or on the default one.
    SinkCapture = 0,
    Play = 1,
    /// A microphone other programs record from, named `target`.
    Microphone = 2,
    /// What one program's stream plays; `target` is its serial.
    AppCapture = 3,
}
pub(crate) struct Open<'a> {
    pub(crate) kind: Kind,
    pub(crate) target: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) rate: u32,
    pub(crate) positions: &'a [u32],
    pub(crate) latency_frames: u32,
}
/// The other end of a stream. Runs on PipeWire's data thread, so it must not block.
pub(crate) trait Samples: Send + Sync {
    /// Reads captured samples, or writes every one to play.
    fn process(&self, samples: &mut [f32], channels: usize);
    fn ended(&self) {}
}
struct User {
    samples: Arc<dyn Samples>,
    failed: Mutex<Option<String>>,
}
pub(crate) struct Stream {
    raw: NonNull<c_void>,
    user: Box<User>,
    connection: Arc<Connection>,
}
// SAFETY: used only through the connection's lock.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}
impl Stream {
    /// Why the stream ended, once it has.
    pub(crate) fn check(&self) -> Result<()> {
        if let Some(error) = &*self
            .user
            .failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            bail!("the audio stream ended: {error}");
        }
        if self.connection.broken() {
            bail!("the connection to PipeWire ended");
        }
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: closed once; no callback runs after it, and `user` drops afterwards.
        unsafe { rl_pw_stream_close(self.raw.as_ptr()) };
    }
}

/// `weak` for callers that must not keep the connection.
#[allow(dead_code)]
pub(crate) fn existing() -> Weak<Connection> {
    CONNECTION
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map_or_else(Weak::new, Arc::downgrade)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_masks_follow_the_channel_order() {
        assert_eq!(mask(&positions(2)), 0x3);
        assert_eq!(mask(&positions(6)), 0x3f);
        assert_eq!(mask(&positions(8)), 0x63f);
        assert_eq!(mask(&[4, 3]), 0);
        let node = Node {
            position: "FL,FR,FC,LFE,SL,SR".into(),
            channels: 6,
            ..std::default::Default::default()
        };
        assert_eq!(mask(&node.positions()), 0x60f);
        assert_eq!(position_text(6), "FL,FR,FC,LFE,RL,RR");
    }
}
