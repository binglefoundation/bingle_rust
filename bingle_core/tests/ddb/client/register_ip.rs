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

/// A proxy API that delegates to the started client instance for the methods we need.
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

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ddb_client_register_ip_ok() {
    let (relay, client, relay_addr, client_addr) = start_pair();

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

/// A DDB client for `client` that registers through `relay`.
fn ddb_client_via(
    relay: &Arc<BingleApiImpl>,
    relay_addr: SocketAddr,
    client: &Arc<BingleApiImpl>,
) -> DdbClientImpl {
    let api_arc: Arc<dyn InnerBingleApi + Send + Sync> = Arc::new(ApiProxy(client.clone()));
    let relay_id = relay.get_my_id().expect("relay id");
    let discover = Arc::new(move || vec![test_util::signed_root_relay(&relay_id, relay_addr)]);
    DdbClientImpl::with_discovery(
        to_weak_api_both(MockApiBoth::new_with_api_override(api_arc)),
        discover,
    )
}

/// The record `relay` holds for `id`.
fn stored_on(relay: &Arc<BingleApiImpl>, id: &str) -> Option<bingle_core::ddb::AdvertRecord> {
    relay.engine_for_tests().ddb_backend_lookup_for_tests(id)
}

/// Issues #493 and #499: an advert signed with `endpoint6` is stored by a relay with its
/// signature intact and re-served to a lookup, which verifies it. Re-registering without
/// `endpoint6` (a withdraw) is dated after it and replaces it, and a non-global address is never
/// signed in.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ddb_client_publishes_and_withdraws_endpoint6_through_a_relay() {
    let (relay, client, relay_addr, client_addr) = start_pair();
    let cli = ddb_client_via(&relay, relay_addr, &client);
    let id = client.get_my_id().expect("client id");
    let endpoint6: SocketAddr = "[2001:db8::1]:3478".parse().unwrap();

    cli.register_ip(client_addr, false, Some(endpoint6))
        .expect("publish");
    let published = stored_on(&relay, &id).expect("relay stored the advert");
    assert_eq!(published.usable_endpoint6(), Some(endpoint6));
    assert!(
        published.verify(),
        "signature intact after the relay stored it"
    );
    // A lookup re-serves the stored record and verifies it.
    let nsk = cli
        .lookup(&id)
        .expect("lookup verifies the re-served record");
    assert_eq!(nsk.inet_socket_address(), Some(client_addr));

    cli.register_ip(client_addr, false, None).expect("withdraw");
    let withdrawn = stored_on(&relay, &id).expect("relay stored the withdraw");
    assert_eq!(withdrawn.endpoint6, None);
    assert!(withdrawn.verify());
    assert!(
        withdrawn.date > published.date,
        "withdraw dated after the publish: {} then {}",
        published.date,
        withdrawn.date
    );
    cli.lookup(&id).expect("lookup verifies the withdraw");

    // A non-global endpoint6 is left out of the signed advert.
    cli.register_ip(client_addr, false, Some("[fd00::1]:3478".parse().unwrap()))
        .expect("register");
    let refused = stored_on(&relay, &id).expect("relay stored the advert");
    assert_eq!(refused.endpoint6, None);
    assert!(refused.verify());

    client.access_unsafe_for_tests(|g| g.stop());
    relay.access_unsafe_for_tests(|rg| rg.stop());
}

/// Issue #583: the client dates its adverts from a shared, strictly increasing source. After the
/// node's clock steps back, its next advert is dated 1 ms after the previous one, and a relay
/// stores it instead of refusing it as older than the stored record.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ddb_client_advert_after_a_clock_step_back_is_dated_after_the_previous_one_and_stored() {
    let (relay, client, relay_addr, client_addr) = start_pair();
    let start = chrono::Utc::now();
    let node_clock = Arc::new(std::sync::Mutex::new(start + chrono::Duration::seconds(60)));
    let clock_for_source = node_clock.clone();
    let dates = Arc::new(bingle_core::ddb::AdvertDateSource::with_wall_clock(
        Arc::new(move || *clock_for_source.lock().unwrap()),
    ));
    let cli = ddb_client_via(&relay, relay_addr, &client).with_advert_dates(dates.clone());
    let id = client.get_my_id().expect("client id");

    cli.register_ip(client_addr, false, None)
        .expect("first advert");
    let first = stored_on(&relay, &id).expect("relay stored the first advert");

    // NTP steps the clock back a minute.
    *node_clock.lock().unwrap() = start;
    let endpoint6: SocketAddr = "[2001:db8::1]:3478".parse().unwrap();
    cli.register_ip(client_addr, false, Some(endpoint6))
        .expect("second advert");
    let second = stored_on(&relay, &id).expect("relay stored the second advert");
    assert_eq!(
        second.usable_endpoint6(),
        Some(endpoint6),
        "the relay stored the advert made after the step back"
    );
    let date = |d: &str| {
        chrono::DateTime::parse_from_rfc3339(d)
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    assert_eq!(
        date(&second.date),
        date(&first.date) + chrono::Duration::milliseconds(1)
    );

    client.access_unsafe_for_tests(|g| g.stop());
    relay.access_unsafe_for_tests(|rg| rg.stop());
}
