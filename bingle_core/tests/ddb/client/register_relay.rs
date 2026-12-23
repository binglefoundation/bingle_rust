use std::net::SocketAddr;
use std::sync::Arc;

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth, to_weak_api_both};
use crate::util::test_util::init_test_logging;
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
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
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
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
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
pub fn ddb_client_register_relay_ok_and_persisted() {
    init_test_logging();

    let (relay, client, relay_addr, _client_addr) = start_pair();

    // Proxy to use client's API methods for send-with-response against relay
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

    // Discover closure returns the started relay
    let relay_id = relay.get_my_id().expect("relay id should be Some");
    let relay_id_for_discovery = relay_id.clone();
    let discover = Arc::new(move || {
        vec![test_util::signed_root_relay(
            &relay_id_for_discovery,
            relay_addr,
        )]
    });
    let cli = DdbClientImpl::with_discovery(
        to_weak_api_both(MockApiBoth::new_with_api_override(api_arc.clone())),
        discover,
    );

    // Perform register_relay against the relay
    let res = cli.register_relay(relay_id.clone(), None, None);
    assert!(res.is_ok(), "register_relay should succeed: {:?}", res);

    // Verify via an explicit DDB QueryResolve request: advert.relayId should equal relay_id
    let client_id = api_arc.get_my_id().expect("client id should be Some");
    let q = bingle_core::messages::types::Message::Ddb(
        bingle_core::messages::types::DdbMessage::QueryResolve(
            bingle_core::messages::types::DdbQueryResolve {
                app: "ddb".to_string(),
                id: client_id.clone(),
                tag: None,
                text: None,
                data: None,
            },
        ),
    );
    let json = bingle_core::messages::marshal::to_json_value(&q);
    let nsk = NetworkEndpoint::new_direct(relay_addr);
    let resp = api_arc
        .send_message_to_network_with_response(&nsk, &relay_id, json, None)
        .expect("query response");

    assert_eq!(
        resp.get("type")
            .and_then(|v: &serde_json::Value| v.as_str()),
        Some("queryResponse")
    );
    assert_eq!(
        resp.get("found")
            .and_then(|v: &serde_json::Value| v.as_bool()),
        Some(true)
    );
    let adv = resp
        .get("advert")
        .and_then(|v| v.as_object())
        .expect("advert object");
    let relay_id_json = adv
        .get("relayId")
        .and_then(|v: &serde_json::Value| v.as_str());
    assert_eq!(relay_id_json, Some(relay_id.as_str()));

    // Cleanup
    client_shared.access_unsafe_for_tests(|g| g.stop());
    relay.access_unsafe_for_tests(|rg| rg.stop());
}
