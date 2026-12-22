//! The PipeWire end of a screen cast.
use crate::Options;
use std::{
    ffi::{c_char, c_int, c_void},
    fmt,
    os::fd::{AsRawFd, BorrowedFd, IntoRawFd, OwnedFd},
    ptr::NonNull,
    sync::{Arc, Mutex, PoisonError},
};

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The desktop has no such interface.
    Unsupported,
    /// It said no, and this is why.
    Refused(String),
    /// The running cast ended.
    Lost(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("the desktop shares no screen"),
            Self::Refused(why) | Self::Lost(why) => f.write_str(why),
        }
    }
}
impl std::error::Error for Error {}
impl From<zbus::Error> for Error {
    fn from(error: zbus::Error) -> Self {
        Self::Refused(error.to_string())
    }
}

const PLANES: usize = 4;
#[repr(C)]
struct Raw {
    width: u32,
    height: u32,
    fourcc: u32,
    dmabuf: u32,
    planes: u32,
    bytes_length: u32,
    fds: [i32; PLANES],
    offsets: [u32; PLANES],
    strides: [u32; PLANES],
    modifier: u64,
    id: u64,
    presented_ns: u64,
    bytes: *const u8,
    buffer: *mut c_void,
    memory: *mut c_void,
}
unsafe extern "C" {
    fn rl_cast_open(
        remote: c_int,
        node: u32,
        refresh: u32,
        width: u32,
        height: u32,
        modifiers: *const u64,
        count: u32,
        patience_ms: u32,
        skip_unchanged: bool,
        message: *mut c_char,
        room: usize,
    ) -> *mut c_void;
    fn rl_cast_close(cast: *mut c_void);
    fn rl_cast_fd(cast: *const c_void) -> c_int;
    fn rl_cast_take(
        cast: *mut c_void,
        picture: *mut Raw,
        message: *mut c_char,
        room: usize,
    ) -> c_int;
    fn rl_cast_release(cast: *mut c_void, picture: *mut Raw);
}
const ROOM: usize = 256;
/// How long a compositor may take to start its stream.
const PATIENCE_MS: u32 = 5000;

/// The stream while it is open. Pictures outlive it.
struct Open(Mutex<Option<NonNull<c_void>>>);
// SAFETY: the C side takes PipeWire's lock in every call, and the mutex keeps close apart.
unsafe impl Send for Open {}
// SAFETY: as above.
unsafe impl Sync for Open {}
impl Open {
    fn with<R>(&self, run: impl FnOnce(*mut c_void) -> R) -> R {
        let cast = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        run(cast.map_or(std::ptr::null_mut(), NonNull::as_ptr))
    }
}
pub(crate) struct Stream {
    open: Arc<Open>,
    fd: c_int,
}
fn text(message: &[u8]) -> String {
    let end = message
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(message.len());
    String::from_utf8_lossy(&message[..end]).into_owned()
}
impl Stream {
    /// `unpaced`: KWin, which takes 0 for "as they are drawn" and marks unchanged pictures. `size`: no other than this.
    pub fn open(
        remote: Option<OwnedFd>,
        node: u32,
        options: &Options,
        unpaced: bool,
        size: Option<(u32, u32)>,
    ) -> Result<Self, Error> {
        let (width, height) = size.unwrap_or_default();
        let mut message = [0u8; ROOM];
        // SAFETY: the list and the buffer are live and passed with their sizes; the descriptor
        // is given away.
        let cast = unsafe {
            rl_cast_open(
                remote.map_or(-1, IntoRawFd::into_raw_fd),
                node,
                if unpaced {
                    0
                } else {
                    options.refresh_mhz.div_ceil(1000).max(1)
                },
                width,
                height,
                options.modifiers.as_ptr(),
                options.modifiers.len() as u32,
                PATIENCE_MS,
                // Checked with KWin only, whose moved cursor counts as a change.
                unpaced,
                message.as_mut_ptr().cast(),
                ROOM,
            )
        };
        let cast = NonNull::new(cast).ok_or_else(|| Error::Refused(text(&message)))?;
        // SAFETY: a live cast; its descriptor lives as long.
        let fd = unsafe { rl_cast_fd(cast.as_ptr()) };
        Ok(Self {
            open: Arc::new(Open(Mutex::new(Some(cast)))),
            fd,
        })
    }
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: open until this is dropped.
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
    pub fn take(&self) -> Result<Option<Frame>, Error> {
        let mut raw = std::mem::MaybeUninit::<Raw>::uninit();
        let mut message = [0u8; ROOM];
        let result = self.open.with(|cast| {
            // SAFETY: open while this lives; both outputs are live and of the size passed.
            unsafe { rl_cast_take(cast, raw.as_mut_ptr(), message.as_mut_ptr().cast(), ROOM) }
        });
        match result {
            0 => Ok(None),
            // SAFETY: filled when the result is positive.
            1.. => {
                let frame = Frame {
                    raw: unsafe { raw.assume_init() },
                    open: self.open.clone(),
                };
                frame.wait_drawn();
                Ok(Some(frame))
            }
            _ => Err(Error::Lost(text(&message))),
        }
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        let mut open = self.open.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cast) = open.take() {
            // SAFETY: closed once; pictures find it gone and keep their own memory.
            unsafe { rl_cast_close(cast.as_ptr()) };
        }
    }
}
/// Sleeps until `fd` can be read, at most `timeout` milliseconds; -1 for ever.
pub(crate) fn wait(fd: BorrowedFd<'_>, timeout: i32) {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one live entry.
    unsafe { libc::poll(&mut poll, 1, timeout) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneLayout {
    pub offset: u32,
    pub stride: u32,
}
/// A picture. The compositor gets its buffer back when this is dropped.
pub struct Frame {
    raw: Raw,
    open: Arc<Open>,
}
// SAFETY: the memory is read only, belongs to the picture, and the C side locks.
unsafe impl Send for Frame {}
// SAFETY: as above.
unsafe impl Sync for Frame {}
impl Frame {
    pub fn width(&self) -> u32 {
        self.raw.width
    }
    pub fn height(&self) -> u32 {
        self.raw.height
    }
    pub fn fourcc(&self) -> u32 {
        self.raw.fourcc
    }
    pub fn stride(&self) -> u32 {
        self.raw.strides[0]
    }
    pub fn modifier(&self) -> u64 {
        self.raw.modifier
    }
    /// CLOCK_MONOTONIC in nanoseconds, or 0 when the compositor gives none.
    pub fn presented_ns(&self) -> u64 {
        self.raw.presented_ns
    }
    /// The same for every picture in one buffer.
    pub fn buffer_id(&self) -> u64 {
        self.raw.id
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        (self.raw.dmabuf == 0 && !self.raw.bytes.is_null()).then(|| {
            // SAFETY: a mapping of at least this length that the picture owns a share of.
            unsafe { std::slice::from_raw_parts(self.raw.bytes, self.raw.bytes_length as usize) }
        })
    }
    pub fn dmabuf(&self) -> Option<impl Iterator<Item = (BorrowedFd<'_>, PlaneLayout)>> {
        (self.raw.dmabuf != 0).then(|| {
            (0..self.raw.planes as usize).map(|plane| {
                // SAFETY: open while the picture lives.
                let fd = unsafe { BorrowedFd::borrow_raw(self.raw.fds[plane]) };
                let layout = PlaneLayout {
                    offset: self.raw.offsets[plane],
                    stride: self.raw.strides[plane],
                };
                (fd, layout)
            })
        })
    }
    /// Compositors hand a GPU buffer over before the GPU is done with it, with a fence in the
    /// buffer to wait for. NVIDIA's driver attaches none: KWin finishes drawing first there.
    /// Not known of Mutter, and not tried on NVIDIA at all.
    fn wait_drawn(&self) {
        if let Some((fd, _)) = self.dmabuf().and_then(|mut planes| planes.next()) {
            wait(fd, 100);
        }
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: released once; without its stream only the memory is given up.
        self.open
            .with(|cast| unsafe { rl_cast_release(cast, &mut self.raw) });
    }
}
