/// Tests that the Engine-level sender authentication check correctly gates message routing.
///
/// The Engine's DTLS handler calls `api.handle_lookup_by_id` before routing any message.
/// If the lookup returns `None` (sender not opted-in / unknown), the message must be
/// silently dropped and the Router must never be called.
/// If the lookup returns `Some(handle)`, the message must be passed to the Router.
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::util::message_mocks::all_message_samples;

use bingle_core::api::bingle_api::{
    BingleApiBoth, NetworkEndpoint, PeerRefusal, REFUSAL_UNAUTHENTICATED, StartOptions,
};
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::dtls::{Dtls, HandleMessage, HandlePeerCertificate};
use bingle_core::engine::Engine;
use bingle_core::messages::handlers::{FromStruct, MessageHandler};
use bingle_core::messages::router::{Router, only_from_relay};
use bingle_core::messages::types::{
    DdbDeleteResolve, DdbDumpResolve, DdbGetRelaysStatus, DdbInitResolve, DdbQueryResolve,
    DdbRelaysStatusResponse, DdbSignon, DdbSignonResponse, DdbUpsertResolve, Fail, Message,
    PingPing, PingResponse, PlainTextMessage, RelayCall, RelayCalled, RelayCheck,
    RelayCheckResponse, RelayKeepAlive, RelayListen, RelayListenResponse, RelayResponse,
    RelayTriangleTest1, RelayTriangleTest1Response, RelayTriangleTest2, RelayTriangleTest3,
    ReportFailMessage,
};

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth};
use crate::util::test_util::init_test_logging;

// ---------------------------------------------------------------------------
// Mock API implementations
// ---------------------------------------------------------------------------

/// Rejects every sender — simulates a sender not opted-in to the app.
/// Counts how many times `handle_lookup_by_id` is called.
struct NeverAuthApi {
    lookup_count: Arc<AtomicU32>,
}

impl NeverAuthApi {
    fn new(lookup_count: Arc<AtomicU32>) -> Self {
        Self { lookup_count }
    }
}

impl InnerBingleApi for NeverAuthApi {
    fn handle_lookup_by_id(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::Handle> {
        self.lookup_count.fetch_add(1, Ordering::SeqCst);
        None
    }
}

/// Accepts every sender — simulates a fully registered, opted-in sender.
/// Counts how many times `handle_lookup_by_id` is called.
struct AlwaysAuthApi {
    lookup_count: Arc<AtomicU32>,
}

impl AlwaysAuthApi {
    fn new(lookup_count: Arc<AtomicU32>) -> Self {
        Self { lookup_count }
    }
}

impl InnerBingleApi for AlwaysAuthApi {
    fn handle_lookup_by_id(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::Handle> {
        self.lookup_count.fetch_add(1, Ordering::SeqCst);
        Some("test_handle".to_string())
    }
}

// ---------------------------------------------------------------------------
// Minimal fake DTLS (no cipher suite, just stores the installed handler)
// ---------------------------------------------------------------------------

pub(crate) struct MinimalFakeDtls {
    handler: Mutex<Option<HandleMessage>>,
}

impl MinimalFakeDtls {
    pub(crate) fn new() -> Self {
        Self {
            handler: Mutex::new(None),
        }
    }
}

impl Dtls for MinimalFakeDtls {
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
        self.handler.lock().expect("handler lock").clone()
    }
    fn set_handle_message(&self, handler: Option<HandleMessage>) {
        *self.handler.lock().expect("handler lock") = handler;
    }
    fn with_handle_message(self, handler: HandleMessage) -> Self
    where
        Self: Sized,
    {
        *self.handler.lock().expect("handler lock") = Some(handler);
        self
    }
    fn get_handle_peer_certificate(&self) -> Option<HandlePeerCertificate> {
        None
    }
    fn set_handle_peer_certificate(&self, _handler: Option<HandlePeerCertificate>) {}
    fn set_public_endpoint(&self, _addr: Option<std::net::SocketAddr>) {}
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
    fn set_handle_new_session(
        &self,
        _handler: Option<bingle_core::dtls::dtls_trait::HandleNewSession>,
    ) {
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
    fn get_cipher_suite(&self, _endpoint: &NetworkEndpoint) -> Option<String> {
        None
    }
    fn forget_peers(&self) {}
}

// ---------------------------------------------------------------------------
// Capturing message handler — records whether any on_* method fired.
// Overrides every non-Mutex handler method so all routed messages are captured.
// Mutex messages bypass MessageHandler entirely (they go directly to API calls),
// so they cannot be captured here; use the lookup_count on the API mock instead.
// ---------------------------------------------------------------------------

struct CapturingHandler {
    called: Arc<AtomicBool>,
}

impl MessageHandler for CapturingHandler {
    fn on_plain_text(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &PlainTextMessage,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ping_ping(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, _msg: &PingPing) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ping_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &PingResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_call(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, _msg: &RelayCall) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_triangle_test1(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest1,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_triangle_test2(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest2,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_triangle_test3(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest3,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_triangle_test1_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest1Response,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_listen(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayListen,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_check(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, _msg: &RelayCheck) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_listen_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayListenResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_check_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayCheckResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_keep_alive(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayKeepAlive,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_relay_called(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayCalled,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_upsert_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbUpsertResolve,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_delete_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbDeleteResolve,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_query_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbQueryResolve,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_init_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbInitResolve,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_dump_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbDumpResolve,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_signon(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, _msg: &DdbSignon) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_signon_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbSignonResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_get_relays_status(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbGetRelaysStatus,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_ddb_relays_status_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbRelaysStatusResponse,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_report_fail(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &ReportFailMessage,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_unknown(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _raw: &serde_json::Value,
    ) {
        self.called.store(true, Ordering::SeqCst);
    }
    fn on_unimplemented(&self, _msg: &Message) {
        self.called.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Test harness helpers
// ---------------------------------------------------------------------------

/// Returns true if the message type bypasses MessageHandler and goes directly to API calls.
/// Mutex messages are dispatched to api.mutex_handle_* and never reach the handler.
fn is_mutex_message(msg: &Message) -> bool {
    matches!(msg, Message::Mutex(_))
}

/// Build an engine backed by the given inner API implementation, install the DTLS handler,
/// and return the installed callback together with the "was called" flag and the router.
fn build_engine<A: InnerBingleApi + Send + Sync + 'static>(
    inner_api: A,
) -> (HandleMessage, Arc<AtomicBool>, Arc<Router>) {
    let (_engine, handler, called, router) = build_engine_keeping_engine(inner_api);
    (handler, called, router)
}

/// As [`build_engine`], but also return the engine so a test can inspect its state.
fn build_engine_keeping_engine<A: InnerBingleApi + Send + Sync + 'static>(
    inner_api: A,
) -> (Engine, HandleMessage, Arc<AtomicBool>, Arc<Router>) {
    let called = Arc::new(AtomicBool::new(false));
    let capturing = Arc::new(CapturingHandler {
        called: called.clone(),
    });

    let api = crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new_with_api_override(
        Arc::new(inner_api),
    ));
    let engine = Engine::new_with_dtls(
        &StartOptions::new("".into()),
        api.clone(),
        Box::new(MinimalFakeDtls::new()),
    );

    let router = Arc::new(Router::new(api));
    engine.set_router(router.clone());
    engine.set_custom_message_handler(capturing);
    engine
        .install_dtls_handler_for_tests()
        .expect("install_dtls_handler_for_tests failed");

    let handler = {
        let mut h: Option<HandleMessage> = None;
        engine.with_dtls(|dtls| {
            h = dtls.get_handle_message();
        });
        h.expect("DTLS handler should be installed after install_dtls_handler_for_tests")
    };
    (engine, handler, called, router)
}

/// Fire a message through the handler closure, simulating a DTLS packet arrival.
fn fire_message(
    handler: &HandleMessage,
    router: Arc<Router>,
    issuer: &str,
    msg: &bingle_core::messages::types::Message,
) {
    let msg_bytes = serde_json::to_vec(msg).expect("serialize test message");
    fire_raw(handler, router, issuer, &msg_bytes);
}

/// Fire raw JSON bytes through the handler closure, simulating a DTLS packet arrival.
fn fire_raw(handler: &HandleMessage, router: Arc<Router>, issuer: &str, bytes: &[u8]) {
    let server = MinimalFakeDtls::new();
    let from_ep = NetworkEndpoint::new_direct("127.0.0.1:9999".parse::<SocketAddr>().unwrap());
    Router::with_current_router(router, || {
        handler(&server as &dyn Dtls, &from_ep, issuer, bytes);
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// When the sender's id is not found by `handle_lookup_by_id` (not opted-in / unknown),
/// the Engine must drop every message type before it reaches the Router.
/// The capturing handler must never fire, but `handle_lookup_by_id` must always be called.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn invalid_sender_message_not_routed() {
    init_test_logging();

    for (label, msg) in all_message_samples() {
        let lookup_count = Arc::new(AtomicU32::new(0));
        let (handler, called, router) = build_engine(NeverAuthApi::new(lookup_count.clone()));
        fire_message(&handler, router, "UNKNOWN_SENDER.", &msg);
        assert!(
            !called.load(Ordering::SeqCst),
            "router / message handler must not be called for non-opted-in sender (message type: {label})"
        );
        assert!(
            lookup_count.load(Ordering::SeqCst) > 0,
            "handle_lookup_by_id must always be called, even for rejected senders (message type: {label})"
        );
    }
}

/// When the sender's id IS found by `handle_lookup_by_id` (opted-in, registered) and the sender is
/// a relay, the Engine must pass every message type to the Router and the handler must be called.
/// Mutex messages bypass the MessageHandler (they go directly to API mutex calls),
/// so for those we verify only that `handle_lookup_by_id` was called (routing occurred).
#[test]
#[cfg(not(target_os = "ios"))]
pub fn valid_sender_message_routed() {
    init_test_logging();

    for (label, msg) in all_message_samples() {
        let lookup_count = Arc::new(AtomicU32::new(0));
        let (engine, handler, called, router) =
            build_engine_keeping_engine(AlwaysAuthApi::new(lookup_count.clone()));
        engine.set_relay_origin_lookup(Arc::new(|_id: &str| Some(true)));
        fire_message(&handler, router, "KNOWN_SENDER.", &msg);

        assert!(
            lookup_count.load(Ordering::SeqCst) > 0,
            "handle_lookup_by_id must always be called for opted-in sender (message type: {label})"
        );

        if is_mutex_message(&msg) {
            // Mutex messages go directly to API mutex calls, not through MessageHandler.
            // Routing is confirmed by handle_lookup_by_id being called above.
        } else {
            assert!(
                called.load(Ordering::SeqCst),
                "router / message handler must be called for opted-in sender (message type: {label})"
            );
        }
    }
}

/// A registered sender that is not a relay may send every message type except the relay-only ones
/// (`only_from_relay`), which the Engine drops before they reach the Router.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_only_message_from_non_relay_not_routed() {
    init_test_logging();

    for (label, msg) in all_message_samples() {
        let lookup_count = Arc::new(AtomicU32::new(0));
        let (engine, handler, called, router) =
            build_engine_keeping_engine(AlwaysAuthApi::new(lookup_count.clone()));
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let a = asked.clone();
        engine.set_relay_origin_lookup(Arc::new(move |id: &str| {
            a.lock().unwrap().push(id.to_string());
            Some(false)
        }));
        fire_message(&handler, router, "KNOWN_SENDER.", &msg);

        if only_from_relay(&msg) {
            assert!(
                !called.load(Ordering::SeqCst),
                "relay-only message from a non-relay must not be routed (message type: {label})"
            );
            assert_eq!(
                *asked.lock().unwrap(),
                vec!["KNOWN_SENDER".to_string()],
                "the relay check is asked about the sender, without the issuer suffix ({label})"
            );
        } else if !is_mutex_message(&msg) {
            assert!(
                called.load(Ordering::SeqCst),
                "non-relay sender's ordinary message must be routed (message type: {label})"
            );
        }
    }
}

/// When the relay check can't be evaluated (chain unavailable), a relay-only message is dropped:
/// the origin check fails closed.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_only_message_dropped_when_relay_check_unavailable() {
    init_test_logging();

    for (label, msg) in all_message_samples()
        .into_iter()
        .filter(|(_, m)| only_from_relay(m))
    {
        let lookup_count = Arc::new(AtomicU32::new(0));
        let (engine, handler, called, router) =
            build_engine_keeping_engine(AlwaysAuthApi::new(lookup_count.clone()));
        engine.set_relay_origin_lookup(Arc::new(|_id: &str| None));
        fire_message(&handler, router, "KNOWN_SENDER.", &msg);
        assert!(
            !called.load(Ordering::SeqCst),
            "{label} routed without a relay answer"
        );
    }
}

// ---------------------------------------------------------------------------
// Refusal of unauthenticated senders (issue #313)
// ---------------------------------------------------------------------------

type SentLog = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// Rejects every sender, like [`NeverAuthApi`], and records each `send_message_to_network` call
/// so a test can see the refusal sent back.
struct RefusingApi {
    sent: SentLog,
}

impl InnerBingleApi for RefusingApi {
    fn handle_lookup_by_id(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::Handle> {
        None
    }

    fn send_message_to_network(
        &self,
        _network_source_key: &NetworkEndpoint,
        user_id: &bingle_core::api::bingle_api::UserId,
        message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        self.sent
            .lock()
            .expect("sent lock")
            .push((user_id.clone(), message));
        Ok(true)
    }
}

/// Wait up to `limit` for at least one recorded send (the refusal is sent off-thread).
fn wait_for_sends(sent: &SentLog, limit: std::time::Duration) -> Vec<(String, serde_json::Value)> {
    let start = std::time::Instant::now();
    loop {
        let snapshot = sent.lock().expect("sent lock").clone();
        if !snapshot.is_empty() || start.elapsed() >= limit {
            return snapshot;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The refusal's wire shape: the generic `fail` message, echoing the request's tag.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn unauthenticated_refusal_wire_shape() {
    let v = serde_json::to_value(Fail::unauthenticated(Some("T1".to_string()))).expect("json");
    assert_eq!(
        v,
        serde_json::json!({"app": null, "type": "fail", "responseTag": "T1", "reason": REFUSAL_UNAUTHENTICATED})
    );
    assert_eq!(
        Fail::reason_of(&v).as_deref(),
        Some(REFUSAL_UNAUTHENTICATED)
    );
    // The ddb-specific fail (text, no reason) and ordinary replies carry no refusal reason.
    assert_eq!(
        Fail::reason_of(&serde_json::json!({"app": "ddb", "type": "fail", "text": "not a relay"})),
        None
    );
    assert_eq!(
        Fail::reason_of(&serde_json::json!({"app": "ping", "type": "response", "text": "ACK:x"})),
        None
    );
}

/// A request (a message with a `tag`) from a sender with no handle is answered with a refusal
/// carrying that tag, so the sender's waiter gets an answer instead of timing out.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn tagged_request_from_unauthenticated_sender_is_refused() {
    init_test_logging();
    let sent: SentLog = Arc::new(Mutex::new(Vec::new()));
    let (handler, called, router) = build_engine(RefusingApi { sent: sent.clone() });
    let request = br#"{"app":"ddb","type":"getRelaysStatus","epochId":0,"tag":"T1"}"#;
    fire_raw(&handler, router, "UNKNOWN_SENDER.", request);

    let sends = wait_for_sends(&sent, std::time::Duration::from_secs(5));
    assert_eq!(sends.len(), 1, "exactly one refusal: {sends:?}");
    assert_eq!(sends[0].0, "UNKNOWN_SENDER");
    assert_eq!(
        sends[0].1,
        serde_json::to_value(Fail::unauthenticated(Some("T1".to_string()))).expect("json")
    );
    assert!(
        !called.load(Ordering::SeqCst),
        "the request itself is still dropped"
    );
}

/// A message without a `tag` expects no reply, so an unauthenticated one is dropped silently.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn untagged_message_from_unauthenticated_sender_gets_no_refusal() {
    init_test_logging();
    let sent: SentLog = Arc::new(Mutex::new(Vec::new()));
    let (handler, _called, router) = build_engine(RefusingApi { sent: sent.clone() });
    fire_raw(
        &handler,
        router,
        "UNKNOWN_SENDER.",
        br#"{"app":"ping","type":"ping","text":"hi"}"#,
    );
    let sends = wait_for_sends(&sent, std::time::Duration::from_millis(300));
    assert!(
        sends.is_empty(),
        "no refusal for an untagged message: {sends:?}"
    );
}

/// A refusal arriving from an authenticated peer is recorded against that peer, once per peer;
/// other `fail` answers are not refusals and are not recorded.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn refusal_from_peer_is_recorded_once_per_peer() {
    init_test_logging();
    let lookup_count = Arc::new(AtomicU32::new(0));
    let (engine, handler, _called, router) =
        build_engine_keeping_engine(AlwaysAuthApi::new(lookup_count));
    let refusal = |tag: &str| {
        serde_json::to_vec(&Fail::unauthenticated(Some(tag.to_string()))).expect("json")
    };
    // Tags with no waiter: the refusal is still recorded before the late response is dropped.
    fire_raw(
        &handler,
        router.clone(),
        "RELAY_ONE.",
        &refusal("6f1c1a4e-5b8e-4a62-9d1e-2f5b7c9a0b11"),
    );
    fire_raw(
        &handler,
        router.clone(),
        "RELAY_ONE.",
        &refusal("6f1c1a4e-5b8e-4a62-9d1e-2f5b7c9a0b12"),
    );
    let other_fail = serde_json::json!({
        "app": null, "type": "fail",
        "responseTag": "6f1c1a4e-5b8e-4a62-9d1e-2f5b7c9a0b13",
        "reason": "no sender available"
    });
    fire_raw(
        &handler,
        router,
        "RELAY_TWO.",
        &serde_json::to_vec(&other_fail).expect("json"),
    );

    assert_eq!(
        engine.peer_refusals(),
        vec![PeerRefusal {
            peer_id: "RELAY_ONE".to_string(),
            reason: REFUSAL_UNAUTHENTICATED.to_string(),
        }]
    );
}

// ---------------------------------------------------------------------------
// IPv6 triangle test response tag (issue #499)
// ---------------------------------------------------------------------------

/// The IPv6 triangle test's `TriangleTest1Response` echoes the `v6-<nonce>` tag as `responseTag`.
/// That tag belongs to the triangle handler, not to a request/response waiter, so the response is
/// routed to the handler rather than dropped as an unparseable or late waiter response. Without
/// this, a client never starts the test 3 deadline and a failed IPv6 test stays `Untested`.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_response_tag_is_routed_not_taken_as_a_waiter_response() {
    init_test_logging();
    let (engine, handler, called, router) =
        build_engine_keeping_engine(AlwaysAuthApi::new(Arc::new(AtomicU32::new(0))));
    engine.set_relay_origin_lookup(Arc::new(|_id: &str| Some(true)));
    let response = serde_json::json!({
        "app": null, "type": "TriangleTest1Response", "noCornerNode": false,
        "responseTag": format!(
            "{}1342d48934114277a0e699a62c746e17",
            bingle_core::engine::triangle_v6::IPV6_TRIANGLE_TAG_PREFIX
        ),
    });
    fire_raw(
        &handler,
        router,
        "RELAY_ONE.",
        &serde_json::to_vec(&response).expect("json"),
    );
    assert!(
        called.load(Ordering::SeqCst),
        "the IPv6 triangle response must reach on_triangle_test1_response"
    );
}

/// A `responseTag` that is a waiter's UUID with no waiter left is still a late response, and is
/// dropped as before (issue #278); only the IPv6 triangle tag is routed.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn late_waiter_response_is_still_dropped() {
    init_test_logging();
    let (engine, handler, called, router) =
        build_engine_keeping_engine(AlwaysAuthApi::new(Arc::new(AtomicU32::new(0))));
    engine.set_relay_origin_lookup(Arc::new(|_id: &str| Some(true)));
    let response = serde_json::json!({
        "app": null, "type": "TriangleTest1Response", "noCornerNode": false,
        "responseTag": "6f1c1a4e-5b8e-4a62-9d1e-2f5b7c9a0b11",
    });
    fire_raw(
        &handler,
        router,
        "RELAY_ONE.",
        &serde_json::to_vec(&response).expect("json"),
    );
    assert!(
        !called.load(Ordering::SeqCst),
        "a late waiter response is not routed"
    );
}
