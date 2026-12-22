//! Free space and thread priority for the host's own file writers.
use std::{io, os::unix::ffi::OsStrExt, path::Path};

/// Free and total bytes of `folder`'s file system for an unprivileged user.
pub(crate) fn volume_bytes(folder: &Path) -> io::Result<(u64, u64)> {
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: the path is a C string and the structure is live.
    unsafe {
        let mut stat: libc::statvfs64 = std::mem::zeroed();
        if libc::statvfs64(path.as_ptr(), &mut stat) != 0 {
            return Err(io::Error::last_os_error());
        }
        let size = stat.f_frsize as u64;
        Ok((stat.f_bavail * size, stat.f_blocks * size))
    }
}
/// The bytes the host may still write to `folder`'s volume.
pub fn free_bytes(folder: &Path) -> io::Result<u64> {
    volume_bytes(folder).map(|(free, _)| free)
}
pub use crate::sched::lower_current_thread;
