//! DSCP and queue priority for video and audio UDP streams, in place of qWAVE.
use anyhow::Result;
use std::{
    collections::HashMap,
    net::{SocketAddr, UdpSocket},
    os::fd::AsRawFd,
    sync::{LazyLock, Mutex, PoisonError},
};

/// Marking needs no setup on Linux.
pub fn warm_up_qos() -> bool {
    true
}

/// How many flows mark each socket. Linux marks a socket, not a flow, so the marking stays until
/// the last of a shared socket's clients left.
static MARKED: LazyLock<Mutex<HashMap<i32, usize>>> = LazyLock::new(Mutex::default);

/// Tags one client's stream on `socket` while it lives. The socket must outlive it.
pub struct QosFlow(i32);

fn mark(fd: i32, ipv6: bool, dscp: i32, priority: i32) -> std::io::Result<()> {
    let set = |level: i32, option: i32, value: i32| {
        // SAFETY: the option value is a live integer passed with its size.
        let result = unsafe {
            libc::setsockopt(
                fd,
                level,
                option,
                (&raw const value).cast(),
                size_of::<i32>() as u32,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    if ipv6 {
        set(libc::IPPROTO_IPV6, libc::IPV6_TCLASS, dscp << 2)?;
        // An IPv6-only socket carries no IPv4 type of service.
        let _ = set(libc::IPPROTO_IP, libc::IP_TOS, dscp << 2);
    } else {
        set(libc::IPPROTO_IP, libc::IP_TOS, dscp << 2)?;
    }
    // After the type of service, which resets it. Up to 6 needs no privilege.
    set(libc::SOL_SOCKET, libc::SO_PRIORITY, priority)
}

impl QosFlow {
    /// Marks video as AF41 and voice as EF, which Wi-Fi drivers map to the video and voice
    /// queues. A loopback or IPv4-mapped peer is left alone, as on Windows.
    pub fn new(socket: &UdpSocket, peer: SocketAddr, voice: bool) -> Result<Option<Self>> {
        const AF41: i32 = 34;
        const EF: i32 = 46;
        if peer.ip().to_canonical().is_loopback() {
            return Ok(None);
        }
        let fd = socket.as_raw_fd();
        let ipv6 = socket.local_addr()?.is_ipv6();
        let (dscp, priority) = if voice { (EF, 6) } else { (AF41, 5) };
        let mut marked = MARKED.lock().unwrap_or_else(PoisonError::into_inner);
        mark(fd, ipv6, dscp, priority)?;
        *marked.entry(fd).or_default() += 1;
        Ok(Some(Self(fd)))
    }
}
impl Drop for QosFlow {
    fn drop(&mut self) {
        let mut marked = MARKED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = marked.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                marked.remove(&self.0);
                let _ = mark(self.0, true, 0, 0).or_else(|_| mark(self.0, false, 0, 0));
            }
        }
    }
}
