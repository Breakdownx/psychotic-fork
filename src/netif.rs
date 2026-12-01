//! Interfaces on Linux and macOS, for «Проверить маршрут к Google»: which
//! interface owns a connection's local address, and whether it is a tunnel.
//!
//! A tunnel is a point-to-point interface, a Linux interface whose hardware type
//! is not Ethernet-like (WireGuard and tun are ARPHRD_NONE, PPP is 512), or one
//! named like a VPN's. Deliberately not "has no `/sys/class/net/X/device`": a
//! bridge carrying the real NIC is the ISP link on some desktops.

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone)]
pub struct Iface {
    pub name: String,
    pub index: u32,
    pub addresses: Vec<IpAddr>,
    pub flags: u32,
}

/// Every interface with its IP addresses. Empty when `getifaddrs` fails.
pub fn interfaces() -> Vec<Iface> {
    let mut out: Vec<Iface> = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below and never keep.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: a node of the list getifaddrs returned, alive until freeifaddrs.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: a NUL-terminated name owned by the list.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        let address = if ifa.ifa_addr.is_null() {
            None
        } else {
            // SAFETY: ifa_addr points at a sockaddr; its family says how to read it.
            let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
            match family {
                libc::AF_INET => {
                    // SAFETY: AF_INET identifies a sockaddr_in.
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    Some(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes()).into())
                }
                libc::AF_INET6 => {
                    // SAFETY: AF_INET6 identifies a sockaddr_in6.
                    let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                    Some(Ipv6Addr::from(sin6.sin6_addr.s6_addr).into())
                }
                _ => None,
            }
        };
        let pos = match out.iter().position(|i| i.name == name) {
            Some(p) => p,
            None => {
                // SAFETY: the same NUL-terminated name.
                let index = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                out.push(Iface {
                    name,
                    index,
                    addresses: Vec::new(),
                    flags: ifa.ifa_flags as u32,
                });
                out.len() - 1
            }
        };
        if let Some(a) = address {
            out[pos].addresses.push(a);
        }
    }
    // SAFETY: the list getifaddrs allocated, freed once.
    unsafe { libc::freeifaddrs(head) };
    out
}

/// The interface that owns a local address.
pub fn owner_of_ip(addr: IpAddr, ifaces: &[Iface]) -> Option<&Iface> {
    ifaces
        .iter()
        .find(|i| i.index != 0 && i.addresses.contains(&addr))
}

/// Name prefixes VPN clients give their interfaces. A backstop for the flag and
/// type checks, never the only evidence on Linux.
const TUNNEL_PREFIXES: &[&str] = &[
    "tun",
    "tap",
    "wg",
    "ppp",
    "utun",
    "ipsec",
    "awg",
    "amn",
    "nordlynx",
    "proton",
    "tailscale",
    "zt",
    "vpn",
    "outline",
    "gpd",
    "cscotun",
];

fn named_like_tunnel(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    TUNNEL_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Linux hardware types that are not a link to a router: none (WireGuard, tun),
/// PPP, IPIP, IPv6-in-IPv4, GRE, IP6GRE.
#[cfg(target_os = "linux")]
fn tunnel_hw_type(name: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{}/type", name))
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .is_some_and(|t| matches!(t, 65534 | 512 | 768 | 769 | 776 | 778 | 823))
}

#[cfg(not(target_os = "linux"))]
fn tunnel_hw_type(_: &str) -> bool {
    false
}

pub fn is_tunnel(iface: &Iface) -> bool {
    iface.flags & libc::IFF_POINTOPOINT as u32 != 0
        || tunnel_hw_type(&iface.name)
        || named_like_tunnel(&iface.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpn_names_are_tunnels_and_nics_are_not() {
        for n in [
            "wg0",
            "tun0",
            "utun3",
            "ppp0",
            "nordlynx",
            "tailscale0",
            "awg0",
        ] {
            assert!(named_like_tunnel(n), "{}", n);
        }
        for n in ["eth0", "en0", "wlan0", "enp3s0", "wlp2s0", "br0"] {
            assert!(!named_like_tunnel(n), "{}", n);
        }
    }

    /// Live: what this machine reports. `cargo test netif_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn netif_live() {
        for i in interfaces() {
            println!(
                "{:>3} {:<12} {:?} tunnel={}",
                i.index,
                i.name,
                i.addresses,
                is_tunnel(&i)
            );
        }
    }
}
