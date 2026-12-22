//! Captures an output through the desktop's own screen cast, for desktops without the capture
//! protocols of wlroots: GNOME through Mutter's interface, KDE through KWin's, and any other
//! through the screen-sharing portal, where the user approves it once. The pictures come from
//! PipeWire, in the compositor's GPU buffers or in shared memory.
#![cfg(target_os = "linux")]

#[cfg(test)]
mod early_tests;
mod kwin;
mod layouts;
mod mutter;
mod portal;
mod stream;

pub use kwin::VirtualOutput;
use std::{
    os::fd::{BorrowedFd, OwnedFd},
    path::PathBuf,
    time::{Duration, Instant},
};
pub use stream::{Error, Frame, PlaneLayout};

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The compositor's connection; `None` on X11.
    pub connection: Option<wayland_client::Connection>,
    /// The connector's name, such as `DP-1`. The first output, or the one the user picks, when
    /// `None`.
    pub output: Option<String>,
    /// Draw the cursor into the picture.
    pub cursor: bool,
    /// The most pictures the desktop may send. KWin sends each as it is drawn.
    pub refresh_mhz: u32,
    /// Take GPU buffers of these layouts. Shared memory when empty.
    pub modifiers: Vec<u64>,
    /// Where the portal's permission is kept, so that it asks only once.
    pub permission: Option<PathBuf>,
}

/// What the desktop answered: where its pictures are, and what keeps them coming.
struct Cast {
    remote: Option<OwnedFd>,
    node: u32,
    /// The size the stream has to have, where asking for another would change the display.
    size: Option<(u32, u32)>,
    /// Dropping it ends the cast.
    _session: Box<dyn Send>,
}

/// Which way a capture takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Mutter,
    Kwin,
    Portal,
}
impl Way {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mutter => "org.gnome.Mutter.ScreenCast",
            Self::Kwin => "zkde_screencast_unstable_v1",
            Self::Portal => "org.freedesktop.portal.ScreenCast",
        }
    }
}

pub struct Capture {
    // Before the cast: the stream ends first.
    stream: stream::Stream,
    _cast: Cast,
    way: Way,
}
impl Capture {
    /// Opens the first way that works. Only the portal asks the user.
    pub fn open(options: &Options) -> Result<Self, Error> {
        let mut refused = Vec::new();
        for way in [Way::Mutter, Way::Kwin, Way::Portal] {
            match Self::open_way(way, options) {
                Ok(capture) => return Ok(capture),
                Err(Error::Unsupported) => {}
                Err(error) => refused.push(format!("{}: {error}", way.name())),
            }
        }
        Err(match refused.is_empty() {
            true => Error::Unsupported,
            false => Error::Refused(refused.join("; ")),
        })
    }
    pub fn open_way(way: Way, options: &Options) -> Result<Self, Error> {
        let cast = match way {
            Way::Mutter => mutter::cast(options),
            Way::Kwin => kwin::cast(options),
            Way::Portal => portal::cast(options),
        }?;
        let Cast {
            remote,
            node,
            size,
            _session,
        } = cast;
        let stream = stream::Stream::open(remote, node, options, way == Way::Kwin, size)?;
        Ok(Self {
            stream,
            _cast: Cast {
                remote: None,
                node,
                size,
                _session,
            },
            way,
        })
    }
    pub fn protocol(&self) -> &'static str {
        self.way.name()
    }
    /// The newest picture, or `None` when there is no new one by `deadline`.
    pub fn next(&mut self, deadline: Option<Instant>) -> Result<Option<Frame>, Error> {
        loop {
            if let Some(frame) = self.stream.take()? {
                return Ok(Some(frame));
            }
            let timeout = match deadline.map(|end| end.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => return Ok(None),
                Some(left) => left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32,
                None => -1,
            };
            stream::wait(self.stream.poll_fd(), timeout);
        }
    }
    /// Readable when [`Self::next`] has something to do.
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        self.stream.poll_fd()
    }
}
pub use layouts::{Gpu, gpu};
