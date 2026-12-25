use crate::api::bingle_api::{BingleApi, BingleApiBoth, BingleApiInternal, BingleError};
use crate::blockchain::algo_bingle::RelayGate;
use crate::ddb::{DdbBackend, UpsertOutcome};
use crate::engine::RelayState;
use crate::messages::types::*;
use crate::relay::relay_finder::RelayFinderTrait;
use std::sync::{Arc, Mutex};
use tracing::{error, warn};

/// Delay before sending TriangleTest1Response when a corner node is available, to allow the
/// triangle test to complete before the initiator processes the response.
pub const TRIANGLE_TEST_1_DELAY: std::time::Duration = std::time::Duration::from_secs(10);

/// Convert a peer-supplied endpoint to a socket address this node can send to, or `None` when it
/// can't be used. Endpoints in relay messages come from the network, so a bad one must never panic
/// the handler. Doesn't log: the caller reports once per message, so a message carrying many bad
/// endpoints can't multiply log volume.
///
/// IPv6 is usable since issue #499 when it is an address a node may advertise (global unicast, or
/// loopback for the test topologies; see `is_advertisable_ipv6`): link-local, unique local,
/// multicast and unspecified addresses are refused. An IPv4-mapped IPv6 endpoint is reduced to
/// IPv4 and used.
pub fn usable_endpoint(endpoint: &InetSocketAddress) -> Option<std::net::SocketAddr> {
    std::net::SocketAddr::try_from(endpoint.clone())
        .ok()
        .filter(|addr| match addr.ip() {
            std::net::IpAddr::V4(_) => true,
            std::net::IpAddr::V6(v6) => crate::ddb::is_advertisable_ipv6(&v6),
        })
}

/// The usable endpoints in `endpoints`, in order, skipping any that `usable_endpoint` rejects.
pub fn usable_endpoints(endpoints: &[InetSocketAddress]) -> Vec<std::net::SocketAddr> {
    endpoints.iter().filter_map(usable_endpoint).collect()
}

/// The corner relay for a triangle test checking `checking`, skipping relays the client has sent
/// to. An IPv6 test needs a corner that advertises a usable `endpoint6` (issue #499), since the
/// corner sends `TriangleTest3` to the IPv6 address; an IPv4 test takes any relay, as before.
pub fn find_triangle_corner(
    finder: &dyn RelayFinderTrait,
    my_id: &str,
    checking: std::net::SocketAddr,
    exclude: &[std::net::SocketAddr],
) -> Result<crate::relay::relay_finder::RelayInfo, String> {
    if checking.is_ipv6() {
        finder.find_ipv6_corner_excluding(my_id, exclude)
    } else {
        finder.find_relay_excluding(my_id, exclude)
    }
}

/// This relay's own usable IPv6 endpoint, from its entry in the discovered root relays (#642).
/// `None` when it isn't listed or has no usable IPv6 endpoint.
fn own_ipv6_endpoint(finder: &dyn RelayFinderTrait, my_id: &str) -> Option<std::net::SocketAddr> {
    let my_id = my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
    finder
        .list_root_relays(my_id, true)
        .into_iter()
        .find(|r| r.id() == my_id)
        .and_then(|r| r.usable_endpoint6())
}

/// Send `TriangleTest3` to `endpoint`, the address of the node `checking_id` being tested, from
/// this node: as the corner relay, or as its own IPv6 corner (#642). `test_tag` is the tag of the
/// test 1 it answers, echoed so the client can tell it is its own (#694).
fn send_triangle_test3(
    api: &Arc<dyn BingleApiBoth>,
    endpoint: std::net::SocketAddr,
    checking_id: &str,
    test_tag: Option<String>,
) {
    use crate::api::bingle_api::NetworkEndpoint;
    let t3 = RelayTriangleTest3 {
        app: None,
        test_tag,
    };
    let out = Message::Relay(RelayMessage::TriangleTest3(t3));
    let json_val = crate::messages::marshal::to_json_value(&out);
    let nsk = NetworkEndpoint::new_direct(endpoint);
    // Convert checking_id (issuer) to raw address by trimming issuer suffix (base32 Algorand address)
    let user_id = checking_id
        .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
        .to_string();
    let ok = api.send_message_to_network(&nsk, &user_id, json_val, None);
    tracing::info!("[handlers] TriangleTest3 -> {} ok={:?}", endpoint, ok);
}

/// Send a TriangleTest1Response to the originator after an optional delay.
/// Called with `delay = TRIANGLE_TEST_1_DELAY` when a corner node was found, or `Duration::ZERO`
/// when no corner node is available (can't validate full NAT config, so respond immediately).
pub fn send_triangle_test1_response(
    api: &Arc<dyn BingleApiBoth>,
    from_nsk: &crate::api::bingle_api::NetworkEndpoint,
    from_user_id: &str,
    response_tag: Option<String>,
    no_corner_node: bool,
    delay: std::time::Duration,
) {
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }
    let resp = Message::Relay(RelayMessage::TriangleTest1Response(
        RelayTriangleTest1Response {
            app: None,
            no_corner_node,
            response_tag,
        },
    ));
    let resp_json = crate::messages::marshal::to_json_value(&resp);
    if from_user_id.is_empty() {
        warn!("[handlers::send_triangle_test1_response] skipping: empty sender id");
    } else {
        let ok = api.send_message_to_network(from_nsk, &from_user_id.to_string(), resp_json, None);
        tracing::info!(
            "[handlers::send_triangle_test1_response] no_corner_node={} sent ok={:?}",
            no_corner_node,
            ok
        );
    }
}

#[derive(Clone)]
pub struct FromStruct {
    pub id: String,
    pub network_source_key: crate::api::bingle_api::NetworkEndpoint,
    pub router: Arc<crate::messages::router::Router>,
    /// Per-call accumulator for outbound responses. Private to this dispatch.
    pub(crate) responses: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl FromStruct {
    pub fn new(
        id: String,
        network_source_key: crate::api::bingle_api::NetworkEndpoint,
        router: Arc<crate::messages::router::Router>,
    ) -> Self {
        Self {
            id,
            network_source_key,
            router,
            responses: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn push_response(&self, json: serde_json::Value) {
        if let Ok(mut g) = self.responses.lock() {
            g.push(json);
        }
    }

    pub fn take_responses(&self) -> Vec<serde_json::Value> {
        self.responses
            .lock()
            .map(|mut g| g.drain(..).collect())
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for FromStruct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FromStruct")
            .field("id", &self.id)
            .field("network_source_key", &self.network_source_key)
            .finish()
    }
}

// Adapter to allow passing the composite API where a plain BingleApi is required (e.g., RelayFinder)
struct BothAsApi {
    inner: Arc<dyn BingleApiBoth>,
}
impl BingleApiInternal for BothAsApi {
    fn with_engine(&self, f: &mut dyn FnMut(&crate::engine::Engine)) {
        self.inner.with_engine(f)
    }
    fn mutex_handle_request(&self, from_id: String, req: MutexRequest) {
        self.inner.mutex_handle_request(from_id, req)
    }
    fn mutex_handle_response(&self, from_id: String, resp: MutexResponse) {
        self.inner.mutex_handle_response(from_id, resp)
    }
    fn mutex_handle_release(&self, from_id: String, rel: MutexRelease) {
        self.inner.mutex_handle_release(from_id, rel)
    }
    fn get_relay_state(&self) -> String {
        self.inner.get_relay_state()
    }
    fn set_state(&self, state: crate::engine::EngineState) {
        self.inner.set_state(state)
    }
    fn get_state(&self) -> crate::engine::EngineState {
        self.inner.get_state()
    }
    fn set_nat_type(&self, nat: crate::engine::NatType) {
        self.inner.set_nat_type(nat)
    }
    fn get_nat_type(&self) -> crate::engine::NatType {
        self.inner.get_nat_type()
    }
    fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
        self.inner.get_last_public_addr4()
    }
    fn ddb_register_ip(
        &self,
        endpoint: std::net::SocketAddr,
        am_relay: bool,
    ) -> Result<(), BingleError> {
        self.inner.ddb_register_ip(endpoint, am_relay)
    }
    fn ddb_register_relay(
        &self,
        relay_id: String,
        relay_sig: Option<String>,
    ) -> Result<(), BingleError> {
        self.inner.ddb_register_relay(relay_id, relay_sig)
    }
    fn update_turn_listener_relay(
        &self,
        relay_id: String,
        relay_addr: std::net::SocketAddr,
    ) -> Result<(), BingleError> {
        self.inner.update_turn_listener_relay(relay_id, relay_addr)
    }
    fn start_relay_keep_alive(&self, relay_id: String, relay_addr: std::net::SocketAddr) {
        self.inner.start_relay_keep_alive(relay_id, relay_addr)
    }
    fn stop_relay_keep_alive(&self) {
        self.inner.stop_relay_keep_alive()
    }
    fn turn_client_handle_listen_response(
        &self,
        relay_addr: std::net::SocketAddr,
        relay_id: String,
    ) {
        self.inner
            .turn_client_handle_listen_response(relay_addr, relay_id)
    }
    fn turn_lookup_addr_by_id(&self, id: String) -> Option<std::net::SocketAddr> {
        self.inner.turn_lookup_addr_by_id(id)
    }
    fn turn_handle_call(
        &self,
        source_id: String,
        dest_id: String,
        source: std::net::SocketAddr,
        dest: std::net::SocketAddr,
    ) -> i32 {
        self.inner
            .turn_handle_call(source_id, dest_id, source, dest)
    }
    fn turn_handle_listen(&self, id: String, source: std::net::SocketAddr) -> bool {
        self.inner.turn_handle_listen(id, source)
    }
    fn turn_handle_called(
        &self,
        source: std::net::SocketAddr,
        dest: std::net::SocketAddr,
        channel: u16,
    ) {
        self.inner.turn_handle_called(source, dest, channel)
    }
    fn notify_listening(&self, listening: bool, nat_type: crate::engine::NatType) {
        self.inner.notify_listening(listening, nat_type)
    }
    fn set_relay_state(&self, state: RelayState) {
        self.inner.set_relay_state(state)
    }
    fn get_peer_ddb_target(&self) -> Option<usize> {
        self.inner.get_peer_ddb_target()
    }
    fn ddb_upsert_record(&self, record: AdvertRecord) {
        self.inner.ddb_upsert_record(record)
    }
    fn relay_mark_suspect(&self, relay_id: &str) -> bool {
        self.inner.relay_mark_suspect(relay_id)
    }
    fn ddb_backend_size(&self) -> usize {
        self.inner.ddb_backend_size()
    }
    fn initialize_relay(&self) {
        self.inner.initialize_relay()
    }
    fn is_relay(&self) -> bool {
        self.inner.is_relay()
    }
    fn signal_signon_complete(&self) {
        self.inner.signal_signon_complete()
    }
    fn reset_signon_complete(&self) {
        self.inner.reset_signon_complete()
    }
    fn ripple_message(
        &self,
        message: serde_json::Value,
        originator_id: String,
        ddb_backend: &dyn DdbBackend,
    ) {
        self.inner
            .ripple_message(message, originator_id, ddb_backend)
    }
}
impl BingleApi for BothAsApi {
    fn debug_print_options(&self) {
        self.inner.debug_print_options()
    }
    fn list_all_relays(&self, include_self: bool) -> Vec<crate::relay::relay_finder::RelayInfo> {
        self.inner.list_all_relays(include_self)
    }
    fn get_my_id(&self) -> Option<String> {
        self.inner.get_my_id()
    }
    fn get_user_id(&self) -> Option<String> {
        self.inner.get_user_id()
    }
    fn get_handle(&self) -> Option<String> {
        self.inner.get_handle()
    }
    fn get_app_id(&self) -> Option<u64> {
        self.inner.get_app_id()
    }
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        self.inner.get_algo_provider_config()
    }
    fn start(&self, options: &crate::api::bingle_api::StartOptions) -> Result<(), BingleError> {
        self.inner.start(options)
    }
    fn stop(&self) {
        self.inner.stop()
    }
    fn network_change(&self) {
        self.inner.network_change()
    }
    fn handle_lookup(
        &self,
        _handle: &crate::api::bingle_api::Handle,
    ) -> Result<Option<crate::api::bingle_api::UserId>, BingleError> {
        self.inner.handle_lookup(_handle)
    }
    fn handle_lookup_partial(
        &self,
        handle: &crate::api::bingle_api::Handle,
    ) -> Result<
        Option<(
            crate::api::bingle_api::UserId,
            crate::api::bingle_api::Handle,
        )>,
        BingleError,
    > {
        self.inner.handle_lookup_partial(handle)
    }
    fn handle_lookup_matches(
        &self,
        prefix: &crate::api::bingle_api::Handle,
        limit: usize,
    ) -> Result<Vec<crate::api::bingle_api::HandleMatch>, BingleError> {
        self.inner.handle_lookup_matches(prefix, limit)
    }
    fn handle_lookup_by_id(
        &self,
        user_id: &crate::api::bingle_api::UserId,
    ) -> Option<crate::api::bingle_api::Handle> {
        self.inner.handle_lookup_by_id(user_id)
    }
    fn send_message_to_id(
        &self,
        user_id: &crate::api::bingle_api::UserId,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.inner.send_message_to_id(user_id, message, progress)
    }
    fn send_message_to_handle(
        &self,
        handle: &crate::api::bingle_api::Handle,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.inner.send_message_to_handle(handle, message, progress)
    }
    fn sent_session_security(
        &self,
        user_id: &crate::api::bingle_api::UserId,
    ) -> Option<crate::api::bingle_api::SessionSecurity> {
        self.inner.sent_session_security(user_id)
    }
    fn send_message_to_network(
        &self,
        nsk: &crate::api::bingle_api::NetworkEndpoint,
        user_id: &crate::api::bingle_api::UserId,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.inner
            .send_message_to_network(nsk, user_id, message, progress)
    }
    fn send_message_to_id_with_response(
        &self,
        user_id: &crate::api::bingle_api::UserId,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        self.inner
            .send_message_to_id_with_response(user_id, message, progress)
    }
    fn send_message_to_handle_with_response(
        &self,
        handle: &crate::api::bingle_api::Handle,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        self.inner
            .send_message_to_handle_with_response(handle, message, progress)
    }
    fn send_message_to_network_with_response(
        &self,
        nsk: &crate::api::bingle_api::NetworkEndpoint,
        user_id: &crate::api::bingle_api::UserId,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        self.inner
            .send_message_to_network_with_response(nsk, user_id, message, progress)
    }
    fn send_message_to_network_with_response_timeout(
        &self,
        nsk: &crate::api::bingle_api::NetworkEndpoint,
        user_id: &crate::api::bingle_api::UserId,
        message: serde_json::Value,
        progress: Option<Arc<crate::api::bingle_api::ProgressCallback>>,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, BingleError> {
        self.inner
            .send_message_to_network_with_response_timeout(nsk, user_id, message, progress, timeout)
    }
    fn set_on_message(&self, _handler: Option<Arc<crate::api::bingle_api::OnMessageHandler>>) {}
    fn set_on_connect(&self, _handler: Option<Arc<crate::api::bingle_api::OnConnectHandler>>) {}
    fn set_on_listening(&self, _handler: Option<Arc<crate::api::bingle_api::OnListeningHandler>>) {}
}

pub trait MessageHandler {
    // Plain text
    fn on_plain_text(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &PlainTextMessage,
    ) {
        // Build JSON for callback
        let json =
            serde_json::to_value(msg).unwrap_or_else(|_| serde_json::json!({"text": msg.text}));
        // Delegate to API on_message via the per-API Router if installed
        if let Some(cb) = from.router.get_on_message() {
            // Normalize sender id: issuer without suffix
            let sender_id = from
                .id
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string();
            // Look up the sender's handle by id via the API. If not found, log an error and abort.
            match api.handle_lookup_by_id(&sender_id) {
                Some(sender_handle) => cb(sender_id, sender_handle, json),
                None => {
                    tracing::error!(
                        "[MessageHandler::on_plain_text] failed to resolve handle for sender id {}",
                        sender_id
                    );
                }
            }
            return;
        }
        // Fallback to logging if no on_message callback is installed
        tracing::warn!(
            "[MessageHandler::on_plain_text] No callback set up {:?}",
            msg
        );
    }

    // Ping messages
    fn on_ping_ping(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &PingPing) {
        tracing::info!("[on_ping_ping] handling ping {:?} from {:?}", msg, from);
        // Reply with PingResponse: app="ping", type="response", verifiedId from API, text="ACK: {text}"
        let sender_opt = from.router.get_sender();
        if sender_opt.is_none() {
            warn!("[handlers::on_ping_ping] No sender available");
            return;
        }
        let sender = sender_opt.unwrap();

        // Obtain our id (verifiedId)
        let my_id = match api.get_my_id() {
            Some(id) => id,
            None => {
                warn!("[handlers::on_ping_ping] get_my_id returned None");
                return;
            }
        };

        // Build response JSON following OpenAPI schema
        let mut json_obj = serde_json::Map::new();
        json_obj.insert(
            "app".to_string(),
            serde_json::Value::String("ping".to_string()),
        );
        json_obj.insert(
            "type".to_string(),
            serde_json::Value::String("response".to_string()),
        );
        json_obj.insert("verifiedId".to_string(), serde_json::Value::String(my_id));
        // Echo the ping's own tag as responseTag
        if let Some(tag) = msg.tag.clone() {
            json_obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
        }
        let ack_text = format!("ACK: {}", msg.text.clone().unwrap_or_default());
        json_obj.insert("text".to_string(), serde_json::Value::String(ack_text));
        let json_val = serde_json::Value::Object(json_obj);

        // Prepare destination (use from.id (issuer) as base32 algorand address without conversion)
        let nsk = from.network_source_key.clone();
        let user_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        tracing::info!(
            "[handlers::on_ping_ping] sending response {:?} to {:?}",
            crate::messages::LogMessage(&json_val),
            nsk
        );
        let ok = sender(&nsk, &user_id, json_val);
        if !ok {
            tracing::warn!("[handlers::on_ping_ping] sender returned false");
        }
    }
    fn on_ping_response(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &PingResponse) {
        if msg.response_tag.is_none() {
            // Build JSON for callback
            let json = serde_json::to_value(msg)
                .unwrap_or_else(|_| serde_json::json!({"verifiedId": msg.verified_id}));
            // Delegate to API on_message via the per-API Router if installed
            if let Some(cb) = from.router.get_on_message() {
                // Normalize sender id: issuer without suffix
                let sender_id = from
                    .id
                    .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                    .to_string();
                // Look up the sender's handle by id via the API. If not found, log and abort.
                match api.handle_lookup_by_id(&sender_id) {
                    Some(sender_handle) => cb(sender_id, sender_handle, json),
                    None => {
                        tracing::error!(
                            "[MessageHandler::on_ping_response] failed to resolve handle for sender id {}",
                            sender_id
                        );
                    }
                }
                return;
            }
        }
        self.on_unimplemented(&Message::Ping(PingMessage::Response(msg.clone())));
    }

    // Relay messages
    fn on_relay_call(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &RelayCall) {
        let router = &from.router;
        if !router.get_am_relay() {
            warn!("[handlers::on_relay_call] Not a relay: ignoring Call");
            return;
        }
        // The caller's address is the source of this Call, not of whichever message arrived last
        // (#682).
        let src = match from.network_source_key.inet_socket_address() {
            Some(a) => a,
            None => {
                warn!("[handlers::on_relay_call] No source address available");
                return;
            }
        };
        // Resolve destination address by id recorded via Listen using internal API
        let called_id_raw = msg
            .called_id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let dest = match api.turn_lookup_addr_by_id(called_id_raw.clone()) {
            Some(a) => a,
            None => {
                warn!(
                    "[handlers::on_relay_call] called id not registered: {}",
                    called_id_raw
                );
                return;
            }
        };
        let source_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let ch = api.turn_handle_call(source_id, called_id_raw.clone(), src, dest);
        if ch < 0 {
            warn!("[handlers::on_relay_call] turn_handle_call failed");
            return;
        }

        // Before setting the response, notify the called node with a RelayCalled message
        if let Some(sender) = router.get_sender() {
            let msg = Message::Relay(RelayMessage::RelayCalled(RelayCalled {
                app: None,
                channel: ch as u16,
            }));
            let json_val = crate::messages::marshal::to_json_value(&msg);
            let nsk = crate::api::bingle_api::NetworkEndpoint::new_direct(dest);
            let ok = sender(&nsk, &called_id_raw, json_val);
            if !ok {
                warn!("[handlers::on_relay_call] sender returned false when sending RelayCalled");
            }
        } else {
            error!("[handlers::on_relay_call] No sender available to notify called node");
        }

        // Build RelayResponse { app: null, channel }
        let mut obj = serde_json::Map::new();
        obj.insert("app".to_string(), serde_json::Value::Null);
        obj.insert(
            "type".to_string(),
            serde_json::Value::String("RelayResponse".to_string()),
        );
        obj.insert(
            "channel".to_string(),
            serde_json::Value::Number(serde_json::Number::from(ch as u64)),
        );
        // Echo the Call's own tag. It is read from the request, not from shared router state, so a
        // message routed while RelayCalled was being sent can't replace or clear it (#675).
        if let Some(tag) = msg.tag.clone() {
            obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
        }
        from.push_response(serde_json::Value::Object(obj));
    }
    fn on_relay_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayResponse,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::RelayResponse(_msg.clone())));
    }
    fn on_triangle_test1(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest1,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::TriangleTest1(_msg.clone())));
    }
    fn on_triangle_test2(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest2,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::TriangleTest2(_msg.clone())));
    }
    fn on_triangle_test3(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest3,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::TriangleTest3(_msg.clone())));
    }
    fn on_triangle_test1_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayTriangleTest1Response,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::TriangleTest1Response(
            _msg.clone(),
        )));
    }
    fn on_relay_listen(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &RelayListen) {
        // Only process on relay nodes
        let router = &from.router;
        if !router.get_am_relay() {
            warn!("[handlers::on_relay_listen] Not a relay: ignoring Listen request");
            return;
        }
        // Test hook: deterministically drop the first N Listens (no response) to exercise the
        // client-side Listen retry. Always false in production.
        if api.test_take_listen_drop() {
            warn!(
                "[handlers::on_relay_listen] test hook: dropping Listen (no response) to force client retry"
            );
            return;
        }
        // The source address of this Listen, from the DTLS/mux layer (#682)
        let src = match from.network_source_key.inet_socket_address() {
            Some(a) => a,
            None => {
                warn!("[handlers::on_relay_listen] No source address available");
                return;
            }
        };
        let source_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let _ok = api.turn_handle_listen(source_id, src);
        // Build and stash a ListenResponse, echoing the Listen's own tag as responseTag
        let mut obj = serde_json::Map::new();
        obj.insert("app".to_string(), serde_json::Value::Null);
        obj.insert(
            "type".to_string(),
            serde_json::Value::String("ListenResponse".to_string()),
        );
        if let Some(tag) = msg.tag.clone() {
            obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
        }
        from.push_response(serde_json::Value::Object(obj));
    }
    fn on_relay_check(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &RelayCheck) {
        // Send CheckResponse with current relay state back to the last sender address using the real Bingle API sender
        let router_opt = Some(from.router.clone());
        let sender_opt = router_opt.as_ref().and_then(|r| r.get_sender());
        if sender_opt.is_none() {
            warn!("[handlers::on_relay_check] No sender available");
            if router_opt.is_some() {
                // Use typed Fail message per OpenAPI instead of building a raw map
                let fail = Fail {
                    app: None,
                    typ: "fail".to_string(),
                    response_tag: msg.tag.clone(),
                    reason: "no sender available".to_string(),
                };
                let json = serde_json::to_value(fail).unwrap_or(serde_json::Value::Null);
                from.push_response(json);
            }
            return;
        }
        let sender = sender_opt.unwrap();
        // Compose JSON manually to include responseTag if present
        let mut json_obj = serde_json::Map::new();
        json_obj.insert("app".to_string(), serde_json::Value::Null);
        json_obj.insert(
            "type".to_string(),
            serde_json::Value::String("CheckResponse".to_string()),
        );
        let state = api.get_relay_state();
        json_obj.insert("state".to_string(), serde_json::Value::String(state));
        if let Some(tag) = msg.tag.clone() {
            json_obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
        }
        let json_val = serde_json::Value::Object(json_obj);
        let nsk = from.network_source_key.clone();
        // Convert from.id (issuer) to raw Algorand address (base32)
        let user_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        tracing::info!(
            "[handlers::on_relay_check] Sending CheckResponse to {}: {}",
            user_id,
            crate::messages::LogMessage(&json_val)
        );
        let _ok = sender(&nsk, &user_id, json_val);
    }
    fn on_relay_listen_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayListenResponse,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::ListenResponse(_msg.clone())));
    }
    fn on_relay_check_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &RelayCheckResponse,
    ) {
        self.on_unimplemented(&Message::Relay(RelayMessage::CheckResponse(_msg.clone())));
    }
    fn on_relay_keep_alive(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        _msg: &RelayKeepAlive,
    ) {
        // Fire-and-forget refresh of the client's TURN listener mapping; no response.
        let router = &from.router;
        if !router.get_am_relay() {
            warn!("[handlers::on_relay_keep_alive] Not a relay: ignoring KeepAlive");
            return;
        }
        let src = match from.network_source_key.inet_socket_address() {
            Some(a) => a,
            None => {
                warn!("[handlers::on_relay_keep_alive] No source address available");
                return;
            }
        };
        let source_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        // Re-registering also picks up a NAT rebind to a new public port.
        let _ok = api.turn_handle_listen(source_id, src);
    }

    // New: RelayCalled handler (client-side) – register TURN mapping via internal API
    fn on_relay_called(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &RelayCalled) {
        // The UDP sender of this message should be the relay address (#682)
        let relay_addr = match from.network_source_key.inet_socket_address() {
            Some(a) => a,
            None => {
                warn!("[handlers::on_relay_called] No relay address available");
                return;
            }
        };
        // On a client, our own address is only the other half of the channel map key. Behind a
        // symmetric NAT (STUN Inconsistent) we have none, and must still take the call, so key
        // it on the relay and channel with an unspecified address of the relay's family
        // (issue #600).
        let my_addr = api.get_last_public_addr4().map(std::net::SocketAddr::V4).unwrap_or_else(|| {
            tracing::info!(
                "[handlers::on_relay_called] no public address (symmetric NAT); registering channel {} from relay {} without one",
                msg.channel,
                relay_addr
            );
            let unspecified: std::net::IpAddr = if relay_addr.is_ipv4() {
                std::net::Ipv4Addr::UNSPECIFIED.into()
            } else {
                std::net::Ipv6Addr::UNSPECIFIED.into()
            };
            std::net::SocketAddr::new(unspecified, 0)
        });
        api.turn_handle_called(relay_addr, my_addr, msg.channel);
    }

    // Mutex messages
    fn on_mutex_request(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &MutexRequest) {
        api.mutex_handle_request(from.id.clone(), msg.clone());
    }
    fn on_mutex_response(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &MutexResponse,
    ) {
        api.mutex_handle_response(from.id.clone(), msg.clone());
    }
    fn on_mutex_release(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &MutexRelease) {
        api.mutex_handle_release(from.id.clone(), msg.clone());
    }

    // DDB messages (default to unimplemented unless overridden)
    fn on_ddb_upsert_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbUpsertResolve,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::UpsertResolve(msg.clone())));
    }
    fn on_ddb_delete_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbDeleteResolve,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::DeleteResolve(msg.clone())));
    }
    fn on_ddb_signoff(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, msg: &DdbSignoff) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::Signoff(msg.clone())));
    }
    fn on_ddb_query_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbQueryResolve,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::QueryResolve(msg.clone())));
    }
    fn on_ddb_init_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbInitResolve,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::InitResolve(msg.clone())));
    }
    fn on_ddb_dump_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbDumpResolve,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::DumpResolve(msg.clone())));
    }
    fn on_ddb_signon(&self, _api: Arc<dyn BingleApiBoth>, _from: &FromStruct, msg: &DdbSignon) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::Signon(msg.clone())));
    }
    fn on_ddb_signon_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbSignonResponse,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::SignonResponse(msg.clone())));
    }
    fn on_ddb_get_relays_status(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbGetRelaysStatus,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::GetRelaysStatus(msg.clone())));
    }
    fn on_ddb_relays_status_response(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &DdbRelaysStatusResponse,
    ) {
        self.on_unimplemented(&Message::Ddb(DdbMessage::RelaysStatusResponse(msg.clone())));
    }

    // ReportFail messages
    fn on_report_fail(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &ReportFailMessage,
    ) {
        self.on_unimplemented(&Message::ReportFail(msg.clone()));
    }

    // Unknown
    fn on_unknown(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, raw: &serde_json::Value) {
        // Delegate to API on_message via the per-API Router if installed
        if let Some(cb) = from.router.get_on_message() {
            // Normalize sender id: issuer without suffix
            let sender_id = from
                .id
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string();
            // Look up the sender's handle by id via the API.
            match api.handle_lookup_by_id(&sender_id) {
                Some(sender_handle) => cb(sender_id, sender_handle, raw.clone()),
                None => {
                    tracing::error!(
                        "[MessageHandler::on_unknown] failed to resolve handle for sender id {}",
                        sender_id
                    );
                }
            }
            return;
        }
        tracing::info!(
            "[UNIMPLEMENTED] Unknown message: {}",
            crate::messages::LogMessage(raw)
        );
    }

    // Default unimplemented handler: prints the message JSON
    fn on_unimplemented(&self, msg: &Message) {
        tracing::warn!("[on_unimplemented] {:?}", msg);
    }
}

pub struct DefaultPrintingHandler;

impl MessageHandler for DefaultPrintingHandler {
    fn on_ddb_get_relays_status(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &DdbGetRelaysStatus,
    ) {
        let msg_tag = msg.tag.clone();
        let router = &from.router;
        // Only relays in Available state may serve getRelaysStatus
        if !router.get_am_relay() {
            let mut obj = serde_json::Map::new();
            obj.insert("app".to_string(), serde_json::Value::String("ddb".into()));
            obj.insert("type".to_string(), serde_json::Value::String("fail".into()));
            if let Some(tag) = msg_tag {
                obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
            }
            obj.insert(
                "text".to_string(),
                serde_json::Value::String("not a relay".into()),
            );
            from.push_response(serde_json::Value::Object(obj));
            return;
        }
        // Consult API for relay state
        let responder_state = match api.get_relay_state().to_ascii_lowercase().as_str() {
            "off" => RelayState::Off,
            "starting" => RelayState::Starting,
            "loading" => RelayState::Loading,
            "loaded" => RelayState::Loaded,
            "available" => RelayState::Available,
            "own" => RelayState::Own,
            _ => RelayState::Off,
        };
        if responder_state != RelayState::Available {
            let mut obj = serde_json::Map::new();
            obj.insert("app".to_string(), serde_json::Value::String("ddb".into()));
            obj.insert("type".to_string(), serde_json::Value::String("fail".into()));
            if let Some(tag) = msg_tag {
                obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
            }
            obj.insert(
                "text".to_string(),
                serde_json::Value::String("relay not available".into()),
            );
            from.push_response(serde_json::Value::Object(obj));
            return;
        }
        // Build DdbEpochInfo from backend snapshot
        if let Some(backend_arc) = router.get_ddb_backend() {
            if let Ok(backend) = backend_arc.lock() {
                let (relay_ids, relay_endpoints) = backend.make_epoch_info();
                let relay_states = vec![responder_state; relay_ids.len()];
                let info = DdbRelaysStatusResponse {
                    app: "ddb".into(),
                    responder_state,
                    epoch_id: msg.epoch_id,
                    tree_order: 2,
                    relay_ids,
                    relay_endpoints,
                    relay_states,
                    response_tag: msg_tag,
                    text: None,
                    data: None,
                };
                let resp = Message::Ddb(DdbMessage::RelaysStatusResponse(info));
                let json = crate::messages::marshal::to_json_value(&resp);
                from.push_response(json);
            } else {
                let mut obj = serde_json::Map::new();
                obj.insert("app".to_string(), serde_json::Value::String("ddb".into()));
                obj.insert("type".to_string(), serde_json::Value::String("fail".into()));
                if let Some(tag) = msg_tag {
                    obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
                }
                obj.insert(
                    "text".to_string(),
                    serde_json::Value::String("ddb backend unavailable".into()),
                );
                from.push_response(serde_json::Value::Object(obj));
            }
        } else {
            let mut obj = serde_json::Map::new();
            obj.insert("app".to_string(), serde_json::Value::String("ddb".into()));
            obj.insert("type".to_string(), serde_json::Value::String("fail".into()));
            if let Some(tag) = msg_tag {
                obj.insert("responseTag".to_string(), serde_json::Value::String(tag));
            }
            obj.insert(
                "text".to_string(),
                serde_json::Value::String("no ddb backend".into()),
            );
            from.push_response(serde_json::Value::Object(obj));
        }
    }

    fn on_ddb_init_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &DdbInitResolve,
    ) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        let sender_opt = router.get_sender();
        if sender_opt.is_none() {
            warn!("[handlers::on_ddb_init_resolve] No sender available");
            return;
        }
        let sender = sender_opt.unwrap();

        // Get backend
        let backend_opt = router.get_ddb_backend();
        if backend_opt.is_none() {
            warn!("[handlers::on_ddb_init_resolve] No DDB backend available");
            return;
        }
        let backend_arc = backend_opt.unwrap();
        let guard = backend_arc.lock();
        if guard.is_err() {
            warn!("[handlers::on_ddb_init_resolve] Backend lock poisoned");
            return;
        }
        let backend = guard.unwrap();

        // Prepare destination from FromStruct
        let nsk = from.network_source_key.clone();
        let user_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();

        // Invoke backend handle_init: snapshot and send InitResponse + DumpResolve per record.
        let response_tag = msg.tag.clone();
        backend.handle_init(&nsk, &user_id, response_tag, &|nsk2, uid2, val| {
            sender(nsk2, &uid2.to_string(), val)
        });
    }

    fn on_ddb_upsert_resolve(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        up: &DdbUpsertResolve,
    ) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        // Validate sender id
        let sender_id = from.id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        if up.record.id != up.start_id {
            return;
        }
        if !up.rippled && up.record.id != sender_id {
            return;
        }
        if up.tag.is_none() {
            tracing::error!(
                "[handlers::on_ddb_upsert_resolve] No responseTag in DdbUpsertResolve {:?}",
                up
            );
            return;
        }
        // Verify the record signature before taking the backend lock or doing any network I/O.
        if !up.record.verify() {
            tracing::warn!(
                "[handlers::on_ddb_upsert_resolve] signature verification failed for record id={}",
                up.record.id
            );
            return;
        }
        // A record that claims relay status must pass the on-chain allow_relay gate, matching the
        // check enforced in Engine::ddb_upsert_record. Done before taking the backend lock so no
        // blockchain network I/O is held under the mutex.
        if up.record.am_relay.unwrap_or(false)
            && crate::blockchain::algo_bingle::check_relay_allowed(
                api.as_ref(),
                &up.record.id,
                "handlers::on_ddb_upsert_resolve",
            ) == RelayGate::Rejected
        {
            return;
        }
        // Upsert to backend. The backend applies the rules on the record's signed date (#434);
        // a record it doesn't store is not rippled on.
        let mut outcome = UpsertOutcome::Stored;
        if let Some(backend) = router.get_ddb_backend() {
            if let Ok(mut b) = backend.lock() {
                tracing::info!(
                    "[handlers::on_ddb_upsert_resolve] Upserting record: {:?}",
                    up.record
                );
                outcome = b.upsert(up.record.clone());
            } else {
                tracing::error!(
                    "[handlers::on_ddb_upsert_resolve] Could not lock DDB backend for upsert"
                );
            }
        } else {
            tracing::error!("[handlers::on_ddb_upsert_resolve] No DDB backend available");
        }

        if !up.rippled {
            // The node gets an answer either way; a refusal says why in `text`.
            let text = match outcome {
                UpsertOutcome::Rejected(reason) => {
                    Some(format!("{}{}", crate::ddb::UPSERT_REJECTED_PREFIX, reason))
                }
                UpsertOutcome::Stored | UpsertOutcome::Unchanged => None,
            };
            let resp = Message::Ddb(DdbMessage::UpdateResponse(DdbUpdateResponse {
                app: "ddb".to_string(),
                response_tag: up.tag.clone(),
                text,
                data: None,
            }));
            from.push_response(crate::messages::marshal::to_json_value(&resp));
        }

        if !up.rippled && outcome.is_stored() {
            let mut rippled_up = up.clone();
            rippled_up.rippled = true;
            let ripple_msg = Message::Ddb(DdbMessage::UpsertResolve(rippled_up));
            let ripple_json = crate::messages::marshal::to_json_value(&ripple_msg);
            if let Some(backend) = router.get_ddb_backend()
                && let Ok(b) = backend.lock()
            {
                api.ripple_message(ripple_json, up.start_id.clone(), &*b);
            }
        }
    }

    fn on_ddb_delete_resolve(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &DdbDeleteResolve,
    ) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        // Validate sender id from transport against message startId
        let sender_id = from.id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        if !msg.rippled && msg.start_id != sender_id {
            tracing::warn!(
                "[handlers::on_ddb_delete_resolve] Unauthorized delete attempt: sender={} target={}",
                sender_id,
                msg.start_id
            );
            return;
        }

        // Delete from backend
        if let Some(backend) = router.get_ddb_backend()
            && let Ok(mut b) = backend.lock()
        {
            // Validate that the existing record matches the sender if not rippled
            // FUTURE: delete messages will also be signed by id
            if let Some(record) = b.lookup(&msg.start_id)
                && !msg.rippled
                && record.id != sender_id
            {
                tracing::warn!(
                    "[handlers::on_ddb_delete_resolve] Record ID mismatch for delete: record.id={} sender_id={}",
                    record.id,
                    sender_id
                );
                return;
            }
            b.delete_with_tombstone(&msg.start_id);
        }

        // Prepare response JSON and stash on router for Engine/DTLS layer to send.
        let response_tag = msg.tag.clone();
        let resp = Message::Ddb(DdbMessage::UpdateResponse(DdbUpdateResponse {
            app: "ddb".to_string(),
            response_tag,
            text: None,
            data: None,
        }));
        let json = crate::messages::marshal::to_json_value(&resp);
        from.push_response(json);

        if !msg.rippled {
            let mut rippled_msg = msg.clone();
            rippled_msg.rippled = true;
            let ripple_msg = Message::Ddb(DdbMessage::DeleteResolve(rippled_msg));
            let ripple_json = crate::messages::marshal::to_json_value(&ripple_msg);
            if let Some(backend) = router.get_ddb_backend()
                && let Ok(b) = backend.lock()
            {
                api.ripple_message(ripple_json, msg.start_id.clone(), &*b);
            }
        }
    }

    fn on_ddb_signoff(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &DdbSignoff) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        // Validate sender id from transport against message startId
        let sender_id = from.id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        if !msg.rippled && msg.start_id != sender_id {
            tracing::warn!(
                "[handlers::on_ddb_signoff] Unauthorized signoff attempt: sender={} target={}",
                sender_id,
                msg.start_id
            );
            return;
        }

        // Endpoint the signoff arrived from, for validation against the registered record.
        let sender_ep = from
            .network_source_key
            .inet_socket_address()
            .map(InetSocketAddress::from);

        // Delete from backend
        if let Some(backend) = router.get_ddb_backend()
            && let Ok(mut b) = backend.lock()
        {
            if let Some(record) = b.lookup(&msg.start_id)
                && !msg.rippled
            {
                // Validate the record belongs to the sender.
                if record.id != sender_id {
                    tracing::warn!(
                        "[handlers::on_ddb_signoff] Record ID mismatch for signoff: record.id={} sender_id={}",
                        record.id,
                        sender_id
                    );
                    return;
                }
                // Validate the signoff comes from the endpoint registered for the node.
                if let Some(reg_ep) = &record.endpoint
                    && sender_ep.as_ref() != Some(reg_ep)
                {
                    tracing::warn!(
                        "[handlers::on_ddb_signoff] Endpoint mismatch for signoff: registered={} sender={:?}",
                        reg_ep,
                        sender_ep
                    );
                    return;
                }
            }
            b.delete_with_tombstone(&msg.start_id);
        }

        // Drop the node from the relay pool so it is no longer offered as a relay.
        api.relay_finder_clear_state_cache();

        // No response is pushed: the transport ACK confirms delivery.

        if !msg.rippled {
            let mut rippled_msg = msg.clone();
            rippled_msg.rippled = true;
            let ripple_msg = Message::Ddb(DdbMessage::Signoff(rippled_msg));
            let ripple_json = crate::messages::marshal::to_json_value(&ripple_msg);
            if let Some(backend) = router.get_ddb_backend()
                && let Ok(b) = backend.lock()
            {
                api.ripple_message(ripple_json, msg.start_id.clone(), &*b);
            }
        }
    }

    fn on_ddb_query_resolve(
        &self,
        _api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        q: &DdbQueryResolve,
    ) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        // Lookup
        let (found, advert_opt) = if let Some(backend) = router.get_ddb_backend() {
            if let Ok(b) = backend.lock() {
                let r = b.lookup(&q.id);
                (r.is_some(), r)
            } else {
                (false, None)
            }
        } else {
            (false, None)
        };
        let response_tag = q.tag.clone();
        let resp = Message::Ddb(DdbMessage::QueryResponse(DdbQueryResponse {
            app: "ddb".to_string(),
            found,
            advert: advert_opt,
            tag: None,
            response_tag,
            text: None,
            data: None,
        }));
        let json = crate::messages::marshal::to_json_value(&resp);
        from.push_response(json);
    }

    fn on_ddb_dump_resolve(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &DdbDumpResolve,
    ) {
        tracing::info!("[handlers::on_ddb_dump_resolve] upserting from {:?}", msg);
        api.ddb_upsert_record(msg.record.clone());
        if let Some(target) = api.get_peer_ddb_target()
            && target == api.ddb_backend_size()
        {
            tracing::info!(
                "[handlers::on_ddb_dump_resolve] DDB sync complete (all {} records received). Sending DdbSignon.",
                target
            );
            let my_id = match api.get_my_id() {
                Some(id) => id,
                None => {
                    tracing::warn!(
                        "[handlers::on_ddb_dump_resolve] get_my_id returned None; cannot send Signon"
                    );
                    return;
                }
            };

            let signon = DdbSignon {
                app: "ddb".to_string(),
                start_id: my_id,
                original_signature: None,
                rippled: Some(false),
                tag: None,
                response_tag: None,
                text: None,
                data: None,
            };
            let msg_out = Message::Ddb(DdbMessage::Signon(signon));
            let json = crate::messages::marshal::to_json_value(&msg_out);

            let nsk = from.network_source_key.clone();
            let peer_id = from
                .id
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string();

            let api_for_thread = api.clone();
            std::thread::spawn(move || {
                tracing::info!(
                    "[on_ddb_dump_resolve] sending DdbSignon to {} via {}",
                    peer_id,
                    nsk
                );
                let ok = api_for_thread.send_message_to_network(&nsk, &peer_id, json, None);
                tracing::info!("[on_ddb_dump_resolve] DdbSignon sent ok={:?}", ok);
            });
        }
    }

    fn on_ddb_signon_response(
        &self,
        api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        _msg: &DdbSignonResponse,
    ) {
        tracing::info!("[on_ddb_signon_response] received SignonResponse, signaling completion");
        api.signal_signon_complete();
    }

    fn on_ddb_signon(&self, api: Arc<dyn BingleApiBoth>, from: &FromStruct, msg: &DdbSignon) {
        let router = &from.router;
        if !router.get_am_relay() {
            return;
        }
        tracing::info!("[on_ddb_signon] received Signon from {}", msg.start_id);

        let sender_id = from.id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        if msg.rippled != Some(true) && msg.start_id != sender_id {
            tracing::warn!(
                "[on_ddb_signon] start_id mismatch: msg={} sender={}",
                msg.start_id,
                sender_id
            );
            return;
        }

        // Create and insert relay record for the new peer
        let _endpoint =
            from.network_source_key
                .inet_socket_address()
                .map(|addr| InetSocketAddress {
                    host: match addr.ip() {
                        std::net::IpAddr::V4(v4) => v4.to_string(),
                        std::net::IpAddr::V6(v6) => v6.to_string(),
                    },
                    port: addr.port(),
                });

        // We have the relay entry in the local DDB already from its initial register
        // It will shortly send us another upsert which sets the am_relay state

        // Queue SignonResponse FIRST — the new relay needs to receive this and
        // transition to Available before other relays learn about it and try
        // getRelaysStatus on it.
        let resp = Message::Ddb(DdbMessage::SignonResponse(DdbSignonResponse {
            app: "ddb".to_string(),
            tag: None,
            response_tag: msg.tag.clone(),
            text: None,
            data: None,
        }));
        let json = crate::messages::marshal::to_json_value(&resp);
        from.push_response(json);

        // Ripple asynchronously with a delay so the new relay has time to
        // process SignonResponse and transition to Available state before
        // other relays discover it and try getRelaysStatus on it.
        if msg.rippled != Some(true) {
            let mut rippled_msg = msg.clone();
            rippled_msg.rippled = Some(true);
            let ripple_msg = Message::Ddb(DdbMessage::Signon(rippled_msg));
            let ripple_json = crate::messages::marshal::to_json_value(&ripple_msg);
            let start_id = msg.start_id.clone();
            let api_clone = api.clone();
            let router_clone = from.router.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(3));
                tracing::info!(
                    "[on_ddb_signon] rippling signon for {} after delay",
                    start_id
                );
                if let Some(backend) = router_clone.get_ddb_backend()
                    && let Ok(b) = backend.lock()
                {
                    api_clone.ripple_message(ripple_json, start_id, &*b);
                }
            });
        }
    }

    fn on_triangle_test1(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &RelayTriangleTest1,
    ) {
        // Print options via API for debugging
        api.debug_print_options();
        tracing::info!(
            "[handlers::on_triangle_test1] received {:?} from {}",
            msg,
            from.id
        );

        let msg_tag = msg.tag.clone();
        // The checking endpoint is forwarded to the corner relay in TriangleTest2; drop a message
        // whose endpoint we can't use rather than pass it on. Unusable entries are reported in one
        // line per message, not one per endpoint, so a message can't multiply log volume.
        let checking_addr = usable_endpoint(&msg.checking_endpoint);
        let checking_usable = checking_addr.is_some();
        let exclusions = usable_endpoints(&msg.do_not_use_endpoints);
        let skipped_exclusions = msg.do_not_use_endpoints.len() - exclusions.len();
        if !checking_usable || skipped_exclusions > 0 {
            warn!(
                "[handlers::on_triangle_test1] from {}: checkingEndpoint usable={}, {} unusable doNotUseEndpoints skipped",
                from.id, checking_usable, skipped_exclusions
            );
        }
        let Some(checking_addr) = checking_addr else {
            return;
        };
        // Run in a thread per requirements
        let checking = msg.checking_endpoint.clone();
        let api_for_thread = api.clone();
        // Clone sender context needed inside the spawned thread (avoid borrowing 'from')
        let from_nsk = from.network_source_key.clone();
        // Convert issuer-form id to raw Algorand address (base32) for network send
        let from_user_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let msg2 = msg.clone();
        std::thread::spawn(move || {
            // Proceed to construct a RelayFinder like in stun_consistent_process, using Indexer-based discovery when available.
            use crate::relay::relay_finder::{RelayFinder, RelayInfo};
            tracing::info!(
                "[handlers::on_triangle_test1] in thread for triangle test1: {:?}",
                msg2
            );
            let discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync> = {
                // Prefer app_id from API options; fallback to env var for legacy
                let app_id_opt = api_for_thread.get_app_id().or_else(|| {
                    std::env::var("BINGLE_APP_ID")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                });
                let app_id = app_id_opt
                    .expect("on_triangle_test1: app_id is required (options.api or BINGLE_APP_ID)");
                let cfg = api_for_thread.get_algo_provider_config();
                let cache = api_for_thread.get_accounts_cache();
                crate::relay::discovery::indexer_discover_closure(app_id, cfg, cache)
            };
            // Use the BingleApi instance passed to the handler (wrap combined API as plain BingleApiBoth)
            let api_plain: Arc<dyn BingleApiBoth> = Arc::new(BothAsApi {
                inner: api_for_thread.clone(),
            });
            let finder = RelayFinder::new(Arc::downgrade(&api_plain), discover);

            // Obtain our id from API (derived from engine issuer)
            let my_id = match api_for_thread.get_my_id() {
                Some(id) => id,
                None => {
                    warn!("[handlers::on_triangle_test1] get_my_id returned None");
                    return;
                }
            };
            // An IPv6 test whose test 1 came over IPv4 can be answered by this relay itself, from
            // its own IPv6 address, when the client hasn't sent to that address (#642). That
            // needs no second relay. The IPv4 test keeps the usual rule: never itself.
            let own = own_ipv6_endpoint(&finder, &my_id);
            if let Some(source) = from_nsk.inet_socket_address()
                && let Some(own) = crate::relay::corner_exclusion::self_corner_v6(
                    source,
                    checking_addr,
                    own,
                    &exclusions,
                )
            {
                tracing::info!(
                    "[handlers::on_triangle_test1] IPv6 test 1 came over IPv4 from {}; sending TriangleTest3 to {} from this relay ({})",
                    source,
                    checking_addr,
                    own
                );
                send_triangle_test3(
                    &api_for_thread,
                    checking_addr,
                    &from_user_id,
                    msg_tag.clone(),
                );
                send_triangle_test1_response(
                    &api_for_thread,
                    &from_nsk,
                    &from_user_id,
                    msg_tag,
                    false,
                    TRIANGLE_TEST_1_DELAY,
                );
                return;
            }
            tracing::info!(
                "[handlers::on_triangle_test1] call find_relay_excluding my_id = {}",
                my_id
            );
            let associated_relay =
                match find_triangle_corner(&finder, &my_id, checking_addr, &exclusions) {
                    Ok(info) => info,
                    Err(e) => {
                        warn!("[handlers::on_triangle_test1] find_relay failed: {}", e);
                        // No corner node — respond immediately; can't validate full NAT config
                        send_triangle_test1_response(
                            &api_for_thread,
                            &from_nsk,
                            &from_user_id,
                            msg_tag,
                            true,
                            std::time::Duration::ZERO,
                        );
                        return;
                    }
                };
            tracing::info!(
                "[handlers::on_triangle_test1] found relay: {:?}",
                associated_relay
            );

            // Build TriangleTest2 with checking_endpoint from TriangleTest1. checking_id is the id
            // of the node being checked (our sender, no issuer suffix): the corner relay sends
            // TriangleTest3 to that id at checking_endpoint, echoing test 1's tag (#694).
            let t2 = RelayTriangleTest2 {
                app: None,
                checking_id: from_user_id.clone(),
                checking_endpoint: checking,
                test_tag: msg_tag.clone(),
            };
            let msg_out = Message::Relay(RelayMessage::TriangleTest2(t2));
            let json_val = crate::messages::marshal::to_json_value(&msg_out);

            // Build NetworkSourceKey and user id base64(36) as required by API
            use crate::api::bingle_api::NetworkEndpoint;
            let nsk = NetworkEndpoint::new_direct(associated_relay.address());
            let user_id = associated_relay.id().to_string();
            // Use the provided API for sending
            let ok = api_for_thread.send_message_to_network(&nsk, &user_id, json_val, None);
            tracing::info!(
                "[handlers::on_triangle_test1] TriangleTest2 -> {} ok={:?}",
                associated_relay.address(),
                ok
            );

            // Delay before responding to allow the triangle test to complete, then send TriangleTest1Response
            send_triangle_test1_response(
                &api_for_thread,
                &from_nsk,
                &from_user_id,
                msg_tag,
                false,
                TRIANGLE_TEST_1_DELAY,
            );

            tracing::info!("[handlers::on_triangle_test1] done for {:?}", msg2);
        });
    }

    fn on_triangle_test2(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &RelayTriangleTest2,
    ) {
        // On T2: send T3 to checking_endpoint (acts as peer relay behavior).
        let Some(endpoint) = usable_endpoint(&msg.checking_endpoint) else {
            warn!(
                "[handlers::on_triangle_test2] dropping message from {}: unusable checkingEndpoint",
                from.id
            );
            return;
        };
        send_triangle_test3(&api, endpoint, &msg.checking_id, msg.test_tag.clone());
    }

    fn on_triangle_test3(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &RelayTriangleTest3,
    ) {
        // A test 3 that arrived over IPv6 answers the IPv6 triangle test (#499) and never touches
        // the IPv4 FullCone or registration path. With the option off, everything takes the IPv4
        // path as before. Its tag says which test run it answers (#694).
        let mut route = crate::engine::triangle_v6::Ipv6Test3::Ipv4Path;
        let source = from.network_source_key.inet_socket_address();
        let test_tag = msg.test_tag.as_deref();
        api.with_engine(&mut |e| route = e.on_ipv6_triangle_test3(source, test_tag));
        if route != crate::engine::triangle_v6::Ipv6Test3::Ipv4Path {
            tracing::info!(
                "[handlers::on_triangle_test3] from {:?}: IPv6 test 3 {:?}",
                source,
                route
            );
            return;
        }
        // On the IPv4 path too, only a test 3 for the run waiting, from an address this node
        // hasn't sent to, proves the public IPv4 address is reachable unsolicited (#705). Without
        // an engine to check against, nothing is proven.
        let mut ipv4 = crate::engine::triangle_v4::Ipv4Test3::Ignored;
        api.with_engine(&mut |e| ipv4 = e.on_ipv4_triangle_test3(source, test_tag));
        if ipv4 != crate::engine::triangle_v4::Ipv4Test3::Accepted {
            tracing::info!(
                "[handlers::on_triangle_test3] from {:?}: IPv4 test 3 {:?}",
                source,
                ipv4
            );
            return;
        }
        // Use the combined API (BingleApi + BingleApiInternal) instead of Router::get_bingle_api_internal
        api.set_state(crate::engine::EngineState::EndpointAvailable);
        api.set_nat_type(crate::engine::NatType::FullCone);
        // After setting NAT type, start a background thread to register our discovered public endpoint in DDB.
        let api_for_thread = api.clone();
        std::thread::spawn(move || {
            // Obtain the discovered public address (including port)
            if let Some(addr) = api_for_thread
                .get_last_public_addr4()
                .map(std::net::SocketAddr::V4)
            {
                // Register the IP as not relay first
                match api_for_thread.ddb_register_ip(addr, false) {
                    Ok(()) => {
                        tracing::info!(
                            "[handlers::on_triangle_test3] initial DDB registration successful: {}",
                            addr
                        );
                        if api_for_thread.is_relay() {
                            // We should have a relay_finder here, created in stun_consistent_process
                            api_for_thread.initialize_relay();
                            if let Err(e) = api_for_thread.ddb_register_ip(addr, true) {
                                tracing::warn!(
                                    "[handlers::on_triangle_test3] second ddb_register_ip(true) failed: {}",
                                    e
                                );
                            } else {
                                tracing::info!(
                                    "[handlers::on_triangle_test3] relay DDB registration successful: {}",
                                    addr
                                );
                            }
                        }
                        // Mark engine state as Registered and print id/handle for debugging
                        let uid = api_for_thread
                            .get_user_id()
                            .unwrap_or_else(|| "<unknown>".to_string());
                        let handle = api_for_thread
                            .get_handle()
                            .unwrap_or_else(|| "<unknown>".to_string());
                        tracing::info!(
                            "[handlers::on_triangle_test3] registration process completed (user_id={}, handle={})",
                            uid,
                            handle
                        );
                        api_for_thread.set_state(crate::engine::EngineState::Registered);
                        // Notify that we are listening now
                        api_for_thread.notify_listening(true, crate::engine::NatType::FullCone);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "[handlers::on_triangle_test3] initial ddb_register_ip failed: {}",
                            e
                        );
                    }
                }
            } else {
                tracing::warn!(
                    "[handlers::on_triangle_test3] get_last_public_addr4 returned None; skipping DDB register"
                );
            }
        });
    }

    fn on_triangle_test1_response(
        &self,
        api: Arc<dyn BingleApiBoth>,
        _from: &FromStruct,
        msg: &RelayTriangleTest1Response,
    ) {
        tracing::info!(
            "[DefaultPrintingHandler] TriangleTest1Response received (no_corner_node={}, response_tag={:?})",
            msg.no_corner_node,
            msg.response_tag
        );

        if msg.no_corner_node {
            // No corner node available — immediately set NATRestricted if appropriate, then
            // run the same post-triangle logic that the delayed thread would execute.
            warn!(
                "[DefaultPrintingHandler][on_triangle_test1_response] no corner node available for triangle test"
            );

            // Execute the post-triangle relay registration logic immediately in a thread (no delay)
            let api_for_thread = api.clone();
            std::thread::spawn(move || {
                Self::post_triangle_relay_register(api_for_thread);
            });
        } else {
            // Normal path: spawn a delayed thread to check state after 10 seconds
            let api_for_thread = api.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(10));
                Self::post_triangle_relay_register(api_for_thread);
            });
        }
    }

    fn on_report_fail(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        msg: &ReportFailMessage,
    ) {
        let router = &from.router;

        // Only relays should handle ReportFail messages
        if !router.get_am_relay() {
            warn!(
                "[handlers::on_report_fail] received ReportFail but we are not a relay, ignoring"
            );
            return;
        }

        match msg {
            ReportFailMessage::RelayReportFailed(relay_report_failed) => {
                self.on_relay_report_failed(api, from, relay_report_failed);
            }
            ReportFailMessage::ReportFailedRipple(ripple) => {
                self.on_report_failed_ripple(api, from, ripple);
            }
            _ => {
                self.on_unimplemented(&Message::ReportFail(msg.clone()));
            }
        }
    }
}

impl DefaultPrintingHandler {
    fn on_relay_report_failed(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        relay_report_failed: &RelayReportFailed,
    ) {
        let router = &from.router;

        let failed_relay_id = &relay_report_failed.failed_relay_id;
        tracing::info!(
            "[handlers::on_report_fail] {} reported relay {} as {:?}",
            from.id,
            failed_relay_id,
            relay_report_failed.fail_type
        );

        // Find the failed relay's address via list_all_relays, else from its DDB record.
        let relay_addr_opt = api
            .list_all_relays(true)
            .into_iter()
            .find(|r| r.id() == failed_relay_id)
            .map(|r| r.address())
            .or_else(|| {
                let backend = router.get_ddb_backend()?;
                let b = backend.lock().ok()?;
                b.lookup(failed_relay_id)
                    .and_then(|rec| rec.endpoint)
                    .and_then(|ep| std::net::SocketAddr::try_from(ep).ok())
            });

        let mark_failed = match relay_addr_opt {
            None => {
                warn!(
                    "[handlers::on_report_fail] could not find address for failed relay {}",
                    failed_relay_id
                );
                true
            }
            Some(relay_addr) => {
                match crate::relay::relay_suspects::probe_relay_state(
                    api.as_ref(),
                    failed_relay_id,
                    relay_addr,
                ) {
                    Err(e) => {
                        warn!(
                            "[handlers::on_report_fail] check of reported relay {} failed: {}",
                            failed_relay_id, e
                        );
                        true
                    }
                    Ok(RelayState::Available) => {
                        warn!(
                            "[handlers::on_report_fail] relay {} responded as Available, ignoring report",
                            failed_relay_id
                        );
                        false
                    }
                    Ok(state) => {
                        warn!(
                            "[handlers::on_report_fail] relay {} responded but state is {:?}, marking failed",
                            failed_relay_id, state
                        );
                        true
                    }
                }
            }
        };

        // A relay already suspect has been rippled once; don't ripple it again (#516).
        if mark_failed && api.relay_mark_suspect(failed_relay_id) {
            // Build ReportFailedRipple and send to all peer relays
            let ripple = ReportFailedRipple {
                app: "reportFail".to_string(),
                tag: None,
                response_tag: None,
                failed_relay_id: relay_report_failed.failed_relay_id.clone(),
                fail_type: relay_report_failed.fail_type.clone(),
                timestamp: relay_report_failed.timestamp.clone(),
                confirmations: vec![],
                disputes: vec![],
            };
            let ripple_msg = Message::ReportFail(ReportFailMessage::ReportFailedRipple(ripple));
            let ripple_json = crate::messages::marshal::to_json_value(&ripple_msg);

            if let Some(backend) = router.get_ddb_backend() {
                if let Ok(b) = backend.lock() {
                    api.ripple_message(
                        ripple_json,
                        relay_report_failed.failed_relay_id.clone(),
                        &*b,
                    );
                } else {
                    warn!("[handlers::on_report_fail] could not lock ddb backend for ripple");
                }
            } else {
                warn!("[handlers::on_report_fail] no ddb backend available for ripple");
            }
        }
    }

    fn on_report_failed_ripple(
        &self,
        api: Arc<dyn BingleApiBoth>,
        from: &FromStruct,
        ripple: &ReportFailedRipple,
    ) {
        // Validate sender is a relay
        let sender_id = from
            .id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let sender_is_relay = api
            .list_all_relays(true)
            .into_iter()
            .any(|r| r.id() == sender_id);
        if !sender_is_relay {
            warn!(
                "[handlers::on_report_failed_ripple] received ReportFailedRipple from non-relay {}, ignoring",
                sender_id
            );
            return;
        }
        tracing::info!(
            "[handlers::on_report_failed_ripple] relay {} rippled a report of relay {} as {:?}",
            sender_id,
            ripple.failed_relay_id,
            ripple.fail_type
        );

        api.relay_mark_suspect(&ripple.failed_relay_id);
        // no response returned (temporary implementation)
    }
}

impl DefaultPrintingHandler {
    /// Shared logic executed after a triangle test response (either delayed or immediate).
    ///
    /// Falls back to NATRestricted (and registers with a relay) unless the node is already
    /// genuinely settled — i.e. a full-cone EndpointAvailable, or a Registered node that already
    /// has a concrete (non-Unknown) NAT type. A stale EndpointAvailable/Registered flag left over
    /// from before a STUN public-address change reset the node (nat_type back to Unknown, not
    /// listening) must NOT suppress re-classification; otherwise a client that can't complete the
    /// triangle test (no corner node) stays Unknown forever (issue #41).
    pub(crate) fn post_triangle_relay_register(api_for_thread: Arc<dyn BingleApiBoth>) {
        let cur = api_for_thread.get_state();
        let settled = matches!(
            cur,
            crate::engine::EngineState::EndpointAvailable | crate::engine::EngineState::Registered
        ) && api_for_thread.get_nat_type() != crate::engine::NatType::Unknown;
        if !settled {
            api_for_thread.set_state(crate::engine::EngineState::NATRestricted);
            api_for_thread.set_nat_type(crate::engine::NatType::Restricted);

            // After setting NAT type Restricted, contact our associated relay to start TURN Listen
            // and register relay in DDB. The engine remembers the relay, which the reconnect
            // triggers need (issue #381).
            api_for_thread.with_engine(&mut |e| {
                e.register_with_relay(None);
            });
        } else {
            tracing::info!(
                "[on_triangle_test1_response] already settled (state={:?}, nat_type={:?}); no fallback needed",
                cur,
                api_for_thread.get_nat_type()
            );
        }
    }
}
