//! Generic IP address helpers: the address family of an address, a value held per family, and
//! IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) reduced to the IPv4 address they carry.
//!
//! A dual-stack socket reports an IPv4 peer as IPv4-mapped IPv6, so everything here treats an
//! IPv4-mapped address as IPv4.

use std::net::{IpAddr, SocketAddr, SocketAddrV4};

/// An address family. An IPv4-mapped IPv6 address belongs to `V4`.
///
/// For STUN (issue #498), the family of a state is that of the mapped address a server reports,
/// not of the server's own address: an IPv4 server reached through NAT64 reports an IPv4 mapped
/// address, so it counts towards the IPv4 state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddrFamily {
    /// IPv4, including IPv4-mapped IPv6.
    V4,
    /// IPv6.
    V6,
}

impl AddrFamily {
    /// The family of `addr`; an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) counts as IPv4.
    pub fn of(addr: &SocketAddr) -> Self {
        if addr.ip().to_canonical().is_ipv6() {
            AddrFamily::V6
        } else {
            AddrFamily::V4
        }
    }
}

/// One value for each address family, such as a node's public endpoint in each (issue #501).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerFamily<T> {
    /// The IPv4 value.
    pub v4: T,
    /// The IPv6 value.
    pub v6: T,
}

impl<T> PerFamily<T> {
    /// The value for `family`.
    pub fn get(&self, family: AddrFamily) -> &T {
        match family {
            AddrFamily::V4 => &self.v4,
            AddrFamily::V6 => &self.v6,
        }
    }

    /// Replace the value for `family`.
    pub fn set(&mut self, family: AddrFamily, value: T) {
        match family {
            AddrFamily::V4 => self.v4 = value,
            AddrFamily::V6 => self.v6 = value,
        }
    }

    /// The value in `addr`'s family; an IPv4-mapped address counts as IPv4.
    pub fn for_addr(&self, addr: &SocketAddr) -> &T {
        self.get(AddrFamily::of(addr))
    }
}

/// `ip` with an IPv4-mapped IPv6 address reduced to the IPv4 address it carries, so a dual-stack
/// socket's view of an IPv4 peer and the peer's own IPv4 view compare equal.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// `addr` with its IP made canonical ([`canonical_ip`]) and its port kept.
pub fn canonical_socket_addr(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(canonical_ip(addr.ip()), addr.port())
}

/// `addr` as an IPv4 address, or `None` if it is IPv6. An IPv4-mapped IPv6 address counts as
/// IPv4, as in [`AddrFamily::of`].
pub fn ipv4_socket_addr(addr: SocketAddr) -> Option<SocketAddrV4> {
    match canonical_ip(addr.ip()) {
        IpAddr::V4(ip) => Some(SocketAddrV4::new(ip, addr.port())),
        IpAddr::V6(_) => None,
    }
}
