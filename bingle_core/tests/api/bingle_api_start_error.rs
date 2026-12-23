use bingle_core::api::bingle_api::{BingleApi, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::engine::BingleAccessUnsafeForTests;

// Ensure that BingleApiImpl::start does not ignore Engine start errors
// and propagates them to the caller.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn bingle_api_start_propagates_engine_error() {
    let api = BingleApiImpl::new(&StartOptions::new("".into()));
    // No static_ip and empty STUN server list will cause Engine::start to error
    let opts = StartOptions {
        handle: "tester".into(),
        algo_passphrase: None,
        static_ip: None,
        am_relay: false,
        stun_servers: Some(vec![]),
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

    let res = api.access_unsafe_for_tests(|a: &mut BingleApiImpl| a.start(&opts));
    assert!(res.is_err(), "expected start() to propagate Engine error");
    let msg = res.err().unwrap().to_string().to_lowercase();
    assert!(msg.contains("missing server credentials"));
}
