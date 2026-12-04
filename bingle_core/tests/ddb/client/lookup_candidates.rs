// Issue #501, slice 1: lookup_candidates lists every way to reach a peer, best first: its direct
// IPv6 endpoint when it advertises one and this node can send over IPv6, then what lookup returns.

use ed25519_dalek::SigningKey;
use rand_core::OsRng;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use crate::util::reusable_mock_api::{
    InnerBingleApi, InnerBingleApiInternal, MockApiBoth, to_weak_api_both,
};
use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, SendFailureKind, StartOptions};
use bingle_core::ddb::{AdvertRecord, DdbClient, DdbClientImpl, InetSocketAddress};
use bingle_core::engine::{Engine, NatTypeV6};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;

const RELAY_ID: &str = "OO3BIFZDJPGMNXZ74NOVH5KZ5WBL3KCPLPELAF32P7HDCQGQIBID7PJC7A";
const PEER_RELAY: &str = "CEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCE";

/// A relay that serves `advert` for every query.
struct ServingRelay {
    advert: Value,
    me: String,
}

impl InnerBingleApi for ServingRelay {
    fn get_my_id(&self) -> Option<String> {
        Some(self.me.clone())
    }
    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _uid: &bingle_core::api::bingle_api::UserId,
        msg: Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<Value, BingleError> {
        match msg.get("type").and_then(|v| v.as_str()) {
            Some("getRelaysStatus") => Ok(json!({
                "app": "ddb", "type": "relaysStatusResponse", "responderState": "available",
                "epochId": 0, "treeOrder": 0, "relayIds": [RELAY_ID],
                "relayStates": ["available"],
                "relayEndpoints": [{ "host": "127.0.0.1", "port": 1234 }]
            })),
            Some("queryResolve") => Ok(json!({
                "app": "ddb", "type": "queryResponse", "found": true, "advert": self.advert
            })),
            other => Err(BingleError::Other(format!(
                "unexpected message {:?}",
                other
            ))),
        }
    }
}

/// Hands the DDB client this node's engine, which says whether it can send over IPv6.
#[derive(Default)]
struct WithEngine(OnceLock<Engine>);

impl InnerBingleApiInternal for WithEngine {
    fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
        if let Some(engine) = self.0.get() {
            f(engine);
        }
    }
}

/// Whether this node has IPv6 (IPv6 STUN answered), and which family it reaches relays over.
#[derive(Clone, Copy)]
struct Node {
    ipv6: bool,
    relays_over: AddrFamily,
}

const DUAL_STACK: Node = Node {
    ipv6: true,
    relays_over: AddrFamily::V4,
};
const IPV4_ONLY: Node = Node {
    ipv6: false,
    relays_over: AddrFamily::V4,
};
const IPV6_ONLY: Node = Node {
    ipv6: true,
    relays_over: AddrFamily::V6,
};

fn peer() -> (SigningKey, String) {
    let key = SigningKey::generate(&mut OsRng);
    let address = algo_ops::byte_key_to_address(&key.verifying_key().to_bytes()).unwrap();
    (key, address)
}

fn inet(host: &str, port: u16) -> InetSocketAddress {
    InetSocketAddress {
        host: host.into(),
        port,
    }
}

/// A peer's advert: relayed (`relayId`) or direct (`endpoint`), with an optional `endpoint6`.
fn advert(relayed: bool, endpoint6: Option<InetSocketAddress>) -> (Value, String) {
    let (key, address) = peer();
    let record = AdvertRecord::new_unsigned(
        address.clone(),
        (!relayed).then(|| inet("203.0.113.9", 4433)),
        Some(false),
        relayed.then(|| PEER_RELAY.to_string()),
        None,
        "2025-01-01T00:00:00Z".into(),
    )
    .with_endpoint6(endpoint6)
    .signed(&key);
    (serde_json::to_value(&record).unwrap(), address)
}

fn candidates(node: Node, advert: Value, id: &str) -> Result<Vec<NetworkEndpoint>, BingleError> {
    candidates_with(node, advert, id, false)
}

/// As `candidates`, with a peer's loopback `endpoint6` allowed or not (issue #611).
fn candidates_with(
    node: Node,
    advert: Value,
    id: &str,
    allow_loopback: bool,
) -> Result<Vec<NetworkEndpoint>, BingleError> {
    let with_engine = Arc::new(WithEngine::default());
    let engine = Engine::new(
        &StartOptions::new("candidates".into()),
        crate::util::mock_bingle_api::mock_api_weak(),
    );
    if node.ipv6 {
        engine.test_stun_v6_process(
            StunState::Consistent,
            Some("[2001:db8:1::7]:40000".parse().unwrap()),
        );
    }
    engine.test_set_relay_family(node.relays_over);
    assert_eq!(
        node.ipv6,
        matches!(
            engine.nat_type_v6(),
            NatTypeV6::OpenFirewalled | NatTypeV6::Open
        ),
        "the engine's IPv6 state is as the test means it"
    );
    engine.set_allow_loopback_endpoint6_for_tests(allow_loopback);
    if with_engine.0.set(engine).is_err() {
        panic!("engine already set");
    }
    let relay_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1234);
    let discover = Arc::new(move || {
        // With an IPv6 endpoint too, so an IPv6-only node can ask it.
        vec![
            crate::util::test_util::signed_root_relay(RELAY_ID, relay_addr)
                .with_endpoint6(Some("[2600:1f18::9]:1234".parse().unwrap())),
        ]
    });
    let api = MockApiBoth::new_with_both_overrides(
        Arc::new(ServingRelay {
            advert,
            me: id.to_string(),
        }),
        with_engine,
    );
    let client = DdbClientImpl::with_discovery(to_weak_api_both(api), discover);
    client.lookup_candidates(id)
}

fn direct(addr: &str) -> NetworkEndpoint {
    NetworkEndpoint::new_direct(addr.parse().unwrap())
}

fn peer_relay() -> NetworkEndpoint {
    NetworkEndpoint::new_relay(PEER_RELAY.to_string(), None, None)
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_relayed_peer_with_endpoint6_is_tried_directly_first() {
    let (advert, id) = advert(true, Some(inet("2606:4700::1111", 4434)));
    assert_eq!(
        candidates(DUAL_STACK, advert, &id).unwrap(),
        vec![direct("[2606:4700::1111]:4434"), peer_relay()]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_direct_peer_with_endpoint6_lists_ipv6_then_ipv4() {
    let (advert, id) = advert(false, Some(inet("2606:4700::1111", 4434)));
    assert_eq!(
        candidates(DUAL_STACK, advert, &id).unwrap(),
        vec![direct("[2606:4700::1111]:4434"), direct("203.0.113.9:4433")]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn without_ipv6_here_endpoint6_is_left_out() {
    let (advert, id) = advert(true, Some(inet("2606:4700::1111", 4434)));
    assert_eq!(
        candidates(IPV4_ONLY, advert, &id).unwrap(),
        vec![peer_relay()]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_peer_without_endpoint6_gives_what_lookup_gives() {
    let (advert, id) = advert(true, None);
    assert_eq!(
        candidates(DUAL_STACK, advert, &id).unwrap(),
        vec![peer_relay()]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn an_ipv6_only_node_reaches_a_direct_ipv4_peer_at_its_endpoint6() {
    let (advert, id) = advert(false, Some(inet("2606:4700::1111", 4434)));
    assert_eq!(
        candidates(IPV6_ONLY, advert, &id).unwrap(),
        vec![direct("[2606:4700::1111]:4434")]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn an_ipv6_only_node_still_cant_reach_a_direct_ipv4_only_peer() {
    let (advert, id) = advert(false, None);
    match candidates(IPV6_ONLY, advert, &id) {
        Err(BingleError::Send {
            kind: SendFailureKind::PeerUnreachable,
            ..
        }) => {}
        other => panic!("expected PeerUnreachable, got {:?}", other),
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn an_unusable_endpoint6_is_left_out() {
    // A link-local address, which `usable_endpoint6` refuses.
    let (advert, id) = advert(true, Some(inet("fe80::5", 4434)));
    assert_eq!(
        candidates(DUAL_STACK, advert, &id).unwrap(),
        vec![peer_relay()]
    );
}

// Issue #611: a peer's own client refuses to sign loopback, but a modified one could. The sender
// would then try that port on its own device first, so a loopback endpoint6 is left out.
#[test]
#[cfg(not(target_os = "ios"))]
fn a_loopback_endpoint6_is_left_out() {
    let (advert, id) = advert(true, Some(inet("::1", 4434)));
    assert_eq!(
        candidates(DUAL_STACK, advert, &id).unwrap(),
        vec![peer_relay()]
    );
}

// The loopback test topologies (#501's localnet test on ::1) turn the allowance on.
#[test]
#[cfg(not(target_os = "ios"))]
fn a_loopback_endpoint6_is_used_when_a_test_allows_it() {
    let (advert, id) = advert(true, Some(inet("::1", 4434)));
    assert_eq!(
        candidates_with(DUAL_STACK, advert, &id, true).unwrap(),
        vec![direct("[::1]:4434"), peer_relay()]
    );
}
