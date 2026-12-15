// Issue #499 slice C (and the emission criteria of #493): a client re-signs and re-registers its
// advert with `endpoint6` once the IPv6 triangle test passes, and without it when the test fails
// or the IPv6 mapping changes. Nothing changes with `StartOptions::ipv6_triangle_test` off.

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleApiInternal, BingleError, NetworkEndpoint, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::ddb::{AdvertRegistration, DdbClient};
use bingle_core::engine::{Ipv6Triangle, NatTypeV6};
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};

const HOST: Ipv6Addr = Ipv6Addr::new(0x2a01, 0x4f8, 0, 0, 0, 0, 0, 0x42);
const ROTATED: Ipv6Addr = Ipv6Addr::new(0x2a01, 0x4f8, 0, 0, 0, 0, 0, 0x43);
const RELAY_ID: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// A fixed view of the host's IPv6 addresses.
struct FixedLocal(LocalIpv6);

impl LocalAddrSource for FixedLocal {
    fn local_ipv6(&self) -> LocalIpv6 {
        self.0.clone()
    }
    fn local_ipv4(&self) -> Option<std::net::Ipv4Addr> {
        None
    }
}

/// Records every advert it is asked to register, with the endpoint6 it carried.
#[derive(Default)]
struct RecordingDdbClient {
    adverts: Mutex<Vec<(AdvertRegistration, Option<SocketAddr>)>>,
}

impl RecordingDdbClient {
    fn adverts(&self) -> Vec<(AdvertRegistration, Option<SocketAddr>)> {
        self.adverts.lock().unwrap().clone()
    }
    fn endpoint6s(&self) -> Vec<Option<SocketAddr>> {
        self.adverts().into_iter().map(|(_, e6)| e6).collect()
    }
}

impl DdbClient for RecordingDdbClient {
    fn lookup_candidates(
        &self,
        id: &str,
    ) -> Result<
        Vec<bingle_core::api::bingle_api::NetworkEndpoint>,
        bingle_core::api::bingle_api::BingleError,
    > {
        self.lookup(id).map(|endpoint| vec![endpoint])
    }
    fn register_ip(
        &self,
        endpoint: SocketAddr,
        am_relay: bool,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        self.adverts
            .lock()
            .unwrap()
            .push((AdvertRegistration::Ip { endpoint, am_relay }, endpoint6));
        Ok(())
    }
    fn register_relay(
        &self,
        relay_id: String,
        relay_sig: Option<String>,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        self.adverts.lock().unwrap().push((
            AdvertRegistration::Relay {
                relay_id,
                relay_sig,
            },
            endpoint6,
        ));
        Ok(())
    }
    fn lookup(&self, _id: &str) -> Result<NetworkEndpoint, BingleError> {
        Err(BingleError::Other("not used".to_string()))
    }
    fn signoff(&self) -> Result<(), BingleError> {
        Ok(())
    }
    fn start_load_from_peer(&self, _peer_id: &str) -> Result<usize, BingleError> {
        Ok(0)
    }
}

/// A client (not started) whose adverts go to a recording DDB client, with no advert refresh.
fn client(option_on: bool, local: Vec<Ipv6Addr>) -> (Arc<BingleApiImpl>, Arc<RecordingDdbClient>) {
    let mut options = StartOptions::new("endpoint6-advert".into());
    options.ipv6_triangle_test = option_on;
    options.advert_ttl = Some(Duration::ZERO);
    let api = BingleApiImpl::new(&options);
    let ddb = Arc::new(RecordingDdbClient::default());
    api.engine_set_ddb_client_for_tests(ddb.clone());
    api.engine_for_tests()
        .set_local_addrs_for_tests(Arc::new(FixedLocal(LocalIpv6 {
            addrs: local,
            route: true,
        })));
    (api, ddb)
}

fn host_client(option_on: bool) -> (Arc<BingleApiImpl>, Arc<RecordingDdbClient>) {
    client(option_on, vec![HOST, ROTATED])
}

fn host_mapped() -> SocketAddr {
    SocketAddr::new(HOST.into(), 40000)
}

fn rotated_mapped() -> SocketAddr {
    SocketAddr::new(ROTATED.into(), 40000)
}

fn relay_registration() -> AdvertRegistration {
    AdvertRegistration::Relay {
        relay_id: RELAY_ID.to_string(),
        relay_sig: None,
    }
}

/// Register via a relay, as a NAT-restricted client does, and check that advert has no endpoint6.
fn register(api: &BingleApiImpl, ddb: &RecordingDdbClient) {
    api.ddb_register_relay(RELAY_ID.to_string(), None)
        .expect("registers");
    assert_eq!(ddb.adverts(), vec![(relay_registration(), None)]);
}

/// Drive the IPv6 state to `Open` at `mapped`: STUN shows a consistent mapping, then the triangle
/// test passes.
fn pass_triangle(api: &BingleApiImpl, mapped: SocketAddr) {
    let e = api.engine_for_tests();
    e.test_stun_v6_process(StunState::Consistent, Some(mapped));
    e.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);
    e.wait_endpoint6_publish_for_tests();
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_passed_ipv6_triangle_republishes_the_advert_with_the_tested_endpoint6() {
    let (api, ddb) = host_client(true);
    register(&api, &ddb);

    pass_triangle(&api, host_mapped());

    assert_eq!(api.engine_for_tests().nat_type_v6(), NatTypeV6::Open);
    assert_eq!(
        ddb.adverts(),
        vec![
            (relay_registration(), None),
            (relay_registration(), Some(host_mapped())),
        ],
        "the same advert, re-signed with endpoint6"
    );
    assert_eq!(
        api.engine_for_tests().endpoint6_advert().published(),
        Some(host_mapped())
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_passed_test_on_a_translated_mapping_publishes_it_as_endpoint6() {
    // #643: a NAT66 or prefix translator's address, not one of the host's own.
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    let translated: SocketAddr = "[2a02:6b8:ffff::9]:5000".parse().unwrap();

    pass_triangle(&api, translated);

    assert_eq!(api.engine_for_tests().nat_type_v6(), NatTypeV6::Open);
    assert_eq!(
        ddb.adverts().last(),
        Some(&(relay_registration(), Some(translated)))
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_failed_ipv6_triangle_withdraws_endpoint6() {
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    pass_triangle(&api, host_mapped());

    let e = api.engine_for_tests();
    e.set_ipv6_triangle_result(Ipv6Triangle::Failed);
    e.wait_endpoint6_publish_for_tests();

    assert_eq!(e.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(ddb.endpoint6s(), vec![None, Some(host_mapped()), None]);
    assert_eq!(e.endpoint6_advert().published(), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_changed_ipv6_mapping_withdraws_endpoint6() {
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    pass_triangle(&api, host_mapped());

    // A rotated privacy address is a new mapping that hasn't been tested.
    let e = api.engine_for_tests();
    e.test_stun_v6_process(StunState::Consistent, Some(rotated_mapped()));
    e.wait_endpoint6_publish_for_tests();

    assert_eq!(ddb.endpoint6s(), vec![None, Some(host_mapped()), None]);

    // Once the new mapping passes, it is the one published.
    e.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);
    e.wait_endpoint6_publish_for_tests();
    assert_eq!(
        ddb.endpoint6s(),
        vec![None, Some(host_mapped()), None, Some(rotated_mapped())]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn losing_ipv6_withdraws_endpoint6() {
    // A network change that leaves no IPv6: the STUN re-poll gets no IPv6 answer.
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    pass_triangle(&api, host_mapped());

    let e = api.engine_for_tests();
    e.test_stun_v6_process(StunState::Blocked, None);
    e.wait_endpoint6_publish_for_tests();

    assert_eq!(ddb.endpoint6s(), vec![None, Some(host_mapped()), None]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn nothing_is_republished_when_endpoint6_has_not_changed() {
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    pass_triangle(&api, host_mapped());
    assert_eq!(ddb.adverts().len(), 2);

    // STUN re-polls with the same mapping, and the result is recorded again.
    let e = api.engine_for_tests();
    for _ in 0..3 {
        e.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
        e.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);
    }
    e.wait_endpoint6_publish_for_tests();
    assert_eq!(ddb.adverts().len(), 2, "adverts: {:?}", ddb.adverts());

    // A failure before any publish withdraws nothing, since nothing was published.
    let (api, ddb) = host_client(true);
    register(&api, &ddb);
    let e = api.engine_for_tests();
    e.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    e.set_ipv6_triangle_result(Ipv6Triangle::Failed);
    e.wait_endpoint6_publish_for_tests();
    assert_eq!(ddb.adverts().len(), 1, "adverts: {:?}", ddb.adverts());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_the_option_off_endpoint6_is_never_published() {
    let (api, ddb) = host_client(false);
    register(&api, &ddb);

    pass_triangle(&api, host_mapped());
    // A later registration (for example after a relay switch) carries none either.
    api.ddb_register_ip("203.0.113.5:4433".parse().unwrap(), false)
        .expect("registers");

    assert_eq!(ddb.endpoint6s(), vec![None, None]);
    assert_eq!(api.engine_for_tests().endpoint6_to_publish(), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_registration_after_the_test_passed_carries_endpoint6() {
    // No advert yet when the test passes: nothing to re-publish, and the first advert carries it.
    let (api, ddb) = host_client(true);
    pass_triangle(&api, host_mapped());
    assert!(ddb.adverts().is_empty());

    api.ddb_register_relay(RELAY_ID.to_string(), None)
        .expect("registers");
    assert_eq!(
        ddb.adverts(),
        vec![(relay_registration(), Some(host_mapped()))]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_non_global_ipv6_address_is_never_published_as_endpoint6() {
    for ip in [
        "fe80::42",       // link-local
        "fd00::42",       // unique local
        "::1",            // loopback
        "::ffff:1.2.3.4", // IPv4-mapped
    ] {
        let ip: Ipv6Addr = ip.parse().unwrap();
        let (api, ddb) = client(true, vec![ip]);
        register(&api, &ddb);
        pass_triangle(&api, SocketAddr::new(ip.into(), 40000));
        api.ddb_register_relay(RELAY_ID.to_string(), None)
            .expect("registers");

        assert_eq!(
            ddb.endpoint6s(),
            vec![None, None],
            "{ip}: nothing published, and later adverts carry none"
        );
        assert_eq!(api.engine_for_tests().endpoint6_to_publish(), None, "{ip}");
    }
}

// Issue #501: the loopback test topologies let a `::1` client publish its endpoint6. Other
// non-global addresses are still refused.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_loopback_endpoint6_is_published_only_when_a_test_allows_it() {
    let loopback: SocketAddr = "[::1]:40000".parse().unwrap();
    let (api, ddb) = client(true, vec![Ipv6Addr::LOCALHOST]);
    api.engine_for_tests()
        .set_allow_loopback_endpoint6_for_tests(true);
    register(&api, &ddb);
    pass_triangle(&api, loopback);
    api.ddb_register_relay(RELAY_ID.to_string(), None)
        .expect("registers");
    assert_eq!(
        api.engine_for_tests().endpoint6_to_publish(),
        Some(loopback)
    );
    assert_eq!(ddb.endpoint6s().last(), Some(&Some(loopback)));

    let unique_local: Ipv6Addr = "fd00::42".parse().unwrap();
    let (api, ddb) = client(true, vec![unique_local]);
    api.engine_for_tests()
        .set_allow_loopback_endpoint6_for_tests(true);
    register(&api, &ddb);
    pass_triangle(&api, SocketAddr::new(unique_local.into(), 40000));
    assert_eq!(api.engine_for_tests().endpoint6_to_publish(), None);
    assert!(ddb.endpoint6s().iter().all(Option::is_none));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relays_own_advert_never_carries_endpoint6() {
    // Relays publish their IPv6 endpoint on chain (#500), not in their advert.
    let (api, ddb) = host_client(true);
    pass_triangle(&api, host_mapped());
    api.ddb_register_ip("203.0.113.5:4433".parse().unwrap(), true)
        .expect("registers");
    assert_eq!(ddb.endpoint6s(), vec![None]);
}

/// Signs each advert as `DdbClientImpl` does (dated from an `AdvertDateSource` when called, with
/// endpoint6 when given) and upserts it into a relay's backend, recording the outcome.
struct SigningRelayClient {
    key: ed25519_dalek::SigningKey,
    id: String,
    dates: bingle_core::ddb::AdvertDateSource,
    backend: Mutex<bingle_core::ddb::InMemoryDdbBackend>,
    upserts: Mutex<
        Vec<(
            bingle_core::ddb::AdvertRecord,
            bingle_core::ddb::UpsertOutcome,
        )>,
    >,
}

impl SigningRelayClient {
    fn new() -> Self {
        let key = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let id = algo_ops::byte_key_to_address(&key.verifying_key().to_bytes()).unwrap();
        Self {
            key,
            id,
            dates: bingle_core::ddb::AdvertDateSource::new(),
            backend: Mutex::new(bingle_core::ddb::InMemoryDdbBackend::with_advert_ttl(Some(
                bingle_core::ddb::DEFAULT_ADVERT_TTL,
            ))),
            upserts: Mutex::new(Vec::new()),
        }
    }
}

impl DdbClient for SigningRelayClient {
    fn lookup_candidates(
        &self,
        id: &str,
    ) -> Result<
        Vec<bingle_core::api::bingle_api::NetworkEndpoint>,
        bingle_core::api::bingle_api::BingleError,
    > {
        self.lookup(id).map(|endpoint| vec![endpoint])
    }
    fn register_ip(
        &self,
        _endpoint: SocketAddr,
        _am_relay: bool,
        _endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        Err(BingleError::Other("not used".to_string()))
    }
    fn register_relay(
        &self,
        relay_id: String,
        relay_sig: Option<String>,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        use bingle_core::ddb::DdbBackend;
        let record = bingle_core::ddb::AdvertRecord::new_unsigned(
            self.id.clone(),
            None,
            Some(false),
            Some(relay_id),
            relay_sig,
            self.dates.next_date(),
        )
        .with_endpoint6(endpoint6.map(Into::into))
        .signed(&self.key);
        let outcome = self.backend.lock().unwrap().upsert(record.clone());
        self.upserts.lock().unwrap().push((record, outcome));
        Ok(())
    }
    fn lookup(&self, _id: &str) -> Result<NetworkEndpoint, BingleError> {
        Err(BingleError::Other("not used".to_string()))
    }
    fn signoff(&self) -> Result<(), BingleError> {
        Ok(())
    }
    fn start_load_from_peer(&self, _peer_id: &str) -> Result<usize, BingleError> {
        Ok(0)
    }
}

/// #434 ordering: each re-signed advert, publish or withdraw, is dated after the one it replaces,
/// even when they follow each other within a millisecond, and the relay stores every one.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_withdraw_is_dated_after_the_publish_it_replaces_and_the_relay_stores_it() {
    use bingle_core::ddb::DdbBackend;
    use bingle_core::engine::endpoint6_advert::Endpoint6Advert;

    let advert = Endpoint6Advert::new();
    let relay = SigningRelayClient::new();
    let registration = relay_registration();
    advert
        .register(&registration, &relay)
        .expect("first advert");
    for i in 0..20 {
        let desired = if i % 2 == 0 {
            Some(host_mapped())
        } else {
            None
        };
        assert!(advert.set_desired(desired));
        assert!(
            advert
                .republish_if_changed(&registration, &relay)
                .expect("re-published")
        );
        // Nothing changed: no further advert.
        assert!(!advert.republish_if_changed(&registration, &relay).unwrap());
    }

    let upserts = relay.upserts.lock().unwrap().clone();
    assert_eq!(upserts.len(), 21);
    for pair in upserts.windows(2) {
        assert!(
            pair[1].0.date > pair[0].0.date,
            "dated after the advert it replaces: {} then {}",
            pair[0].0.date,
            pair[1].0.date
        );
    }
    for (record, outcome) in &upserts {
        assert!(outcome.is_stored(), "{:?} for {:?}", outcome, record);
        assert!(record.verify());
    }
    let stored = relay.backend.lock().unwrap().lookup(&relay.id).unwrap();
    assert_eq!(stored, upserts.last().unwrap().0);
    assert_eq!(stored.endpoint6, None, "the last advert withdrew endpoint6");
}
