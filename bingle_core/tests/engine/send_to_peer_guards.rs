use crate::util::reusable_mock_api::MockApiBoth;
use crate::util::test_util::init_test_logging;
use bingle_core::api::bingle_api::{NetworkEndpoint, StartOptions};
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::dtls::{Dtls, HandleMessage};
use bingle_core::engine::{Engine, SendToPeerError};
use std::net::SocketAddr;

#[derive(Default)]
struct FakeDtls {
    handler: std::sync::Mutex<Option<HandleMessage>>,
}

impl FakeDtls {
    fn new() -> Self {
        Self {
            handler: std::sync::Mutex::new(None),
        }
    }
}

impl Dtls for FakeDtls {
    fn set_public_endpoint(
        &self,
        _family: bingle_core::stun::AddrFamily,
        _addr: Option<std::net::SocketAddr>,
    ) {
    }
    fn start(&self, _mux: std::sync::Arc<UdpNetworkMux>) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn stop(&self) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> bingle_core::dtls::Result<()> {
        let has_frpt_header = data.len() >= 4;
        let is_data_single = has_frpt_header && data[0] == 0x11;

        if is_data_single {
            let tx_id_hi = data[2];
            let tx_id_lo = data[3];
            let ack_complete_packet = [0x14, 0x00, tx_id_hi, tx_id_lo];

            let handler = self
                .get_handle_message()
                .ok_or_else(|| "FakeDtls::send expected a handle_message callback".to_string())?;
            handler(self, to, "fake-dtls", &ack_complete_packet);
        }

        Ok(())
    }

    fn get_handle_message(&self) -> Option<HandleMessage> {
        self.handler.lock().ok().and_then(|g| g.clone())
    }
    fn set_handle_message(&self, handler: Option<HandleMessage>) {
        let _ = self.handler.lock().map(|mut g| *g = handler);
    }
    fn set_handle_new_session(
        &self,
        _handler: Option<bingle_core::dtls::dtls_trait::HandleNewSession>,
    ) {
    }
    fn with_handle_message(self, handler: HandleMessage) -> Self
    where
        Self: Sized,
    {
        let _ = self.handler.lock().map(|mut g| *g = Some(handler));
        self
    }

    fn get_handle_peer_certificate(&self) -> Option<bingle_core::dtls::HandlePeerCertificate> {
        None
    }
    fn set_handle_peer_certificate(
        &self,
        _handler: Option<bingle_core::dtls::HandlePeerCertificate>,
    ) {
    }
    fn with_handle_peer_certificate(
        self,
        _handler: bingle_core::dtls::HandlePeerCertificate,
    ) -> Self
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
    fn get_cipher_suite(
        &self,
        _endpoint: &bingle_core::api::bingle_api::NetworkEndpoint,
    ) -> Option<String> {
        None
    }
    fn forget_peers(&self) {}
}

fn make_engine_with_public_addr(addr: SocketAddr) -> Engine {
    let mut opts = StartOptions::new("".into());
    opts.static_ip = Some(addr);
    Engine::new_with_dtls(
        &opts,
        crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new()),
        Box::new(FakeDtls::new()),
    )
}

fn make_engine_no_public_addr() -> Engine {
    Engine::new_with_dtls(
        &StartOptions::new("".into()),
        crate::util::reusable_mock_api::to_weak_api_both(MockApiBoth::new()),
        Box::new(FakeDtls::new()),
    )
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_to_peer_rejects_incomplete_relay_endpoint() {
    let engine = make_engine_no_public_addr();
    // Relay endpoint without a channel (incomplete) should be rejected
    let relay_nsk = NetworkEndpoint::new_relay(
        "SOME_RELAY_ID".to_string(),
        Some("10.0.0.1:5000".parse::<SocketAddr>().expect("valid addr")),
        None,
    );
    let result = engine.send_to_peer(&relay_nsk, b"hello");
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(&err, SendToPeerError::Rejected(text) if text.contains("rejecting incomplete relay endpoint")),
        "unexpected error: {}",
        err
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_to_peer_allows_complete_relay_endpoint() {
    init_test_logging();

    let engine = make_engine_no_public_addr();
    // Relay endpoint with channel+address+id is valid (handled by TURN layer)
    let relay_nsk = NetworkEndpoint::new_relay(
        "SOME_RELAY_ID".to_string(),
        Some("10.0.0.1:5000".parse::<SocketAddr>().expect("valid addr")),
        Some(0x4000),
    );
    let result = engine.send_to_peer(&relay_nsk, b"hello");
    assert!(result.is_ok());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_to_peer_rejects_send_to_self() {
    let my_addr: SocketAddr = "44.223.62.108:12121".parse().expect("valid addr");
    let engine = make_engine_with_public_addr(my_addr);
    let nsk = NetworkEndpoint::new_direct(my_addr);
    let result = engine.send_to_peer(&nsk, b"hello");
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(&err, SendToPeerError::Rejected(text) if text.contains("rejecting send to self")),
        "unexpected error: {}",
        err
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_to_peer_allows_direct_to_different_addr() {
    let my_addr: SocketAddr = "44.223.62.108:12121".parse().expect("valid addr");
    let engine = make_engine_with_public_addr(my_addr);
    let other_addr: SocketAddr = "10.0.0.1:5000".parse().expect("valid addr");
    let nsk = NetworkEndpoint::new_direct(other_addr);
    let result = engine.send_to_peer(&nsk, b"hello");
    assert!(result.is_ok());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_to_peer_allows_direct_when_no_public_addr() {
    let engine = make_engine_no_public_addr();
    let addr: SocketAddr = "10.0.0.1:5000".parse().expect("valid addr");
    let nsk = NetworkEndpoint::new_direct(addr);
    let result = engine.send_to_peer(&nsk, b"hello");
    assert!(result.is_ok());
}
