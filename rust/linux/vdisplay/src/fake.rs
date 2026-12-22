//! A driver without a kernel module, for tests of code that uses this crate.
//!
//! [`FakeDriver::driver`] gives the ordinary [`Driver`]; the [`FakeDisplay`]s it creates play
//! the compositor: show frames, move the cursor, change the mode, unplug the monitor.

use crate::map::{bytes_per_pixel, os};
use crate::{
    Color, Cursor, CursorImage, Display, DisplayConfig, DisplayId, DisplayOps, Driver, DriverInfo,
    DriverOps, Error, Features, FrameInfo, HdrMetadata, ListedDisplay, Mode, Phase, PhaseRequest,
    Plane, Properties, RawFrame, Ready, Reconfigure, Rect, Released, Result, State, Stats, TurnOn,
    uapi,
};
use std::collections::VecDeque;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const SLOTS: u32 = 16;
const HELD_FRAMES: usize = 8;

/// `DRM_FORMAT_XRGB8888`: bytes B, G, R, X.
pub const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

/// CLOCK_MONOTONIC in nanoseconds, the clock of every timestamp here.
#[must_use]
pub fn monotonic_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes one timespec; this clock always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A frame for [`FakeDisplay::show`].
#[derive(Clone, Debug)]
pub struct FakeFrame {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub stride: u32,
    pub pixels: Vec<u8>,
    /// Empty: everything.
    pub damage: Vec<Rect>,
    pub hdr: Option<HdrMetadata>,
    pub colorspace: u32,
}

impl FakeFrame {
    /// One colour, XRGB8888.
    #[must_use]
    pub fn solid(width: u32, height: u32, [r, g, b]: [u8; 3]) -> Self {
        Self {
            width,
            height,
            fourcc: XRGB8888,
            stride: width * 4,
            pixels: [b, g, r, 0xff].repeat(width as usize * height as usize),
            damage: Vec::new(),
            hdr: None,
            colorspace: 0,
        }
    }
}

struct Shown {
    info: FrameInfo,
    memory: Arc<OwnedFd>,
    acquired: bool,
}

struct Held {
    sequence: u64,
    memory: Arc<OwnedFd>,
    overrun: bool,
}

struct Slot {
    id: DisplayId,
    config: DisplayConfig,
    owned: bool,
    gone: bool,
    newest: Option<Shown>,
    held: Vec<Held>,
    dropped: u64,
    state: State,
    seen_state: u64,
    seen_cursor: u64,
    cursor: Cursor,
    image: Option<CursorImage>,
    color: Color,
    phase: Phase,
    phase_requests: Vec<PhaseRequest>,
    stats: Stats,
}

impl Slot {
    fn ready(&self) -> Ready {
        let standby = self.config.properties.contains(Properties::STANDBY);
        Ready {
            frame: !standby && self.newest.as_ref().is_some_and(|frame| !frame.acquired),
            state: self.seen_state != self.state.serial || self.seen_cursor != self.cursor.serial,
            gone: self.gone,
        }
    }

    fn unplug(&mut self) {
        self.gone = true;
        self.newest = None;
        self.held.clear();
    }
}

struct Shared {
    slot: Mutex<Slot>,
    changed: Condvar,
    event: OwnedFd,
}

impl Shared {
    /// Wake waiters and make `poll_fd` readable. The descriptor is an eventfd, so unlike the
    /// kernel's it reports state changes and removal as `POLLIN`.
    fn wake(&self, slot: &Slot) {
        self.changed.notify_all();
        let mut count = 1u64;
        let count = &raw mut count;
        // SAFETY: reads or writes the eventfd's eight bytes; it never blocks.
        unsafe {
            if slot.ready().any() {
                libc::write(self.event.as_raw_fd(), count.cast(), 8);
            } else {
                libc::read(self.event.as_raw_fd(), count.cast(), 8);
            }
        }
    }
}

struct DriverState {
    info: DriverInfo,
    slots: Mutex<Vec<Option<Arc<Shared>>>>,
    created: Mutex<VecDeque<Arc<Shared>>>,
    generations: Mutex<u64>,
    refuse: Mutex<Option<fn() -> Error>>,
}

/// The test's side of a driver whose displays live in this process.
#[derive(Clone)]
pub struct FakeDriver {
    state: Arc<DriverState>,
}

impl Default for FakeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDriver {
    #[must_use]
    pub fn new() -> Self {
        let every_feature = (uapi::FEATURE_PHASE << 1) - 1;
        Self {
            state: Arc::new(DriverState {
                info: DriverInfo {
                    abi: (uapi::ABI_MAJOR, uapi::ABI_MINOR),
                    version: "fake".to_owned(),
                    features: Features::from_bits(every_feature),
                    max_displays: SLOTS,
                    max_modes: 64,
                    max_held_frames: HELD_FRAMES as u32,
                    max_width: 16384,
                    max_height: 16384,
                    min_refresh_mhz: 1_000,
                    max_refresh_mhz: 1_000_000,
                    max_cursor_size: 256,
                    drm_node: (226, 0),
                },
                slots: Mutex::new((0..SLOTS).map(|_| None).collect()),
                created: Mutex::default(),
                generations: Mutex::default(),
                refuse: Mutex::default(),
            }),
        }
    }

    /// What the code under test uses.
    #[must_use]
    pub fn driver(&self) -> Driver {
        Driver {
            ops: Arc::new(self.clone()),
        }
    }

    /// The oldest display the code under test created that this has not returned yet.
    #[must_use]
    pub fn next_created(&self) -> Option<FakeDisplay> {
        let shared = lock(&self.state.created).pop_front()?;
        Some(FakeDisplay { shared })
    }

    /// The live display on a connector, from 1.
    #[must_use]
    pub fn display(&self, slot: u32) -> Option<FakeDisplay> {
        let slots = lock(&self.state.slots);
        let shared = slots.get(slot.checked_sub(1)? as usize)?.clone()?;
        Some(FakeDisplay { shared })
    }

    /// Fail every create with this error until it is set to `None`.
    pub fn refuse_creates(&self, error: Option<fn() -> Error>) {
        *lock(&self.state.refuse) = error;
    }

    fn remove(&self, shared: &Arc<Shared>) {
        for slot in lock(&self.state.slots).iter_mut() {
            if slot.as_ref().is_some_and(|live| Arc::ptr_eq(live, shared)) {
                *slot = None;
            }
        }
        let mut slot = lock(&shared.slot);
        slot.unplug();
        shared.wake(&slot);
    }

    fn handle(&self, id: DisplayId, shared: Arc<Shared>) -> Display {
        lock(&self.state.created).push_back(shared.clone());
        Display::from_ops(
            id,
            Box::new(FakeHandle {
                driver: self.clone(),
                shared,
            }),
        )
    }
}

fn descriptor(fd: i32, operation: &'static str) -> Result<OwnedFd> {
    if fd < 0 {
        return Err(os(operation));
    }
    // SAFETY: both callers just created it, so nobody else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn eventfd() -> Result<OwnedFd> {
    // SAFETY: creates a descriptor, or fails with a negative number.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    descriptor(fd, "create an eventfd")
}

fn memfd(pixels: &[u8]) -> Result<OwnedFd> {
    use std::io::Write;
    // SAFETY: a valid C string; creates a descriptor, or fails with a negative number.
    let fd = unsafe { libc::memfd_create(c"fake-frame".as_ptr(), libc::MFD_CLOEXEC) };
    let mut file = std::fs::File::from(descriptor(fd, "create a fake frame")?);
    file.write_all(pixels).map_err(|source| Error::Os {
        operation: "fill a fake frame",
        source,
    })?;
    Ok(file.into())
}

impl DriverOps for FakeDriver {
    fn info(&self) -> &DriverInfo {
        &self.state.info
    }

    fn create(&self, config: &DisplayConfig) -> Result<Display> {
        if let Some(refuse) = *lock(&self.state.refuse) {
            return Err(refuse());
        }
        let mut slots = lock(&self.state.slots);
        let named = config.identity != [0; 16];
        let same = slots
            .iter()
            .flatten()
            .find(|shared| named && lock(&shared.slot).config.identity == config.identity)
            .cloned();
        if let Some(shared) = same {
            let mut slot = lock(&shared.slot);
            if slot.owned {
                return Err(Error::IdentityInUse);
            }
            slot.owned = true;
            slot.id.reattached = true;
            slot.config = config.clone();
            slot.state.properties = config.properties;
            slot.state.serial += 1;
            shared.wake(&slot);
            let id = slot.id.clone();
            drop(slot);
            return Ok(self.handle(id, shared));
        }
        let free = |at: &usize| slots.get(*at).is_some_and(Option::is_none);
        let wanted = config.slot.map(|slot| slot.wrapping_sub(1) as usize);
        let at = match wanted.filter(free) {
            Some(at) => at,
            None if config.exact_slot && wanted.is_some() => return Err(Error::NoFreeDisplay),
            None => (0..slots.len()).find(free).ok_or(Error::NoFreeDisplay)?,
        };
        let generation = {
            let mut generations = lock(&self.state.generations);
            *generations += 1;
            *generations
        };
        let index = at as u32 + 1;
        let id = DisplayId {
            display_id: generation as u32,
            slot: index,
            connector: format!("Virtual-{index}"),
            connector_id: 100 + index,
            crtc_id: 200 + index,
            generation,
            reattached: false,
        };
        let now = monotonic_ns();
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot {
                id: id.clone(),
                config: config.clone(),
                owned: true,
                gone: false,
                newest: None,
                held: Vec::new(),
                dropped: 0,
                state: State {
                    generation,
                    properties: config.properties,
                    turn_on: TurnOn {
                        on_ns: now,
                        hotplug_ns: now,
                        ..TurnOn::default()
                    },
                    ..State::default()
                },
                seen_state: 0,
                seen_cursor: 0,
                cursor: Cursor::default(),
                image: None,
                color: Color::default(),
                phase: Phase::default(),
                phase_requests: Vec::new(),
                stats: Stats::default(),
            }),
            changed: Condvar::new(),
            event: eventfd()?,
        });
        slots[at] = Some(shared.clone());
        Ok(self.handle(id, shared))
    }

    fn list(&self) -> Result<Vec<ListedDisplay>> {
        let slots = lock(&self.state.slots);
        let entry = |shared: &Arc<Shared>| {
            let slot = lock(&shared.slot);
            ListedDisplay {
                display_id: slot.id.display_id,
                slot: slot.id.slot,
                connector_id: slot.id.connector_id,
                connector: slot.id.connector.clone(),
                name: slot.config.name.clone(),
                uid: 0,
                identity: slot.config.identity,
                owned: slot.owned,
                active: slot.state.active,
                grace_left: (!slot.owned).then_some(slot.config.grace),
            }
        };
        Ok(slots.iter().flatten().map(entry).collect())
    }
}

/// The compositor's side of one display.
#[derive(Clone)]
pub struct FakeDisplay {
    shared: Arc<Shared>,
}

impl FakeDisplay {
    #[must_use]
    pub fn id(&self) -> DisplayId {
        lock(&self.shared.slot).id.clone()
    }

    /// The configuration as created, with later changes.
    #[must_use]
    pub fn config(&self) -> DisplayConfig {
        lock(&self.shared.slot).config.clone()
    }

    #[must_use]
    pub fn is_gone(&self) -> bool {
        lock(&self.shared.slot).gone
    }

    #[must_use]
    pub fn stats(&self) -> Stats {
        lock(&self.shared.slot).stats
    }

    /// Every [`Display::set_phase`] so far, oldest first.
    #[must_use]
    pub fn phase_requests(&self) -> Vec<PhaseRequest> {
        lock(&self.shared.slot).phase_requests.clone()
    }

    fn change<T>(&self, change: impl FnOnce(&mut Slot) -> T) -> T {
        let mut slot = lock(&self.shared.slot);
        let result = change(&mut slot);
        self.shared.wake(&slot);
        result
    }

    /// Light the display in `mode`, as a compositor's mode set does.
    pub fn set_mode(&self, mode: Mode) {
        self.change(|slot| {
            let now = monotonic_ns();
            slot.state.active = true;
            slot.state.mode = Some(mode);
            slot.state.serial += 1;
            slot.stats.modesets += 1;
            slot.newest = None;
            slot.phase.period_ps = mode.period().as_nanos() as u64 * 1000;
            slot.phase.last_vblank_ns = now;
            if slot.state.turn_on.modeset_ns == 0 {
                slot.state.turn_on.probe_ns = now;
                slot.state.turn_on.modeset_ns = now;
            }
        });
    }

    /// Turn the display off, as a compositor's DPMS does.
    pub fn set_inactive(&self) {
        self.change(|slot| {
            slot.state.active = false;
            slot.state.serial += 1;
        });
    }

    /// Commit a frame and return its sequence. It lights a dark display in its preferred mode.
    pub fn show(&self, frame: &FakeFrame) -> Result<u64> {
        let bytes = bytes_per_pixel(frame.fourcc).ok_or(Error::Invalid("the frame's format"))?;
        let row = frame.width as usize * bytes;
        let stride = frame.stride as usize;
        let rows = (frame.height as usize).saturating_sub(1);
        if row == 0 || stride < row || frame.pixels.len() < rows * stride + row {
            return Err(Error::Invalid("the frame's size"));
        }
        let memory = Arc::new(memfd(&frame.pixels)?);
        let dark = {
            let slot = lock(&self.shared.slot);
            if slot.gone {
                return Err(Error::Gone);
            }
            (!slot.state.active).then(|| slot.config.modes[0])
        };
        if let Some(mode) = dark {
            self.set_mode(mode);
        }
        Ok(self.change(|slot| commit(slot, frame, memory)))
    }

    /// Move or hide the cursor; `image` replaces its picture.
    pub fn set_cursor(&self, visible: bool, x: i32, y: i32, image: Option<CursorImage>) {
        self.change(|slot| {
            slot.cursor.serial += 1;
            slot.state.cursor_serial = slot.cursor.serial;
            slot.cursor.visible = visible;
            slot.cursor.x = x;
            slot.cursor.y = y;
            slot.cursor.update_ns = monotonic_ns();
            slot.stats.cursor_updates += 1;
            if image.is_some() {
                slot.image = image;
                slot.cursor.image_serial += 1;
                slot.stats.cursor_images += 1;
            }
        });
    }

    pub fn set_color(&self, color: Color) {
        self.change(|slot| {
            slot.state.color_serial += 1;
            slot.state.serial += 1;
            slot.color = color;
            slot.color.serial = slot.state.color_serial;
        });
    }

    /// Remove the display from under its owner, as unloading the driver does.
    pub fn unplug(&self) {
        self.change(Slot::unplug);
    }
}

fn commit(slot: &mut Slot, frame: &FakeFrame, memory: Arc<OwnedFd>) -> u64 {
    let now = monotonic_ns();
    let mode = slot.state.mode.unwrap_or(slot.config.modes[0]);
    let period = mode.period().as_nanos() as u64;
    slot.stats.commits += 1;
    slot.stats.frames += 1;
    let sequence = slot.stats.frames;
    let mut damage = frame.damage.clone();
    let mut after_modeset = slot.newest.is_none();
    let mut full = damage.is_empty() || after_modeset;
    if let Some(old) = slot.newest.take() {
        for held in &mut slot.held {
            held.overrun |= held.sequence == old.info.sequence;
        }
        if !old.acquired {
            slot.dropped += 1;
            slot.stats.dropped += 1;
            full |= old.info.full_damage;
            after_modeset |= old.info.after_modeset;
            damage.extend(old.info.damage);
        }
    }
    if full || damage.len() > uapi::MAX_DAMAGE {
        full = true;
        damage.clear();
    }
    slot.phase.last_vblank_ns = now;
    slot.phase.next_vblank_ns = now + period;
    slot.phase.vblank_count += 1;
    if slot.state.turn_on.first_frame_ns == 0 {
        slot.state.turn_on.first_frame_ns = now;
    }
    slot.newest = Some(Shown {
        info: FrameInfo {
            sequence,
            generation: slot.id.generation,
            // Every fake frame has memory of its own.
            buffer_id: (slot.id.generation << 32) | sequence,
            dropped: 0,
            commit_ns: now,
            publish_ns: now,
            vblank_ns: now + period,
            width: frame.width,
            height: frame.height,
            fourcc: frame.fourcc,
            modifier: Some(0),
            planes: vec![Plane {
                offset: 0,
                stride: frame.stride,
            }],
            imported: false,
            mode_width: mode.width,
            mode_height: mode.height,
            refresh_mhz: mode.refresh_mhz(),
            source: [0, 0, frame.width << 16, frame.height << 16],
            destination: Rect {
                x1: 0,
                y1: 0,
                x2: mode.width as i32,
                y2: mode.height as i32,
            },
            rotation: 1,
            colorspace: frame.colorspace,
            max_bpc: slot.config.max_bpc.max(8),
            hdr: frame.hdr,
            color_serial: slot.color.serial,
            damage,
            full_damage: full,
            after_modeset,
            repeated: false,
        },
        memory,
        acquired: false,
    });
    sequence
}

struct FakeHandle {
    driver: FakeDriver,
    shared: Arc<Shared>,
}

impl FakeHandle {
    fn live(&self) -> Result<MutexGuard<'_, Slot>> {
        let slot = lock(&self.shared.slot);
        if slot.gone {
            Err(Error::Gone)
        } else {
            Ok(slot)
        }
    }
}

impl Drop for FakeHandle {
    fn drop(&mut self) {
        let in_grace = {
            let mut slot = lock(&self.shared.slot);
            slot.owned = false;
            slot.held.clear();
            !slot.gone && slot.config.grace > Duration::ZERO
        };
        // The fake's grace period lasts until a new owner comes.
        if !in_grace {
            self.driver.remove(&self.shared);
        }
    }
}

impl DisplayOps for FakeHandle {
    fn poll_fd(&self) -> BorrowedFd<'_> {
        self.shared.event.as_fd()
    }

    fn wait(&self, timeout: Option<Duration>) -> Result<Ready> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut slot = lock(&self.shared.slot);
        loop {
            let ready = slot.ready();
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            if ready.any() || left.is_some_and(|left| left.is_zero()) {
                return Ok(ready);
            }
            let changed = &self.shared.changed;
            slot = match left {
                None => changed.wait(slot).unwrap_or_else(PoisonError::into_inner),
                Some(left) => {
                    let waited = changed.wait_timeout(slot, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    fn acquire(&self, repeat: bool) -> Result<Option<RawFrame>> {
        let mut slot = self.live()?;
        let slot = &mut *slot;
        let Some(frame) = &mut slot.newest else {
            return Ok(None);
        };
        if frame.acquired && !repeat {
            return Ok(None);
        }
        if slot.held.len() >= HELD_FRAMES {
            return Err(Error::TooManyFrames);
        }
        let mut info = frame.info.clone();
        info.repeated = frame.acquired;
        info.dropped = std::mem::take(&mut slot.dropped);
        if !frame.acquired {
            frame.acquired = true;
            let now = monotonic_ns();
            let delay = now.saturating_sub(info.publish_ns);
            slot.stats.acquired += 1;
            slot.stats.acquire_delay_sum_ns += delay;
            slot.stats.acquire_delay_max_ns = slot.stats.acquire_delay_max_ns.max(delay);
            if slot.state.turn_on.first_acquire_ns == 0 {
                slot.state.turn_on.first_acquire_ns = now;
            }
        }
        slot.held.push(Held {
            sequence: info.sequence,
            memory: frame.memory.clone(),
            overrun: false,
        });
        slot.stats.held_now = slot.held.len() as u64;
        self.shared.wake(slot);
        Ok(Some(RawFrame { info, fence: None }))
    }

    fn export(&self, info: &FrameInfo) -> Result<Vec<OwnedFd>> {
        let slot = self.live()?;
        let held = slot.held.iter().find(|held| held.sequence == info.sequence);
        let memory = &held.ok_or(Error::Invalid("the frame is not held"))?.memory;
        let copy = memory.try_clone().map_err(|source| Error::Os {
            operation: "export a fake frame",
            source,
        })?;
        Ok(vec![copy])
    }

    fn release(&self, sequence: u64, _read_fence: Option<BorrowedFd<'_>>) -> Result<Released> {
        let mut slot = self.live()?;
        let at = slot.held.iter().position(|held| held.sequence == sequence);
        let at = at.ok_or(Error::Invalid("the frame is not held"))?;
        let overrun = slot.held.remove(at).overrun;
        slot.stats.held_now = slot.held.len() as u64;
        slot.stats.overruns += u64::from(overrun);
        Ok(Released { overrun })
    }

    fn configure(&self, change: &Reconfigure) -> Result<()> {
        let mut slot = self.live()?;
        let config = &mut slot.config;
        fn set<T: Clone>(field: &mut T, value: Option<&T>) {
            if let Some(value) = value {
                field.clone_from(value);
            }
        }
        set(&mut config.modes, change.modes.as_ref());
        set(&mut config.edid, change.edid.as_ref());
        set(&mut config.properties, change.properties.as_ref());
        set(&mut config.physical_mm, change.physical_mm.as_ref());
        set(&mut config.max_bpc, change.max_bpc.as_ref());
        set(&mut config.grace, change.grace.as_ref());
        set(&mut config.hold_vblanks, change.hold_vblanks.as_ref());
        set(&mut config.vrr_min_mhz, change.vrr_min_mhz.as_ref());
        slot.state.properties = slot.config.properties;
        slot.state.serial += 1;
        self.shared.wake(&slot);
        Ok(())
    }

    fn state(&self) -> Result<State> {
        let mut slot = self.live()?;
        slot.seen_state = slot.state.serial;
        self.shared.wake(&slot);
        Ok(slot.state)
    }

    fn cursor(&self, known_image: u64) -> Result<Cursor> {
        let mut slot = self.live()?;
        slot.seen_cursor = slot.cursor.serial;
        self.shared.wake(&slot);
        let mut cursor = slot.cursor.clone();
        if cursor.image_serial != known_image {
            cursor.image.clone_from(&slot.image);
        }
        Ok(cursor)
    }

    fn color(&self) -> Result<Color> {
        Ok(self.live()?.color.clone())
    }

    fn phase(&self, request: Option<&PhaseRequest>) -> Result<Phase> {
        let mut slot = self.live()?;
        slot.phase_requests.extend(request);
        Ok(slot.phase)
    }

    fn stats(&self) -> Result<Stats> {
        Ok(self.live()?.stats)
    }

    fn destroy(&self) -> Result<()> {
        self.driver.remove(&self.shared);
        Ok(())
    }
}
