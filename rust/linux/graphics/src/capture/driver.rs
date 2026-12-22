//! Takes the frames of a Rubylight virtual display straight from its kernel driver: the buffer
//! the compositor or a full-screen game drew, without a copy and without the compositor's help.
use super::{
    ClaimGrid, Device, GpuImage, Picture, Pixel, for_cpu, instant,
    route::{self, Import, Maker},
    slot::{Runner, Slot},
};
use crate::{cursor::Cursor, timing::Signal};
use anyhow::{Context, Result, anyhow, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::hdr::Metadata;
use rubylight_linux_vdisplay::{self as vdisplay, Properties, Reconfigure};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// CTA-861 transfer functions.
const PQ: u8 = 2;

#[derive(Default)]
struct Wanted {
    hardware_cursor: AtomicBool,
    pointer: Mutex<Option<Cursor>>,
    grid: Mutex<Option<Arc<Mutex<ClaimGrid>>>>,
}
pub struct Session {
    runner: Runner,
    wanted: Arc<Wanted>,
    display: vdisplay::Display,
    /// Of the newest picture with new desktop pixels.
    origin: u64,
}
impl Session {
    /// `None` when `name` is no display of the driver.
    pub fn open(name: &str, _hdr: bool, config: &Config) -> Result<Option<Self>> {
        let Some(display) = rubylight_linux_display::display::virtual_source(name) else {
            return Ok(None);
        };
        let device = Device::for_display(
            name,
            config.get("adapter_name", ""),
            config.get("adapter_pnp_id", ""),
        )?;
        let software = for_cpu(config);
        let wanted = Arc::new(Wanted::default());
        let (source, shared) = (display.clone(), wanted.clone());
        let (runner, ()) = Runner::start("display-capture", move |slot, ready| {
            let mut state = State {
                display: source,
                device,
                software,
                wanted: shared,
                hardware_cursor: false,
                cursor: None,
                cursor_serial: 0,
                image_serial: 0,
            };
            let opened = state.start(slot);
            let failed = opened.is_err();
            let _ = ready.send(opened);
            if failed {
                return;
            }
            if let Err(error) = state.run(slot) {
                slot.fail(error);
            }
        })?;
        Ok(Some(Self {
            runner,
            wanted,
            display,
            origin: 0,
        }))
    }
    pub fn take(&mut self, origin: u64) -> Result<Option<GpuImage>> {
        let mut image = self.runner.take()?;
        if let Some(image) = &mut image {
            if image.desktop_updated || self.origin == 0 {
                self.origin = origin;
            }
            image.origin = self.origin;
        }
        Ok(image)
    }
    pub fn signal(&self) -> &Signal {
        self.runner.signal()
    }
    pub fn set_hardware_cursor(&self, enabled: bool) {
        if self.wanted.hardware_cursor.swap(enabled, Ordering::AcqRel) != enabled {
            self.runner.wake();
        }
    }
    pub fn set_claim_grid(&self, grid: Arc<Mutex<ClaimGrid>>) {
        *self
            .wanted
            .grid
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(grid);
    }
    pub fn pointer(&self) -> Option<Cursor> {
        self.wanted
            .pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub fn resume_pointer(&self, pointer: Cursor) {
        // The driver knows the pointer itself; this only bridges until it is asked.
        *self
            .wanted
            .pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(pointer);
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(stats) = self.display.stats() {
            tracing::info!(
                frames = stats.frames,
                acquired = stats.acquired,
                dropped = stats.dropped,
                overruns = stats.overruns,
                vblanks_missed = stats.vblanks_missed,
                "display capture ended"
            );
        }
    }
}

struct State {
    display: vdisplay::Display,
    device: Device,
    software: bool,
    wanted: Arc<Wanted>,
    hardware_cursor: bool,
    cursor: Option<Cursor>,
    cursor_serial: u64,
    /// The newest shape that was fetched.
    image_serial: u64,
}
impl State {
    fn start(&mut self, slot: &Slot) -> Result<()> {
        self.follow_cursor_mode(true)?;
        self.follow_state()?;
        // What is on the display now, so that a still desktop shows at once.
        if let Some(frame) = self.display.acquire_latest()? {
            self.publish(frame, slot)?;
        }
        Ok(())
    }
    fn run(&mut self, slot: &Slot) -> Result<()> {
        while !slot.stopped() {
            self.follow_cursor_mode(false)?;
            slot.wait(self.display.poll_fd());
            if slot.stopped() {
                break;
            }
            let ready = self.display.wait(Some(std::time::Duration::ZERO))?;
            if ready.gone {
                return Err(anyhow!("the virtual display was removed"));
            }
            let moved = ready.state && self.follow_state()?;
            if ready.frame
                && let Some(frame) = self.display.acquire()?
            {
                self.publish(frame, slot)?;
            } else if moved
                && self.hardware_cursor
                && let Some(frame) = self.display.acquire_latest()?
            {
                // The same frame again under the moved pointer.
                self.publish(frame, slot)?;
            }
        }
        Ok(())
    }
    /// Tells the display whether its pointer is wanted apart from the picture.
    fn follow_cursor_mode(&mut self, force: bool) -> Result<()> {
        let wanted = self.wanted.hardware_cursor.load(Ordering::Acquire);
        if wanted == self.hardware_cursor && !force {
            return Ok(());
        }
        let now = self.display.state()?.properties;
        let properties = if wanted {
            now | Properties::CURSOR
        } else {
            now.without(Properties::CURSOR)
        };
        if properties != now {
            self.display.configure(&Reconfigure {
                properties: Some(properties),
                ..Reconfigure::default()
            })?;
        }
        self.hardware_cursor = wanted;
        self.cursor = None;
        self.cursor_serial = 0;
        self.image_serial = 0;
        if wanted {
            self.follow_state()?;
        }
        Ok(())
    }
    /// Reads mode, colour and pointer. Whether the pointer changed.
    fn follow_state(&mut self) -> Result<bool> {
        let state = self
            .display
            .state()
            .context("the virtual display's state cannot be read")?;
        let refresh = state.mode.map_or(0, |mode| mode.refresh_mhz());
        let hdr = state.hdr.filter(|hdr| hdr.eotf == PQ);
        self.device.update(|shown| {
            shown.refresh_mhz = refresh;
            shown.hdr = Some(hdr.is_some());
            shown.metadata = hdr.map_or_else(Metadata::default, |hdr| Metadata {
                primaries: hdr.primaries,
                white: hdr.white_point,
                maximum_nits: hdr.max_mastering_luminance,
                minimum: hdr.min_mastering_luminance,
                max_cll: hdr.max_cll,
                max_fall: hdr.max_fall,
                full_frame_nits: 0,
            });
        });
        if !self.hardware_cursor || state.cursor_serial == self.cursor_serial {
            return Ok(false);
        }
        let now = self.display.cursor(self.image_serial)?;
        self.cursor_serial = state.cursor_serial.max(now.serial);
        if let Some(image) = &now.image {
            let hotspot = now.hotspot.unwrap_or_default();
            self.cursor = Some(Cursor::from_premultiplied(
                (image.width, image.height, image.stride),
                &image.pixels,
                [now.x, now.y],
                [hotspot.0, hotspot.1],
            ));
            self.image_serial = now.image_serial;
        } else if let Some(cursor) = &mut self.cursor {
            cursor.position = [now.x, now.y];
        }
        let shown = now.visible.then(|| self.cursor.clone()).flatten();
        *self
            .wanted
            .pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = shown;
        Ok(true)
    }
    fn publish(&mut self, frame: vdisplay::Frame, slot: &Slot) -> Result<()> {
        let detected = Instant::now();
        let info = frame.info();
        let repeated = info.repeated;
        let stamp = instant(info.commit_ns, detected).filter(|_| !repeated);
        let pixel = match info.hdr {
            Some(hdr) if hdr.eotf == PQ => Pixel::Rgba10Pq,
            _ => Pixel::Bgra8,
        };
        let picture = Picture::driver(frame);
        // The compositor can still copy such a picture for the encoder: this capture ends, and
        // the one that replaces it goes through the compositor.
        let refused = route::import(self.device.key(), Maker::Display) == Import::Refused;
        ensure!(
            picture.readable() || !(self.software || refused),
            "the desktop draws the display in a layout the encoder cannot read"
        );
        let mut image = GpuImage::new(self.device.clone(), picture, pixel);
        image.detected = detected;
        image.captured = stamp.unwrap_or(detected);
        image.wgc_stamp = stamp;
        image.desktop_updated = !repeated;
        image.separated_cursor = self.hardware_cursor;
        if self.hardware_cursor {
            image.cursor = self
                .wanted
                .pointer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
        }
        slot.put(image);
        Ok(())
    }
}
