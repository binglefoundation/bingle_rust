use crate::util::test_util::CapturedPackets;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::{
    BingleApi, BingleApiBoth, Handle, NetworkEndpoint, OnConnectHandler, OnMessageHandler,
    ProgressCallback, StartOptions, UserId,
};
use bingle_core::dtls::{
    Dtls, HandleMessage, HandlePeerCertificate, Result as DtlsResult, UdpNetworkMux,
};
use bingle_core::messages::handlers::MessageHandler;
use bingle_core::messages::relay_ping_handler::RelayPingHandler;
use bingle_core::messages::types::RelayTriangleTest1;

#[derive(Clone)]
struct MockDtls {
    pub sends: CapturedPackets,
}
impl MockDtls {
    fn new() -> (Self, CapturedPackets) {
        let v = Arc::new(Mutex::new(vec![]));
        (Self { sends: v.clone() }, v)
    }
}
impl Dtls for MockDtls {
    fn start(&self, _mux: Arc<UdpNetworkMux>) -> DtlsResult<()> {
        Ok(())
    }
    fn stop(&self) -> DtlsResult<()> {
        Ok(())
    }
    fn send(
        &self,
        to: &bingle_core::api::bingle_api::NetworkEndpoint,
        data: &[u8],
    ) -> DtlsResult<()> {
        let addr = to
            .inet_socket_address()
            .expect("MockDtls::send requires inet_socket_address");
        self.sends.lock().unwrap().push((addr, data.to_vec()));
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
    fn expect_peer_id(&self, _endpoint: &bingle_core::api::bingle_api::NetworkEndpoint, _id: &str) {
    }
    fn get_negotiated_protocol(
        &self,
        _endpoint: &NetworkEndpoint,
    ) -> Option<bingle_core::dtls::dtls13::NegotiatedProtocol> {
        None
    }
    fn get_cipher_suite(
        &self,
        _endpoint: &bingle_core::api::bingle_api::NetworkEndpoint,
    ) -> Option<String> {
        None
    }
    fn forget_peers(&self) {}
    fn set_null_encryption(&self, _enabled: bool) {}
    fn with_null_encryption(self, _enabled: bool) -> Self
    where
        Self: Sized,
    {
        self
    }
}

#[derive(Clone)]
struct MockApi;
impl bingle_core::api::bingle_api::BingleApiInternal for MockApi {
    fn get_relay_state(&self) -> String {
        "off".to_string()
    }
}
impl BingleApi for MockApi {
    fn sent_session_security(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        None
    }
    fn list_all_relays(
        &self,
        _include_self: bool,
    ) -> Vec<bingle_core::relay::relay_finder::RelayInfo> {
        Vec::new()
    }
    fn get_handle(&self) -> Option<String> {
        None
    }
    fn set_on_listening(
        &self,
        _handler: Option<std::sync::Arc<bingle_core::api::bingle_api::OnListeningHandler>>,
    ) {
    }
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        None
    }
    fn get_user_id(&self) -> Option<String> {
        None
    }
    fn debug_print_options(&self) {}
    fn get_my_id(&self) -> Option<String> {
        Some("MYID".to_string())
    }
    fn get_app_id(&self) -> Option<u64> {
        None
    }
    fn start(
        &self,
        _options: &StartOptions,
    ) -> Result<(), bingle_core::api::bingle_api::BingleError> {
        Ok(())
    }
    fn stop(&self) {}
    fn network_change(&self) {}
    fn handle_lookup(
        &self,
        _handle: &Handle,
    ) -> Result<Option<UserId>, bingle_core::api::bingle_api::BingleError> {
        Ok(None)
    }
    fn handle_lookup_partial(
        &self,
        _handle: &Handle,
    ) -> Result<Option<(UserId, Handle)>, bingle_core::api::bingle_api::BingleError> {
        Ok(None)
    }
    fn handle_lookup_by_id(&self, _user_id: &UserId) -> Option<Handle> {
        None
    }
    fn send_message_to_id(
        &self,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_handle(
        &self,
        _handle: &Handle,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_network(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, bingle_core::api::bingle_api::BingleError> {
        Ok(false)
    }
    fn send_message_to_id_with_response(
        &self,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "ni".into(),
        ))
    }
    fn send_message_to_handle_with_response(
        &self,
        _handle: &Handle,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "ni".into(),
        ))
    }
    fn send_message_to_network_with_response(
        &self,
        _nsk: &NetworkEndpoint,
        _user_id: &UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, bingle_core::api::bingle_api::BingleError> {
        Err(bingle_core::api::bingle_api::BingleError::Other(
            "ni".into(),
        ))
    }
    fn set_on_message(&self, _handler: Option<Arc<OnMessageHandler>>) {}
    fn set_on_connect(&self, _handler: Option<Arc<OnConnectHandler>>) {}
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_ping_handler_uses_sender_id_for_checking_id() {
    // Arrange
    let (mock_dtls, sends) = MockDtls::new();
    let handler = RelayPingHandler::new(
        Arc::new(mock_dtls),
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 34567)),
    );
    let api: Arc<dyn BingleApiBoth> = Arc::new(MockApi);
    let router = Arc::new(bingle_core::messages::router::Router::new(Arc::downgrade(
        &api,
    )));
    let t1 = RelayTriangleTest1 {
        app: None,
        checking_endpoint: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345).into(),
        do_not_use_endpoints: Vec::new(),
        tag: Some("run-1".to_string()),
    };

    // Act: invoke handler directly
    let from = bingle_core::messages::handlers::FromStruct::new(
        "FROM-OTHER-ID".to_string(),
        bingle_core::api::bingle_api::NetworkEndpoint::new_direct("127.0.0.1:1".parse().unwrap()),
        router,
    );
    handler.on_triangle_test1(api, &from, &t1);

    // Assert: one send to the configured peer, and TriangleTest2's checkingId is the id of the
    // node being checked (the TriangleTest1 sender), which the peer relay sends TriangleTest3 to
    let locked = sends.lock().unwrap();
    assert_eq!(locked.len(), 1, "expected exactly one DTLS send");
    let (_to, data) = &locked[0];
    let txt = std::str::from_utf8(data).expect("utf8 json");
    let v: serde_json::Value = serde_json::from_str(txt).expect("json parse");
    assert_eq!(
        v.get("type").and_then(|vv| vv.as_str()),
        Some("TriangleTest2")
    );
    assert_eq!(
        v.get("checkingId").and_then(|vv| vv.as_str()),
        Some("FROM-OTHER-ID")
    );
    // Test 1's tag goes on to the corner, which echoes it in test 3 (issue #694).
    assert_eq!(v.get("testTag").and_then(|vv| vv.as_str()), Some("run-1"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_ping_handler_drops_triangle_test2_with_unusable_checking_endpoint() {
    let (mock_dtls, sends) = MockDtls::new();
    let handler = RelayPingHandler::new(Arc::new(mock_dtls), None);
    let api: Arc<dyn BingleApiBoth> = Arc::new(MockApi);
    let router = Arc::new(bingle_core::messages::router::Router::new(Arc::downgrade(
        &api,
    )));
    let from = bingle_core::messages::handlers::FromStruct::new(
        "FROM-RELAY".to_string(),
        NetworkEndpoint::new_direct("127.0.0.1:1".parse().unwrap()),
        router,
    );
    let t2 = bingle_core::messages::types::RelayTriangleTest2 {
        app: None,
        checking_id: "CHECKED".to_string(),
        checking_endpoint: bingle_core::messages::types::InetSocketAddress {
            host: "fe80::1".to_string(),
            port: 3478,
        },
        test_tag: None,
    };

    handler.on_triangle_test2(api, &from, &t2);

    assert!(
        sends.lock().unwrap().is_empty(),
        "no TriangleTest3 for an unusable endpoint"
    );
}
