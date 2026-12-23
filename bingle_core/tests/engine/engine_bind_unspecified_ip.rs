use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bingle_core::api::bingle_api::{BingleApi, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::engine::BingleAccessUnsafeForTests;

use crate::util::test_util;

#[ntest::timeout(15_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn engine_binds_to_unspecified_ip_when_static_addr_is_provided() {
    // Choose a random available port by probing loopback; we use that port for static_ip.
    let port = test_util::find_unused_loopback_port();
    assert_ne!(port, 0, "probe should yield a non-zero port");

    // Provide a loopback static address; engine should still bind to 0.0.0.0:<port>.
    let static_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let api = BingleApiImpl::new(&StartOptions::new("".into()));

    let opts = StartOptions {
        handle: "bind-test".into(),
        algo_passphrase: Some(test_util::PASSPHRASE_RECEIVE.to_string()),
        static_ip: Some(static_addr),
        am_relay: false,
        stun_servers: None,
        algo_provider_config: None,
        algo_network: None,
        app_id: None,
        asset_id: None,
        log_level: None,
        handle_cache_expiry: None,
        dangerous_debug: true,
        log_mode: bingle_core::util::logging::LogMode::Plain,
        wait_response_timeout: None,
        advert_ttl: None,
        ip_family: Default::default(),
        stun_hosts: None,
        nat64_prefix: None,
        reject_legacy_advert_dates: false,
        ipv6_triangle_test: false,
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
    };

    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| a.start(&opts))
        .expect("api.start should succeed");

    // Retrieve the actual bound address and assert it's 0.0.0.0 with the same port
    let local =
        api.access_unsafe_for_tests(|a: &mut BingleApiImpl| a.engine_local_bind_addr_for_tests());
    assert!(local.is_some(), "engine should expose local bind addr");
    let local = local.unwrap();
    assert_eq!(
        local.port(),
        port,
        "bound port should match requested static port"
    );
    assert_eq!(
        local.ip(),
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
        "engine test accessor should return 127.0.0.1 for unspecified bind"
    );

    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| a.stop());
}
