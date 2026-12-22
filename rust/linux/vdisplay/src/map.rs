//! Exported buffers and their CPU mappings, kept between the frames that share a buffer.

use crate::{Error, FrameInfo, Result};
use std::io;
use std::marker::PhantomData;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Buffers remembered per display; compositors cycle through two to four.
const REMEMBERED: usize = 8;

pub(crate) fn os(operation: &'static str) -> Error {
    Error::Os {
        operation,
        source: io::Error::last_os_error(),
    }
}

/// `poll` one descriptor; the returned events are 0 after the timeout.
pub(crate) fn poll(fd: BorrowedFd<'_>, events: i16, timeout: Option<Duration>) -> Result<i16> {
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    loop {
        let left = deadline.map(|deadline| {
            let left = deadline.saturating_duration_since(Instant::now());
            libc::timespec {
                tv_sec: libc::time_t::try_from(left.as_secs()).unwrap_or(libc::time_t::MAX),
                tv_nsec: libc::c_long::from(left.subsec_nanos()),
            }
        });
        let mut entry = libc::pollfd {
            fd: fd.as_raw_fd(),
            events,
            revents: 0,
        };
        let left = left.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `entry` is one valid pollfd; `left` is null or outlives the call.
        match unsafe { libc::ppoll(&raw mut entry, 1, left, std::ptr::null()) } {
            0 => return Ok(0),
            1.. => return Ok(entry.revents),
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return Err(os("poll")),
        }
    }
}

pub(crate) fn wait_fence(fence: BorrowedFd<'_>, timeout: Option<Duration>) -> Result<bool> {
    Ok(poll(fence, libc::POLLIN, timeout)? != 0)
}

struct Mapping {
    address: NonNull<u8>,
    length: usize,
}

// SAFETY: a read-only mapping that only the owner's drop unmaps; no thread writes through it.
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl Mapping {
    fn new(fd: BorrowedFd<'_>, length: usize) -> Result<Self> {
        // SAFETY: a fresh read-only mapping of a descriptor this call borrows.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(os("map a virtual display frame"));
        }
        NonNull::new(address.cast())
            .map(|address| Self { address, length })
            .ok_or(Error::Invalid("a frame mapped at address 0"))
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`; every `CpuImage` holds an `Arc` of it.
        unsafe { libc::munmap(self.address.as_ptr().cast(), self.length) };
    }
}

struct Buffer {
    id: u64,
    fds: Arc<[OwnedFd]>,
    mapping: Option<Arc<Mapping>>,
}

/// Most recently used last.
#[derive(Default)]
pub(crate) struct BufferCache(Mutex<Vec<Buffer>>);

impl BufferCache {
    pub fn fds(
        &self,
        info: &FrameInfo,
        export: impl FnOnce() -> Result<Vec<OwnedFd>>,
    ) -> Result<Arc<[OwnedFd]>> {
        let mut buffers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = buffers.iter().position(|known| known.id == info.buffer_id) {
            let buffer = buffers.remove(at);
            let fds = buffer.fds.clone();
            buffers.push(buffer);
            return Ok(fds);
        }
        let fds: Arc<[OwnedFd]> = export()?.into();
        if info.after_modeset {
            // The old mode's buffers do not come back; do not keep their memory.
            buffers.clear();
        }
        if buffers.len() == REMEMBERED {
            buffers.remove(0);
        }
        buffers.push(Buffer {
            id: info.buffer_id,
            fds: fds.clone(),
            mapping: None,
        });
        Ok(fds)
    }

    pub fn map<'a>(&self, info: &FrameInfo, fds: &Arc<[OwnedFd]>) -> Result<CpuImage<'a>> {
        let (Some(plane), Some(fd), 1) = (info.planes.first(), fds.first(), info.planes.len())
        else {
            return Err(Error::Invalid("only single-plane frames can be mapped"));
        };
        if info.modifier.is_some_and(|modifier| modifier != 0) {
            return Err(Error::Invalid("a tiled frame cannot be read by the CPU"));
        }
        let bytes_per_pixel = bytes_per_pixel(info.fourcc)
            .ok_or(Error::Invalid("the frame's format has no CPU layout"))?;
        let row = info.width as usize * bytes_per_pixel;
        let stride = plane.stride as usize;
        let offset = plane.offset as usize;
        if info.height == 0 || row > stride {
            return Err(Error::Invalid("the frame's stride is too small"));
        }
        let length = (info.height as usize - 1)
            .checked_mul(stride)
            .and_then(|bytes| bytes.checked_add(offset + row))
            .ok_or(Error::Invalid("the frame is too large"))?;
        let mut buffers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let known = buffers.iter_mut().find(|known| known.id == info.buffer_id);
        let kept = known.as_ref().and_then(|buffer| buffer.mapping.clone());
        let mapping = match kept {
            Some(mapping) if mapping.length >= length => mapping,
            _ => {
                let mapping = Arc::new(Mapping::new(fd.as_fd(), length)?);
                if let Some(buffer) = known {
                    buffer.mapping = Some(mapping.clone());
                }
                mapping
            }
        };
        drop(buffers);
        sync(fd.as_fd(), SYNC_START)?;
        Ok(CpuImage {
            mapping,
            fds: fds.clone(),
            offset,
            stride,
            row,
            width: info.width,
            height: info.height,
            fourcc: info.fourcc,
            frame: PhantomData,
        })
    }
}

/// `_IOW('b', 0, struct dma_buf_sync)`, whose one field is a `u64`.
const DMA_BUF_IOCTL_SYNC: u32 = (1 << 30) | (8 << 16) | ((b'b' as u32) << 8);
const SYNC_READ: u64 = 1;
const SYNC_START: u64 = 0;
const SYNC_END: u64 = 4;

fn sync(fd: BorrowedFd<'_>, phase: u64) -> Result<()> {
    let flags = SYNC_READ | phase;
    loop {
        // SAFETY: the ioctl reads one u64.
        if unsafe { libc::ioctl(fd.as_raw_fd(), DMA_BUF_IOCTL_SYNC as _, &raw const flags) } == 0 {
            return Ok(());
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR | libc::EAGAIN) => {}
            // Not a DMA-BUF: the fake driver's memfd, which is always coherent.
            Some(libc::ENOTTY) => return Ok(()),
            _ => return Err(os("sync a virtual display frame")),
        }
    }
}

/// Bytes per pixel of the packed RGB formats the driver takes.
#[must_use]
pub fn bytes_per_pixel(fourcc: u32) -> Option<usize> {
    match &fourcc.to_le_bytes() {
        b"XR24" | b"AR24" | b"XB24" | b"AB24" | b"XR30" | b"AR30" | b"XB30" | b"AB30" => Some(4),
        b"XR48" | b"AR48" | b"XB48" | b"AB48" | b"XR4H" | b"AR4H" | b"XB4H" | b"AB4H" => Some(8),
        b"RG16" => Some(2),
        _ => None,
    }
}

/// A frame's pixels. The compositor may start its next picture in this buffer once a newer
/// frame is shown (see [`crate::DisplayConfig::hold_vblanks`]), so copy or encode at once.
pub struct CpuImage<'a> {
    mapping: Arc<Mapping>,
    fds: Arc<[OwnedFd]>,
    offset: usize,
    stride: usize,
    row: usize,
    width: u32,
    height: u32,
    fourcc: u32,
    frame: PhantomData<&'a crate::Frame>,
}

impl CpuImage<'_> {
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }
    #[must_use]
    pub fn fourcc(&self) -> u32 {
        self.fourcc
    }
    #[must_use]
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// The image as one slice, `stride` bytes per row; the last row has no padding.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        let length = (self.height as usize - 1) * self.stride + self.row;
        // SAFETY: `BufferCache::map` mapped at least `offset + length` bytes and `self` keeps
        // the mapping. The compositor can write to it meanwhile, as with any memory shared
        // between processes: bytes may be torn, never invalid.
        unsafe {
            std::slice::from_raw_parts(self.mapping.address.as_ptr().add(self.offset), length)
        }
    }

    /// The pixels of row `y`, without padding. Panics past the last row.
    #[must_use]
    pub fn row(&self, y: u32) -> &[u8] {
        let start = y as usize * self.stride;
        &self.bytes()[start..start + self.row]
    }
}

impl Drop for CpuImage<'_> {
    fn drop(&mut self) {
        if let Some(fd) = self.fds.first() {
            // Nothing to do about a failure: the access has ended either way.
            let _ = sync(fd.as_fd(), SYNC_END);
        }
    }
}
