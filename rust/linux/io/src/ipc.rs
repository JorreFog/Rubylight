//! Private, bounded local IPC for owned user-session helpers: a `SOCK_SEQPACKET` socket in the
//! host's runtime folder, whose peer is checked by the kernel's credentials.
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{Error, ErrorKind},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::PathBuf,
    sync::OnceLock,
};

pub const MESSAGE_LIMIT: usize = 4096;

struct Listener {
    fd: OwnedFd,
    path: PathBuf,
}
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
pub struct Pipe {
    listener: Option<Listener>,
    peer: OnceLock<OwnedFd>,
}

fn new_socket() -> Result<OwnedFd> {
    // SAFETY: a new descriptor owned once.
    unsafe {
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        );
        ensure!(fd >= 0, "create helper socket: {}", Error::last_os_error());
        Ok(OwnedFd::from_raw_fd(fd))
    }
}
fn address(path: &std::path::Path) -> Result<libc::sockaddr_un> {
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as u16;
    let bytes = path.as_os_str().as_bytes();
    ensure!(
        bytes.len() < address.sun_path.len(),
        "the helper socket path is too long"
    );
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    Ok(address)
}
fn credentials(fd: &OwnedFd) -> Result<libc::ucred> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut size = size_of::<libc::ucred>() as u32;
    // SAFETY: the output has the size passed.
    let result = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut size,
        )
    };
    ensure!(
        result == 0,
        "read helper identity: {}",
        Error::last_os_error()
    );
    Ok(peer)
}
fn unique() -> Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: writes at most the buffer's length.
    let read = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    ensure!(read == 16, "no randomness for a helper socket name");
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
/// The socket's file: the name without the Windows pipe folder the host's prefixes carry.
fn path(name: &str) -> Result<PathBuf> {
    let file = name.trim_start_matches(r"\\.\pipe\");
    ensure!(
        !file.is_empty()
            && !file.starts_with('.')
            && file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "invalid helper pipe name"
    );
    Ok(crate::runtime_dir().join(file))
}

impl Pipe {
    pub fn server(prefix: &str) -> Result<(Self, String)> {
        let name = format!("{prefix}{}", unique()?);
        let path = path(&name)?;
        let fd = new_socket()?;
        let address = address(&path)?;
        // SAFETY: the address is live and passed with its size.
        let bound = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&raw const address).cast(),
                size_of_val(&address) as u32,
            ) == 0
                && libc::listen(fd.as_raw_fd(), 1) == 0
        };
        ensure!(bound, "create helper pipe: {}", Error::last_os_error());
        Ok((
            Self {
                listener: Some(Listener { fd, path }),
                peer: OnceLock::new(),
            },
            name,
        ))
    }
    pub fn client(name: &str, parent: u32, prefix: &str) -> Result<Self> {
        ensure!(
            name.starts_with(prefix) && name.len() < 128 && !name.contains('\0'),
            "invalid helper pipe name"
        );
        let fd = new_socket()?;
        let address = address(&path(name)?)?;
        // SAFETY: the address is live and passed with its size.
        let result = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&raw const address).cast(),
                size_of_val(&address) as u32,
            )
        };
        ensure!(result == 0, "open helper pipe: {}", Error::last_os_error());
        ensure!(
            credentials(&fd)?.pid as u32 == parent && parent != 0,
            "helper pipe server identity mismatch"
        );
        Ok(Self {
            listener: None,
            peer: fd.into(),
        })
    }
    pub fn connected(&self, expected_pid: u32) -> Result<bool> {
        Ok(self
            .accept_checked(|pid| Ok(pid == expected_pid))?
            .is_some())
    }
    /// Accepts a local peer. The caller verifies the PID the kernel names before any of the
    /// peer's data is read; another user is refused here.
    pub fn accept_checked(&self, verify: impl FnOnce(u32) -> Result<bool>) -> Result<Option<u32>> {
        if self.peer.get().is_none() {
            let listener = self.listener.as_ref().context("not a helper pipe server")?;
            // SAFETY: a new descriptor owned once.
            let fd = unsafe {
                let fd = libc::accept4(
                    listener.fd.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                );
                if fd < 0 {
                    let error = Error::last_os_error();
                    if error.kind() == ErrorKind::WouldBlock {
                        return Ok(None);
                    }
                    return Err(error.into());
                }
                OwnedFd::from_raw_fd(fd)
            };
            let _ = self.peer.set(fd);
        }
        let peer = credentials(self.peer.get().context("no helper connected")?)?;
        // SAFETY: geteuid has no preconditions.
        let own = unsafe { libc::geteuid() };
        ensure!(
            peer.pid > 0 && (peer.uid == own || own == 0) && verify(peer.pid as u32)?,
            "helper pipe client identity mismatch"
        );
        Ok(Some(peer.pid as u32))
    }
    fn peer(&self) -> Result<&OwnedFd> {
        self.peer.get().context("no helper connected")
    }
    pub fn send(&self, message: &impl Serialize) -> Result<()> {
        self.send_bytes(&serde_json::to_vec(message)?)
    }
    /// Sends one message, or fails at once when the peer stalls or exited.
    pub fn send_bytes(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() <= MESSAGE_LIMIT,
            "helper message exceeds its bound"
        );
        // SAFETY: the buffer is live and passed with its length.
        let sent = unsafe {
            libc::send(
                self.peer()?.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if sent < 0 {
            let error = Error::last_os_error();
            ensure!(error.kind() != ErrorKind::WouldBlock, "helper pipe is full");
            return Err(error.into());
        }
        ensure!(sent as usize == bytes.len(), "helper pipe is full");
        Ok(())
    }
    pub fn receive<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        match self.receive_bytes()? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }
    pub fn receive_bytes(&self) -> Result<Option<Vec<u8>>> {
        let mut bytes = vec![0; MESSAGE_LIMIT];
        // SAFETY: the buffer is live and passed with its length; MSG_TRUNC reports the message's
        // real size.
        let read = unsafe {
            libc::recv(
                self.peer()?.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            )
        };
        if read < 0 {
            let error = Error::last_os_error();
            if error.kind() == ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(error.into());
        }
        // Rubylight's helpers send no empty message: this is the peer's end.
        ensure!(read > 0, "the helper closed its pipe");
        ensure!(read as usize <= MESSAGE_LIMIT, "oversized helper message");
        bytes.truncate(read as usize);
        Ok(Some(bytes))
    }
}

/// The pipe a workstation's pictures come through. Never made here
/// ([`crate::workstation`]).
pub struct WorkstationMedia(std::convert::Infallible);
impl butterpollo_session::workstation::presentation::bridge::Port for WorkstationMedia {
    fn try_send(
        &mut self,
        _data: &[u8],
    ) -> std::result::Result<bool, butterpollo_session::workstation::provider::ProviderError> {
        match self.0 {}
    }
    fn try_receive(
        &mut self,
    ) -> std::result::Result<
        Option<Vec<u8>>,
        butterpollo_session::workstation::provider::ProviderError,
    > {
        match self.0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_is_checked_before_its_messages() {
        let prefix = r"\\.\pipe\Rubylight.Test-";
        let (server, name) = Pipe::server(prefix).unwrap();
        assert!(!server.connected(std::process::id()).unwrap());
        assert!(Pipe::client(&name, 1, prefix).is_err());
        let (server, name) = Pipe::server(prefix).unwrap();
        let client = Pipe::client(&name, std::process::id(), prefix).unwrap();
        assert!(server.connected(std::process::id()).unwrap());
        assert!(server.receive::<u32>().unwrap().is_none());
        client.send(&7u32).unwrap();
        client.send(&8u32).unwrap();
        assert_eq!(server.receive::<u32>().unwrap(), Some(7));
        assert_eq!(server.receive::<u32>().unwrap(), Some(8));
        assert!(client.send_bytes(&[0; MESSAGE_LIMIT + 1]).is_err());
        drop(client);
        assert!(server.receive::<u32>().is_err());
        assert!(server.connected(1).is_err());
    }
}
