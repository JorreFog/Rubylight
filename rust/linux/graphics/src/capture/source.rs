//! The compositor's pictures, whichever way the desktop gives them: the capture protocols of
//! wlroots and its kin, else the desktop's screen cast.
use anyhow::{Result, anyhow};
use rubylight_linux_screencast as cast;
use rubylight_linux_wlcapture::{self as wl, Error, Options, Share};
use std::{
    os::fd::{AsRawFd, BorrowedFd},
    time::Instant,
};

// One for each stream, so its size does not matter.
#[allow(clippy::large_enum_variant)]
pub(super) enum Source {
    Copy(wl::Capture),
    Cast {
        capture: cast::Capture,
        share: Option<Share>,
        /// Of the first picture. The stream follows a mode change by itself; the host does not.
        size: Option<(u32, u32)>,
    },
}
pub(super) enum Frame {
    Copy(wl::Frame),
    Cast(cast::Frame),
}
/// One plane of a GPU buffer: descriptor, offset and stride.
pub(super) type Plane = (i32, u32, u32);

impl Source {
    /// Opens the capture with GPU buffers when they are wanted. Where the compositor shares
    /// none, pictures come through shared memory and the encoder uploads them.
    pub fn open(options: &mut Options, refresh_mhz: u32) -> Result<Self> {
        let copy = match wl::Capture::open(options) {
            Err(Error::Buffer(why)) if options.dmabuf.is_some() => {
                tracing::warn!(%why, "the compositor shares no GPU buffers with the encoder's GPU; pictures are copied through memory, which costs latency");
                options.dmabuf = None;
                wl::Capture::open(options)
            }
            opened => opened,
        };
        match copy {
            Ok(capture) => Ok(Self::Copy(capture)),
            Err(Error::Unsupported | Error::Connect(_)) => Self::cast(options, refresh_mhz),
            Err(error) => Err(anyhow!(error)),
        }
    }
    fn cast(options: &mut Options, refresh_mhz: u32) -> Result<Self> {
        let connection = rubylight_linux_desktop::connect().ok();
        let shared = options.dmabuf.as_ref().and_then(|wanted| {
            let gpu = cast::gpu(connection.as_ref()?);
            wl::shared_layouts(gpu.device, wanted.node.as_deref(), &gpu.layouts)
        });
        if shared.is_none() {
            options.dmabuf = None;
        }
        let (modifiers, share) = shared.unzip();
        let mut wanted = cast::Options {
            connection,
            output: options.output.clone(),
            cursor: options.cursor,
            refresh_mhz,
            modifiers: modifiers.unwrap_or_default(),
            // Where the host keeps its own data.
            permission: rubylight_linux_io::user_folder::console_local_app_data()
                .ok()
                .flatten()
                .map(|data| data.join("rubylight/screen-sharing")),
        };
        let opened = match cast::Capture::open(&wanted) {
            Err(error) if !wanted.modifiers.is_empty() => {
                tracing::warn!(%error, "the desktop's screen cast shares no GPU buffers; pictures are copied through memory, which costs latency");
                options.dmabuf = None;
                wanted.modifiers.clear();
                cast::Capture::open(&wanted)
            }
            opened => opened,
        };
        match opened {
            Ok(capture) => Ok(Self::Cast {
                capture,
                share: share.filter(|_| options.dmabuf.is_some()),
                size: None,
            }),
            Err(error) => Err(anyhow!(
                "this desktop's screen cast is not available: {error}"
            )),
        }
    }
    pub fn protocol(&self) -> &'static str {
        match self {
            Self::Copy(capture) => capture.protocol(),
            Self::Cast { capture, .. } => capture.protocol(),
        }
    }
    pub fn share(&self) -> Option<Share> {
        match self {
            Self::Copy(capture) => capture.share(),
            Self::Cast { share, .. } => *share,
        }
    }
    pub fn next(&mut self, deadline: Option<Instant>) -> Result<Option<Frame>, Error> {
        match self {
            Self::Copy(capture) => Ok(capture.next(deadline)?.map(Frame::Copy)),
            Self::Cast { capture, size, .. } => match capture.next(deadline) {
                Ok(Some(frame)) => {
                    let now = (frame.width(), frame.height());
                    if *size.get_or_insert(now) != now {
                        return Err(Error::Changed);
                    }
                    Ok(Some(Frame::Cast(frame)))
                }
                Ok(None) => Ok(None),
                // The output changed or went; opening the cast again tells which.
                Err(error) => {
                    tracing::info!(%error, "the screen cast ended");
                    Err(Error::Changed)
                }
            },
        }
    }
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Copy(capture) => capture.poll_fd(),
            Self::Cast { capture, .. } => capture.poll_fd(),
        }
    }
}
macro_rules! both {
    ($self:ident, $frame:ident => $value:expr) => {
        match $self {
            Frame::Copy($frame) => $value,
            Frame::Cast($frame) => $value,
        }
    };
}
impl Frame {
    pub fn width(&self) -> u32 {
        both!(self, frame => frame.width())
    }
    pub fn height(&self) -> u32 {
        both!(self, frame => frame.height())
    }
    pub fn fourcc(&self) -> u32 {
        both!(self, frame => frame.fourcc())
    }
    pub fn stride(&self) -> u32 {
        both!(self, frame => frame.stride())
    }
    pub fn modifier(&self) -> u64 {
        both!(self, frame => frame.modifier())
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        both!(self, frame => frame.bytes())
    }
    pub fn presented_ns(&self) -> u64 {
        match self {
            Self::Copy(frame) => frame.presented_ns,
            Self::Cast(frame) => frame.presented_ns(),
        }
    }
    pub fn on_gpu(&self) -> bool {
        both!(self, frame => frame.dmabuf().is_some())
    }
    pub fn dmabuf(&self) -> Option<Vec<Plane>> {
        both!(self, frame => frame.dmabuf().map(|planes| {
            planes
                .map(|(fd, layout)| (fd.as_raw_fd(), layout.offset, layout.stride))
                .collect()
        }))
    }
}
