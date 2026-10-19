use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// The SSDP multicast group every UPnP device listens on.
pub const SSDP_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
pub const SSDP_PORT: u16 = 1900;

/// Returns the local address the OS would use to reach `peer`.
///
/// Connecting a UDP socket sends no packets; it only performs a route lookup,
/// which tells us which interface (and so which of our addresses) faces that
/// peer. This matters on machines with several adapters (Wi-Fi, Ethernet,
/// VPN, Hyper-V switches) where advertising the wrong one makes the renderer
/// unreachable.
pub fn local_ip_for(peer: IpAddr) -> std::io::Result<IpAddr> {
    let bind: SocketAddr = match peer {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(bind)?;
    socket.connect((peer, SSDP_PORT))?;
    Ok(socket.local_addr()?.ip())
}

/// Picks the IPv4 address to advertise in SSDP announcements.
///
/// Prefers the interface holding the default route (the real LAN adapter).
/// The multicast route is only a fallback for networks with no gateway:
/// virtual adapters (WSL, Hyper-V, VPNs) often claim it, and an address on
/// one of those is unreachable from the LAN.
pub fn primary_ipv4() -> Ipv4Addr {
    let candidates = [
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V4(SSDP_MULTICAST),
    ];
    candidates
        .into_iter()
        .filter_map(|peer| local_ip_for(peer).ok())
        .find_map(|ip| match ip {
            IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// Like [`local_ip_for`], but always yields an IPv4 address, falling back to
/// `fallback` when the route lookup fails or yields something unusable.
pub fn local_ipv4_for(peer: IpAddr, fallback: Ipv4Addr) -> Ipv4Addr {
    match local_ip_for(peer) {
        Ok(IpAddr::V4(v4)) if !v4.is_unspecified() => v4,
        _ => fallback,
    }
}
