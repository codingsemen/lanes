//! Lanes talks to PCs on the local network only (same rule as LANPARTY). Local means: this PC, the
//! private ranges (10/8, 172.16/12, 192.168/16, fc00::/7), link-local addresses, and any address
//! inside a network this PC is directly attached to (some campus or hall networks hand out public
//! addresses). Everything else is refused: incoming connections, discovery beacons, the
//! download page and typed addresses.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const NOT_LAN: &str = "that address is not on your local network (Lanes only connects within it)";

pub fn on_lan(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    let fixed = match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    };
    fixed || attached_networks().iter().any(|(net, prefix)| same_network(ip, *net, *prefix))
}

fn same_network(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix as u32) };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

/// (address, prefix length) of a network this PC is attached to.
type Network = (IpAddr, u8);

/// Networks of this PC's network cards, refreshed at most every 30 s. Masks wider than half the
/// address space (e.g. a /8 on a public address) don't count as a LAN.
fn attached_networks() -> Vec<Network> {
    static CACHE: Mutex<Option<(Instant, Vec<Network>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, nets)) = c.as_ref()
        && at.elapsed() < Duration::from_secs(30)
    {
        return nets.clone();
    }
    let mut nets = Vec::new();
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        let (ip, prefix, bits) = match &iface.addr {
            if_addrs::IfAddr::V4(v4) => (IpAddr::V4(v4.ip), u32::from(v4.netmask).count_ones() as u8, 32),
            if_addrs::IfAddr::V6(v6) => (IpAddr::V6(v6.ip), u128::from(v6.netmask).count_ones() as u8, 128),
        };
        if prefix >= bits / 2 {
            nets.push((ip, prefix));
        }
    }
    *c = Some((Instant::now(), nets.clone()));
    nets
}

/// This PC's own addresses.
pub fn local_addresses() -> Vec<IpAddr> {
    if_addrs::get_if_addrs().unwrap_or_default().into_iter().map(|i| i.ip()).collect()
}

/// The address other PCs reach this one at (the interface of the default route), if any.
pub fn preferred_lan_ip() -> Option<Ipv4Addr> {
    // A UDP "connect" only picks a route; nothing is sent. 192.0.2.1 is a documentation address.
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(a) if !a.ip().is_loopback() && !a.ip().is_unspecified() => Some(*a.ip()),
        _ => if_addrs::get_if_addrs().ok()?.into_iter().find_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() && !v4.ip.is_link_local() => Some(v4.ip),
            _ => None,
        }),
    }
}

const TUNNELS: [&str; 10] = ["utun", "ipsec", "ppp", "gif", "stf", "tun", "tap", "awdl", "llw", "bridge"];

fn is_tunnel(name: &str) -> bool {
    TUNNELS.iter().any(|t| name.starts_with(t))
}

/// Network cards with a LAN address (no VPN tunnels), en0 first.
fn lan_cards() -> Vec<(String, Ipv4Addr)> {
    let mut found: Vec<(String, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if v4.ip.is_private() && !is_tunnel(&i.name) => Some((i.name, v4.ip)),
            _ => None,
        })
        .collect();
    found.sort_by_key(|(name, _)| (!name.starts_with("en"), name.len(), name.clone()));
    found
}

/// The adapter the system uses for the local network (`route get`), macOS only.
#[cfg(target_os = "macos")]
pub fn route_interface(to: Ipv4Addr) -> Option<String> {
    let out = std::process::Command::new("/sbin/route").args(["-n", "get", &to.to_string()]).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().strip_prefix("interface:").map(|v| v.trim().to_string()))
}

/// The adapter Lanes uses for the local network, `(name, index, address)`: the one the system
/// routes it through, or (if a VPN tunnel took that route) a Wi-Fi/Ethernet card on it.
/// The flag says whether sockets have to be pinned to it (only when a tunnel took the route).
pub fn lan_interface() -> Option<(String, u32, Ipv4Addr, bool)> {
    let cards = lan_cards();
    let (first_name, first_ip) = cards.first().cloned()?;
    #[cfg(target_os = "macos")]
    {
        // A host on the first card's /24 stands for "the local network".
        let probe = Ipv4Addr::from(u32::from(first_ip) & 0xFFFF_FF00 | 1);
        if let Some(route) = route_interface(probe) {
            if is_tunnel(&route) {
                return Some((first_name.clone(), interface_index(&first_name)?, first_ip, true));
            }
            if let Some((name, ip)) = cards.iter().find(|(n, _)| *n == route) {
                return Some((name.clone(), interface_index(name)?, *ip, false));
            }
        }
    }
    Some((first_name.clone(), interface_index(&first_name)?, first_ip, false))
}

#[cfg(unix)]
fn interface_index(name: &str) -> Option<u32> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: a valid NUL-terminated string.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (i != 0).then_some(i)
}

#[cfg(not(unix))]
fn interface_index(_name: &str) -> Option<u32> {
    Some(0) // only used for pinning, which only a Mac needs
}

/// macOS: when a VPN tunnel took the route to the local network, pins a socket on a wildcard
/// address to a Wi-Fi/Ethernet card on it (`IP_BOUND_IF`), so Lanes' replies don't vanish into
/// the tunnel. With a normal route (or on other systems) nothing changes: pinning to one card
/// would make the socket deaf to the others.
pub fn pin_to_lan(socket: &socket2::Socket, bind: &SocketAddr) {
    if !bind.ip().is_unspecified() || !bind.is_ipv4() {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some((name, index, _, true)) = lan_interface() {
        match socket.bind_device_by_index_v4(std::num::NonZeroU32::new(index)) {
            Ok(()) => lanes_core::logging::info(format!("socket {bind} pinned to {name}")),
            Err(e) => lanes_core::logging::warn(format!("can't pin socket {bind} to {name}: {e}")),
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = socket;
}

/// A UDP socket on `bind`, pinned to the LAN adapter (see `pin_to_lan`).
pub fn udp_socket(bind: SocketAddr, pin: bool) -> std::io::Result<socket2::Socket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(bind), Type::DGRAM, Some(Protocol::UDP))?;
    if pin {
        pin_to_lan(&s, &bind);
    }
    // A keyframe arrives as a burst of hundreds of datagrams; the default buffers (64 KB on
    // Windows) overflow and lose part of it. The system may grant less; that's fine.
    let _ = s.set_recv_buffer_size(8 * 1024 * 1024);
    let _ = s.set_send_buffer_size(8 * 1024 * 1024);
    Ok(s)
}

/// A TCP listener on `bind`, pinned to the LAN adapter.
pub fn tcp_listener(bind: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(bind), Type::STREAM, Some(Protocol::TCP))?;
    #[cfg(unix)]
    s.set_reuse_address(true)?;
    pin_to_lan(&s, &bind);
    s.bind(&bind.into())?;
    s.listen(64)?;
    Ok(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn private_and_local_ranges_are_lan() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "172.31.255.1",
            "192.168.178.20",
            "169.254.3.4",
            "::1",
            "fd12::5",
            "fe80::1",
        ] {
            assert!(on_lan(ip(a)), "{a}");
        }
        assert!(on_lan(ip("::ffff:192.168.1.5")), "v4-mapped");
    }

    #[test]
    fn public_addresses_are_not() {
        for a in ["8.8.8.8", "1.1.1.1", "172.32.0.1", "2001:4860:4860::8888"] {
            // (unless this test machine happens to sit in that network)
            assert!(!on_lan(ip(a)), "{a}");
        }
    }

    #[test]
    fn subnet_math() {
        assert!(same_network(ip("203.0.113.77"), ip("203.0.113.1"), 24));
        assert!(!same_network(ip("203.0.114.77"), ip("203.0.113.1"), 24));
        assert!(same_network(ip("2001:db8::9"), ip("2001:db8::1"), 64));
        assert!(!same_network(ip("10.0.0.1"), ip("2001:db8::1"), 64));
    }
}
