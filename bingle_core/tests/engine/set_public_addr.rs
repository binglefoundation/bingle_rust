use crate::util::reusable_mock_api::MockApiBoth;
use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::Engine;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[test]
#[cfg(not(target_os = "ios"))]
pub fn engine_set_last_public_addr4_updates_both_fields() {
    let api = MockApiBoth::new();
    let api_weak = crate::util::reusable_mock_api::to_weak_api_both(api);

    let mut opts = StartOptions::new("".into());
    opts.am_relay = false;

    let engine = Engine::new(&opts, api_weak);

    let test_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)), 1234);

    // Initial state (should be None since opts.static_ip is None)
    assert_eq!(
        engine.last_public_addr4().map(std::net::SocketAddr::V4),
        None
    );

    // Use setter
    engine.set_last_public_addr4(Some(crate::util::test_util::ipv4(test_addr)));

    // Check both fields
    assert_eq!(
        engine.last_public_addr4().map(std::net::SocketAddr::V4),
        Some(test_addr)
    );

    // Check shared field
    assert_eq!(
        engine
            .last_public_addr4_shared_for_tests()
            .map(std::net::SocketAddr::V4),
        Some(test_addr)
    );

    // Set to None
    engine.set_last_public_addr4(None);
    assert_eq!(
        engine.last_public_addr4().map(std::net::SocketAddr::V4),
        None
    );
    assert_eq!(
        engine
            .last_public_addr4_shared_for_tests()
            .map(std::net::SocketAddr::V4),
        None
    );
}

// The public address is IPv4 by type (#600): a static_ip that arrives as IPv6 (not through the
// CLI or JSI, which refuse it) is refused, and an IPv4-mapped one is stored as IPv4.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn engine_refuses_an_ipv6_static_ip() {
    let api_weak = crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new());
    let mut opts = StartOptions::new("".into());
    opts.static_ip = Some("[2001:db8::1]:12121".parse().unwrap());
    let engine = Engine::new(&opts, api_weak);
    assert_eq!(engine.last_public_addr4(), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn engine_stores_an_ipv4_mapped_static_ip_as_ipv4() {
    let api_weak = crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new());
    let mut opts = StartOptions::new("".into());
    opts.static_ip = Some("[::ffff:203.0.113.5]:12121".parse().unwrap());
    let engine = Engine::new(&opts, api_weak);
    assert_eq!(
        engine.last_public_addr4(),
        Some("203.0.113.5:12121".parse().unwrap())
    );
}
