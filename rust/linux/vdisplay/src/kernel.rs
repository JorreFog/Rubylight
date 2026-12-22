//! The displays of the loaded kernel module.

use crate::map::{os, poll};
use crate::{
    Color, Cursor, CursorImage, Display, DisplayConfig, DisplayId, DisplayOps, DriverInfo,
    DriverOps, Error, Features, FrameInfo, HdrMetadata, ListedDisplay, Mode, Phase, PhaseRequest,
    Plane, Properties, RawFrame, Ready, Reconfigure, Rect, Released, Result, State, Stats, TurnOn,
    uapi,
};
use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

fn ioctl<T>(fd: BorrowedFd<'_>, request: u32, argument: &mut T) -> io::Result<()> {
    loop {
        let argument = std::ptr::from_mut(argument);
        // SAFETY: every caller passes the structure `request` was made from, which the kernel
        // reads and writes within that size; pointers inside it cover the lengths beside them.
        if unsafe { libc::ioctl(fd.as_raw_fd(), request as _, argument) } >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn failed(operation: &'static str, source: io::Error) -> Error {
    match source.raw_os_error() {
        Some(libc::ENODEV) => Error::Gone,
        _ => Error::Os { operation, source },
    }
}

fn owned(fd: i32) -> Option<OwnedFd> {
    // SAFETY: the kernel installed this descriptor for us in the call that returned it.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

fn string(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn fixed_name(name: &str) -> [u8; uapi::NAME_LEN] {
    let mut end = name.len().min(uapi::NAME_LEN - 1);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = [0; uapi::NAME_LEN];
    for (to, from) in out.iter_mut().zip(name[..end].bytes()) {
        *to = if from.is_ascii_control() { b' ' } else { from };
    }
    out
}

fn length(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| Error::Invalid("a list is too long"))
}

fn milliseconds(duration: Duration) -> Result<u32> {
    u32::try_from(duration.as_millis()).map_err(|_| Error::Invalid("the grace period is too long"))
}

/// A slice's address for the kernel; 0 when it is empty.
fn address<T>(slice: &[T]) -> u64 {
    if slice.is_empty() {
        0
    } else {
        slice.as_ptr() as u64
    }
}

fn wire_modes(modes: &[Mode]) -> Vec<uapi::Mode> {
    modes
        .iter()
        .enumerate()
        .map(|(i, mode)| uapi::Mode {
            width: mode.width,
            height: mode.height,
            refresh_num: mode.refresh_num,
            refresh_den: mode.refresh_den,
            flags: if i == 0 { uapi::MODE_PREFERRED } else { 0 },
            reserved: 0,
        })
        .collect()
}

fn hdr(wire: &uapi::HdrMetadata) -> Option<HdrMetadata> {
    (wire.valid != 0).then_some(HdrMetadata {
        eotf: wire.eotf,
        primaries: wire.primaries,
        white_point: wire.white_point,
        max_mastering_luminance: wire.max_mastering_luminance,
        min_mastering_luminance: wire.min_mastering_luminance,
        max_cll: wire.max_cll,
        max_fall: wire.max_fall,
    })
}

pub(crate) struct KernelDriver {
    control: OwnedFd,
    info: DriverInfo,
}

impl KernelDriver {
    pub fn open(path: &Path) -> Result<Self> {
        let name = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::Invalid("the control node's path"))?;
        // SAFETY: a valid C string; the result is checked.
        let fd = unsafe { libc::open(name.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        let Some(control) = owned(fd) else {
            let source = io::Error::last_os_error();
            return Err(match source.raw_os_error() {
                Some(libc::ENOENT | libc::ENXIO | libc::ENODEV) => Error::NotInstalled,
                Some(libc::EACCES | libc::EPERM) => Error::PermissionDenied,
                _ => Error::Os {
                    operation: "open the virtual display driver",
                    source,
                },
            });
        };
        let mut info = uapi::Info::default();
        ioctl(control.as_fd(), uapi::IOC_INFO, &mut info)
            .map_err(|e| failed("ask the virtual display driver for its version", e))?;
        if info.abi_major != uapi::ABI_MAJOR {
            return Err(Error::Incompatible {
                driver_major: info.abi_major,
                driver_minor: info.abi_minor,
            });
        }
        Ok(Self {
            control,
            info: DriverInfo {
                abi: (info.abi_major, info.abi_minor),
                version: string(&info.driver_version),
                features: Features::from_bits(info.features),
                max_displays: info.max_displays,
                max_modes: info.max_modes,
                max_held_frames: info.max_held_frames,
                max_width: info.max_width,
                max_height: info.max_height,
                min_refresh_mhz: info.min_refresh_mhz,
                max_refresh_mhz: info.max_refresh_mhz,
                max_cursor_size: info.max_cursor_size,
                drm_node: (info.drm_major, info.drm_minor),
            },
        })
    }
}

impl DriverOps for KernelDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn create(&self, config: &DisplayConfig) -> Result<Display> {
        let modes = wire_modes(&config.modes);
        let mut create_flags = 0;
        if config.exact_slot {
            create_flags |= uapi::CREATE_EXACT_SLOT;
        }
        if config.no_reattach {
            create_flags |= uapi::CREATE_NO_REATTACH;
        }
        let mut request = uapi::Create {
            flags: config.properties.bits(),
            mode_count: length(modes.len())?,
            modes_ptr: address(&modes),
            edid_ptr: address(&config.edid),
            edid_len: length(config.edid.len())?,
            grace_ms: milliseconds(config.grace)?,
            identity: config.identity,
            name: fixed_name(&config.name),
            slot: config.slot.unwrap_or(0),
            create_flags,
            hold_vblanks: config.hold_vblanks,
            vrr_min_mhz: config.vrr_min_mhz,
            width_mm: config.physical_mm.0,
            height_mm: config.physical_mm.1,
            max_bpc: config.max_bpc,
            ..uapi::Create::default()
        };
        ioctl(self.control.as_fd(), uapi::IOC_CREATE, &mut request).map_err(
            |source| match source.raw_os_error() {
                Some(libc::ENOSPC | libc::EBUSY) => Error::NoFreeDisplay,
                Some(libc::EEXIST) => Error::IdentityInUse,
                Some(libc::EAGAIN) => Error::TooFast,
                _ => failed("create a virtual display", source),
            },
        )?;
        let fd = owned(request.fd).ok_or(Error::Invalid("the driver returned no display"))?;
        Ok(Display::from_ops(
            DisplayId {
                display_id: request.display_id,
                slot: request.assigned_slot,
                connector: string(&request.connector),
                connector_id: request.connector_id,
                crtc_id: request.crtc_id,
                generation: request.generation,
                reattached: request.reattached != 0,
            },
            Box::new(KernelDisplay { fd }),
        ))
    }

    fn list(&self) -> Result<Vec<ListedDisplay>> {
        let mut entries = vec![uapi::ListEntry::default(); self.info.max_displays as usize];
        let mut request = uapi::List {
            entries_ptr: entries.as_mut_ptr() as u64,
            count: length(entries.len())?,
            entry_size: length(size_of::<uapi::ListEntry>())?,
            reserved: [0; 2],
        };
        ioctl(self.control.as_fd(), uapi::IOC_LIST, &mut request)
            .map_err(|e| failed("list the virtual displays", e))?;
        entries.truncate(request.count as usize);
        Ok(entries
            .iter()
            .map(|entry| ListedDisplay {
                display_id: entry.display_id,
                slot: entry.slot,
                connector_id: entry.connector_id,
                connector: string(&entry.connector),
                name: string(&entry.name),
                uid: entry.uid,
                identity: entry.identity,
                owned: entry.state & uapi::LIST_OWNED != 0,
                active: entry.state & uapi::LIST_ACTIVE != 0,
                grace_left: (entry.state & uapi::LIST_IN_GRACE != 0)
                    .then(|| Duration::from_millis(entry.grace_left_ms.into())),
            })
            .collect())
    }
}

struct KernelDisplay {
    fd: OwnedFd,
}

impl DisplayOps for KernelDisplay {
    fn poll_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    fn wait(&self, timeout: Option<Duration>) -> Result<Ready> {
        let events = poll(self.fd.as_fd(), libc::POLLIN | libc::POLLPRI, timeout)?;
        Ok(Ready {
            frame: events & libc::POLLIN != 0,
            state: events & libc::POLLPRI != 0,
            gone: events & (libc::POLLHUP | libc::POLLNVAL) != 0,
        })
    }

    fn acquire(&self, repeat: bool) -> Result<Option<RawFrame>> {
        let mut frame = uapi::Acquire {
            flags: if repeat { uapi::ACQUIRE_REPEAT } else { 0 },
            ..uapi::Acquire::default()
        };
        if let Err(source) = ioctl(self.fd.as_fd(), uapi::IOC_ACQUIRE, &mut frame) {
            return match source.raw_os_error() {
                Some(libc::EAGAIN) => Ok(None),
                Some(libc::EBUSY) => Err(Error::TooManyFrames),
                _ => Err(failed("take a virtual display frame", source)),
            };
        }
        let has = |flag: u32| frame.frame_flags & flag != 0;
        let info = FrameInfo {
            sequence: frame.frame_id,
            generation: frame.generation,
            buffer_id: frame.buffer_id,
            dropped: frame.dropped,
            commit_ns: frame.commit_ns,
            publish_ns: frame.publish_ns,
            vblank_ns: frame.vblank_ns,
            width: frame.width,
            height: frame.height,
            fourcc: frame.fourcc,
            modifier: (!has(uapi::FRAME_NO_MODIFIER)).then_some(frame.modifier),
            planes: frame
                .offsets
                .into_iter()
                .zip(frame.pitches)
                .take(frame.num_planes as usize)
                .map(|(offset, stride)| Plane { offset, stride })
                .collect(),
            imported: has(uapi::FRAME_IMPORTED),
            mode_width: frame.mode_width,
            mode_height: frame.mode_height,
            refresh_mhz: frame.refresh_mhz,
            source: [frame.src_x, frame.src_y, frame.src_w, frame.src_h],
            destination: Rect {
                x1: frame.dst_x,
                y1: frame.dst_y,
                x2: frame.dst_x.saturating_add_unsigned(frame.dst_w),
                y2: frame.dst_y.saturating_add_unsigned(frame.dst_h),
            },
            rotation: frame.rotation,
            colorspace: frame.colorspace,
            max_bpc: frame.max_bpc,
            hdr: hdr(&frame.hdr),
            color_serial: frame.color_serial,
            damage: frame
                .damage
                .into_iter()
                .take(frame.damage_count as usize)
                .map(|uapi::Rect { x1, y1, x2, y2 }| Rect { x1, y1, x2, y2 })
                .collect(),
            full_damage: has(uapi::FRAME_FULL_DAMAGE),
            after_modeset: has(uapi::FRAME_MODESET),
            repeated: has(uapi::FRAME_REPEATED),
        };
        Ok(Some(RawFrame {
            info,
            fence: owned(frame.fence_fd),
        }))
    }

    fn export(&self, info: &FrameInfo) -> Result<Vec<OwnedFd>> {
        let mut export = uapi::Export {
            frame_id: info.sequence,
            ..uapi::Export::default()
        };
        ioctl(self.fd.as_fd(), uapi::IOC_EXPORT, &mut export)
            .map_err(|e| failed("export a virtual display frame", e))?;
        Ok(export
            .fds
            .into_iter()
            .take(export.num_planes as usize)
            .filter_map(owned)
            .collect())
    }

    fn release(&self, sequence: u64, read_fence: Option<BorrowedFd<'_>>) -> Result<Released> {
        let mut release = uapi::Release {
            frame_id: sequence,
            fence_fd: read_fence.map_or(-1, |fence| fence.as_raw_fd()),
            ..uapi::Release::default()
        };
        ioctl(self.fd.as_fd(), uapi::IOC_RELEASE, &mut release)
            .map_err(|e| failed("release a virtual display frame", e))?;
        Ok(Released {
            overrun: release.status & uapi::RELEASE_OVERRUN != 0,
        })
    }

    fn configure(&self, change: &Reconfigure) -> Result<()> {
        let modes = change.modes.as_deref().map(wire_modes);
        let mut request = uapi::Configure::default();
        if let Some(modes) = &modes {
            request.mask |= uapi::CONFIGURE_MODES;
            request.modes_ptr = address(modes);
            request.mode_count = length(modes.len())?;
        }
        if let Some(edid) = &change.edid {
            request.mask |= uapi::CONFIGURE_EDID;
            request.edid_ptr = address(edid);
            request.edid_len = length(edid.len())?;
        }
        if let Some(properties) = change.properties {
            request.mask |= uapi::CONFIGURE_FLAGS;
            request.flags = properties.bits();
        }
        if let Some((width, height)) = change.physical_mm {
            request.mask |= uapi::CONFIGURE_SIZE;
            (request.width_mm, request.height_mm) = (width, height);
        }
        if let Some(max_bpc) = change.max_bpc {
            request.mask |= uapi::CONFIGURE_MAX_BPC;
            request.max_bpc = max_bpc;
        }
        if let Some(grace) = change.grace {
            request.mask |= uapi::CONFIGURE_GRACE;
            request.grace_ms = milliseconds(grace)?;
        }
        if let Some(hold) = change.hold_vblanks {
            request.mask |= uapi::CONFIGURE_HOLD;
            request.hold_vblanks = hold;
        }
        if let Some(min) = change.vrr_min_mhz {
            request.mask |= uapi::CONFIGURE_VRR_MIN;
            request.vrr_min_mhz = min;
        }
        if change.replug {
            request.options |= uapi::CONFIGURE_REPLUG;
        }
        ioctl(self.fd.as_fd(), uapi::IOC_CONFIGURE, &mut request)
            .map_err(|e| failed("configure a virtual display", e))
    }

    fn state(&self) -> Result<State> {
        let mut state = uapi::State::default();
        ioctl(self.fd.as_fd(), uapi::IOC_STATE, &mut state)
            .map_err(|e| failed("read a virtual display's state", e))?;
        Ok(State {
            serial: state.serial,
            generation: state.generation,
            active: state.flags & uapi::STATE_ACTIVE != 0,
            vrr_enabled: state.flags & uapi::STATE_VRR != 0,
            properties: Properties::from_bits(state.display_flags),
            mode: (state.mode_width != 0).then_some(Mode {
                width: state.mode_width,
                height: state.mode_height,
                refresh_num: state.refresh_num,
                refresh_den: state.refresh_den,
            }),
            colorspace: state.colorspace,
            max_bpc: state.max_bpc,
            hdr: hdr(&state.hdr),
            color_serial: state.color_serial,
            cursor_serial: state.cursor_serial,
            turn_on: TurnOn {
                on_ns: state.on_ns,
                hotplug_ns: state.hotplug_ns,
                probe_ns: state.probe_ns,
                modeset_ns: state.modeset_ns,
                first_frame_ns: state.first_frame_ns,
                first_acquire_ns: state.first_acquire_ns,
            },
        })
    }

    fn cursor(&self, known_image: u64) -> Result<Cursor> {
        // Room for the usual cursor; a larger one takes a second call.
        let mut pixels = vec![0u8; 64 * 64 * 4];
        loop {
            let mut cursor = uapi::Cursor {
                known_image,
                image_ptr: pixels.as_mut_ptr() as u64,
                image_len: length(pixels.len())?,
                ..uapi::Cursor::default()
            };
            ioctl(self.fd.as_fd(), uapi::IOC_CURSOR, &mut cursor)
                .map_err(|e| failed("read a virtual display's cursor", e))?;
            let needed = cursor.pitch as usize * cursor.height as usize;
            let unknown = cursor.image_serial != known_image;
            if unknown && needed > pixels.len() {
                pixels = vec![0u8; needed];
                continue;
            }
            pixels.truncate(cursor.image_len as usize);
            return Ok(Cursor {
                serial: cursor.serial,
                visible: cursor.visible != 0,
                x: cursor.x,
                y: cursor.y,
                hotspot: (cursor.hotspot_valid != 0).then_some((cursor.hot_x, cursor.hot_y)),
                update_ns: cursor.update_ns,
                image: (unknown && !pixels.is_empty()).then_some(CursorImage {
                    width: cursor.width,
                    height: cursor.height,
                    stride: cursor.pitch,
                    pixels,
                }),
                image_serial: cursor.image_serial,
            });
        }
    }

    fn color(&self) -> Result<Color> {
        let mut entries = 0usize;
        loop {
            let mut degamma = vec![uapi::ColorLut::default(); entries];
            let mut gamma = degamma.clone();
            let mut color = uapi::Color {
                degamma_ptr: address(&degamma),
                gamma_ptr: address(&gamma),
                degamma_len: length(entries)?,
                gamma_len: length(entries)?,
                ..uapi::Color::default()
            };
            // The kernel writes through these addresses: take them from the unique borrows.
            if entries != 0 {
                color.degamma_ptr = degamma.as_mut_ptr() as u64;
                color.gamma_ptr = gamma.as_mut_ptr() as u64;
            }
            ioctl(self.fd.as_fd(), uapi::IOC_COLOR, &mut color)
                .map_err(|e| failed("read a virtual display's colour pipeline", e))?;
            let needed = color.degamma_len.max(color.gamma_len) as usize;
            if needed > entries {
                entries = needed;
                continue;
            }
            let table = |lut: &[uapi::ColorLut], len: u32| {
                lut.iter()
                    .take(len as usize)
                    .map(|entry| [entry.red, entry.green, entry.blue])
                    .collect()
            };
            return Ok(Color {
                serial: color.serial,
                degamma: table(&degamma, color.degamma_len),
                ctm: (color.ctm_valid != 0).then(|| color.ctm.map(sign_magnitude)),
                gamma: table(&gamma, color.gamma_len),
            });
        }
    }

    fn phase(&self, request: Option<&PhaseRequest>) -> Result<Phase> {
        let mut phase = uapi::Phase::default();
        if let Some(request) = request {
            phase.flags = uapi::PHASE_SET;
            if let Some(anchor) = request.anchor_ns {
                phase.flags |= uapi::PHASE_ANCHOR;
                phase.anchor_ns = anchor;
            }
            if let Some(shift) = request.shift_ns {
                phase.flags |= uapi::PHASE_SHIFT;
                phase.shift_ns = shift;
            }
            if let Some(rate) = request.rate_ppb {
                phase.flags |= uapi::PHASE_RATE;
                phase.rate_ppb = rate;
            }
            if let Some(slew) = request.max_slew {
                phase.max_slew_ns = u32::try_from(slew.as_nanos()).unwrap_or(u32::MAX);
            }
        }
        ioctl(self.fd.as_fd(), uapi::IOC_PHASE, &mut phase)
            .map_err(|e| failed("set a virtual display's vblank phase", e))?;
        Ok(Phase {
            last_vblank_ns: phase.last_vblank_ns,
            next_vblank_ns: phase.next_vblank_ns,
            vblank_count: phase.vblank_count,
            period_ps: phase.period_ps,
            pending_ns: phase.pending_ns,
        })
    }

    fn stats(&self) -> Result<Stats> {
        let mut s = uapi::Stats::default();
        ioctl(self.fd.as_fd(), uapi::IOC_STATS, &mut s)
            .map_err(|e| failed("read a virtual display's statistics", e))?;
        Ok(Stats {
            commits: s.commits,
            frames: s.frames,
            acquired: s.acquired,
            dropped: s.dropped,
            overruns: s.overruns,
            held_vblanks: s.held_vblanks,
            unchanged: s.unchanged,
            cursor_updates: s.cursor_updates,
            cursor_images: s.cursor_images,
            modesets: s.modesets,
            vblanks: s.vblanks,
            vblanks_missed: s.vblanks_missed,
            vblank_late_sum_ns: s.vblank_late_sum_ns,
            vblank_late_max_ns: s.vblank_late_max_ns,
            acquire_delay_sum_ns: s.acquire_delay_sum_ns,
            acquire_delay_max_ns: s.acquire_delay_max_ns,
            held_now: s.held_now,
        })
    }

    fn destroy(&self) -> Result<()> {
        // SAFETY: an ioctl without an argument on a descriptor this owns.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), uapi::IOC_DESTROY as _, 0) } == 0 {
            return Ok(());
        }
        match os("remove a virtual display") {
            Error::Os { source, .. } if source.raw_os_error() == Some(libc::ENODEV) => Ok(()),
            error => Err(error),
        }
    }
}

/// DRM's S31.32 colour matrix entries: a sign bit and a magnitude.
fn sign_magnitude(value: u64) -> f64 {
    let magnitude = (value & !(1 << 63)) as f64 / 4_294_967_296.0;
    if value >> 63 == 0 {
        magnitude
    } else {
        -magnitude
    }
}
