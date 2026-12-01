use std::net::SocketAddr;
use std::sync::Arc;

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth, to_weak_api_both};
use bingle_core::api::bingle_api::{
    BingleApi, BingleApiInternal, NetworkEndpoint, ProgressCallback, StartOptions, UserId,
};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::ddb::{DdbClient, DdbClientImpl};
use bingle_core::engine::BingleAccessUnsafeForTests;

use crate::util::test_util;

fn start_pair() -> (
    Arc<BingleApiImpl>,
    Arc<BingleApiImpl>,
    SocketAddr,
    SocketAddr,
) {
    let relay_opts = StartOptions {
        handle: "relay".into(),
        algo_passphrase: Some(test_util::PASSPHRASE_RECEIVE.to_string()),
        static_ip: Some(test_util::loopback_addr(0)),
        am_relay: true,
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
    };
    let client_opts = StartOptions {
        handle: "client".into(),
        algo_passphrase: Some(test_util::PASSPHRASE_SPEND.to_string()),
        static_ip: Some(test_util::loopback_addr(0)),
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
    };

    let relay = BingleApiImpl::new(&relay_opts);
    let client = BingleApiImpl::new(&client_opts);

    relay.set_id_to_handle_lookup_mock_for_tests(Box::new(|user_id| {
        if user_id.is_empty() {
            Ok(None)
        } else {
            Ok(Some("mock-client".to_string()))
        }
    }));
    client.set_id_to_handle_lookup_mock_for_tests(Box::new(|user_id| {
        if user_id.is_empty() {
            Ok(None)
        } else {
            Ok(Some("mock-relay".to_string()))
        }
    }));

    relay
        .access_unsafe_for_tests(|r| r.start(&relay_opts))
        .expect("relay start ok");
    let relay_addr = test_util::node_loopback_addr(&relay);
    if !test_util::wait_for_relay_available(&relay, std::time::Duration::from_secs(30)) {
        panic!("relay did not become Available within 30s");
    }
    client
        .access_unsafe_for_tests(|c| c.start(&client_opts))
        .expect("client start ok");
    let client_addr = test_util::node_loopback_addr(&client);
    (relay, client, relay_addr, client_addr)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ddb_client_register_ip_ok() {
    let (relay, client, relay_addr, client_addr) = start_pair();

    // Build a proxy API that delegates to the started client instance for the methods we need
    #[derive(Clone)]
    struct ApiProxy(Arc<BingleApiImpl>);
    impl InnerBingleApi for ApiProxy {
        fn get_my_id(&self) -> Option<String> {
            self.0.get_my_id()
        }
        fn get_signing_key(&self) -> Option<ed25519_dalek::SigningKey> {
            self.0.access_unsafe_for_tests(|a| a.get_signing_key())
        }
        fn send_message_to_network_with_response(
            &self,
            nsk: &NetworkEndpoint,
            uid: &UserId,
            msg: serde_json::Value,
            progress: Option<Arc<ProgressCallback>>,
        ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
            self.0
                .send_message_to_network_with_response(nsk, uid, msg, progress)
        }
    }

    let client_shared = client.clone();
    let api_arc: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(ApiProxy(client_shared.clone()));

    // Build a discovery closure that returns the started relay
    let relay_id = relay.get_my_id().expect("relay id");
    let discover = Arc::new(move || vec![test_util::signed_root_relay(&relay_id, relay_addr)]);
    let cli = DdbClientImpl::with_discovery(
        to_weak_api_both(MockApiBoth::new_with_api_override(api_arc.clone())),
        discover,
    );

    // Register the client's endpoint on the relay
    cli.registerIP(client_addr, false)
        .expect("registerIP should succeed");

    // Verify via lookup using the same DDB client
    let id = api_arc.get_my_id().expect("client id");
    let nsk = cli.lookup(&id).expect("lookup should succeed");
    let ep = nsk.inet_socket_address().expect("direct endpoint");
    assert_eq!(ep, client_addr);

    // Cleanup
    client_shared.access_unsafe_for_tests(|g| g.stop());
    relay.access_unsafe_for_tests(|rg| rg.stop());
}
