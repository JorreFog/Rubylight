//! Virtual displays on Linux: a safe wrapper around the `rubylight_vdisplay` kernel module.
//!
//! [`Driver::open`] opens the control node, [`Driver::create`] plugs a monitor into the
//! driver's DRM device, and the returned [`Display`] hands over what the compositor shows on
//! it. Dropping the last [`Display`] unplugs the monitor, at once or after its grace period.
//!
//! Every operation also exists on a [`fake::FakeDriver`], which needs no kernel module: code
//! that takes a [`Driver`] and a [`Display`] cannot tell the two apart.
//!
//! ```no_run
//! use rubylight_linux_vdisplay::{Driver, DisplayConfig, Mode, Properties};
//! use std::time::Duration;
//!
//! # fn main() -> Result<(), rubylight_linux_vdisplay::Error> {
//! let driver = Driver::open()?;
//! let mut config = DisplayConfig::for_client([7; 16], "Living room", Mode::new(2560, 1440, 119_880));
//! config.properties = Properties::CURSOR | Properties::VRR;
//! let display = driver.create(&config)?;
//! loop {
//!     let ready = display.wait(Some(Duration::from_millis(500)))?;
//!     if ready.gone {
//!         break;
//!     }
//!     if let Some(frame) = display.acquire()? {
//!         // GPU path: frame.dmabuf() and frame.fence(). CPU path:
//!         let image = frame.map()?;
//!         let first_row = image.row(0);
//!         # let _ = first_row;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
#![cfg(target_os = "linux")]

pub mod edid;
pub mod fake;
mod kernel;
mod map;
pub mod uapi;

use std::fmt;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use map::{CpuImage, bytes_per_pixel};

/// Where udev puts the driver's control node.
pub const CONTROL_NODE: &str = "/dev/rubylight-vdisplay";

/// Why an operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The control node does not exist: the module is not installed or not loaded.
    NotInstalled,
    /// The control node exists and this user may not open it.
    PermissionDenied,
    /// The module speaks another major version of the interface.
    Incompatible {
        driver_major: u32,
        driver_minor: u32,
    },
    /// This user creates and removes displays faster than the driver allows; try again soon.
    TooFast,
    /// Every connector, the one asked for, or this user's share of them, is taken.
    NoFreeDisplay,
    /// Another live owner has a display with this identity.
    IdentityInUse,
    /// The display was removed, or the module is unloading.
    Gone,
    /// Too many frames are held; drop one first.
    TooManyFrames,
    /// A value the driver would refuse; the text names it.
    Invalid(&'static str),
    /// The driver or the system refused the operation.
    Os {
        operation: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(
                f,
                "the virtual display driver is not loaded ({CONTROL_NODE} does not exist)"
            ),
            Self::PermissionDenied => write!(f, "no permission to open {CONTROL_NODE}"),
            Self::Incompatible {
                driver_major,
                driver_minor,
            } => write!(
                f,
                "the virtual display driver speaks interface {driver_major}.{driver_minor}, \
                 this program {}.{}",
                uapi::ABI_MAJOR,
                uapi::ABI_MINOR
            ),
            Self::TooFast => write!(f, "virtual displays are being created too fast"),
            Self::NoFreeDisplay => write!(f, "no free virtual display"),
            Self::IdentityInUse => write!(f, "this client already has a virtual display"),
            Self::Gone => write!(f, "the virtual display was removed"),
            Self::TooManyFrames => write!(f, "too many virtual display frames are held"),
            Self::Invalid(what) => write!(f, "invalid virtual display request: {what}"),
            Self::Os { operation, source } => write!(f, "{operation}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Os { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

macro_rules! bit_set {
    ($(#[$doc:meta])* $name:ident: $repr:ty { $($(#[$bit_doc:meta])* $bit:ident = $value:expr;)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub struct $name($repr);

        impl $name {
            $($(#[$bit_doc])* pub const $bit: Self = Self($value);)*

            #[must_use]
            pub const fn empty() -> Self {
                Self(0)
            }
            #[must_use]
            pub const fn bits(self) -> $repr {
                self.0
            }
            /// Keeps bits this version does not know.
            #[must_use]
            pub const fn from_bits(bits: $repr) -> Self {
                Self(bits)
            }
            #[must_use]
            pub const fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }
            #[must_use]
            pub const fn without(self, other: Self) -> Self {
                Self(self.0 & !other.0)
            }
        }

        impl std::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }
        }

        impl std::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, other: Self) {
                self.0 |= other.0;
            }
        }
    };
}

bit_set! {
    /// What the loaded driver can do.
    Features: u64 {
        FRAMES = uapi::FEATURE_FRAMES;
        CURSOR = uapi::FEATURE_CURSOR;
        HDR = uapi::FEATURE_HDR;
        VRR = uapi::FEATURE_VRR;
        PLANE_TRANSFORM = uapi::FEATURE_PLANE_TRANSFORM;
        COLOR = uapi::FEATURE_COLOR;
        EXPLICIT_SYNC = uapi::FEATURE_EXPLICIT_SYNC;
        /// Buffers of another GPU come back as that GPU's own, never mapped or moved.
        IMPORT_PASSTHROUGH = uapi::FEATURE_IMPORT_PASSTHROUGH;
        REATTACH = uapi::FEATURE_REATTACH;
        CURSOR_HOTSPOT = uapi::FEATURE_CURSOR_HOTSPOT;
        PHASE = uapi::FEATURE_PHASE;
    }
}

bit_set! {
    /// What a display offers the compositor, and so what its consumer has to handle. With
    /// none set every frame is the finished picture at the size of the mode.
    Properties: u32 {
        /// HDR metadata and wide colorspaces: read [`FrameInfo::hdr`] and `colorspace`.
        HDR = uapi::DISPLAY_HDR;
        /// Variable refresh rate.
        VRR = uapi::DISPLAY_VRR;
        /// The cursor is not in the frames: draw what [`Display::cursor`] returns. Without
        /// it the compositor draws the cursor into the picture.
        CURSOR = uapi::DISPLAY_CURSOR;
        /// Apply [`FrameInfo::source`], `destination` and `rotation`.
        TRANSFORM = uapi::DISPLAY_TRANSFORM;
        /// Apply [`Display::color`].
        COLOR = uapi::DISPLAY_COLOR;
        /// Frames become ready at the vblank that shows them, not at the commit.
        AT_VBLANK = uapi::DISPLAY_AT_VBLANK;
        /// Warm standby: the monitor stays plugged in, its vblanks slow to 4 Hz and frames
        /// wake nobody. [`Display::set_standby`] switches it.
        STANDBY = uapi::DISPLAY_STANDBY;
    }
}

/// Pixels and an exact refresh rate of `refresh_num / refresh_den` Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
}

impl Mode {
    /// A refresh in millihertz. The rounded NTSC rates (23.976, 59.94, 119.88, 143.86 Hz and
    /// so on) become the exact `n * 1000 / 1001` they stand for.
    #[must_use]
    pub fn new(width: u32, height: u32, refresh_mhz: u32) -> Self {
        let whole = refresh_mhz.div_ceil(1000);
        let ntsc = (u64::from(whole) * 1_000_000 + 500) / 1001;
        let (refresh_num, refresh_den) =
            if !refresh_mhz.is_multiple_of(1000) && u64::from(refresh_mhz).abs_diff(ntsc) <= 5 {
                (whole.saturating_mul(1000), 1001)
            } else {
                (refresh_mhz, 1000)
            };
        Self {
            width,
            height,
            refresh_num,
            refresh_den,
        }
    }

    #[must_use]
    pub const fn exact(width: u32, height: u32, refresh_num: u32, refresh_den: u32) -> Self {
        Self {
            width,
            height,
            refresh_num,
            refresh_den,
        }
    }

    #[must_use]
    pub fn refresh_mhz(&self) -> u32 {
        let den = u64::from(self.refresh_den.max(1));
        u32::try_from((u64::from(self.refresh_num) * 1000 + den / 2) / den).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn period(&self) -> Duration {
        Duration::from_nanos(
            u64::from(self.refresh_den) * 1_000_000_000 / u64::from(self.refresh_num.max(1)),
        )
    }
}

/// What the loaded driver reports about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverInfo {
    pub abi: (u32, u32),
    pub version: String,
    pub features: Features,
    pub max_displays: u32,
    pub max_modes: u32,
    pub max_held_frames: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub min_refresh_mhz: u32,
    pub max_refresh_mhz: u32,
    pub max_cursor_size: u32,
    /// `/dev/dri/cardN` as `(major, minor)`.
    pub drm_node: (u32, u32),
}

/// The monitor to plug in.
#[derive(Clone, Debug)]
pub struct DisplayConfig {
    /// Names the client. The same identity gets the same connector while it is free and takes
    /// over its display during the grace period. All zero: anonymous.
    pub identity: [u8; 16],
    /// For logs and [`Driver::list`]; cut at 31 bytes.
    pub name: String,
    /// At least one; the first is the preferred mode.
    pub modes: Vec<Mode>,
    pub properties: Properties,
    /// The monitor's EDID, normally from [`edid::Edid::build`]. Empty: none, and compositors
    /// then tell displays apart by connector name only.
    pub edid: Vec<u8>,
    pub physical_mm: (u32, u32),
    /// 8 to 16; 0 picks 8, or 10 with [`Properties::HDR`].
    pub max_bpc: u32,
    /// How long the monitor stays plugged in after its owner is gone.
    pub grace: Duration,
    /// A connector from 1, or `None` to let the identity choose.
    pub slot: Option<u32>,
    /// Fail with [`Error::NoFreeDisplay`] rather than take another slot.
    pub exact_slot: bool,
    /// Plug a fresh monitor in even when this identity's display is in its grace period.
    pub no_reattach: bool,
    /// Up to how many vblanks a held frame may delay the compositor's next flip. The
    /// compositor waits only while a frame it wants back is held, so a consumer that keeps up
    /// costs it nothing. [`Self::for_client`] picks the safe 1. With `0` a frame held past
    /// the next vblank may be torn: copy, release, and retry on [`Released::overrun`].
    pub hold_vblanks: u32,
    /// The lowest refresh with VRR; 0 picks a third of the mode's.
    pub vrr_min_mhz: u32,
}

impl DisplayConfig {
    /// A display for one client: identity, name and a matching EDID.
    #[must_use]
    pub fn for_client(identity: [u8; 16], name: &str, mode: Mode) -> Self {
        Self {
            identity,
            name: name.to_owned(),
            modes: vec![mode],
            properties: Properties::empty(),
            edid: edid::Edid::for_client(identity, name, mode).build(),
            physical_mm: edid::physical_size_mm(mode.width, mode.height),
            max_bpc: 0,
            grace: Duration::ZERO,
            slot: None,
            exact_slot: false,
            no_reattach: false,
            hold_vblanks: 1,
            vrr_min_mhz: 0,
        }
    }
}

/// Changes to a live display; `None` keeps a field.
#[derive(Clone, Debug, Default)]
pub struct Reconfigure {
    pub modes: Option<Vec<Mode>>,
    pub edid: Option<Vec<u8>>,
    pub properties: Option<Properties>,
    pub physical_mm: Option<(u32, u32)>,
    pub max_bpc: Option<u32>,
    pub grace: Option<Duration>,
    pub hold_vblanks: Option<u32>,
    pub vrr_min_mhz: Option<u32>,
    /// Report the monitor unplugged and plugged in again, for compositors that read the mode
    /// list only then (wlroots). The connector and this [`Display`] stay.
    pub replug: bool,
}

/// One display the driver has, whoever owns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedDisplay {
    pub display_id: u32,
    pub slot: u32,
    pub connector_id: u32,
    pub connector: String,
    pub name: String,
    pub uid: u32,
    /// Zero unless this user owns it.
    pub identity: [u8; 16],
    pub owned: bool,
    pub active: bool,
    pub grace_left: Option<Duration>,
}

/// How a compositor finds the display.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayId {
    pub display_id: u32,
    pub slot: u32,
    /// As compositors name it, for example `Virtual-3`.
    pub connector: String,
    pub connector_id: u32,
    pub crtc_id: u32,
    /// New for every plug-in, never reused; frames and states carry it.
    pub generation: u64,
    /// This call took over the display from its grace period.
    pub reattached: bool,
}

/// What [`Display::wait`] woke up for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ready {
    /// [`Display::acquire`] has a new frame.
    pub frame: bool,
    /// [`Display::state`] or [`Display::cursor`] changed since it was last called.
    pub state: bool,
    /// The display is gone; every call fails with [`Error::Gone`].
    pub gone: bool,
}

impl Ready {
    #[must_use]
    pub const fn any(self) -> bool {
        self.frame || self.state || self.gone
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

/// CTA-861 static metadata, in its units: chromaticities in 0.00002, luminance in cd/m2, the
/// minimum in 0.0001 cd/m2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HdrMetadata {
    /// 0 SDR, 1 traditional HDR gamma, 2 PQ, 3 HLG.
    pub eotf: u8,
    pub primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    pub max_mastering_luminance: u16,
    pub min_mastering_luminance: u16,
    pub max_cll: u16,
    pub max_fall: u16,
}

/// Where one plane of a frame lies in its DMA-BUF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plane {
    pub offset: u32,
    pub stride: u32,
}

/// Everything about a frame but its pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    /// Counts every frame the compositor committed, from 1.
    pub sequence: u64,
    /// [`DisplayId::generation`].
    pub generation: u64,
    /// The same for all frames shown from one buffer, never reused: cache imports by it.
    pub buffer_id: u64,
    /// Frames replaced by newer ones since the last acquire.
    pub dropped: u64,
    /// CLOCK_MONOTONIC ns: the compositor's commit reached the driver.
    pub commit_ns: u64,
    /// CLOCK_MONOTONIC ns: the frame became ready.
    pub publish_ns: u64,
    /// CLOCK_MONOTONIC ns: the vblank it is due at.
    pub vblank_ns: u64,
    pub width: u32,
    pub height: u32,
    /// `DRM_FORMAT_*`.
    pub fourcc: u32,
    /// `None`: the compositor gave none; import without one.
    pub modifier: Option<u64>,
    pub planes: Vec<Plane>,
    /// The buffer belongs to another DRM device or allocator, not to the driver.
    pub imported: bool,
    pub mode_width: u32,
    pub mode_height: u32,
    pub refresh_mhz: u32,
    /// Crop as `x, y, width, height` in 1/65536 pixel.
    pub source: [u32; 4],
    pub destination: Rect,
    /// `DRM_MODE_ROTATE_* | DRM_MODE_REFLECT_*`; 1 is upright.
    pub rotation: u32,
    /// `DRM_MODE_COLORIMETRY_*`; 9 is BT.2020 RGB.
    pub colorspace: u32,
    pub max_bpc: u32,
    pub hdr: Option<HdrMetadata>,
    pub color_serial: u64,
    /// What changed since the last acquired frame, in buffer coordinates.
    pub damage: Vec<Rect>,
    pub full_damage: bool,
    /// The first frame after a mode change.
    pub after_modeset: bool,
    /// Acquired before; only from [`Display::acquire_latest`].
    pub repeated: bool,
}

/// The result of giving a frame back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Released {
    /// The compositor got the buffer back before this release, so what was read may be torn.
    pub overrun: bool,
}

/// The cursor plane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub serial: u64,
    pub visible: bool,
    /// Top left of the image on the display.
    pub x: i32,
    pub y: i32,
    pub hotspot: Option<(i32, i32)>,
    pub update_ns: u64,
    /// The current image, or `None` when `known_image` named it or there is none.
    pub image: Option<CursorImage>,
    /// Pass this to the next [`Display::cursor`].
    pub image_serial: u64,
}

/// Premultiplied `DRM_FORMAT_ARGB8888` (bytes B, G, R, A).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CursorImage {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
}

/// When each step of turning the display on happened, CLOCK_MONOTONIC ns, 0 until then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnOn {
    /// [`Driver::create`] plugged the monitor in, or standby ended.
    pub on_ns: u64,
    pub hotplug_ns: u64,
    /// The compositor read the connector.
    pub probe_ns: u64,
    pub modeset_ns: u64,
    pub first_frame_ns: u64,
    pub first_acquire_ns: u64,
}

/// What the compositor made of the display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub serial: u64,
    pub generation: u64,
    /// The compositor lit the display.
    pub active: bool,
    pub vrr_enabled: bool,
    pub properties: Properties,
    /// The mode the compositor set, which need not be one the display offered.
    pub mode: Option<Mode>,
    pub colorspace: u32,
    pub max_bpc: u32,
    pub hdr: Option<HdrMetadata>,
    pub color_serial: u64,
    pub cursor_serial: u64,
    pub turn_on: TurnOn,
}

/// The colour pipeline for [`Properties::COLOR`]: degamma, matrix, gamma. Empty tables are
/// linear.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Color {
    pub serial: u64,
    pub degamma: Vec<[u16; 3]>,
    /// Row major.
    pub ctm: Option<[f64; 9]>,
    pub gamma: Vec<[u16; 3]>,
}

/// A change to the vblank grid. The timer moves there by at most `max_slew` per vblank.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhaseRequest {
    /// Put vblanks at this CLOCK_MONOTONIC time plus whole periods.
    pub anchor_ns: Option<u64>,
    /// Move the grid once; positive is later.
    pub shift_ns: Option<i64>,
    /// Run faster by so many parts per billion, within 5,000,000 (0.5 %).
    pub rate_ppb: Option<i32>,
    /// `None`: 1/64 of a period.
    pub max_slew: Option<Duration>,
}

/// Where the vblank grid is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Phase {
    pub last_vblank_ns: u64,
    pub next_vblank_ns: u64,
    pub vblank_count: u64,
    pub period_ps: u64,
    /// The part of the last request still to be slewed.
    pub pending_ns: i64,
}

/// Counters since the display was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub commits: u64,
    pub frames: u64,
    pub acquired: u64,
    pub dropped: u64,
    pub overruns: u64,
    pub held_vblanks: u64,
    pub unchanged: u64,
    pub cursor_updates: u64,
    pub cursor_images: u64,
    pub modesets: u64,
    pub vblanks: u64,
    pub vblanks_missed: u64,
    pub vblank_late_sum_ns: u64,
    pub vblank_late_max_ns: u64,
    pub acquire_delay_sum_ns: u64,
    pub acquire_delay_max_ns: u64,
    pub held_now: u64,
}

pub(crate) trait DriverOps: Send + Sync {
    fn info(&self) -> &DriverInfo;
    fn create(&self, config: &DisplayConfig) -> Result<Display>;
    fn list(&self) -> Result<Vec<ListedDisplay>>;
}

pub(crate) trait DisplayOps: Send + Sync {
    fn poll_fd(&self) -> BorrowedFd<'_>;
    fn wait(&self, timeout: Option<Duration>) -> Result<Ready>;
    fn acquire(&self, repeat: bool) -> Result<Option<RawFrame>>;
    fn export(&self, info: &FrameInfo) -> Result<Vec<OwnedFd>>;
    fn release(&self, sequence: u64, read_fence: Option<BorrowedFd<'_>>) -> Result<Released>;
    fn configure(&self, change: &Reconfigure) -> Result<()>;
    fn state(&self) -> Result<State>;
    fn cursor(&self, known_image: u64) -> Result<Cursor>;
    fn color(&self) -> Result<Color>;
    fn phase(&self, request: Option<&PhaseRequest>) -> Result<Phase>;
    fn stats(&self) -> Result<Stats>;
    fn destroy(&self) -> Result<()>;
}

pub(crate) struct RawFrame {
    pub info: FrameInfo,
    pub fence: Option<OwnedFd>,
}

/// The loaded driver.
#[derive(Clone)]
pub struct Driver {
    ops: Arc<dyn DriverOps>,
}

impl fmt::Debug for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Driver").field(self.ops.info()).finish()
    }
}

impl Driver {
    /// Open [`CONTROL_NODE`] and check that the driver speaks this crate's interface.
    pub fn open() -> Result<Self> {
        Self::open_at(Path::new(CONTROL_NODE))
    }

    pub fn open_at(path: &Path) -> Result<Self> {
        Ok(Self {
            ops: Arc::new(kernel::KernelDriver::open(path)?),
        })
    }

    #[must_use]
    pub fn info(&self) -> &DriverInfo {
        self.ops.info()
    }

    /// Plug a monitor in. Returns without waiting for the compositor.
    pub fn create(&self, config: &DisplayConfig) -> Result<Display> {
        if config.modes.is_empty() {
            return Err(Error::Invalid("a display needs a mode"));
        }
        self.ops.create(config)
    }

    pub fn list(&self) -> Result<Vec<ListedDisplay>> {
        self.ops.list()
    }
}

struct DisplayInner {
    id: DisplayId,
    ops: Box<dyn DisplayOps>,
    buffers: map::BufferCache,
}

/// A plugged-in monitor. Clones share it; it is unplugged when the last clone and the last
/// [`Frame`] are dropped.
#[derive(Clone)]
pub struct Display {
    inner: Arc<DisplayInner>,
}

impl fmt::Debug for Display {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Display").field(&self.inner.id).finish()
    }
}

impl Display {
    pub(crate) fn from_ops(id: DisplayId, ops: Box<dyn DisplayOps>) -> Self {
        Self {
            inner: Arc::new(DisplayInner {
                id,
                ops,
                buffers: map::BufferCache::default(),
            }),
        }
    }

    #[must_use]
    pub fn id(&self) -> &DisplayId {
        &self.inner.id
    }

    /// Readable (`POLLIN`) with a new frame, `POLLPRI` with new state or cursor, `POLLHUP`
    /// once the display is gone. For epoll or tokio's `AsyncFd`; do not read from it.
    #[must_use]
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        self.inner.ops.poll_fd()
    }

    /// Wait for a frame, a state or cursor change, or removal. `None` waits forever; nothing
    /// is set in the result after a timeout.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<Ready> {
        self.inner.ops.wait(timeout)
    }

    /// The newest frame, or `None` when it was acquired before. Never blocks.
    pub fn acquire(&self) -> Result<Option<Frame>> {
        self.acquire_with(false)
    }

    /// The newest frame even when it was acquired before: a picture of a static desktop.
    /// `None` only while nothing has been shown.
    pub fn acquire_latest(&self) -> Result<Option<Frame>> {
        self.acquire_with(true)
    }

    fn acquire_with(&self, repeat: bool) -> Result<Option<Frame>> {
        Ok(self.inner.ops.acquire(repeat)?.map(|raw| Frame {
            display: self.clone(),
            info: raw.info,
            fence: raw.fence,
            released: false,
        }))
    }

    /// Change the live display, with at most one hotplug event for the compositor.
    pub fn configure(&self, change: &Reconfigure) -> Result<()> {
        if change.modes.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::Invalid("a display needs a mode"));
        }
        self.inner.ops.configure(change)
    }

    /// Offer `mode` as the preferred one of a live display.
    pub fn set_mode(&self, mode: Mode, replug: bool) -> Result<()> {
        self.configure(&Reconfigure {
            modes: Some(vec![mode]),
            replug,
            ..Reconfigure::default()
        })
    }

    /// Report the monitor unplugged and plugged in again. The connector, this [`Display`] and
    /// its frames stay; the compositor starts over with the output.
    pub fn replug(&self) -> Result<()> {
        self.configure(&Reconfigure {
            replug: true,
            ..Reconfigure::default()
        })
    }

    /// Wait for the first frame of a display just plugged in; `false` on timeout.
    ///
    /// Weston 16 can miss a monitor that comes back while it still turns the output off, and
    /// then leaves the output dark. Without a frame for a second this replugs the monitor.
    pub fn wait_lit(&self, timeout: Duration) -> Result<bool> {
        let start = Instant::now();
        let mut replug_at = Duration::from_secs(1);
        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Ok(false);
            }
            let ready = self.wait(Some(replug_at.min(timeout).saturating_sub(elapsed)))?;
            if ready.frame {
                return Ok(true);
            }
            if ready.gone {
                return Err(Error::Gone);
            }
            if ready.state {
                // Reading it clears the event, so that the next wait sleeps.
                self.state()?;
                self.cursor(0)?;
            }
            if start.elapsed() >= replug_at {
                if !self.state()?.active {
                    self.replug()?;
                }
                replug_at *= 2;
            }
        }
    }

    /// Enter or leave [`Properties::STANDBY`]. The compositor sees no hotplug event.
    pub fn set_standby(&self, standby: bool) -> Result<()> {
        let now = self.state()?.properties;
        let properties = if standby {
            now | Properties::STANDBY
        } else {
            now.without(Properties::STANDBY)
        };
        self.configure(&Reconfigure {
            properties: Some(properties),
            ..Reconfigure::default()
        })
    }

    pub fn state(&self) -> Result<State> {
        self.inner.ops.state()
    }

    /// The cursor, with its image unless `known_image` is the current one (0: always).
    pub fn cursor(&self, known_image: u64) -> Result<Cursor> {
        self.inner.ops.cursor(known_image)
    }

    pub fn color(&self) -> Result<Color> {
        self.inner.ops.color()
    }

    pub fn phase(&self) -> Result<Phase> {
        self.inner.ops.phase(None)
    }

    pub fn set_phase(&self, request: &PhaseRequest) -> Result<Phase> {
        self.inner.ops.phase(Some(request))
    }

    pub fn stats(&self) -> Result<Stats> {
        self.inner.ops.stats()
    }

    /// Unplug the monitor now, without its grace period, whoever still holds a clone.
    /// Returns without waiting for the compositor.
    pub fn remove(self) -> Result<()> {
        self.inner.ops.destroy()
    }
}

/// A frame the compositor finished or is finishing. It is the compositor's own buffer: read
/// it promptly and drop it.
pub struct Frame {
    display: Display,
    info: FrameInfo,
    fence: Option<OwnedFd>,
    released: bool,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("info", &self.info)
            .field("fenced", &self.fence.is_some())
            .finish()
    }
}

impl Frame {
    #[must_use]
    pub fn info(&self) -> &FrameInfo {
        &self.info
    }

    /// A `sync_file` that signals when the picture is complete, or `None` when it is. GPU
    /// readers must wait for it; [`Self::map`] does.
    #[must_use]
    pub fn fence(&self) -> Option<BorrowedFd<'_>> {
        self.fence.as_ref().map(AsFd::as_fd)
    }

    /// The buffer's DMA-BUFs, one per entry of [`FrameInfo::planes`]. The fds stay the same
    /// for every frame with this `buffer_id`, so exporting costs one ioctl per buffer.
    pub fn dmabuf(&self) -> Result<Arc<[OwnedFd]>> {
        let inner = &self.display.inner;
        inner
            .buffers
            .fds(&self.info, || inner.ops.export(&self.info))
    }

    /// Wait until the picture is complete. `false` after the timeout.
    pub fn wait_rendered(&self, timeout: Option<Duration>) -> Result<bool> {
        match self.fence() {
            None => Ok(true),
            Some(fence) => map::wait_fence(fence, timeout),
        }
    }

    /// The pixels, for software encoders: waits for the fence, then maps the buffer. The
    /// mapping is kept for the buffer's next frame.
    pub fn map(&self) -> Result<CpuImage<'_>> {
        self.wait_rendered(None)?;
        let fds = self.dmabuf()?;
        self.display.inner.buffers.map(&self.info, &fds)
    }

    /// Give the frame back; dropping it does the same without the answer. `read_fence` is a
    /// `sync_file` of GPU work that still reads the buffer.
    pub fn release(mut self, read_fence: Option<BorrowedFd<'_>>) -> Result<Released> {
        self.released = true;
        self.display
            .inner
            .ops
            .release(self.info.sequence, read_fence)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if !self.released {
            // Only a display that is gone refuses this, and it released its frames.
            let _ = self.display.inner.ops.release(self.info.sequence, None);
        }
    }
}

#[cfg(test)]
mod tests;
