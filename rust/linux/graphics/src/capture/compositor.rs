//! Captures an output through its Wayland compositor. One copy is always asked for ahead of
//! time, so a picture is on its way the moment the compositor shows it.
use super::{
    Device, GpuImage, Picture, Pixel, for_cpu, instant,
    route::{self, Import, Maker, Route},
    slot::{Runner, Slot},
    source::{Frame, Source},
};
use crate::timing::Signal;
use anyhow::{Context, Result, anyhow};
use butterpollo_config::config::Config;
use rubylight_linux_wlcapture::{self as wl, Error, Options};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long an output that changes its mode may refuse to be captured.
const SETTLE: Duration = Duration::from_secs(3);
/// How long the first picture may take; without one the route is tested by the stream itself.
const FIRST_PICTURE: Duration = Duration::from_secs(1);

pub struct Session {
    runner: Runner,
    cursor: Arc<AtomicBool>,
    /// The encoder's GPU.
    encoder: usize,
    /// Whether the thread was last known to use GPU buffers.
    on_gpu: AtomicBool,
}
impl Session {
    pub fn open(name: &str, config: &Config) -> Result<Self> {
        let device = Device::for_display(
            name,
            config.get("adapter_name", ""),
            config.get("adapter_pnp_id", ""),
        )?;
        let output = device.display.display_name.clone();
        let encoder = device.key();
        let cursor = Arc::new(AtomicBool::new(config.boolean("wgc_cursor_capture", true)));
        let wanted = cursor.clone();
        let software = for_cpu(config);
        let gpu = !software && route::import(device.key(), Maker::Capture) != Import::Refused;
        let options = Options {
            output: (!output.is_empty()).then_some(output),
            cursor: cursor.load(Ordering::Relaxed),
            ten_bit: false,
            dmabuf: gpu.then(|| wl::DmaBuf {
                node: device.node.clone(),
                accepted: Vec::new(),
            }),
        };
        let (runner, ()) = Runner::start("wayland-capture", move |slot, ready| {
            let mut options = options;
            let opened = Source::open(&mut options, device.display.refresh_mhz)
                .and_then(|capture| settle(capture, &mut options, &device, software, slot));
            let mut capture = match opened {
                Ok((capture, route)) => {
                    tracing::info!(protocol = capture.protocol(), output = ?options.output, encoder = %device.display.adapter, route = route.name(), "capturing through the compositor");
                    let _ = ready.send(Ok(()));
                    capture
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            while !slot.stopped() {
                let cursor = wanted.load(Ordering::Acquire);
                let refused = options.dmabuf.is_some()
                    && route::import(device.key(), Maker::Capture) == Import::Refused;
                let step = if refused {
                    tracing::warn!(
                        route = Route::Memory.name(),
                        "the encoder's GPU cannot read the desktop's GPU buffers; the capture changes its route"
                    );
                    options.dmabuf = None;
                    Err(Error::Changed)
                } else if cursor != options.cursor {
                    options.cursor = cursor;
                    Err(Error::Changed)
                } else {
                    step(&mut capture, &device, slot)
                };
                let reopened = match step {
                    Ok(()) => continue,
                    Err(Error::Changed) => reopen(&mut options, &device, slot),
                    Err(error) => Err(anyhow!(error)),
                };
                match reopened {
                    Ok(Some(next)) => {
                        capture = next;
                        refresh(&device);
                    }
                    Ok(None) => return,
                    Err(error) => return slot.fail(error),
                }
            }
        })?;
        Ok(Self {
            runner,
            cursor,
            encoder,
            on_gpu: gpu.into(),
        })
    }
    pub fn set_cursor(&self, enabled: bool) {
        if self.cursor.swap(enabled, Ordering::AcqRel) != enabled {
            self.runner.wake();
        }
    }
    pub fn take(&self, origin: u64) -> Result<Option<GpuImage>> {
        if self.on_gpu.load(Ordering::Relaxed)
            && route::import(self.encoder, Maker::Capture) == Import::Refused
        {
            // The desktop may stand still; the thread must not wait for its next picture.
            self.on_gpu.store(false, Ordering::Relaxed);
            self.runner.wake();
        }
        let mut image = self.runner.take()?;
        if let Some(image) = &mut image {
            image.origin = origin;
        }
        Ok(image)
    }
    pub fn signal(&self) -> &Signal {
        self.runner.signal()
    }
}

/// Decides the route. Pictures that go from one GPU to another are tested with the first one, so
/// that the stream starts on a route that works.
fn settle(
    mut capture: Source,
    options: &mut Options,
    device: &Device,
    software: bool,
    slot: &Slot,
) -> Result<(Source, Route)> {
    let gpu = device.key();
    let (mut route, test) = route::route(
        software,
        capture.share(),
        route::import(gpu, Maker::Capture),
    );
    if test && let Some(frame) = capture.next(Some(Instant::now() + FIRST_PICTURE))? {
        let image = picture(frame, device);
        let started = Instant::now();
        let result = crate::encoder::imports(&image);
        tracing::info!(
            took_ms = started.elapsed().as_secs_f64() * 1000.,
            result = %result.as_ref().map_or_else(|error| format!("{error:#}"), |()| "works".into()),
            "tested whether the encoder's GPU reads the desktop's pictures"
        );
        route::learn(gpu, Maker::Capture, result.is_ok());
        if result.is_ok() {
            slot.put(image);
        } else {
            route = Route::Memory;
            options.dmabuf = None;
            drop((image, capture));
            capture = Source::open(options, device.display.refresh_mhz)?;
        }
    }
    Ok((capture, route))
}
/// The capture after a mode change: the output may be off for a moment. `None` when stopped.
fn reopen(options: &mut Options, device: &Device, slot: &Slot) -> Result<Option<Source>> {
    let until = Instant::now() + SETTLE;
    loop {
        if slot.stopped() {
            return Ok(None);
        }
        match Source::open(options, device.display.refresh_mhz) {
            Ok(capture) => return Ok(Some(capture)),
            Err(error) if Instant::now() >= until => {
                return Err(error).context("the capture did not come back after a mode change");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}
fn refresh(device: &Device) {
    let outputs = rubylight_linux_desktop::outputs().unwrap_or_default();
    if let Some(output) = outputs
        .iter()
        .find(|output| output.name == device.display.display_name)
    {
        device.update(|shown| shown.refresh_mhz = output.refresh_mhz);
    }
}
/// Hands over what is there, else waits for the compositor.
fn step(capture: &mut Source, device: &Device, slot: &Slot) -> Result<(), Error> {
    let Some(frame) = capture.next(Some(Instant::now()))? else {
        slot.wait(capture.poll_fd());
        return Ok(());
    };
    slot.put(picture(frame, device));
    Ok(())
}
fn picture(frame: Frame, device: &Device) -> GpuImage {
    let detected = Instant::now();
    let stamp = instant(frame.presented_ns(), detected);
    let mut image = GpuImage::new(device.clone(), Picture::compositor(frame), Pixel::Bgra8);
    image.detected = detected;
    image.captured = stamp.unwrap_or(detected);
    image.wgc_stamp = stamp;
    image
}
