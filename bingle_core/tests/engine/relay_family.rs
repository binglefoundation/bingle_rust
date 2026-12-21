// Issue #551, slice 1: relays are addressed by the node's relay family. With the family set to
// IPv6, the Listen, the keep-alive, relay status probes and DDB registration go to the relay's
// IPv6 endpoint, and a relay without one is never chosen. IPv4 (the default) is unchanged.

use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, StartOptions, UserId};
use bingle_core::ddb::{DdbClient, DdbClientImpl};
use bingle_core::engine::{Engine, EngineState, NatType};
use bingle_core::messages::router::Router;
use bingle_core::relay::relay_finder::{AddrFamily, RelayFinder, RelayFinderTrait, RelayInfo};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::relay_keep_alive_engine::NullDtls;
use super::stun_address_change::relays_status_response;
use crate::util::reusable_mock_api::{
    InnerBingleApi, InnerBingleApiInternal, MockApiBoth, to_weak_api_both,
};
use crate::util::test_util::signed_root_relay;

// Valid Algorand addresses, so the DDB client accepts them as relay ids.
pub const RELAY_A: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ";
pub const RELAY_B: &str = "CEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCE";

pub fn v4(port: u16) -> SocketAddr {
    SocketAddr::from(([9, 9, 9, 9], port))
}

pub fn v6(port: u16) -> SocketAddr {
    format!("[2600:1f11:6be:8600::1]:{port}").parse().unwrap()
}

/// A relay with an IPv4 endpoint and, optionally, an IPv6 one.
pub fn relay(id: &str, v4_addr: SocketAddr, v6_addr: Option<SocketAddr>) -> RelayInfo {
    signed_root_relay(id, v4_addr).with_endpoint6(v6_addr)
}

/// Records where every message went, answers as a relay would, and forwards `with_engine` so the
/// relay finder and DDB client read the engine's relay family.
#[derive(Default)]
pub struct Network {
    sends: Mutex<Vec<(String, SocketAddr)>>,
    // Every listening report, with the IPv4 NAT type it carried.
    pub listening: Mutex<Vec<(bool, NatType)>>,
    // Each relay's IPv4 endpoint by id, as its status response reports it.
    relays_v4: Mutex<Vec<(String, SocketAddr)>>,
    engine: OnceLock<Arc<Engine>>,
    // When set, a relay message to an IPv4 address is first written through this socket, as the
    // DTLS layer would write it, and fails as that write fails (issue #624). IPv6 relay messages
    // are answered without a write: the test relays' IPv6 addresses aren't on this host.
    ipv4_socket: OnceLock<Arc<bingle_core::dtls::UdpNetworkMux>>,
    // While set, every relay refuses a Listen, as when no relay can be reached (issue #657).
    pub refuse_listen: std::sync::atomic::AtomicBool,
    // Other relays every status response lists after the asked relay, by id and IPv4 endpoint, as
    // a relay's DDB knows relays the client hasn't discovered (issue #723).
    pub other_status_rows: Mutex<Vec<(String, SocketAddr)>>,
}

impl Network {
    pub fn sent(&self, ty: &str) -> Vec<SocketAddr> {
        self.sends
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == ty)
            .map(|(_, a)| *a)
            .collect()
    }

    /// Report `addr` as relay `id`'s endpoint in status responses, wherever they are asked for.
    /// Without it, a relay reports the address it was asked at, so a status asked over IPv6
    /// would list its IPv6 address, which a real relay never does.
    pub fn report_relay_v4(&self, id: &str, addr: SocketAddr) {
        self.relays_v4.lock().unwrap().push((id.to_string(), addr));
    }

    /// Write IPv4 relay messages through `socket` from now on.
    pub fn send_ipv4_through(&self, socket: Arc<bingle_core::dtls::UdpNetworkMux>) {
        if self.ipv4_socket.set(socket).is_err() {
            panic!("IPv4 socket already set");
        }
    }
}

struct NetworkApi(Arc<Network>);

impl InnerBingleApi for NetworkApi {
    fn get_my_id(&self) -> Option<String> {
        Some("test_client_id".to_string())
    }

    /// Records a one-way message, such as a relay keep-alive, and reports it sent (issue #601).
    fn send_message_to_network(
        &self,
        nsk: &NetworkEndpoint,
        _user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        let addr = nsk.inet_socket_address().expect("direct endpoint");
        let ty = message
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        self.0.sends.lock().unwrap().push((ty, addr));
        Ok(true)
    }

    fn send_message_to_network_with_response(
        &self,
        nsk: &NetworkEndpoint,
        user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        let addr = nsk.inet_socket_address().expect("direct endpoint");
        let ty = message
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        self.0.sends.lock().unwrap().push((ty.clone(), addr));
        if let Some(socket) = self.0.ipv4_socket.get()
            && addr.is_ipv4()
        {
            use bingle_core::dtls::NetworkMux;
            socket
                .write(nsk, ty.as_bytes())
                .map_err(|e| BingleError::Send {
                    kind: bingle_core::api::bingle_api::SendFailureKind::PeerUnreachable,
                    detail: e,
                })?;
        }
        match ty.as_str() {
            "getRelaysStatus" => {
                let status_addr = self
                    .0
                    .relays_v4
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(id, _)| id == user_id)
                    .map(|(_, a)| *a)
                    .unwrap_or(addr);
                let others = self.0.other_status_rows.lock().unwrap().clone();
                if others.is_empty() {
                    return Ok(relays_status_response(user_id, status_addr));
                }
                let mut rows = vec![(user_id.clone(), status_addr)];
                rows.extend(others);
                Ok(status_response_listing(&rows))
            }
            "Listen"
                if self
                    .0
                    .refuse_listen
                    .load(std::sync::atomic::Ordering::SeqCst) =>
            {
                Err(BingleError::Other("Listen refused".to_string()))
            }
            "Listen" => Ok(serde_json::json!({ "type": "ListenResponse" })),
            "Call" => Ok(serde_json::json!({ "type": "RelayResponse", "channel": 5 })),
            _ => Err(BingleError::Other(format!("{ty} not answered"))),
        }
    }
}

/// A status response listing each relay in `rows` as Available at its IPv4 endpoint.
fn status_response_listing(rows: &[(String, SocketAddr)]) -> serde_json::Value {
    use bingle_core::ddb::InetSocketAddress;
    use bingle_core::engine::RelayState;
    use bingle_core::messages::marshal::to_json_value;
    use bingle_core::messages::types::{DdbMessage, DdbRelaysStatusResponse, Message};
    to_json_value(&Message::Ddb(DdbMessage::RelaysStatusResponse(
        DdbRelaysStatusResponse {
            app: "ddb".to_string(),
            responder_state: RelayState::Available,
            epoch_id: 1,
            tree_order: 1,
            relay_ids: rows.iter().map(|(id, _)| id.clone()).collect(),
            relay_endpoints: Some(
                rows.iter()
                    .map(|(_, addr)| InetSocketAddress::from(*addr))
                    .collect(),
            ),
            relay_states: vec![RelayState::Available; rows.len()],
            response_tag: None,
            text: None,
            data: None,
        },
    )))
}

struct NetworkInternal(Arc<Network>);

impl InnerBingleApiInternal for NetworkInternal {
    fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
        if let Some(engine) = self.0.engine.get() {
            f(engine);
        }
    }

    fn ddb_register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
    ) -> Result<(), BingleError> {
        Ok(())
    }

    fn set_state(&self, state: EngineState) {
        if let Some(engine) = self.0.engine.get() {
            engine.set_state_internal(state);
        }
    }

    fn get_state(&self) -> EngineState {
        match self.0.engine.get() {
            Some(engine) => engine.state(),
            None => EngineState::StunIdentify,
        }
    }

    fn notify_listening(&self, listening: bool, nat_type: NatType) {
        self.0.listening.lock().unwrap().push((listening, nat_type));
    }
}

/// An engine over the recording network, reaching relays over `family`.
pub fn build(
    family: AddrFamily,
) -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
) {
    build_with(
        family,
        &StartOptions::new("test_relay_family".into()),
        |_| {},
    )
}

/// As [`build`], with `options`, and `configure` run on the engine before it is shared.
pub fn build_with(
    family: AddrFamily,
    options: &StartOptions,
    configure: impl FnOnce(&mut Engine),
) -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
) {
    let network = Arc::new(Network::default());
    let api = to_weak_api_both(MockApiBoth::new_with_both_overrides(
        Arc::new(NetworkApi(network.clone())),
        Arc::new(NetworkInternal(network.clone())),
    ));
    let mut eng = Engine::new_with_dtls(options, api.clone(), Box::new(NullDtls));
    configure(&mut eng);
    eng.set_router(Arc::new(Router::new(api.clone())));
    eng.test_set_relay_keep_alive_interval(Duration::from_secs(3600));
    eng.test_set_relay_family(family);
    if network.engine.set(Arc::new(eng)).is_err() {
        panic!("engine already set");
    }
    (network, api)
}

pub fn engine(network: &Network) -> &Arc<Engine> {
    network.engine.get().expect("engine set by build")
}

#[test]
pub fn address_for_picks_the_family() {
    let both = relay(RELAY_A, v4(7000), Some(v6(7000)));
    assert_eq!(both.address_for(AddrFamily::V4), Some(v4(7000)));
    assert_eq!(both.address_for(AddrFamily::V6), Some(v6(7000)));

    let v4_only = relay(RELAY_A, v4(7000), None);
    assert_eq!(v4_only.address_for(AddrFamily::V4), Some(v4(7000)));
    assert_eq!(v4_only.address_for(AddrFamily::V6), None);

    // A link-local address is not usable, so it doesn't count as an IPv6 endpoint.
    let link_local = relay(RELAY_A, v4(7000), Some("[fe80::1]:7000".parse().unwrap()));
    assert_eq!(link_local.address_for(AddrFamily::V6), None);
}

#[test]
pub fn the_relay_family_is_ipv4_by_default() {
    let network = Arc::new(Network::default());
    let api = to_weak_api_both(MockApiBoth::new_with_both_overrides(
        Arc::new(NetworkApi(network.clone())),
        Arc::new(NetworkInternal(network.clone())),
    ));
    let eng = Engine::new_with_dtls(
        &StartOptions::new("test_relay_family_default".into()),
        api,
        Box::new(NullDtls),
    );
    assert_eq!(eng.relay_family(), AddrFamily::V4);
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_listen_and_keep_alive_go_to_the_relay_ipv6_endpoint() {
    let (network, _api) = build(AddrFamily::V6);
    let eng = engine(&network);

    eng.test_register_with_relay_direct(relay(RELAY_A, v4(7001), Some(v6(7001))));

    assert_eq!(network.sent("Listen"), vec![v6(7001)]);
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_A.to_string(), v6(7001)))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv4_listen_and_keep_alive_go_to_the_relay_ipv4_endpoint() {
    let (network, _api) = build(AddrFamily::V4);
    let eng = engine(&network);

    eng.test_register_with_relay_direct(relay(RELAY_A, v4(7002), Some(v6(7002))));

    assert_eq!(network.sent("Listen"), vec![v4(7002)]);
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_A.to_string(), v4(7002)))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_a_relay_without_an_ipv6_endpoint_is_not_registered_with() {
    let (network, _api) = build(AddrFamily::V6);
    let eng = engine(&network);

    eng.test_register_with_relay_direct(relay(RELAY_A, v4(7003), None));

    assert!(network.sent("Listen").is_empty());
    assert_eq!(eng.relay_keep_alive_target_for_tests(), None);
    eng.stop();
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_relay_selection_probes_ipv6_and_skips_relays_without_it() {
    let (network, api) = build(AddrFamily::V6);
    let only_v4 = relay(RELAY_A, v4(7004), None);
    let dual = relay(RELAY_B, v4(7005), Some(v6(7005)));
    network.relays_v4.lock().unwrap().extend([
        (RELAY_A.to_string(), v4(7004)),
        (RELAY_B.to_string(), v4(7005)),
    ]);
    let roots = vec![only_v4, dual];
    let finder = RelayFinder::new(api, Arc::new(move || roots.clone()));

    let chosen = finder.find_relay("test_client_id").expect("a relay");

    assert_eq!(chosen.id(), RELAY_B);
    assert_eq!(chosen.address_for(AddrFamily::V6), Some(v6(7005)));
    assert_eq!(network.sent("getRelaysStatus"), vec![v6(7005)]);
    engine(&network).stop();
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv4_relay_selection_probes_ipv4() {
    let (network, api) = build(AddrFamily::V4);
    network
        .relays_v4
        .lock()
        .unwrap()
        .push((RELAY_B.to_string(), v4(7006)));
    let roots = vec![relay(RELAY_B, v4(7006), Some(v6(7006)))];
    let finder = RelayFinder::new(api, Arc::new(move || roots.clone()));

    let chosen = finder.find_relay("test_client_id").expect("a relay");

    assert_eq!(chosen.id(), RELAY_B);
    assert_eq!(network.sent("getRelaysStatus"), vec![v4(7006)]);
    engine(&network).stop();
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_ddb_registration_goes_to_the_relay_ipv6_endpoint() {
    let (network, api) = build(AddrFamily::V6);
    network
        .relays_v4
        .lock()
        .unwrap()
        .push((RELAY_B.to_string(), v4(7007)));
    let roots = vec![relay(RELAY_B, v4(7007), Some(v6(7007)))];
    let client = DdbClientImpl::with_discovery(api, Arc::new(move || roots.clone()));

    // The recording network doesn't answer the upsert; only where it went matters here.
    let _ = client.register_relay(RELAY_B.to_string(), None, None);

    assert_eq!(network.sent("upsertResolve"), vec![v6(7007)]);
    engine(&network).stop();
}
