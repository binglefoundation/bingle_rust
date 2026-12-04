// Generic IP address helpers (util::ip_addr): address families, per-family values, and IPv4-mapped
// IPv6 addresses treated as IPv4.

use std::net::{IpAddr, SocketAddr, SocketAddrV4};

use bingle_core::util::ip_addr::{
    AddrFamily, PerFamily, canonical_ip, canonical_socket_addr, ipv4_socket_addr,
};

fn addr(s: &str) -> SocketAddr {
    s.parse().expect("a socket address")
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_mapped_address_is_in_the_ipv4_family() {
    assert_eq!(AddrFamily::of(&addr("192.0.2.1:1")), AddrFamily::V4);
    assert_eq!(
        AddrFamily::of(&addr("[::ffff:192.0.2.1]:1")),
        AddrFamily::V4
    );
    assert_eq!(AddrFamily::of(&addr("[2001:db8::1]:1")), AddrFamily::V6);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn canonical_forms_unmap_ipv4_mapped_addresses_only() {
    let mapped = addr("[::ffff:192.0.2.1]:3478");
    assert_eq!(canonical_socket_addr(mapped), addr("192.0.2.1:3478"));
    assert_eq!(
        canonical_ip(mapped.ip()),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
    for unchanged in ["[2001:db8::1]:3478", "192.0.2.1:3478", "[::1]:3478"] {
        assert_eq!(canonical_socket_addr(addr(unchanged)), addr(unchanged));
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_socket_addr_accepts_ipv4_and_mapped_only() {
    let v4: SocketAddrV4 = "192.0.2.1:5000".parse().unwrap();
    assert_eq!(ipv4_socket_addr(addr("192.0.2.1:5000")), Some(v4));
    assert_eq!(ipv4_socket_addr(addr("[::ffff:192.0.2.1]:5000")), Some(v4));
    assert_eq!(ipv4_socket_addr(addr("[2001:db8::1]:5000")), None);
}

// Issue #501: a dual-stack node has a public endpoint in each family, and a peer reached over IPv6
// sees its IPv6 one.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn per_family_picks_the_value_in_an_addresss_family() {
    let mut ours: PerFamily<Option<SocketAddr>> = PerFamily::default();
    assert_eq!(*ours.for_addr(&addr("198.51.100.1:12121")), None);
    ours.set(AddrFamily::V4, Some(addr("203.0.113.7:40000")));
    assert_eq!(*ours.for_addr(&addr("[2001:db8:2::9]:5000")), None);
    ours.set(AddrFamily::V6, Some(addr("[2001:db8:1::7]:40000")));
    assert_eq!(
        *ours.for_addr(&addr("198.51.100.1:12121")),
        Some(addr("203.0.113.7:40000"))
    );
    assert_eq!(
        *ours.for_addr(&addr("[2001:db8:2::9]:5000")),
        Some(addr("[2001:db8:1::7]:40000"))
    );
    // An IPv4-mapped remote is an IPv4 peer.
    assert_eq!(
        *ours.for_addr(&addr("[::ffff:198.51.100.1]:12121")),
        Some(addr("203.0.113.7:40000"))
    );
    assert_eq!(
        *ours.get(AddrFamily::V6),
        Some(addr("[2001:db8:1::7]:40000"))
    );
    ours.set(AddrFamily::V6, None);
    assert_eq!(*ours.for_addr(&addr("[2001:db8:2::9]:5000")), None);
}
