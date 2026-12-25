// Tests that Engine::on_stun_inconsistent finds and registers with a relay,
// mirroring the behaviour of post_triangle_relay_register.
//
// on_stun_inconsistent must:
//   - send Relay::Listen to the chosen relay and get ListenResponse
//   - call ddb_register_relay
//   - set state to Registered
//   - call notify_listening(true, NatType::Symmetric): STUN servers saw different mapped
//     ports, so the NAT is symmetric and reachable only through the relay (issue #600)

use std::net::SocketAddr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, StartOptions};
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::dtls::{Dtls, HandleMessage, HandlePeerCertificate};
use bingle_core::engine::{Engine, NatType};
use bingle_core::messages::router::Router;
use bingle_core::relay::relay_finder::RelayInfo;

use crate::util::reusable_mock_api::{InnerBingleApi, InnerBingleApiInternal, MockApiBoth};

// ---------------------------------------------------------------------------
// Minimal DTLS stub.
// ---------------------------------------------------------------------------
#[derive(Clone)]
struct NullDtls;

impl Dtls for NullDtls {
    fn start(&self, _mux: Arc<UdpNetworkMux>) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn stop(&self) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn send(&self, _to: &NetworkEndpoint, _data: &[u8]) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn get_handle_message(&self) -> Option<HandleMessage> {
        None
    }
    fn set_handle_message(&self, _handler: Option<HandleMessage>) {}
    fn set_handle_new_session(
        &self,
        _handler: Option<bingle_core::dtls::dtls_trait::HandleNewSession>,
    ) {
    }
    fn with_handle_message(self, _handler: HandleMessage) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_handle_peer_certificate(&self) -> Option<HandlePeerCertificate> {
        None
    }
    fn set_handle_peer_certificate(&self, _handler: Option<HandlePeerCertificate>) {}
    fn set_public_endpoint(
        &self,
        _family: bingle_core::stun::AddrFamily,
        _addr: Option<std::net::SocketAddr>,
    ) {
    }
    fn with_handle_peer_certificate(self, _handler: HandlePeerCertificate) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_ca_cert(&self) -> Option<&[u8]> {
        None
    }
    fn set_ca_cert(&self, _pem: Option<Vec<u8>>) {}
    fn with_ca_cert(self, _pem: Vec<u8>) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_client_cert(&self) -> Option<&[u8]> {
        None
    }
    fn set_client_cert(&self, _pem: Option<Vec<u8>>) {}
    fn with_client_cert(self, _pem: Vec<u8>) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_client_private_key(&self) -> Option<&[u8]> {
        None
    }
    fn set_client_private_key(&self, _pem: Option<Vec<u8>>) {}
    fn with_client_private_key(self, _pem: Vec<u8>) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_server_signing_cert(&self) -> Option<&[u8]> {
        None
    }
    fn set_server_signing_cert(&self, _pem: Option<Vec<u8>>) {}
    fn with_server_signing_cert(self, _pem: Vec<u8>) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn get_server_signing_private_key(&self) -> Option<&[u8]> {
        None
    }
    fn set_server_signing_private_key(&self, _pem: Option<Vec<u8>>) {}
    fn with_server_signing_private_key(self, _pem: Vec<u8>) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn set_app_layer_only_verification(&self, _enabled: bool) {}
    fn with_app_layer_only_verification(self, _enabled: bool) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn set_dangerous_debug(&self, _enabled: bool) {}
    fn with_dangerous_debug(self, _enabled: bool) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn set_null_encryption(&self, _enabled: bool) {}
    fn with_null_encryption(self, _enabled: bool) -> Self
    where
        Self: Sized,
    {
        self
    }
    fn expect_peer_id(&self, _endpoint: &bingle_core::api::bingle_api::NetworkEndpoint, _id: &str) {
    }
    fn get_negotiated_protocol(
        &self,
        _endpoint: &NetworkEndpoint,
    ) -> Option<bingle_core::dtls::dtls13::NegotiatedProtocol> {
        None
    }
    fn get_cipher_suite(&self, _endpoint: &NetworkEndpoint) -> Option<String> {
        None
    }
    fn forget_peers(&self) {}
}

// ---------------------------------------------------------------------------
// Tracking API override — records ddb_register_relay and
// send_message_to_network_with_response (fakes a ListenResponse).
// ---------------------------------------------------------------------------
struct TrackingApi {
    relay_addr: SocketAddr,
    relay_id: String,
    listen_response_count: Arc<AtomicUsize>,
}

impl InnerBingleApi for TrackingApi {
    fn get_my_id(&self) -> Option<String> {
        Some("test_client_id".to_string())
    }

    fn list_all_relays(&self, _include_self: bool) -> Vec<RelayInfo> {
        vec![crate::util::test_util::signed_non_root_relay(
            &self.relay_id,
            self.relay_addr,
        )]
    }

    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        self.listen_response_count.fetch_add(1, Ordering::SeqCst);
        // Return a fake ListenResponse so the relay registration proceeds
        Ok(serde_json::json!({ "type": "ListenResponse" }))
    }
}

struct TrackingInternal {
    register_relay_count: Arc<AtomicUsize>,
    notify_listening_true_count: Arc<AtomicUsize>,
    registered_state_set: Arc<AtomicBool>,
    set_state_values: Arc<Mutex<Vec<bingle_core::engine::EngineState>>>,
    reported_nat: Arc<Mutex<Vec<NatType>>>,
}

impl InnerBingleApiInternal for TrackingInternal {
    fn ddb_register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
    ) -> Result<(), BingleError> {
        self.register_relay_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn set_state(&self, state: bingle_core::engine::EngineState) {
        if state == bingle_core::engine::EngineState::Registered {
            self.registered_state_set.store(true, Ordering::SeqCst);
        }
        if let Ok(mut v) = self.set_state_values.lock() {
            v.push(state);
        }
    }

    fn get_state(&self) -> bingle_core::engine::EngineState {
        bingle_core::engine::EngineState::NATRestricted
    }

    fn notify_listening(&self, listening: bool, nat_type: NatType) {
        if listening {
            self.notify_listening_true_count
                .fetch_add(1, Ordering::SeqCst);
            if let Ok(mut v) = self.reported_nat.lock() {
                v.push(nat_type);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helper: build a test engine wired with a fake relay finder.
// ---------------------------------------------------------------------------
struct TestEngine {
    eng: Engine,
    // To pass to test_register_with_relay_direct.
    relay_info: RelayInfo,
    register_relay_count: Arc<AtomicUsize>,
    listen_response_count: Arc<AtomicUsize>,
    notify_listening_true_count: Arc<AtomicUsize>,
    registered_state_set: Arc<AtomicBool>,
    // NAT types reported with notify_listening(true).
    reported_nat: Arc<Mutex<Vec<NatType>>>,
}

fn build_engine_with_relay(relay_addr: SocketAddr, relay_id: &str) -> TestEngine {
    let register_relay_count = Arc::new(AtomicUsize::new(0));
    let listen_response_count = Arc::new(AtomicUsize::new(0));
    let notify_listening_true_count = Arc::new(AtomicUsize::new(0));
    let registered_state_set = Arc::new(AtomicBool::new(false));
    let reported_nat = Arc::new(Mutex::new(Vec::new()));

    let inner_api = Arc::new(TrackingApi {
        relay_addr,
        relay_id: relay_id.to_string(),
        listen_response_count: listen_response_count.clone(),
    });

    let inner_internal = Arc::new(TrackingInternal {
        register_relay_count: register_relay_count.clone(),
        notify_listening_true_count: notify_listening_true_count.clone(),
        registered_state_set: registered_state_set.clone(),
        set_state_values: Arc::new(Mutex::new(Vec::new())),
        reported_nat: reported_nat.clone(),
    });

    let mock_api = MockApiBoth::new_with_both_overrides(inner_api, inner_internal);
    let api_weak = crate::util::reusable_mock_api::to_weak_api_both(mock_api.clone());

    let eng = Engine::new_with_dtls(
        &StartOptions::new("test_inconsistent".into()),
        api_weak.clone(),
        Box::new(NullDtls),
    );
    let router = Arc::new(Router::new(api_weak));
    eng.set_router(router);

    // Store a copy of relay_info for later use (no relay finder needed — test uses direct override)
    let relay_info = crate::util::test_util::signed_non_root_relay(relay_id, relay_addr);
    // (relay_info stored for caller's use)

    TestEngine {
        eng,
        relay_info,
        register_relay_count,
        listen_response_count,
        notify_listening_true_count,
        registered_state_set,
        reported_nat,
    }
}

// ---------------------------------------------------------------------------
// Test: on_stun_inconsistent must register with relay (currently FAILS).
// ---------------------------------------------------------------------------
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn on_stun_inconsistent_registers_with_relay() {
    let relay_addr: SocketAddr = "127.0.0.1:19999".parse().unwrap();
    let relay_id = "test_relay_id";

    let TestEngine {
        eng,
        relay_info,
        register_relay_count,
        listen_response_count,
        notify_listening_true_count,
        registered_state_set,
        ..
    } = build_engine_with_relay(relay_addr, relay_id);

    eng.test_register_with_relay_direct(relay_info);

    assert!(
        listen_response_count.load(Ordering::SeqCst) >= 1,
        "on_stun_inconsistent must send Relay::Listen to the relay (listen_response_count={})",
        listen_response_count.load(Ordering::SeqCst)
    );
    assert!(
        register_relay_count.load(Ordering::SeqCst) >= 1,
        "on_stun_inconsistent must call ddb_register_relay (count={})",
        register_relay_count.load(Ordering::SeqCst)
    );
    assert!(
        registered_state_set.load(Ordering::SeqCst),
        "on_stun_inconsistent must set state to Registered after relay registration"
    );
    assert!(
        notify_listening_true_count.load(Ordering::SeqCst) >= 1,
        "on_stun_inconsistent must call notify_listening(true) after relay registration (count={})",
        notify_listening_true_count.load(Ordering::SeqCst)
    );
}

// An Inconsistent client is behind a symmetric NAT: once registered with a relay, it reports
// Symmetric, not Restricted, and keeps Symmetric when it re-registers (issue #600).
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn stun_inconsistent_reports_symmetric() {
    let relay_addr: SocketAddr = "127.0.0.1:19998".parse().unwrap();
    let TestEngine {
        eng,
        relay_info,
        registered_state_set,
        reported_nat,
        ..
    } = build_engine_with_relay(relay_addr, "test_relay_id");

    eng.test_stun_inconsistent_with_relay(relay_info.clone());

    assert!(registered_state_set.load(Ordering::SeqCst));
    assert_eq!(eng.nat_type(), NatType::Symmetric);
    assert_eq!(*reported_nat.lock().unwrap(), vec![NatType::Symmetric]);

    eng.test_register_with_relay_direct(relay_info);
    assert_eq!(
        *reported_nat.lock().unwrap(),
        vec![NatType::Symmetric, NatType::Symmetric]
    );
}

// A Consistent result after a symmetric NAT (the device moved networks) forgets Symmetric, so
// the triangle test classifies the new network afresh.
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn stun_consistent_after_symmetric_forgets_it() {
    let relay_addr: SocketAddr = "127.0.0.1:19997".parse().unwrap();
    let TestEngine {
        eng, relay_info, ..
    } = build_engine_with_relay(relay_addr, "test_relay_id");
    eng.test_stun_inconsistent_with_relay(relay_info);
    assert_eq!(eng.nat_type(), NatType::Symmetric);

    eng.test_stun_consistent_process_with_addr("203.0.113.7:40000".parse().unwrap());

    assert_ne!(eng.nat_type(), NatType::Symmetric);
}

// A relay registered with directly (not from an Inconsistent result) still reports Restricted.
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn register_with_relay_reports_restricted_otherwise() {
    let relay_addr: SocketAddr = "127.0.0.1:19996".parse().unwrap();
    let TestEngine {
        eng,
        relay_info,
        reported_nat,
        ..
    } = build_engine_with_relay(relay_addr, "test_relay_id");

    eng.test_register_with_relay_direct(relay_info);

    assert_eq!(*reported_nat.lock().unwrap(), vec![NatType::Restricted]);
}

// Symmetric describes the IPv4 NAT. IPv6 has its own state (NatTypeV6, #498), so an IPv6 STUN
// result must not clear it: a Consistent IPv6 address on a symmetric IPv4 NAT is normal.
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_stun_consistent_keeps_symmetric() {
    let relay_addr: SocketAddr = "127.0.0.1:19995".parse().unwrap();
    let TestEngine {
        eng, relay_info, ..
    } = build_engine_with_relay(relay_addr, "test_relay_id");
    eng.test_stun_inconsistent_with_relay(relay_info);
    assert_eq!(eng.nat_type(), NatType::Symmetric);

    eng.test_stun_consistent_process_with_addr("[2001:db8::5]:40000".parse().unwrap());

    assert_eq!(eng.nat_type(), NatType::Symmetric);
}

// An Inconsistent IPv6 result leaves the IPv4 NAT type alone and registers with no relay.
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_stun_inconsistent_does_not_report_symmetric() {
    let relay_addr: SocketAddr = "127.0.0.1:19994".parse().unwrap();
    let TestEngine {
        eng,
        listen_response_count,
        reported_nat,
        ..
    } = build_engine_with_relay(relay_addr, "test_relay_id");

    eng.test_stun_v6_process(bingle_core::stun::StunState::Inconsistent, None);

    assert_eq!(eng.nat_type(), NatType::Unknown);
    assert!(reported_nat.lock().unwrap().is_empty());
    assert_eq!(listen_response_count.load(Ordering::SeqCst), 0);
}
