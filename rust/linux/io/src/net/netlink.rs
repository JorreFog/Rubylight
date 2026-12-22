//! The two rtnetlink requests the host needs: one peer's route, and change notifications.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

pub(super) fn socket(groups: u32, nonblocking: bool) -> std::io::Result<OwnedFd> {
    let flags = libc::SOCK_CLOEXEC | if nonblocking { libc::SOCK_NONBLOCK } else { 0 };
    // SAFETY: a new socket owned from here on; the address is a live local of its own size.
    unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | flags,
            libc::NETLINK_ROUTE,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut address: libc::sockaddr_nl = std::mem::zeroed();
        address.nl_family = libc::AF_NETLINK as u16;
        address.nl_groups = groups;
        if libc::bind(
            fd.as_raw_fd(),
            (&raw const address).cast(),
            size_of_val(&address) as u32,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// How the kernel routes one destination now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PeerRoute {
    pub interface: u32,
    pub gateway: Option<IpAddr>,
    /// The route's own MTU: a discovered path MTU or a configured metric.
    pub mtu: Option<u32>,
    pub local: bool,
}

fn attribute(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
    out.extend(((4 + data.len()) as u16).to_ne_bytes());
    out.extend(kind.to_ne_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn attributes(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(data.get(2..4)?.try_into().ok()?);
        let value = data.get(4..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or(&[]);
        Some((kind & 0x3fff, value))
    })
}

fn address(data: &[u8]) -> Option<IpAddr> {
    match data.len() {
        4 => Some(Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?).into()),
        16 => Some(Ipv6Addr::from(<[u8; 16]>::try_from(data).ok()?).into()),
        _ => None,
    }
}

/// Asks the kernel for the route to `peer`, as sending a datagram there would.
pub(super) fn route(peer: IpAddr) -> Option<PeerRoute> {
    let (family, octets) = match peer.to_canonical() {
        IpAddr::V4(ip) => (libc::AF_INET as u8, ip.octets().to_vec()),
        IpAddr::V6(ip) => (libc::AF_INET6 as u8, ip.octets().to_vec()),
    };
    // rtmsg: family, dst_len, src_len, tos, table, protocol, scope, type, flags.
    let mut body = vec![
        family,
        (octets.len() * 8) as u8,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    attribute(&mut body, libc::RTA_DST, &octets);
    let mut request = Vec::with_capacity(16 + body.len());
    request.extend(((16 + body.len()) as u32).to_ne_bytes());
    request.extend(libc::RTM_GETROUTE.to_ne_bytes());
    request.extend((libc::NLM_F_REQUEST as u16).to_ne_bytes());
    request.extend(1u32.to_ne_bytes());
    request.extend(0u32.to_ne_bytes());
    request.extend(body);
    let fd = socket(0, false).ok()?;
    let mut reply = [0u8; 4096];
    // SAFETY: both buffers are live and passed with their own lengths on an open socket.
    let received = unsafe {
        if libc::send(fd.as_raw_fd(), request.as_ptr().cast(), request.len(), 0) < 0 {
            return None;
        }
        libc::recv(fd.as_raw_fd(), reply.as_mut_ptr().cast(), reply.len(), 0)
    };
    let reply = reply.get(..usize::try_from(received).ok()?)?;
    if u16::from_ne_bytes(reply.get(4..6)?.try_into().ok()?) != libc::RTM_NEWROUTE {
        return None;
    }
    let mut route = PeerRoute {
        local: *reply.get(16 + 7)? == libc::RTN_LOCAL,
        ..Default::default()
    };
    for (kind, data) in attributes(reply.get(28..)?) {
        match kind {
            libc::RTA_OIF => route.interface = u32::from_ne_bytes(data.try_into().ok()?),
            libc::RTA_GATEWAY => route.gateway = address(data),
            libc::RTA_METRICS => {
                const RTAX_MTU: u16 = 2;
                route.mtu = attributes(data)
                    .find(|(kind, _)| *kind == RTAX_MTU)
                    .and_then(|(_, data)| Some(u32::from_ne_bytes(data.try_into().ok()?)))
                    .filter(|mtu| *mtu > 0);
            }
            _ => {}
        }
    }
    (route.interface != 0).then_some(route)
}
