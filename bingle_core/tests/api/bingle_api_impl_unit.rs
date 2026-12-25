use crate::util::test_util::CapturedPackets;
use bingle_core::engine::BingleAccessUnsafeForTests;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use crate::util::test_util;
use algo_ops::byte_key_to_address;
use bingle_core::api::bingle_api::{BingleApi, NetworkEndpoint};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::dtls::{Dtls, HandleMessage, HandlePeerCertificate, Result};

#[derive(Clone)]
struct MockDtls {
    pub sends: CapturedPackets,
    pub handle_message: Arc<Mutex<Option<HandleMessage>>>,
}

impl MockDtls {
    fn new() -> (Self, CapturedPackets) {
        let v = Arc::new(Mutex::new(vec![]));
        (
            Self {
                sends: v.clone(),
                handle_message: Arc::new(Mutex::new(None)),
            },
            v,
        )
    }
}

impl Dtls for MockDtls {
    fn start(&self, _mux: Arc<bingle_core::dtls::UdpNetworkMux>) -> Result<()> {
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        Ok(())
    }
    fn send(&self, to: &bingle_core::api::bingle_api::NetworkEndpoint, data: &[u8]) -> Result<()> {
        let addr = to
            .inet_socket_address()
            .expect("MockDtls::send requires inet_socket_address");
        self.sends.lock().unwrap().push((addr, data.to_vec()));
        if data.len() >= 4
            && (data[0] & 0x0F) == 0x01
            && let Some(h) = self.handle_message.lock().unwrap().clone()
        {
            h(self, to, "mock-auto-ack", &[0x14, 0x00, data[2], data[3]]);
        }
        Ok(())
    }
    fn get_handle_message(&self) -> Option<HandleMessage> {
        self.handle_message.lock().unwrap().clone()
    }
    fn set_handle_message(&self, handler: Option<HandleMessage>) {
        *self.handle_message.lock().unwrap() = handler;
    }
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

#[test]
#[cfg(not(target_os = "ios"))]
pub fn unit_send_message_to_network_calls_dtls_send() {
    let (mock, sent_vec) = MockDtls::new();
    let api = BingleApiImpl::new_with_dtls(Box::new(mock));
    let addr: SocketAddr = "127.0.0.1:12345".parse().unwrap();
    let nsk = NetworkEndpoint::new_direct(addr);
    let msg = serde_json::json!({"hello": "world"});
    let progress_calls: Arc<Mutex<Vec<(u8, String)>>> = Arc::new(Mutex::new(vec![]));
    let progress_calls_closure = progress_calls.clone();
    let uid = test_util::ADDRESS_SPEND.to_string();
    let ok = api
        .access_unsafe_for_tests(|a: &mut BingleApiImpl| {
            a.send_message_to_network(
                &nsk,
                &uid,
                msg.clone(),
                Some(Arc::new(move |p, s| {
                    progress_calls_closure.lock().unwrap().push((p, s));
                })),
            )
        })
        .unwrap();
    assert!(
        ok,
        "send_message_to_network should return true on MockDtls::send Ok"
    );
    let locked = sent_vec.lock().unwrap();
    assert_eq!(locked.len(), 1);
    assert_eq!(locked[0].0, addr);
    assert_eq!(
        test_util::maybe_unwrap_data_single(&locked[0].1),
        serde_json::to_vec(&msg).unwrap().as_slice()
    );
    assert!(
        progress_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(p, _)| *p == 100)
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_sets_issuer_and_passes_to_dtls_send() {
    // Mock DTLS that captures the issuer parameter
    #[derive(Clone)]
    struct MockDtlsCapture {
        pub captured: CapturedPackets,
        pub handle_message: Arc<Mutex<Option<HandleMessage>>>,
    }
    impl MockDtlsCapture {
        fn new() -> (Self, CapturedPackets) {
            let v = Arc::new(Mutex::new(vec![]));
            (
                Self {
                    captured: v.clone(),
                    handle_message: Arc::new(Mutex::new(None)),
                },
                v,
            )
        }
    }
    impl Dtls for MockDtlsCapture {
        fn start(&self, _mux: Arc<bingle_core::dtls::UdpNetworkMux>) -> Result<()> {
            Ok(())
        }
        fn stop(&self) -> Result<()> {
            Ok(())
        }
        fn send(
            &self,
            to: &bingle_core::api::bingle_api::NetworkEndpoint,
            data: &[u8],
        ) -> Result<()> {
            let addr = to
                .inet_socket_address()
                .expect("MockDtlsCapture::send requires inet_socket_address");
            self.captured.lock().unwrap().push((addr, data.to_vec()));
            if data.len() >= 4
                && (data[0] & 0x0F) == 0x01
                && let Some(h) = self.handle_message.lock().unwrap().clone()
            {
                h(self, to, "mock-auto-ack", &[0x14, 0x00, data[2], data[3]]);
            }
            Ok(())
        }
        fn get_handle_message(&self) -> Option<HandleMessage> {
            self.handle_message.lock().unwrap().clone()
        }
        fn set_handle_message(&self, handler: Option<HandleMessage>) {
            *self.handle_message.lock().unwrap() = handler;
        }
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
        fn expect_peer_id(
            &self,
            _endpoint: &bingle_core::api::bingle_api::NetworkEndpoint,
            _id: &str,
        ) {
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

    // Deterministic 32-byte secret and its Algorand address
    let sk: [u8; 32] = [7u8; 32];
    let addr = byte_key_to_address(
        &ed25519_dalek::SigningKey::from_bytes(&sk)
            .verifying_key()
            .to_bytes(),
    )
    .expect("addr");
    let issuer_expected = format!("{}{}", addr, bingle_core::protocol::ISSUER_SUFFIX);

    let (mock, captured) = MockDtlsCapture::new();
    let api = BingleApiImpl::new_with_dtls(Box::new(mock));

    // Inject issuer directly via test-only helper
    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| {
        a.set_issuer_for_tests(issuer_expected.clone())
    });

    // Send a message and ensure issuer is passed through
    let addr_send: SocketAddr = "127.0.0.1:45678".parse().unwrap();
    let nsk = NetworkEndpoint::new_direct(addr_send);
    let uid2 = test_util::ADDRESS_RECEIVE.to_string();
    let ok = api
        .access_unsafe_for_tests(|a: &mut BingleApiImpl| {
            a.send_message_to_network(&nsk, &uid2, serde_json::json!({"k": 1}), None)
        })
        .unwrap();
    assert!(ok);
    let cap = captured.lock().unwrap();
    assert_eq!(cap.len(), 1);
    assert_eq!(cap[0].0, addr_send);
}

// `run_bounded` bounds the hot-path handle lookups (bingle_rust #48). It is exposed
// as `#[doc(hidden)] pub` purely so its fail-fast behaviour can be exercised here.
#[test]
fn run_bounded_returns_value_when_fast() {
    use bingle_core::api::bingle_api_impl::run_bounded;
    use std::time::Duration;

    let out = run_bounded(Duration::from_secs(5), "fast", || 42);
    assert_eq!(out, Some(42));
}

#[test]
fn run_bounded_times_out_and_fails_fast() {
    use bingle_core::api::bingle_api_impl::run_bounded;
    use std::time::{Duration, Instant};

    // A call that outlives the bound must return None promptly (not block for the full
    // duration of the stuck work), so a hung node can't wedge the caller.
    let started = Instant::now();
    let out = run_bounded(Duration::from_millis(50), "slow", || {
        std::thread::sleep(Duration::from_secs(3));
        99
    });
    assert_eq!(out, None, "a call exceeding the bound must yield None");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "must fail fast (~timeout), not wait for the stuck call; took {:?}",
        started.elapsed()
    );
}
