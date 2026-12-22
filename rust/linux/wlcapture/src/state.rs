//! What the compositor said, and the requests that follow from it.
use crate::{
    BUFFERS, Error, Frame, Options, Output, Rect,
    buffer::{Buffer, Gbm, Returns, memory_file},
    monotonic_ns,
    share::{Share, layouts, place_buffers},
};
use std::{
    os::fd::AsFd,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
    },
};
use wayland_protocols::{
    ext::{
        image_capture_source::v1::client::{
            ext_image_capture_source_v1::ExtImageCaptureSourceV1,
            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_frame_v1::{
                self as ext_frame, ExtImageCopyCaptureFrameV1, FailureReason,
            },
            ext_image_copy_capture_manager_v1::{
                ExtImageCopyCaptureManagerV1, Options as ExtOptions,
            },
            ext_image_copy_capture_session_v1::{
                self as ext_session, ExtImageCopyCaptureSessionV1,
            },
        },
    },
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self as params, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    },
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self as wlr_frame, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

pub(crate) enum Session {
    None,
    Ext {
        session: ExtImageCopyCaptureSessionV1,
        source: ExtImageCaptureSourceV1,
    },
    Wlr,
}
enum Pending {
    Ext(ExtImageCopyCaptureFrameV1),
    Wlr(ZwlrScreencopyFrameV1),
}
impl Pending {
    fn destroy(&self) {
        match self {
            Self::Ext(frame) => frame.destroy(),
            Self::Wlr(frame) => frame.destroy(),
        }
    }
}

/// What buffers must look like.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shape {
    size: (u32, u32),
    /// (fourcc, stride); a stride of 0 leaves it to us.
    shared: Vec<(u32, u32)>,
    gpu: Vec<(u32, Vec<u64>)>,
    device: Option<u64>,
}

/// What is known of the picture that is on its way
#[derive(Default)]
struct Facts {
    damage: Vec<Rect>,
    transform: u32,
    upside_down: bool,
    presented_ns: u64,
}

struct Slot {
    buffer: Arc<Buffer>,
    /// What changed since this buffer was filled, for compositors that copy only that. `None`:
    /// everything.
    stale: Option<Vec<Rect>>,
}

pub(crate) struct State {
    shm: Option<WlShm>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    sources: Option<ExtOutputImageCaptureSourceManagerV1>,
    copies: Option<ExtImageCopyCaptureManagerV1>,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    known: Vec<(u32, WlOutput, Output)>,
    chosen: Option<(u32, WlOutput)>,
    cursor: bool,
    pub session: Session,
    pub share: Option<Share>,
    /// Being described, until the compositor said it is complete
    draft: Shape,
    shape: Option<Shape>,
    slots: Vec<Slot>,
    pending: Option<Pending>,
    /// The buffer it fills. wlr: `None` until the compositor described what it wants.
    filling: Option<usize>,
    facts: Facts,
    /// wlr: the picture to come may be one without changes: the first.
    first: bool,
    pub ready: Option<Frame>,
    pub failed: bool,
    trouble: Option<Error>,
    pub returns: Arc<Returns>,
    /// `returns` was asked to tell of a free buffer.
    asked: bool,
}

impl State {
    pub fn new(cursor: bool) -> std::io::Result<Self> {
        Ok(Self {
            shm: None,
            dmabuf: None,
            sources: None,
            copies: None,
            screencopy: None,
            known: Vec::new(),
            chosen: None,
            cursor,
            session: Session::None,
            share: None,
            draft: Shape::default(),
            shape: None,
            slots: Vec::new(),
            pending: None,
            filling: None,
            facts: Facts::default(),
            first: true,
            ready: None,
            failed: false,
            trouble: None,
            returns: Arc::new(Returns::new()?),
            asked: false,
        })
    }
    pub fn outputs(&self) -> Vec<Output> {
        self.known
            .iter()
            .map(|(.., output)| output.clone())
            .collect()
    }
    /// Something that ended the capture.
    pub fn check(&mut self) -> Result<(), Error> {
        self.trouble.take().map_or(Ok(()), Err)
    }
    pub fn choose_output(&mut self, name: &str) -> Result<(), Error> {
        let found = self
            .known
            .iter()
            .find(|(.., output)| name.is_empty() || output.name == name)
            .ok_or_else(|| Error::NoOutput(name.to_owned()))?;
        self.chosen = Some((found.0, found.1.clone()));
        Ok(())
    }
    pub fn start(&mut self, handle: &QueueHandle<Self>) -> Result<(), Error> {
        let (_, output) = self.chosen.as_ref().ok_or(Error::OutputGone)?;
        if let (Some(sources), Some(copies)) = (&self.sources, &self.copies) {
            let source = sources.create_source(output, handle, ());
            let options = if self.cursor {
                ExtOptions::PaintCursors
            } else {
                ExtOptions::empty()
            };
            let session = copies.create_session(&source, options, handle, ());
            self.session = Session::Ext { session, source };
        } else if self.screencopy.is_some() {
            self.session = Session::Wlr;
            // The answer to the first request describes the buffer.
            self.request_wlr(handle);
        } else {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
    pub fn described(&self) -> bool {
        self.shape.is_some()
    }

    pub fn make_buffers(
        &mut self,
        handle: &QueueHandle<Self>,
        options: &Options,
    ) -> Result<(), Error> {
        let shape = self.shape.clone().ok_or(Error::Changed)?;
        let (width, height) = shape.size;
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(Error::Buffer(format!(
                "the output's size is {width}x{height}"
            )));
        }
        let place = match &options.dmabuf {
            Some(wanted) => Some(place_buffers(shape.device, wanted.node.as_deref())?),
            None => None,
        };
        self.share = place.as_ref().map(|(_, share)| *share);
        for _ in 0..BUFFERS {
            let buffer = match options.dmabuf.as_ref().zip(place.as_ref()) {
                Some((wanted, place)) => {
                    self.gpu_buffer(handle, &shape, wanted, place, options.ten_bit)?
                }
                None => self.shared_buffer(handle, &shape, options.ten_bit)?,
            };
            self.slots.push(Slot {
                buffer: Arc::new(buffer),
                stale: None,
            });
        }
        // wlr: the request that asked for the description is still open.
        if let Some(Pending::Wlr(_)) = &self.pending {
            self.fill_wlr();
        }
        Ok(())
    }
    fn shared_buffer(
        &self,
        handle: &QueueHandle<Self>,
        shape: &Shape,
        ten_bit: bool,
    ) -> Result<Buffer, Error> {
        let shm = self.shm.as_ref().ok_or(Error::Unsupported)?;
        let (fourcc, stride) = shape
            .shared
            .iter()
            .copied()
            .filter(|(fourcc, _)| rank(*fourcc, ten_bit).is_some())
            .min_by_key(|(fourcc, _)| rank(*fourcc, ten_bit))
            .ok_or_else(|| Error::Buffer("the compositor offers no RGB format".into()))?;
        let (width, height) = shape.size;
        let stride = if stride == 0 { width * 4 } else { stride };
        if stride < width * 4 {
            return Err(Error::Buffer("the compositor's stride is too short".into()));
        }
        let length = stride as usize * height as usize;
        let size =
            i32::try_from(length).map_err(|_| Error::Buffer("the output is too large".into()))?;
        let file = memory_file(length).map_err(|e| Error::Buffer(e.to_string()))?;
        let pool = shm.create_pool(file.as_fd(), size, handle, ());
        let format = shm_format(fourcc);
        let proxy = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            handle,
            (),
        );
        pool.destroy();
        Buffer::shared([width, height, stride, fourcc], &file, proxy)
    }
    fn gpu_buffer(
        &self,
        handle: &QueueHandle<Self>,
        shape: &Shape,
        wanted: &crate::DmaBuf,
        (node, share): &(PathBuf, Share),
        ten_bit: bool,
    ) -> Result<Buffer, Error> {
        let factory = self
            .dmabuf
            .as_ref()
            .ok_or_else(|| Error::Buffer("the compositor takes no GPU buffers".into()))?;
        let mut choices: Vec<(u32, Vec<u64>)> = shape
            .gpu
            .iter()
            .filter(|(fourcc, _)| rank(*fourcc, ten_bit).is_some())
            .filter_map(|(fourcc, modifiers)| {
                let modifiers = &layouts(*share, modifiers)?;
                if wanted.accepted.is_empty() {
                    return Some((*fourcc, modifiers.clone()));
                }
                let mut accepted = wanted
                    .accepted
                    .iter()
                    .filter(|(f, _)| f == fourcc)
                    .peekable();
                accepted.peek()?;
                let accepted: Vec<u64> = accepted.map(|(_, m)| *m).collect();
                if modifiers.is_empty() {
                    // The compositor takes what its driver chooses; linear is safe to share.
                    return Some((
                        *fourcc,
                        if accepted.contains(&0) {
                            vec![0]
                        } else {
                            Vec::new()
                        },
                    ));
                }
                let common: Vec<u64> = modifiers
                    .iter()
                    .copied()
                    .filter(|m| accepted.contains(m))
                    .collect();
                (!common.is_empty()).then_some((*fourcc, common))
            })
            .collect();
        choices.sort_by_key(|(fourcc, _)| rank(*fourcc, ten_bit));
        let gbm = Gbm::open(Some(node))?;
        let mut why = Error::Buffer("the compositor and the encoder share no GPU format".into());
        for (fourcc, modifiers) in choices {
            match gbm.allocate(shape.size.0, shape.size.1, fourcc, &modifiers) {
                Ok(made) => {
                    let params = factory.create_params(handle, ());
                    for (plane, (fd, layout)) in made.fds.iter().zip(&made.planes).enumerate() {
                        params.add(
                            fd.as_fd(),
                            plane as u32,
                            layout.offset,
                            layout.stride,
                            (made.modifier >> 32) as u32,
                            made.modifier as u32,
                        );
                    }
                    let proxy = params.create_immed(
                        made.width as i32,
                        made.height as i32,
                        fourcc,
                        params::Flags::empty(),
                        handle,
                        (),
                    );
                    params.destroy();
                    return Ok(Buffer::gpu(made, proxy));
                }
                Err(error) => why = error,
            }
        }
        Err(why)
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| !slot.buffer.busy.load(Ordering::Acquire))
    }
    /// A free buffer. Without one, `returns` tells when one comes back.
    fn vacant(&mut self) -> Option<usize> {
        if std::mem::take(&mut self.asked) {
            self.returns.seen();
        }
        self.free_slot().or_else(|| {
            self.asked = true;
            self.returns.want();
            self.free_slot()
        })
    }
    /// Asks for the next picture unless one is on its way or waits to be taken.
    pub fn request(&mut self, handle: &QueueHandle<Self>) {
        if self.slots.is_empty() || self.ready.is_some() || self.pending.is_some() {
            return;
        }
        let Some(at) = self.vacant() else { return };
        match &self.session {
            Session::None => {}
            Session::Wlr => self.request_wlr(handle),
            Session::Ext { session, .. } => {
                let slot = &mut self.slots[at];
                let frame = session.create_frame(handle, ());
                frame.attach_buffer(&slot.buffer.proxy);
                match slot.stale.replace(Vec::new()) {
                    Some(rects) => {
                        for r in rects {
                            frame.damage_buffer(r.x, r.y, r.width, r.height);
                        }
                    }
                    None => frame.damage_buffer(
                        0,
                        0,
                        slot.buffer.width as i32,
                        slot.buffer.height as i32,
                    ),
                }
                slot.buffer.busy.store(true, Ordering::Release);
                frame.capture();
                self.facts = Facts::default();
                self.filling = Some(at);
                self.pending = Some(Pending::Ext(frame));
            }
        }
    }
    fn request_wlr(&mut self, handle: &QueueHandle<Self>) {
        let (Some(manager), Some((_, output))) = (&self.screencopy, &self.chosen) else {
            return;
        };
        self.draft = Shape::default();
        self.facts = Facts::default();
        self.pending = Some(Pending::Wlr(manager.capture_output(
            i32::from(self.cursor),
            output,
            handle,
            (),
        )));
    }
    /// wlr: the compositor said what it wants for the open request; give it a buffer.
    fn fill_wlr(&mut self) {
        let Some(Pending::Wlr(frame)) = &self.pending else {
            return;
        };
        // `request` made sure that one is free, and only this takes them.
        let Some(at) = self.free_slot() else { return };
        let buffer = &self.slots[at].buffer;
        buffer.busy.store(true, Ordering::Release);
        if std::mem::take(&mut self.first) || frame.version() < 2 {
            frame.copy(&buffer.proxy);
        } else {
            // Waits until something changes.
            frame.copy_with_damage(&buffer.proxy);
        }
        self.filling = Some(at);
    }

    fn finish(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.destroy();
        }
        let facts = std::mem::take(&mut self.facts);
        let Some(at) = self.filling.take() else {
            return;
        };
        for (other, slot) in self.slots.iter_mut().enumerate() {
            if other == at {
                slot.stale = Some(Vec::new());
            } else if facts.damage.is_empty() {
                slot.stale = None;
            } else if let Some(stale) = &mut slot.stale {
                stale.extend(&facts.damage);
                // A long list costs the compositor more than one large copy.
                if stale.len() > 64 {
                    slot.stale = None;
                }
            }
        }
        self.ready = Some(Frame {
            buffer: self.slots[at].buffer.clone(),
            returns: self.returns.clone(),
            presented_ns: facts.presented_ns,
            arrived_ns: monotonic_ns(),
            damage: facts.damage,
            transform: facts.transform,
            upside_down: facts.upside_down,
        });
    }
    fn fail(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.destroy();
        }
        if let Some(at) = self.filling.take() {
            self.slots[at].stale = None;
            self.slots[at].buffer.busy.store(false, Ordering::Release);
        }
        self.failed = true;
    }
    /// The description is complete.
    fn describe(&mut self) {
        let mut shape = std::mem::take(&mut self.draft);
        shape.shared.sort_unstable();
        shape.gpu.sort_unstable();
        match &self.shape {
            Some(known) if *known != shape => self.trouble = Some(Error::Changed),
            Some(_) => {}
            None => self.shape = Some(shape),
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.destroy();
        }
        if let Session::Ext { session, source } = &self.session {
            session.destroy();
            source.destroy();
        }
    }
}

/// How much a format is wanted, lowest first; `None` for those nothing here reads.
fn rank(fourcc: u32, ten_bit: bool) -> Option<u32> {
    let at = [
        b"XR24", b"XB24", b"AR24", b"AB24", b"XR30", b"XB30", b"AR30", b"AB30",
    ]
    .iter()
    .position(|name| u32::from_le_bytes(**name) == fourcc)? as u32;
    Some(if ten_bit { (at + 4) % 8 } else { at })
}
/// `wl_shm` numbers two formats its own way.
fn drm_format(format: wl_shm::Format) -> u32 {
    match format {
        wl_shm::Format::Argb8888 => u32::from_le_bytes(*b"AR24"),
        wl_shm::Format::Xrgb8888 => u32::from_le_bytes(*b"XR24"),
        other => other.into(),
    }
}
fn shm_format(fourcc: u32) -> wl_shm::Format {
    match &fourcc.to_le_bytes() {
        b"AR24" => wl_shm::Format::Argb8888,
        b"XR24" => wl_shm::Format::Xrgb8888,
        _ => wl_shm::Format::try_from(fourcc).unwrap_or(wl_shm::Format::Xrgb8888),
    }
}
fn time(high: u32, low: u32, nanoseconds: u32) -> u64 {
    ((u64::from(high) << 32) | u64::from(low))
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds.into())
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_shm" => state.shm = Some(registry.bind(name, 1, handle, ())),
                "zwp_linux_dmabuf_v1" if version >= 3 => {
                    state.dmabuf = Some(registry.bind(name, 3, handle, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.sources = Some(registry.bind(name, 1, handle, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.copies = Some(registry.bind(name, 1, handle, ()));
                }
                // Version 3 says when the description of the buffers is complete.
                "zwlr_screencopy_manager_v1" if version >= 3 => {
                    state.screencopy = Some(registry.bind(name, 3, handle, ()));
                }
                "wl_output" => {
                    let output = registry.bind(name, version.min(4), handle, name);
                    let facts = Output {
                        name: format!("output-{name}"),
                        description: String::new(),
                        width: 0,
                        height: 0,
                        refresh_mhz: 0,
                        transform: 0,
                        scale: 1,
                    };
                    state.known.push((name, output, facts));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.known.retain(|(known, ..)| *known != name);
                if state
                    .chosen
                    .as_ref()
                    .is_some_and(|(chosen, _)| *chosen == name)
                {
                    state.trouble = Some(Error::OutputGone);
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((.., output)) = state.known.iter_mut().find(|(known, ..)| known == name) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Description { description } => output.description = description,
            wl_output::Event::Scale { factor } => output.scale = factor,
            wl_output::Event::Geometry { transform, .. } => {
                output.transform = u32::from(transform) as i32;
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                (output.width, output.height, output.refresh_mhz) = (width, height, refresh);
            }
            _ => {}
        }
    }
}
impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_session::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session::Event::BufferSize { width, height } => state.draft.size = (width, height),
            ext_session::Event::ShmFormat {
                format: WEnum::Value(format),
            } => {
                state.draft.shared.push((drm_format(format), 0));
            }
            ext_session::Event::DmabufDevice { device } => {
                state.draft.device = device.as_slice().try_into().ok().map(u64::from_ne_bytes);
            }
            ext_session::Event::DmabufFormat { format, modifiers } => {
                let modifiers = modifiers
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|m| u64::from_ne_bytes(*m))
                    .collect();
                state.draft.gpu.push((format, modifiers));
            }
            ext_session::Event::Done => state.describe(),
            ext_session::Event::Stopped => state.trouble = Some(Error::OutputGone),
            _ => {}
        }
    }
}
impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_frame::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_frame::Event::Transform { transform } => state.facts.transform = transform.into(),
            ext_frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                state.facts.damage.push(Rect {
                    x,
                    y,
                    width,
                    height,
                });
            }
            ext_frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                state.facts.presented_ns = time(tv_sec_hi, tv_sec_lo, tv_nsec);
            }
            ext_frame::Event::Ready => state.finish(),
            ext_frame::Event::Failed { reason } => {
                match reason {
                    WEnum::Value(FailureReason::BufferConstraints) => {
                        state.trouble = Some(Error::Changed)
                    }
                    WEnum::Value(FailureReason::Stopped) => state.trouble = Some(Error::OutputGone),
                    _ => {}
                }
                state.fail();
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: wlr_frame::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wlr_frame::Event::Buffer {
                format: WEnum::Value(format),
                width,
                height,
                stride,
            } => {
                state.draft.size = (width, height);
                state.draft.shared.push((drm_format(format), stride));
            }
            wlr_frame::Event::LinuxDmabuf {
                format,
                width,
                height,
            } => {
                state.draft.size = (width, height);
                state.draft.gpu.push((format, Vec::new()));
            }
            wlr_frame::Event::BufferDone => {
                state.describe();
                state.fill_wlr();
            }
            wlr_frame::Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                state.facts.upside_down = flags.contains(wlr_frame::Flags::YInvert);
            }
            wlr_frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => state.facts.damage.push(Rect {
                x: x as i32,
                y: y as i32,
                width: width as i32,
                height: height as i32,
            }),
            wlr_frame::Event::Ready {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                state.facts.presented_ns = time(tv_sec_hi, tv_sec_lo, tv_nsec);
                if let Some((chosen, _)) = &state.chosen
                    && let Some((.., output)) =
                        state.known.iter().find(|(known, ..)| known == chosen)
                {
                    state.facts.transform = output.transform as u32;
                }
                state.finish();
            }
            wlr_frame::Event::Failed => state.fail(),
            _ => {}
        }
    }
}
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore ZwpLinuxDmabufV1);
delegate_noop!(State: ignore ZwpLinuxBufferParamsV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ZwlrScreencopyManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_translate_both_ways_and_rank_by_depth() {
        for name in [
            b"XR24", b"XB24", b"AR24", b"AB24", b"XR30", b"XB30", b"AR30", b"AB30",
        ] {
            let fourcc = u32::from_le_bytes(*name);
            assert_eq!(drm_format(shm_format(fourcc)), fourcc);
            let deep = name.ends_with(b"30");
            assert_eq!(rank(fourcc, true).unwrap() < 4, deep);
            assert_eq!(rank(fourcc, false).unwrap() < 4, !deep);
        }
        assert_eq!(rank(u32::from_le_bytes(*b"NV12"), false), None);
    }
    #[test]
    fn times_beyond_32_bits_and_nonsense() {
        assert_eq!(time(0, 2, 5), 2_000_000_005);
        assert_eq!(time(1, 0, 0), (1 << 32) * 1_000_000_000);
        assert_eq!(time(u32::MAX, 0, 1), u64::MAX);
    }
}
