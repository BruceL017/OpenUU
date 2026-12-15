//! Adapter selection is deliberately separate from LAN trust and authentication.
//! Only the native desktop WAN path may opt into a specific IPv4 source address.
use super::{addr_priority, is_virtual_or_vpn_iface_name};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

fn virtual_name(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    is_virtual_or_vpn_iface_name(&name)
        || [
            "awdl",
            "llw",
            "anpi",
            "bridge",
            "vethernet",
            "vmware",
            "virtualbox",
            "vpn",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || name.contains("wintun")
        || name.contains("tap-windows")
        || name.contains("atrust")
}

fn virtual_only(interfaces: impl Iterator<Item = (IpAddr, bool)>) -> Vec<IpAddr> {
    let mut virtuals = Vec::new();
    let mut others = Vec::new();
    for (ip, is_virtual) in interfaces {
        let ip = ip.to_canonical();
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }
        let ips = if is_virtual {
            &mut virtuals
        } else {
            &mut others
        };
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    virtuals.retain(|ip| !others.contains(ip));
    virtuals
}

pub(crate) fn local_virtual_interface_ips() -> Vec<IpAddr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    virtual_only(interfaces.iter().map(|i| (i.ip(), virtual_name(&i.name))))
}

pub(super) fn rank_ticket(addrs: &mut Vec<SocketAddr>, virtuals: &[IpAddr], pinned_v4: bool) {
    // Tunnel-only addresses cannot reach an IPv4 listener pinned elsewhere.
    // A wildcard socket may legitimately accept PPP, bridged or VPN traffic.
    // Never remove a global IPv6 candidate because of an IPv4 binding.
    let on_overlay = |a: &SocketAddr| virtuals.contains(&a.ip().to_canonical());
    if pinned_v4 {
        addrs.retain(|a| !a.ip().to_canonical().is_ipv4() || !on_overlay(a));
    }
    if addrs.iter().any(|a| !a.ip().is_loopback()) {
        addrs.retain(|a| !a.ip().is_loopback());
    }
    addrs.sort_by_key(|a| (on_overlay(a), addr_priority(a.ip())));
    addrs.dedup();
}

#[cfg(target_os = "macos")]
fn physical(i: &if_addrs::Interface) -> bool {
    // Ethernet, Wi-Fi and USB network adapters. Do not guess an en0 index.
    i.name
        .strip_prefix("en")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(windows)]
fn physical(i: &if_addrs::Interface) -> bool {
    use windows_sys::Win32::NetworkManagement::{
        IpHelper::{GetIfEntry2, MIB_IF_ROW2},
        Ndis::IfOperStatusUp,
    };
    // Friendly names can be translated or renamed by the user. Ask Windows
    // whether the adapter really is up and backed by hardware.
    let Some(index) = i.index.filter(|&n| n != 0) else {
        return false;
    };
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: the zero-initialized LUID selects lookup by InterfaceIndex.
    // GetIfEntry2 fills this caller-owned struct synchronously.
    let status = unsafe { GetIfEntry2(&mut row) };
    const HARDWARE_INTERFACE: u8 = 1; // First bit of MIB_IF_ROW2.InterfaceAndOperStatusFlags
    status == 0
        && row.OperStatus == IfOperStatusUp
        && row.InterfaceAndOperStatusFlags._bitfield & HARDWARE_INTERFACE != 0
}

#[cfg(any(target_os = "macos", windows))]
fn physical_addresses() -> std::io::Result<Vec<Ipv4Addr>> {
    let mut out = Vec::new();
    for i in if_addrs::get_if_addrs()? {
        let IpAddr::V4(ip) = i.ip() else { continue };
        if !ip.is_loopback()
            && !super::is_unusable_direct_ip(i.ip())
            && !virtual_name(&i.name)
            && !out.contains(&ip)
            && physical(&i)
        {
            out.push(ip);
        }
    }
    Ok(out)
}

pub(super) fn candidates(allowed: bool) -> Vec<Ipv4Addr> {
    if !allowed {
        return Vec::new();
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let mut ips = physical_addresses().unwrap_or_default();
        // A route lookup only orders candidates. Never accept a route without
        // a transaction- and source-validated STUN response on that binding.
        if ips.len() > 1 {
            if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
                if let Ok(addr) = sock.connect("223.5.5.5:53").and_then(|_| sock.local_addr()) {
                    ips.sort_by_key(|ip| IpAddr::V4(*ip) != addr.ip());
                }
            }
        }
        ips.truncate(3);
        ips
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    Vec::new()
}

pub(super) fn bound_ipv4(ep: &iroh::Endpoint) -> Option<Ipv4Addr> {
    ep.bound_sockets()
        .into_iter()
        .find_map(|addr| match addr.ip() {
            IpAddr::V4(ip) => Some(ip),
            _ => None,
        })
}

pub(crate) fn bound_route_stale(ep: &iroh::Endpoint) -> bool {
    #[cfg(any(target_os = "macos", windows))]
    if let Some(ip) = bound_ipv4(ep).filter(|a| !a.is_unspecified() && !a.is_loopback()) {
        return physical_addresses().is_ok_and(|ips| !ips.contains(&ip));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = ep;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pinned_ipv4_excludes_virtual_addresses() {
        let physical: SocketAddr = "192.168.5.8:1234".parse().unwrap();
        let tunnel: SocketAddr = "2.0.0.1:1234".parse().unwrap();
        let overlay: SocketAddr = "10.1.2.3:1234".parse().unwrap();
        let public: SocketAddr = "113.1.2.3:5678".parse().unwrap();
        let names = [
            (physical, "en1"),
            (physical, "bridge100"),
            (tunnel, "utun7"),
            (overlay, "Wintun"),
        ];
        let virtuals = virtual_only(names.iter().map(|(a, n)| (a.ip(), virtual_name(n))));
        assert_eq!(virtuals, vec![tunnel.ip(), overlay.ip()]);
        let v6: SocketAddr = "[240e::1]:1234".parse().unwrap();
        let mut virtuals = virtuals;
        virtuals.push(v6.ip());
        let mut addrs = vec![tunnel, overlay, physical, public, v6];
        rank_ticket(&mut addrs, &virtuals, false);
        assert_eq!(addrs, vec![public, physical, v6, tunnel, overlay]);
        rank_ticket(&mut addrs, &virtuals, true);
        assert_eq!(addrs, vec![public, physical, v6]);
        assert!(candidates(false).is_empty());
    }
}
