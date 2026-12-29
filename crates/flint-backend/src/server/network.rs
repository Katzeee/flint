//! Native OS network interface discovery, address classification, and priority ordering.
//!
//! Enumerates active unicast IPv4/IPv6 addresses without requiring a hardware MAC address so
//! Layer-3 TUN adapters such as Tailscale and WireGuard are discovered alongside LAN NICs.

use flint_contracts::{
    protocol::{LocalReachability, NetworkAddress, NetworkAddressKind},
    remote::{MAX_INVITE_ADDRESSES, is_allowed_peer_ip, is_tailscale_ip},
};
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InterfaceAddress {
    pub(crate) interface: String,
    pub(crate) description: String,
    pub(crate) address: IpAddr,
}

const VIRTUAL_BRIDGE_PATTERNS: &[&str] = &[
    "vethernet",
    "wsl",
    "hyper-v",
    "default switch",
    "docker",
    "podman",
    "vbox",
    "virtualbox",
    "vmware",
    "vmnet",
    "veth",
    "virbr",
    "br-",
    "cni",
    "flannel",
    "calico",
    "kube",
    "npcap",
    "container",
    "mihomo",
    "meta tunnel",
    "clash",
    "sing-box",
];

/// Classifies an interface address into LAN, Tailscale, Virtual, Loopback, or Unknown.
pub(crate) fn classify_address(ip: IpAddr, interface: &str, description: &str) -> NetworkAddressKind {
    if ip.is_loopback() {
        return NetworkAddressKind::Loopback;
    }
    let iface_lower = interface.to_ascii_lowercase();
    let desc_lower = description.to_ascii_lowercase();

    if is_tailscale_ip(ip) || iface_lower.contains("tailscale") || desc_lower.contains("tailscale") {
        return NetworkAddressKind::Tailscale;
    }
    if VIRTUAL_BRIDGE_PATTERNS
        .iter()
        .any(|pattern| iface_lower.contains(pattern) || desc_lower.contains(pattern))
    {
        return NetworkAddressKind::Virtual;
    }
    match ip {
        IpAddr::V4(v4) if v4.is_private() => NetworkAddressKind::Lan,
        IpAddr::V6(v6) if (v6.segments()[0] & 0xfe00) == 0xfc00 => NetworkAddressKind::Lan,
        _ => NetworkAddressKind::Unknown,
    }
}

/// Classifies an IP address when no local interface metadata is available (e.g. dialing an invite).
pub(crate) fn classify_ip(ip: IpAddr) -> NetworkAddressKind {
    classify_address(ip, "", "")
}

fn is_usable_discovered_ip(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
    }
}

/// Priority rank for reachability display and invite address selection:
/// LAN IPv4 -> Tailscale IPv4 -> LAN IPv6 -> Tailscale IPv6 -> Virtual IPv4 -> Virtual IPv6 -> other.
fn address_priority(kind: NetworkAddressKind, ip: IpAddr) -> u8 {
    match (kind, ip.is_ipv6()) {
        (NetworkAddressKind::Lan, false) => 0,
        (NetworkAddressKind::Tailscale, false) => 1,
        (NetworkAddressKind::Lan, true) => 2,
        (NetworkAddressKind::Tailscale, true) => 3,
        (NetworkAddressKind::Virtual, false) => 4,
        (NetworkAddressKind::Virtual, true) => 5,
        (NetworkAddressKind::Loopback, false) => 6,
        (NetworkAddressKind::Loopback, true) => 7,
        (NetworkAddressKind::Unknown, false) => 8,
        (NetworkAddressKind::Unknown, true) => 9,
    }
}

/// Filters, classifies, priority-sorts, and deduplicates discovered interface addresses.
pub(crate) fn organize_addresses(raw: Vec<InterfaceAddress>) -> Vec<NetworkAddress> {
    let mut classified: Vec<(u8, NetworkAddress)> = raw
        .into_iter()
        .filter(|entry| is_usable_discovered_ip(entry.address))
        .map(|entry| {
            let kind = classify_address(entry.address, &entry.interface, &entry.description);
            let rank = address_priority(kind, entry.address);
            (
                rank,
                NetworkAddress {
                    interface: entry.interface,
                    address: entry.address.to_string(),
                    kind: kind as i32,
                },
            )
        })
        .collect();

    classified.sort_by(|(rank_a, a), (rank_b, b)| {
        rank_a
            .cmp(rank_b)
            .then_with(|| a.interface.cmp(&b.interface))
            .then_with(|| a.address.cmp(&b.address))
    });

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(classified.len());
    for (_, addr) in classified {
        if seen.insert(addr.address.clone()) {
            out.push(addr);
        }
    }
    out
}

pub(crate) fn bridge_addresses(listen: IpAddr) -> Vec<NetworkAddress> {
    if !listen.is_unspecified() {
        let kind = classify_ip(listen);
        return vec![NetworkAddress {
            interface: String::new(),
            address: listen.to_string(),
            kind: kind as i32,
        }];
    }
    organize_addresses(enumerate_os_addresses())
}

pub(crate) fn local_reachability(bound_bridge: SocketAddr) -> LocalReachability {
    LocalReachability {
        port: u32::from(bound_bridge.port()),
        addresses: bridge_addresses(bound_bridge.ip()),
    }
}

/// Selects up to `MAX_INVITE_ADDRESSES` peer-allowed addresses in priority order (never alphabetically).
pub(crate) fn select_invite_addresses(addresses: &[NetworkAddress], port: u16) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for net in addresses {
        let Ok(ip) = net.address.parse::<IpAddr>() else {
            continue;
        };
        if !is_allowed_peer_ip(ip) {
            continue;
        }
        let formatted = SocketAddr::new(ip, port).to_string();
        if seen.insert(formatted.clone()) {
            result.push(formatted);
            if result.len() >= MAX_INVITE_ADDRESSES {
                break;
            }
        }
    }
    result
}

#[cfg(windows)]
fn enumerate_os_addresses() -> Vec<InterfaceAddress> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
                IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6},
    };

    unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        String::from_utf16_lossy(slice)
    }

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut buffer: Vec<u8> = vec![0u8; buf_len as usize];

    let mut status = ERROR_BUFFER_OVERFLOW;
    for _ in 0..4 {
        status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };
        if status == ERROR_BUFFER_OVERFLOW {
            buffer.resize(buf_len as usize, 0);
        } else {
            break;
        }
    }
    if status != ERROR_SUCCESS {
        return Vec::new();
    }

    let mut results = Vec::new();
    let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter.is_null() {
        let current = unsafe { &*adapter };
        if current.OperStatus == IfOperStatusUp && current.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
            let interface = unsafe { wide_ptr_to_string(current.FriendlyName) };
            let description = unsafe { wide_ptr_to_string(current.Description) };
            let mut unicast = current.FirstUnicastAddress;
            while !unicast.is_null() {
                let addr_entry = unsafe { &*unicast };
                let sock = addr_entry.Address.lpSockaddr;
                if !sock.is_null() {
                    let family = unsafe { (*sock).sa_family };
                    let ip = if family == AF_INET {
                        let sin = unsafe { &*sock.cast::<SOCKADDR_IN>() };
                        let raw = unsafe { sin.sin_addr.S_un.S_addr };
                        Some(IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes())))
                    } else if family == AF_INET6 {
                        let sin6 = unsafe { &*sock.cast::<SOCKADDR_IN6>() };
                        let bytes = unsafe { sin6.sin6_addr.u.Byte };
                        Some(IpAddr::V6(Ipv6Addr::from(bytes)))
                    } else {
                        None
                    };
                    if let Some(address) = ip {
                        results.push(InterfaceAddress {
                            interface: interface.clone(),
                            description: description.clone(),
                            address,
                        });
                    }
                }
                unicast = addr_entry.Next;
            }
        }
        adapter = current.Next;
    }
    results
}

#[cfg(unix)]
fn enumerate_os_addresses() -> Vec<InterfaceAddress> {
    use std::{
        ffi::CStr,
        net::{Ipv4Addr, Ipv6Addr},
    };

    let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut addrs) } != 0 {
        return Vec::new();
    }

    let mut results = Vec::new();
    let mut cursor = addrs;
    while !cursor.is_null() {
        let entry = unsafe { &*cursor };
        let flags = entry.ifa_flags;
        let is_up = (flags & (libc::IFF_UP as u32)) != 0;
        let is_loopback = (flags & (libc::IFF_LOOPBACK as u32)) != 0;
        if is_up && !is_loopback && !entry.ifa_addr.is_null() {
            let interface = if entry.ifa_name.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy().into_owned()
            };
            let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
            let ip = if family == libc::AF_INET {
                let sin = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                Some(IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes())))
            } else if family == libc::AF_INET6 {
                let sin6 = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in6>() };
                Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
            } else {
                None
            };
            if let Some(address) = ip {
                results.push(InterfaceAddress {
                    interface,
                    description: String::new(),
                    address,
                });
            }
        }
        cursor = entry.ifa_next;
    }
    unsafe { libc::freeifaddrs(addrs) };
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn classifies_lan_tailscale_virtual_and_ipv6_correctly() {
        assert_eq!(
            classify_address(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), "Ethernet", "Realtek PCIe"),
            NetworkAddressKind::Lan
        );
        assert_eq!(
            classify_address(
                IpAddr::V4(Ipv4Addr::new(100, 99, 12, 34)),
                "Tailscale",
                "Tailscale Tunnel"
            ),
            NetworkAddressKind::Tailscale
        );
        assert_eq!(
            classify_address(
                IpAddr::V6("fd7a:115c:a1e0::1234".parse::<Ipv6Addr>().unwrap()),
                "Tailscale",
                "Tailscale Tunnel"
            ),
            NetworkAddressKind::Tailscale
        );
        assert_eq!(
            classify_address(
                IpAddr::V4(Ipv4Addr::new(172, 24, 16, 1)),
                "vEthernet (WSL (Hyper-V firewall))",
                "Hyper-V Virtual Ethernet Adapter"
            ),
            NetworkAddressKind::Virtual
        );
        assert_eq!(
            classify_address(IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1)), "docker0", "Docker bridge"),
            NetworkAddressKind::Virtual
        );
        assert_eq!(
            classify_address(IpAddr::V6("fd12:3456:789a::1".parse::<Ipv6Addr>().unwrap()), "eth0", ""),
            NetworkAddressKind::Lan
        );
    }

    #[test]
    fn prioritizes_lan_and_tailscale_ahead_of_virtual_bridges_and_preserves_order_for_invites() {
        let mut raw = Vec::new();
        // Add 9 virtual adapters with alphabetically early names (would have evicted LAN/Tailscale before)
        for i in 1..=9 {
            raw.push(InterfaceAddress {
                interface: format!("a-vEthernet (WSL {i})"),
                description: "Hyper-V Virtual Ethernet Adapter".into(),
                address: IpAddr::V4(Ipv4Addr::new(172, 20, 0, i)),
            });
        }
        raw.push(InterfaceAddress {
            interface: "Tailscale".into(),
            description: "Tailscale Tunnel".into(),
            address: IpAddr::V4(Ipv4Addr::new(100, 88, 1, 2)),
        });
        raw.push(InterfaceAddress {
            interface: "Tailscale".into(),
            description: "Tailscale Tunnel".into(),
            address: IpAddr::V6("fd7a:115c:a1e0::abcd".parse::<Ipv6Addr>().unwrap()),
        });
        raw.push(InterfaceAddress {
            interface: "Wi-Fi".into(),
            description: "Intel Wi-Fi 6E".into(),
            address: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
        });
        // Link-local and loopback must be excluded from discovered addresses.
        raw.push(InterfaceAddress {
            interface: "Wi-Fi".into(),
            description: "Intel Wi-Fi 6E".into(),
            address: IpAddr::V6("fe80::1".parse::<Ipv6Addr>().unwrap()),
        });
        raw.push(InterfaceAddress {
            interface: "Loopback".into(),
            description: String::new(),
            address: IpAddr::V4(Ipv4Addr::LOCALHOST),
        });

        let organized = organize_addresses(raw);
        assert_eq!(organized[0].address, "192.168.1.42");
        assert_eq!(organized[0].kind(), NetworkAddressKind::Lan);
        assert_eq!(organized[1].address, "100.88.1.2");
        assert_eq!(organized[1].kind(), NetworkAddressKind::Tailscale);
        assert_eq!(organized[2].address, "fd7a:115c:a1e0::abcd");
        assert_eq!(organized[2].kind(), NetworkAddressKind::Tailscale);
        assert_eq!(organized[3].kind(), NetworkAddressKind::Virtual);
        assert!(
            organized
                .iter()
                .all(|a| a.address != "fe80::1" && a.address != "127.0.0.1")
        );

        let invite_addrs = select_invite_addresses(&organized, 6321);
        assert_eq!(invite_addrs.len(), MAX_INVITE_ADDRESSES);
        assert_eq!(invite_addrs[0], "192.168.1.42:6321");
        assert_eq!(invite_addrs[1], "100.88.1.2:6321");
        assert_eq!(invite_addrs[2], "[fd7a:115c:a1e0::abcd]:6321");
    }

    #[test]
    fn os_enumeration_returns_valid_non_loopback_addresses() {
        let addresses = bridge_addresses(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        for addr in &addresses {
            let parsed: IpAddr = addr.address.parse().expect("valid IP string");
            assert!(!parsed.is_loopback());
            assert!(!parsed.is_unspecified());
        }
    }
}
