//! Host name, adapter addresses and link lookups from getifaddrs, sysfs and rtnetlink.
use super::netlink::{self, PeerRoute};
use anyhow::{Context, Result};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
};

/// The PC's DNS host name, which Moonlight clients show by default.
pub fn host_name() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: gethostname writes at most the length passed.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name.iter().position(|b| *b == 0)?;
    let name = String::from_utf8_lossy(&name[..end]).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// One attribute of a network interface, trimmed.
pub(crate) fn sysfs(name: &str, attribute: &str) -> Option<String> {
    let text = std::fs::read_to_string(folder(name).join(attribute)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}
fn folder(name: &str) -> PathBuf {
    PathBuf::from("/sys/class/net").join(name)
}
fn devtype(name: &str) -> String {
    sysfs(name, "uevent")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("DEVTYPE="))
        .unwrap_or_default()
        .to_owned()
}
pub(crate) fn wireless(name: &str) -> bool {
    folder(name).join("wireless").exists()
        || folder(name).join("phy80211").exists()
        || devtype(name) == "wlan"
}
/// Backed by a device rather than by the kernel: not a bridge, tunnel, TAP or veth.
pub(crate) fn hardware(name: &str) -> bool {
    folder(name).join("device").exists() && devtype(name) != "wwan"
}
/// ARPHRD_ETHER, which Wi-Fi interfaces report too.
fn ethernet(name: &str) -> bool {
    sysfs(name, "type").as_deref() == Some("1") && devtype(name) != "wwan"
}
fn point_to_point(name: &str) -> bool {
    // ARPHRD_PPP, ARPHRD_NONE (tun, WireGuard, WWAN), ARPHRD_RAWIP and the IP-in-IP tunnels.
    matches!(
        sysfs(name, "type").as_deref(),
        Some("512" | "65534" | "519" | "768" | "769" | "776" | "778")
    )
}
fn interface_name(index: u32) -> Option<String> {
    let mut name = [0u8; libc::IF_NAMESIZE];
    // SAFETY: the buffer has the IF_NAMESIZE bytes the call requires.
    if unsafe { libc::if_indextoname(index, name.as_mut_ptr().cast()) }.is_null() {
        return None;
    }
    let end = name.iter().position(|b| *b == 0)?;
    String::from_utf8(name[..end].to_vec()).ok()
}
/// The physical adapters under an interface: itself, or a bridge's, bond's or VLAN's members.
fn physical_under(name: &str, depth: u8) -> Vec<String> {
    if hardware(name) {
        return vec![name.to_owned()];
    }
    let mut below = Vec::new();
    if depth < 4
        && let Ok(entries) = std::fs::read_dir(folder(name))
    {
        for entry in entries.flatten() {
            if let Some(lower) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("lower_"))
            {
                below.extend(physical_under(lower, depth + 1));
            }
        }
    }
    below.sort();
    below.dedup();
    below
}
/// Every physical adapter, connected first, wired before Wi-Fi.
pub(crate) fn physical_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| hardware(name) && ethernet(name))
        .collect();
    names.sort_by_key(|name| {
        (
            sysfs(name, "operstate").as_deref() != Some("up"),
            wireless(name),
            name.clone(),
        )
    });
    names
}

struct Address {
    name: String,
    ip: IpAddr,
    /// The other end of a point-to-point interface, or the subnet's mask.
    mask: Option<IpAddr>,
}

fn addresses() -> Result<Vec<Address>> {
    struct List(*mut libc::ifaddrs);
    impl Drop for List {
        fn drop(&mut self) {
            // SAFETY: the list getifaddrs returned, freed once.
            unsafe { libc::freeifaddrs(self.0) }
        }
    }
    unsafe fn ip(address: *const libc::sockaddr) -> Option<IpAddr> {
        // SAFETY: the kernel's address entries are null or hold their family's structure.
        unsafe {
            match i32::from(address.as_ref()?.sa_family) {
                libc::AF_INET => {
                    let v4 = address.cast::<libc::sockaddr_in>().read_unaligned();
                    Some(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()).into())
                }
                libc::AF_INET6 => {
                    let v6 = address.cast::<libc::sockaddr_in6>().read_unaligned();
                    Some(Ipv6Addr::from(v6.sin6_addr.s6_addr).into())
                }
                _ => None,
            }
        }
    }
    let mut list = List(std::ptr::null_mut());
    // SAFETY: the out-pointer is live.
    if unsafe { libc::getifaddrs(&mut list.0) } != 0 {
        return Err(std::io::Error::last_os_error()).context("list network addresses");
    }
    let mut found = Vec::new();
    let mut at = list.0;
    // SAFETY: walks the list the kernel returned while `list` keeps it alive.
    while let Some(entry) = unsafe { at.as_ref() } {
        at = entry.ifa_next;
        let up = entry.ifa_flags & libc::IFF_UP as u32 != 0
            && entry.ifa_flags & libc::IFF_RUNNING as u32 != 0;
        if !up || entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0 {
            continue;
        }
        // SAFETY: the entry's name is a C string and its addresses are as `ip` needs.
        let (name, address, mask) = unsafe {
            (
                std::ffi::CStr::from_ptr(entry.ifa_name)
                    .to_string_lossy()
                    .into_owned(),
                ip(entry.ifa_addr),
                ip(entry.ifa_netmask),
            )
        };
        if let Some(ip) = address {
            found.push(Address { name, ip, mask });
        }
    }
    Ok(found)
}

/// Every address with its interface and prefix length.
pub(crate) fn adapter_addresses() -> Result<Vec<(String, IpAddr, u8)>> {
    Ok(addresses()?
        .into_iter()
        .map(|a| {
            let prefix = match a.mask {
                Some(IpAddr::V4(mask)) => u32::from(mask).count_ones(),
                Some(IpAddr::V6(mask)) => u128::from(mask).count_ones(),
                None => 0,
            };
            (a.name, a.ip, prefix as u8)
        })
        .collect())
}
/// The lowest metric of the default routes through `name`.
pub(crate) fn default_metric(name: &str) -> Option<u32> {
    default_routes()
        .into_iter()
        .filter(|r| r.interface == name)
        .map(|r| r.metric)
        .min()
}

fn link_local(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_unicast_link_local() || ip.is_unspecified(),
    }
}

/// The MAC a magic packet wakes this PC with, for a request that reached it at `address`: the
/// physical adapter carrying it, or the one under a bridge or VPN. Zeros for loopback or when
/// no physical adapter is connected.
pub fn local_mac(address: IpAddr) -> Result<String> {
    const NONE: &str = "00:00:00:00:00:00";
    let address = address.to_canonical();
    if address.is_loopback() {
        return Ok(NONE.into());
    }
    let carrying = addresses()?
        .into_iter()
        .find(|a| a.ip == address)
        .map(|a| physical_under(&a.name, 0))
        .unwrap_or_default();
    let adapter = carrying.into_iter().next().or_else(|| {
        physical_names()
            .into_iter()
            .find(|name| sysfs(name, "operstate").as_deref() == Some("up"))
    });
    Ok(adapter
        .and_then(|name| sysfs(&name, "address"))
        .filter(|mac| mac.len() == 17)
        .unwrap_or_else(|| NONE.into()))
}

/// The unicast addresses of interfaces that are up, without loopback and link-local ones.
pub fn unicast_addresses() -> Result<Vec<IpAddr>> {
    Ok(addresses()?
        .into_iter()
        .map(|a| a.ip)
        .filter(|ip| !link_local(ip))
        .collect())
}

/// The addresses worth advertising over mDNS: physical Ethernet/Wi-Fi, or a bridge or bond over
/// one. Overlay, tunnel and container addresses stay out.
pub fn advertise_addresses() -> Result<Vec<IpAddr>> {
    Ok(addresses()?
        .into_iter()
        .filter(|a| ethernet(&a.name) && !physical_under(&a.name, 0).is_empty())
        .map(|a| a.ip)
        .filter(|ip| !link_local(ip))
        .collect())
}

struct DefaultRoute {
    interface: String,
    gateway: Option<IpAddr>,
    metric: u32,
}
fn default_routes() -> Vec<DefaultRoute> {
    let mut routes = Vec::new();
    for line in std::fs::read_to_string("/proc/net/route")
        .unwrap_or_default()
        .lines()
        .skip(1)
    {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [
            interface,
            "00000000",
            gateway,
            flags,
            _,
            _,
            metric,
            "00000000",
            ..,
        ] = fields[..]
            && let (Ok(gateway), Ok(flags)) = (
                u32::from_str_radix(gateway, 16),
                u32::from_str_radix(flags, 16),
            )
            && flags & 1 != 0
            && flags & 0x200 == 0
        {
            let gateway = Ipv4Addr::from(gateway.to_ne_bytes());
            routes.push(DefaultRoute {
                interface: interface.into(),
                gateway: (!gateway.is_unspecified()).then_some(gateway.into()),
                metric: metric.parse().unwrap_or(0),
            });
        }
    }
    for line in std::fs::read_to_string("/proc/net/ipv6_route")
        .unwrap_or_default()
        .lines()
    {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [target, "00", _, _, gateway, metric, _, _, flags, interface] = fields[..]
            && target.bytes().all(|b| b == b'0')
            && let (Ok(gateway), Ok(flags)) = (
                u128::from_str_radix(gateway, 16),
                u32::from_str_radix(flags, 16),
            )
            // RTF_UP and not RTF_REJECT.
            && flags & 1 != 0
            && flags & 0x200 == 0
            && interface != "lo"
        {
            routes.push(DefaultRoute {
                interface: interface.into(),
                gateway: (gateway != 0).then(|| Ipv6Addr::from(gateway).into()),
                metric: u32::from_str_radix(metric, 16).unwrap_or(0),
            });
        }
    }
    routes
}

/// The next hops of every default route: the routers this PC sends the internet through.
pub fn default_gateways() -> Result<Vec<IpAddr>> {
    let mut gateways: Vec<IpAddr> = default_routes()
        .into_iter()
        .filter_map(|r| r.gateway)
        .collect();
    gateways.sort();
    gateways.dedup();
    Ok(gateways)
}

/// The process that owns the IPv4 TCP connection from `local` to `remote`; None when there is no
/// such connection, or when it belongs to a process this user may not inspect.
pub fn tcp_owner(
    local: std::net::SocketAddrV4,
    remote: std::net::SocketAddrV4,
) -> Result<Option<u32>> {
    let hex = |a: std::net::SocketAddrV4| {
        format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(a.ip().octets()),
            a.port()
        )
    };
    let hex6 = |a: std::net::SocketAddrV4| {
        let bytes = a.ip().to_ipv6_mapped().octets();
        let words: String = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| format!("{:08X}", u32::from_ne_bytes(*w)))
            .collect();
        format!("{words}:{:04X}", a.port())
    };
    let find = |table: &str, local: String, remote: String| -> Option<String> {
        std::fs::read_to_string(table)
            .ok()?
            .lines()
            .skip(1)
            .find_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                (fields.get(1) == Some(&local.as_str()) && fields.get(2) == Some(&remote.as_str()))
                    .then(|| fields.get(9).map(|inode| (*inode).to_owned()))
                    .flatten()
            })
    };
    let inode = find("/proc/net/tcp", hex(local), hex(remote))
        .or_else(|| find("/proc/net/tcp6", hex6(local), hex6(remote)));
    let Some(inode) = inode.filter(|inode| inode != "0") else {
        return Ok(None);
    };
    let wanted = format!("socket:[{inode}]");
    for pid in crate::process::pids().into_iter().flatten() {
        for fd in std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if std::fs::read_link(fd.path()).is_ok_and(|link| link.as_os_str() == wanted.as_str()) {
                return Ok(Some(pid));
            }
        }
    }
    Ok(None)
}

/// Active Ethernet/Wi-Fi IPv4 addresses for Moonlight's manual Add PC flow.
pub fn lan_addresses() -> Result<Vec<String>> {
    Ok(lan_interfaces()?
        .into_iter()
        .map(|i| i.address.to_string())
        .collect())
}

/// An active Ethernet or Wi-Fi interface's IPv4 address, as [`lan_interfaces`] lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanInterface {
    pub address: Ipv4Addr,
    /// A physical adapter.
    pub hardware: bool,
    /// A bridge or bond over a physical adapter, which then carries the PC's own address, as
    /// Hyper-V's adapter does on Windows.
    pub hyper_v: bool,
    /// The default route's metric: of two routes alike, the lower is taken.
    pub metric: u32,
    /// The interface's IPv4 default gateways.
    pub gateways: Vec<Ipv4Addr>,
}
impl LanInterface {
    /// Whether this PC reaches its router through the interface: a physical adapter, or a bridge
    /// over one that holds the default gateway. Container and VM bridges have neither.
    pub fn uplink(&self) -> bool {
        self.hardware || (self.hyper_v && !self.gateways.is_empty())
    }
}

/// Hyper-V's adapter only exists on Windows hosts.
pub fn hyper_v_adapter(_description: &str) -> bool {
    false
}

/// Active Ethernet/Wi-Fi IPv4 addresses, physical first, then private addresses first. A
/// point-to-point interface (PPPoE) joins only while it holds a default route.
pub fn lan_interfaces() -> Result<Vec<LanInterface>> {
    let routes = default_routes();
    let mut found: Vec<LanInterface> = addresses()?
        .into_iter()
        .filter_map(|a| {
            let IpAddr::V4(address) = a.ip else {
                return None;
            };
            let own: Vec<&DefaultRoute> = routes
                .iter()
                .filter(|r| r.interface == a.name && !matches!(r.gateway, Some(IpAddr::V6(_))))
                .collect();
            let ppp = sysfs(&a.name, "type").as_deref() == Some("512");
            if address.is_link_local() || !(ethernet(&a.name) || (ppp && !own.is_empty())) {
                return None;
            }
            let hardware = hardware(&a.name);
            Some(LanInterface {
                address,
                hardware,
                hyper_v: !hardware && !physical_under(&a.name, 0).is_empty(),
                metric: own.iter().map(|r| r.metric).min().unwrap_or(u32::MAX),
                gateways: own
                    .iter()
                    .filter_map(|r| match r.gateway {
                        Some(IpAddr::V4(ip)) => Some(ip),
                        _ => None,
                    })
                    .collect(),
            })
        })
        .collect();
    found.sort_by_key(|i| (!i.hardware, !i.address.is_private(), i.metric, i.address));
    Ok(found)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// Physical Ethernet speed; zero means unknown.
    pub bps: u64,
    pub wireless: bool,
    /// The index of the interface the route leaves by; zero means unknown. It names the
    /// adapter, not the network it is joined to.
    pub interface: u64,
}

fn peer_route(peer: SocketAddr) -> Option<(PeerRoute, String)> {
    if peer.ip().to_canonical().is_loopback() {
        return None;
    }
    let route = netlink::route(peer.ip()).filter(|route| !route.local)?;
    Some((route, interface_name(route.interface)?))
}

/// Classify the route, looking through a bridge, bond or VLAN with one physical adapter.
pub fn routed_link(peer: SocketAddr) -> Link {
    let Some((route, name)) = peer_route(peer) else {
        return Link::default();
    };
    let interface = u64::from(route.interface);
    match &physical_under(&name, 0)[..] {
        [adapter] => {
            let wireless = wireless(adapter);
            Link {
                // The driver reports -1 or an error while the link is down.
                bps: sysfs(adapter, "speed")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|mbps| *mbps > 0 && !wireless)
                    .map_or(0, |mbps| mbps as u64 * 1_000_000),
                wireless,
                interface,
            }
        }
        _ => Link {
            interface,
            ..Link::default()
        },
    }
}

/// Physical Ethernet speed on the route to this client; zero means unknown.
pub fn routed_link_bps(peer: SocketAddr) -> u64 {
    routed_link(peer).bps
}

/// Whether the kernel reaches `peer` without a gateway over a local subnet. Point-to-point
/// interfaces (PPPoE, VPN tunnels, cellular) also name no gateway and never count.
pub fn routed_same_link(peer: SocketAddr) -> bool {
    if netlink::route(peer.ip()).is_some_and(|route| route.local) {
        return false;
    }
    peer_route(peer).is_some_and(|(route, name)| {
        route.gateway.is_none()
            && !point_to_point(&name)
            && addresses().is_ok_and(|all| {
                all.iter()
                    .any(|a| a.name == name && on_subnet(a, peer.ip().to_canonical()))
            })
    })
}
fn on_subnet(address: &Address, peer: IpAddr) -> bool {
    match (address.ip, address.mask, peer) {
        (IpAddr::V4(ip), Some(IpAddr::V4(mask)), IpAddr::V4(peer)) => {
            u32::from(ip) & u32::from(mask) == u32::from(peer) & u32::from(mask)
        }
        (IpAddr::V6(ip), Some(IpAddr::V6(mask)), IpAddr::V6(peer)) => {
            u128::from(ip) & u128::from(mask) == u128::from(peer) & u128::from(mask)
        }
        _ => false,
    }
}

/// The payload MTU of the route to `peer`: the size a datagram may have before the network
/// fragments it. None for loopback, tunnels, or when there is no route.
pub fn routed_mtu(peer: SocketAddr) -> Option<u32> {
    let (route, name) = peer_route(peer)?;
    if point_to_point(&name) && sysfs(&name, "type").as_deref() != Some("512") {
        return None;
    }
    route
        .mtu
        .or_else(|| sysfs(&name, "mtu")?.parse().ok())
        .filter(|mtu| *mtu >= 576)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_to_this_pc_is_not_a_link() {
        let own = unicast_addresses().unwrap();
        for ip in own {
            assert!(!routed_same_link(SocketAddr::new(ip, 9)));
        }
        assert_eq!(routed_link("127.0.0.1:9".parse().unwrap()), Link::default());
        assert_eq!(routed_mtu("127.77.0.1:9".parse().unwrap()), None);
    }

    #[test]
    fn the_kernel_routes_loopback_locally() {
        assert!(netlink::route("127.0.0.1".parse().unwrap()).unwrap().local);
    }

    #[test]
    fn a_connection_names_its_owner() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (SocketAddr::V4(local), SocketAddr::V4(remote)) =
            (client.local_addr().unwrap(), client.peer_addr().unwrap())
        else {
            unreachable!()
        };
        assert_eq!(tcp_owner(local, remote).unwrap(), Some(std::process::id()));
        assert_eq!(tcp_owner(remote, remote).unwrap(), None);
    }

    #[test]
    fn a_subnet_is_matched_by_its_mask() {
        let address = Address {
            name: "eth0".into(),
            ip: "192.168.1.4".parse().unwrap(),
            mask: Some("255.255.255.0".parse().unwrap()),
        };
        assert!(on_subnet(&address, "192.168.1.200".parse().unwrap()));
        assert!(!on_subnet(&address, "192.168.2.200".parse().unwrap()));
    }
}
