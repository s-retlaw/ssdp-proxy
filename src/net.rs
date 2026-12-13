//! Socket construction and interface address lookup.

use crate::config::Ipv4Net;
use anyhow::{Context, Result};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd;

pub const SSDP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
pub const SSDP_PORT: u16 = 1900;
pub const SSDP_ADDR: SocketAddrV4 = SocketAddrV4::new(SSDP_GROUP, SSDP_PORT);

/// The IPv4 address on `iface` that lies inside `subnet`, if any.
pub fn iface_ipv4_in(iface: &str, subnet: &Ipv4Net) -> Result<Option<Ipv4Addr>> {
    let addrs = nix::ifaddrs::getifaddrs().context("getifaddrs")?;
    for ifa in addrs {
        if ifa.interface_name != iface {
            continue;
        }
        if let Some(sin) = ifa.address.as_ref().and_then(|a| a.as_sockaddr_in()) {
            let ip = sin.ip();
            if subnet.contains(ip) {
                return Ok(Some(ip));
            }
        }
    }
    Ok(None)
}

/// Whether the kernel has IPv4 forwarding enabled (None if unreadable).
pub fn ipv4_forwarding_enabled() -> Option<bool> {
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")
        .ok()
        .map(|s| s.trim() != "0")
}

fn set_multicast_all(sock: &Socket, on: bool) -> io::Result<()> {
    let v: libc::c_int = on.into();
    // SAFETY: valid fd, option value is a c_int of the right size.
    let rc = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_ALL,
            &v as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// UDP socket bound to 239.255.255.250:1900, joined and pinned to one interface.
pub fn multicast_listener(iface: &str, iface_addr: Ipv4Addr) -> Result<std::net::UdpSocket> {
    let ctx = || format!("SSDP listener on {iface} ({iface_addr})");
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).with_context(ctx)?;
    s.set_reuse_address(true).with_context(ctx)?;
    s.bind_device(Some(iface.as_bytes()))
        .with_context(|| format!("SO_BINDTODEVICE {iface}"))?;
    set_multicast_all(&s, false).with_context(ctx)?;
    s.bind(&SockAddr::from(SSDP_ADDR)).with_context(ctx)?;
    s.join_multicast_v4(&SSDP_GROUP, &iface_addr)
        .with_context(|| format!("joining {SSDP_GROUP} on {iface}"))?;
    s.set_multicast_loop_v4(false).with_context(ctx)?;
    s.set_nonblocking(true).with_context(ctx)?;
    Ok(s.into())
}

/// UDP socket bound to `addr:port` on the device network, used to send one search
/// to the SSDP group and receive its unicast replies.
pub fn pool_socket(iface: &str, addr: Ipv4Addr, port: u16, ttl: u8) -> Result<std::net::UdpSocket> {
    let ctx = || format!("pool socket {addr}:{port} on {iface}");
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).with_context(ctx)?;
    s.bind_device(Some(iface.as_bytes())).with_context(ctx)?;
    s.bind(&SockAddr::from(SocketAddrV4::new(addr, port)))
        .with_context(ctx)?;
    s.set_multicast_if_v4(&addr).with_context(ctx)?;
    s.set_multicast_ttl_v4(ttl.into()).with_context(ctx)?;
    s.set_multicast_loop_v4(false).with_context(ctx)?;
    set_multicast_all(&s, false).with_context(ctx)?;
    s.set_nonblocking(true).with_context(ctx)?;
    Ok(s.into())
}

/// Plain UDP socket on our client-network address, for `reply_mode = "relay_addr"`.
pub fn client_udp(iface: &str, addr: Ipv4Addr) -> Result<std::net::UdpSocket> {
    let ctx = || format!("relay_addr socket on {iface} ({addr})");
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).with_context(ctx)?;
    s.bind_device(Some(iface.as_bytes())).with_context(ctx)?;
    s.bind(&SockAddr::from(SocketAddrV4::new(addr, 0)))
        .with_context(ctx)?;
    s.set_nonblocking(true).with_context(ctx)?;
    Ok(s.into())
}

/// Send-only raw IPv4 socket (IPPROTO_RAW implies IP_HDRINCL) pinned to one interface.
pub struct RawSender {
    sock: Socket,
}

impl RawSender {
    pub fn new(iface: &str, iface_addr: Ipv4Addr) -> Result<Self> {
        let ctx = || format!("raw socket on {iface} (needs CAP_NET_RAW)");
        let sock = Socket::new(
            Domain::IPV4,
            Type::RAW,
            Some(Protocol::from(libc::IPPROTO_RAW)),
        )
        .with_context(ctx)?;
        sock.bind_device(Some(iface.as_bytes())).with_context(ctx)?;
        sock.set_multicast_if_v4(&iface_addr).with_context(ctx)?;
        sock.set_multicast_loop_v4(false).with_context(ctx)?;
        sock.set_nonblocking(true).with_context(ctx)?;
        Ok(Self { sock })
    }

    /// Send a complete IPv4 packet (from `packet::build_ipv4_udp`) to `dst`.
    pub fn send(&self, packet: &[u8], dst: Ipv4Addr) -> io::Result<usize> {
        self.sock
            .send_to(packet, &SockAddr::from(SocketAddrV4::new(dst, 0)))
    }
}
