//! The parts of `std::os::windows` that the host crates use, with their Linux meaning.
//!
//! Host code imports `butterpollo_win_io::os::...`; on Windows that path is `std::os::windows`
//! itself. File attributes are derived from the inode type, sharing modes become advisory
//! (Linux opens never block a rename or unlink) and creation flags are accepted and ignored
//! except where they carry meaning here.

pub mod fs {
    /// One kind of link serves files and folders here.
    pub fn symlink_dir(
        original: impl AsRef<std::path::Path>,
        link: impl AsRef<std::path::Path>,
    ) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
    pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    /// `FILE_FLAG_OPEN_REPARSE_POINT`: open the link, not what it points to.
    pub const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    pub trait MetadataExt {
        fn file_attributes(&self) -> u32;
        fn file_size(&self) -> u64;
        /// 100 ns since 1601, as Windows reports it.
        fn last_write_time(&self) -> u64;
        fn creation_time(&self) -> u64;
    }
    fn ticks(time: std::io::Result<std::time::SystemTime>) -> u64 {
        const EPOCH: u64 = 116_444_736_000_000_000;
        time.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| EPOCH + (d.as_nanos() / 100) as u64)
    }
    impl MetadataExt for std::fs::Metadata {
        fn file_attributes(&self) -> u32 {
            let kind = self.file_type();
            let mut out = if kind.is_symlink() {
                FILE_ATTRIBUTE_REPARSE_POINT
            } else if kind.is_dir() {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                0
            };
            if self.mode() & 0o200 == 0 && !kind.is_symlink() {
                out |= FILE_ATTRIBUTE_READONLY;
            }
            if out == 0 { FILE_ATTRIBUTE_NORMAL } else { out }
        }
        fn file_size(&self) -> u64 {
            self.len()
        }
        fn last_write_time(&self) -> u64 {
            ticks(self.modified())
        }
        fn creation_time(&self) -> u64 {
            ticks(self.created().or_else(|_| self.modified()))
        }
    }

    pub trait OpenOptionsExt {
        fn share_mode(&mut self, mode: u32) -> &mut Self;
        fn access_mode(&mut self, mode: u32) -> &mut Self;
        fn custom_flags(&mut self, flags: u32) -> &mut Self;
        fn attributes(&mut self, attributes: u32) -> &mut Self;
    }
    impl OpenOptionsExt for std::fs::OpenOptions {
        fn share_mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
        fn access_mode(&mut self, mode: u32) -> &mut Self {
            const GENERIC_READ: u32 = 0x8000_0000;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const FILE_READ_DATA: u32 = 0x1;
            const FILE_WRITE_DATA: u32 = 0x2;
            self.read(mode & (GENERIC_READ | FILE_READ_DATA) != 0)
                .write(mode & (GENERIC_WRITE | FILE_WRITE_DATA) != 0)
        }
        fn custom_flags(&mut self, flags: u32) -> &mut Self {
            if flags & FILE_FLAG_OPEN_REPARSE_POINT != 0 {
                // A link is refused with ELOOP instead of being followed.
                std::os::unix::fs::OpenOptionsExt::custom_flags(
                    self,
                    libc::O_NOFOLLOW | libc::O_CLOEXEC,
                );
            }
            self
        }
        fn attributes(&mut self, _attributes: u32) -> &mut Self {
            self.mode(0o600)
        }
    }
}

pub mod process {
    use std::os::unix::process::CommandExt as _;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    pub trait CommandExt {
        fn creation_flags(&mut self, flags: u32) -> &mut Self;
    }
    fn apply(command: &mut std::process::Command, flags: u32) {
        if flags & (CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB) != 0 {
            command.process_group(0);
        }
    }
    impl CommandExt for std::process::Command {
        fn creation_flags(&mut self, flags: u32) -> &mut Self {
            apply(self, flags);
            self
        }
    }
}

pub mod io {
    pub use std::os::fd::{
        AsRawFd, BorrowedFd as BorrowedSocket, FromRawFd, OwnedFd as OwnedHandle,
        RawFd as RawSocket,
    };

    pub trait AsRawHandle {
        fn as_raw_handle(&self) -> i32;
    }
    impl<T: AsRawFd> AsRawHandle for T {
        fn as_raw_handle(&self) -> i32 {
            self.as_raw_fd()
        }
    }
    pub trait FromRawHandle {
        /// # Safety
        /// The descriptor is open and nothing else owns it.
        unsafe fn from_raw_handle(handle: i32) -> Self;
    }
    impl<T: FromRawFd> FromRawHandle for T {
        unsafe fn from_raw_handle(handle: i32) -> Self {
            // SAFETY: the caller's promise is the same.
            unsafe { T::from_raw_fd(handle) }
        }
    }

    pub trait AsSocket {
        fn as_socket(&self) -> BorrowedSocket<'_>;
    }
    impl AsSocket for std::net::UdpSocket {
        fn as_socket(&self) -> BorrowedSocket<'_> {
            std::os::fd::AsFd::as_fd(self)
        }
    }

    /// Implemented per type, so that the host's own socket wrappers can implement it too.
    pub trait AsRawSocket {
        fn as_raw_socket(&self) -> RawSocket;
    }
    macro_rules! sockets {
        ($($socket:ty),*) => {$(
            impl AsRawSocket for $socket {
                fn as_raw_socket(&self) -> RawSocket {
                    self.as_raw_fd()
                }
            }
        )*};
    }
    sockets!(
        std::net::UdpSocket,
        std::net::TcpStream,
        std::net::TcpListener,
        socket2::Socket,
        BorrowedSocket<'_>
    );
    impl<T: AsRawSocket + ?Sized> AsRawSocket for std::sync::Arc<T> {
        fn as_raw_socket(&self) -> RawSocket {
            (**self).as_raw_socket()
        }
    }
}
