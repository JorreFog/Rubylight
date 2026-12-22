//! Memory the compositor copies pictures into.
use crate::{Error, PlaneLayout};
use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    fs::File,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
    ptr::NonNull,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use wayland_client::protocol::wl_buffer::WlBuffer;

enum Memory {
    Shared { start: NonNull<u8>, length: usize },
    Gpu { fds: Vec<OwnedFd>, _object: Object },
}
// SAFETY: a mapping and a GBM object belong to no thread. The compositor writes the mapping only
// while `busy` says that no `Frame` reads it.
unsafe impl Send for Memory {}
// SAFETY: as above; nothing is changed through a shared reference.
unsafe impl Sync for Memory {}

/// Tells a capture that has no free buffer when one comes back.
pub(crate) struct Returns {
    event: OwnedFd,
    wanted: AtomicBool,
}
impl Returns {
    pub fn new() -> std::io::Result<Self> {
        // SAFETY: a new descriptor, owned here alone.
        let event = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        Ok(Self {
            event,
            wanted: AtomicBool::new(false),
        })
    }
    /// Readable once a buffer came back after [`Self::want`].
    pub fn fd(&self) -> &OwnedFd {
        &self.event
    }
    /// Look for a free buffer again after this: one may have come back just before.
    pub fn want(&self) {
        self.wanted.store(true, Ordering::SeqCst);
    }
    pub fn seen(&self) {
        let mut count = [0u8; 8];
        // SAFETY: eight bytes into a live local.
        unsafe { libc::read(self.event.as_raw_fd(), count.as_mut_ptr().cast(), 8) };
    }
    pub fn give(&self, busy: &AtomicBool) {
        busy.store(false, Ordering::SeqCst);
        if self.wanted.swap(false, Ordering::SeqCst) {
            let one = 1u64.to_ne_bytes();
            // SAFETY: eight bytes from a live local.
            unsafe { libc::write(self.event.as_raw_fd(), one.as_ptr().cast(), 8) };
        }
    }
}

pub(crate) struct Buffer {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<PlaneLayout>,
    /// The compositor or a `Frame` has it.
    pub busy: AtomicBool,
    pub proxy: WlBuffer,
    memory: Memory,
}
pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
impl Buffer {
    pub fn shared(
        [width, height, stride, fourcc]: [u32; 4],
        file: &OwnedFd,
        proxy: WlBuffer,
    ) -> Result<Self, Error> {
        let length = stride as usize * height as usize;
        // SAFETY: a new read-only mapping of a file of that size, which nobody shrinks: it is
        // sealed against that.
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                file.as_raw_fd(),
                0,
            )
        };
        let start = (start != libc::MAP_FAILED)
            .then(|| NonNull::new(start.cast()))
            .flatten()
            .ok_or_else(|| Error::Buffer(std::io::Error::last_os_error().to_string()))?;
        Ok(Self {
            id: next_id(),
            width,
            height,
            fourcc,
            modifier: 0,
            planes: vec![PlaneLayout { offset: 0, stride }],
            busy: AtomicBool::new(false),
            proxy,
            memory: Memory::Shared { start, length },
        })
    }
    pub fn gpu(object: Allocated, proxy: WlBuffer) -> Self {
        Self {
            id: next_id(),
            width: object.width,
            height: object.height,
            fourcc: object.fourcc,
            modifier: object.modifier,
            planes: object.planes,
            busy: AtomicBool::new(false),
            proxy,
            memory: Memory::Gpu {
                fds: object.fds,
                _object: object.object,
            },
        }
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match &self.memory {
            // SAFETY: the mapping lives as long as this buffer, and the compositor does not write
            // it while a `Frame`, the only caller, exists.
            Memory::Shared { start, length } => unsafe {
                Some(std::slice::from_raw_parts(start.as_ptr(), *length))
            },
            Memory::Gpu { .. } => None,
        }
    }
    pub fn fds(&self) -> &[OwnedFd] {
        match &self.memory {
            Memory::Shared { .. } => &[],
            Memory::Gpu { fds, .. } => fds,
        }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.proxy.destroy();
        if let Memory::Shared { start, length } = self.memory {
            // SAFETY: this buffer's own mapping, no longer used.
            unsafe { libc::munmap(start.as_ptr().cast(), length) };
        }
    }
}

/// A sealed memory file of `length` bytes.
pub(crate) fn memory_file(length: usize) -> std::io::Result<OwnedFd> {
    // SAFETY: a new descriptor owned once; the calls take it and plain numbers.
    unsafe {
        let fd = libc::memfd_create(
            c"rubylight-capture".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file = OwnedFd::from_raw_fd(fd);
        if libc::ftruncate(fd, length as libc::off_t) != 0
            || libc::fcntl(
                fd,
                libc::F_ADD_SEALS,
                libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL,
            ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(file)
    }
}

/// The few functions of libgbm this needs. It is part of the graphics driver, so it is loaded
/// when used and a host without one still runs.
struct Library {
    create_device: unsafe extern "C" fn(c_int) -> *mut c_void,
    device_destroy: unsafe extern "C" fn(*mut c_void),
    bo_create: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void,
    bo_create_with_modifiers2:
        unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u64, c_uint, u32) -> *mut c_void,
    bo_destroy: unsafe extern "C" fn(*mut c_void),
    bo_get_modifier: unsafe extern "C" fn(*mut c_void) -> u64,
    bo_get_plane_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    bo_get_fd_for_plane: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    bo_get_stride_for_plane: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
    bo_get_offset: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
}
static LIBRARY: LazyLock<Result<Library, String>> = LazyLock::new(|| {
    // SAFETY: the library is never unloaded, and each symbol has the type gbm.h gives it.
    #[allow(
        clippy::missing_transmute_annotations,
        reason = "the fields give the types"
    )]
    unsafe {
        let handle = libc::dlopen(c"libgbm.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            return Err("libgbm.so.1 is missing (Arch: package mesa)".into());
        }
        let find = |name: &CStr| {
            let symbol = libc::dlsym(handle, name.as_ptr() as *const c_char);
            if symbol.is_null() {
                Err(format!("libgbm lacks {}", name.to_string_lossy()))
            } else {
                Ok(symbol)
            }
        };
        macro_rules! load {
            ($name:literal) => {
                std::mem::transmute::<*mut c_void, _>(find($name)?)
            };
        }
        Ok(Library {
            create_device: load!(c"gbm_create_device"),
            device_destroy: load!(c"gbm_device_destroy"),
            bo_create: load!(c"gbm_bo_create"),
            bo_create_with_modifiers2: load!(c"gbm_bo_create_with_modifiers2"),
            bo_destroy: load!(c"gbm_bo_destroy"),
            bo_get_modifier: load!(c"gbm_bo_get_modifier"),
            bo_get_plane_count: load!(c"gbm_bo_get_plane_count"),
            bo_get_fd_for_plane: load!(c"gbm_bo_get_fd_for_plane"),
            bo_get_stride_for_plane: load!(c"gbm_bo_get_stride_for_plane"),
            bo_get_offset: load!(c"gbm_bo_get_offset"),
        })
    }
});

struct Device {
    library: &'static Library,
    device: *mut c_void,
    _file: File,
}
// SAFETY: GBM devices may be used from any thread; each object is used by one at a time.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: created by this library; every object holds a reference to this and is gone.
        unsafe { (self.library.device_destroy)(self.device) };
    }
}
struct Object {
    object: *mut c_void,
    device: Arc<Device>,
}
impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: this object's own handle, on a device that is still open.
        unsafe { (self.device.library.bo_destroy)(self.object) };
    }
}

pub(crate) struct Allocated {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<PlaneLayout>,
    pub fds: Vec<OwnedFd>,
    object: Object,
}
pub(crate) const MODIFIER_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub(crate) struct Gbm(Arc<Device>);
impl Gbm {
    /// On `node`, else on the first GPU.
    pub fn open(node: Option<&Path>) -> Result<Self, Error> {
        let library = LIBRARY.as_ref().map_err(|why| Error::Buffer(why.clone()))?;
        let node = match node {
            Some(node) => node.to_owned(),
            None => crate::share::render_nodes()
                .into_iter()
                .next()
                .ok_or_else(|| Error::Buffer("no GPU".into()))?,
        };
        let fail = |why: String| Error::Buffer(format!("{}: {why}", node.display()));
        let file = File::options()
            .read(true)
            .write(true)
            .open(&node)
            .map_err(|e| fail(e.to_string()))?;
        // GBM itself takes any descriptor and fails only at the first allocation.
        const DRM_MAJOR: u32 = 226;
        let kind = file.metadata().map_err(|e| fail(e.to_string()))?;
        if !kind.file_type().is_char_device() || libc::major(kind.rdev()) != DRM_MAJOR {
            return Err(fail("not a GPU".into()));
        }
        // SAFETY: the descriptor stays open as long as the device.
        let device = unsafe { (library.create_device)(file.as_raw_fd()) };
        if device.is_null() {
            return Err(fail("GBM cannot use it".into()));
        }
        Ok(Self(Arc::new(Device {
            library,
            device,
            _file: file,
        })))
    }

    /// `modifiers` empty: let the driver choose a layout and not say which.
    pub fn allocate(
        &self,
        width: u32,
        height: u32,
        fourcc: u32,
        modifiers: &[u64],
    ) -> Result<Allocated, Error> {
        const USE_RENDERING: u32 = 1 << 2;
        const USE_LINEAR: u32 = 1 << 4;
        let library = self.0.library;
        let explicit: Vec<u64> = modifiers
            .iter()
            .copied()
            .filter(|m| *m != MODIFIER_INVALID)
            .collect();
        // SAFETY: a live device; the list is live and passed with its length.
        let mut object = unsafe {
            if explicit.is_empty() {
                (library.bo_create)(self.0.device, width, height, fourcc, USE_RENDERING)
            } else {
                (library.bo_create_with_modifiers2)(
                    self.0.device,
                    width,
                    height,
                    fourcc,
                    explicit.as_ptr(),
                    explicit.len() as c_uint,
                    USE_RENDERING,
                )
            }
        };
        if object.is_null() && (explicit.is_empty() || explicit.contains(&0)) {
            // SAFETY: as above.
            object = unsafe {
                (library.bo_create)(
                    self.0.device,
                    width,
                    height,
                    fourcc,
                    USE_RENDERING | USE_LINEAR,
                )
            };
        }
        if object.is_null() {
            return Err(Error::Buffer(format!(
                "the GPU cannot allocate {width}x{height}: {}",
                std::io::Error::last_os_error()
            )));
        }
        let object = Object {
            object,
            device: self.0.clone(),
        };
        // SAFETY: a live object; each descriptor returned is new and owned once.
        let (modifier, planes, fds) = unsafe {
            let count = (library.bo_get_plane_count)(object.object).clamp(0, 4);
            let mut planes = Vec::new();
            let mut fds = Vec::new();
            for plane in 0..count {
                let fd = (library.bo_get_fd_for_plane)(object.object, plane);
                if fd < 0 {
                    break;
                }
                fds.push(OwnedFd::from_raw_fd(fd));
                planes.push(PlaneLayout {
                    offset: (library.bo_get_offset)(object.object, plane),
                    stride: (library.bo_get_stride_for_plane)(object.object, plane),
                });
            }
            if count == 0 || fds.len() != count as usize {
                return Err(Error::Buffer("the GPU buffer cannot be shared".into()));
            }
            let modifier = if explicit.is_empty() {
                MODIFIER_INVALID
            } else {
                (library.bo_get_modifier)(object.object)
            };
            (modifier, planes, fds)
        };
        Ok(Allocated {
            width,
            height,
            fourcc,
            modifier,
            planes,
            fds,
            object,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_files_cannot_shrink() {
        let file = File::from(memory_file(4096).unwrap());
        assert_eq!(file.metadata().unwrap().len(), 4096);
        assert!(file.set_len(10).is_err());
    }
    #[test]
    fn an_unknown_gpu_is_an_error() {
        assert!(Gbm::open(Some(Path::new("/dev/null"))).is_err());
        assert!(crate::share::render_node(u64::MAX).is_none());
    }

    fn told(returns: &Returns) -> bool {
        let mut poll = libc::pollfd {
            fd: returns.fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live entry.
        unsafe { libc::poll(&mut poll, 1, 0) == 1 }
    }

    /// With every buffer in use no copy is on its way, so only this can wake the capture.
    #[test]
    fn a_returned_buffer_wakes_a_capture_without_one() {
        let returns = Returns::new().unwrap();
        let busy = AtomicBool::new(true);
        returns.give(&busy);
        assert!(!told(&returns), "nobody asked");
        busy.store(true, Ordering::SeqCst);
        returns.want();
        assert!(!told(&returns));
        returns.give(&busy);
        assert!(told(&returns) && !busy.load(Ordering::SeqCst));
        returns.seen();
        returns.give(&busy);
        assert!(!told(&returns), "told once for each time it was asked");
    }
}
