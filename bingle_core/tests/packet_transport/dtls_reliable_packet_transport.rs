use crate::util::test_util::CapturedPackets;
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::UdpNetworkMux;
use bingle_core::dtls::dtls_trait::{
    Dtls, HandleMessage, HandleNewSession, HandlePeerCertificate, Result as DtlsResult,
};
use bingle_core::packet_transport::{
    DtlsReliablePacketTransport, PacketTransport, PacketTransportHandleMessage,
};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Called with each packet a `MockDtls` sends, after it is recorded; lets a test link two
/// transports or drop packets (issue #518).
pub type SendHook = Arc<dyn Fn(&NetworkEndpoint, &[u8]) + Send + Sync>;

pub struct MockDtls {
    handle_message: Mutex<Option<HandleMessage>>,
    sent_packets: CapturedPackets,
    forgotten_peers: Arc<Mutex<Vec<SocketAddr>>>,
    auto_ack_on_send: bool,
    // Captures the forwarder the transport installs for outbound-session events, so a test can
    // simulate a DTLS rebuild by invoking it (issue #50).
    outbound_session_handler: Arc<Mutex<Option<HandleNewSession>>>,
    send_hook: Option<SendHook>,
}

impl MockDtls {
    fn new() -> Self {
        Self::new_with_auto_ack(false)
    }

    fn new_with_auto_ack(auto_ack_on_send: bool) -> Self {
        Self {
            handle_message: Mutex::new(None),
            sent_packets: Arc::new(Mutex::new(vec![])),
            forgotten_peers: Arc::new(Mutex::new(vec![])),
            auto_ack_on_send,
            outbound_session_handler: Arc::new(Mutex::new(None)),
            send_hook: None,
        }
    }

    /// A mock that records sent packets in `sent_packets` and forgotten peers in
    /// `forgotten_peers`, then passes each sent packet to `send_hook`.
    pub fn with_send_hook(
        sent_packets: CapturedPackets,
        forgotten_peers: Arc<Mutex<Vec<SocketAddr>>>,
        send_hook: SendHook,
    ) -> Self {
        Self {
            handle_message: Mutex::new(None),
            sent_packets,
            forgotten_peers,
            auto_ack_on_send: false,
            outbound_session_handler: Arc::new(Mutex::new(None)),
            send_hook: Some(send_hook),
        }
    }
}

fn new_transport_with_sent_packets(mtu: usize) -> (DtlsReliablePacketTransport, CapturedPackets) {
    new_transport_with_sent_packets_and_ack(mtu, true)
}

fn new_transport_with_sent_packets_and_ack(
    mtu: usize,
    auto_ack_on_send: bool,
) -> (DtlsReliablePacketTransport, CapturedPackets) {
    let (transport, sent_packets, _forgotten_peers) =
        new_transport_with_sent_and_forgotten(mtu, auto_ack_on_send);
    (transport, sent_packets)
}

fn new_transport_with_sent_and_forgotten(
    mtu: usize,
    auto_ack_on_send: bool,
) -> (
    DtlsReliablePacketTransport,
    CapturedPackets,
    Arc<Mutex<Vec<SocketAddr>>>,
) {
    let sent_packets: CapturedPackets = Arc::new(Mutex::new(vec![]));
    let forgotten_peers: Arc<Mutex<Vec<SocketAddr>>> = Arc::new(Mutex::new(vec![]));
    let dtls = MockDtls {
        handle_message: Mutex::new(None),
        sent_packets: sent_packets.clone(),
        forgotten_peers: forgotten_peers.clone(),
        auto_ack_on_send,
        outbound_session_handler: Arc::new(Mutex::new(None)),
        send_hook: None,
    };
    (
        DtlsReliablePacketTransport::new(Box::new(dtls), mtu),
        sent_packets,
        forgotten_peers,
    )
}

impl Dtls for MockDtls {
    fn start(&self, _mux: Arc<UdpNetworkMux>) -> DtlsResult<()> {
        Ok(())
    }

    fn stop(&self) -> DtlsResult<()> {
        Ok(())
    }

    fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> DtlsResult<()> {
        let address = to
            .inet_socket_address()
            .expect("MockDtls::send requires inet socket address");
        self.sent_packets
            .lock()
            .expect("sent_packets lock should not be poisoned")
            .push((address, data.to_vec()));

        if self.auto_ack_on_send && data.len() >= 4 {
            let packet_type = data[0] & 0x0F;
            if packet_type == 0x01
                && let Some(handler) = self.handle_message.lock().unwrap().clone()
            {
                let ack_complete_packet = vec![0x14, 0x00, data[2], data[3]];
                handler(self, to, "mock-auto-ack", &ack_complete_packet);
            }
        }

        if let Some(hook) = self.send_hook.as_ref() {
            hook(to, data);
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

    fn set_handle_new_outbound_session(&self, handler: Option<HandleNewSession>) {
        *self.outbound_session_handler.lock().unwrap() = handler;
    }

    fn with_handle_message(self, handler: HandleMessage) -> Self
    where
        Self: Sized,
    {
        *self.handle_message.lock().unwrap() = Some(handler);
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
    fn forget_peer(&self, endpoint: &NetworkEndpoint) {
        let address = endpoint
            .inet_socket_address()
            .expect("MockDtls::forget_peer requires inet socket address");
        self.forgotten_peers
            .lock()
            .expect("forgotten_peers lock should not be poisoned")
            .push(address);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn new_installs_dtls_handler_that_uses_transport_handler() {
    let transport = DtlsReliablePacketTransport::new(Box::new(MockDtls::new()), 1492);

    /// (issuer, packet) for each call the transport handler received.
    type HandlerCalls = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
    let calls: HandlerCalls = Arc::new(Mutex::new(vec![]));
    let calls_clone = calls.clone();
    let transport_handler: PacketTransportHandleMessage =
        Arc::new(move |_server, _from, issuer, packet| {
            calls_clone
                .lock()
                .expect("calls lock should not be poisoned")
                .push((issuer.to_string(), packet.to_vec()));
            Ok(Some(packet.to_vec()))
        });
    transport.set_handle_message(Some(transport_handler));

    let dtls_handler = transport
        .dtls()
        .get_handle_message()
        .expect("DTLS handler should be installed by packet transport constructor");

    let from_addr: SocketAddr = "127.0.0.1:9090".parse().expect("valid socket address");
    let from = NetworkEndpoint::new_direct(from_addr);
    dtls_handler(transport.dtls(), &from, "peer-issuer", b"hello");

    let locked_calls = calls
        .lock()
        .expect("calls lock should not be poisoned after dtls callback invocation");
    assert_eq!(locked_calls.len(), 1);
    assert_eq!(locked_calls[0].0, "peer-issuer");
    assert_eq!(locked_calls[0].1, b"hello".to_vec());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_handle_message_and_dispatch_handle_message_are_transport_instance_scoped() {
    let captured: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(vec![]));
    let captured_clone = captured.clone();
    let handler: PacketTransportHandleMessage = Arc::new(move |_server, _from, _issuer, packet| {
        captured_clone
            .lock()
            .expect("captured lock should not be poisoned")
            .push(packet.to_vec());
        Ok(Some(vec![0xAA]))
    });

    let transport = DtlsReliablePacketTransport::new(Box::new(MockDtls::new()), 1492)
        .with_handle_message(handler);
    assert!(transport.get_handle_message().is_some());

    let from_addr: SocketAddr = "127.0.0.1:9191".parse().expect("valid socket address");
    let from = NetworkEndpoint::new_direct(from_addr);
    let handled = transport
        .dispatch_handle_message(&from, "issuer-a", b"payload")
        .expect("transport handler should return success");
    assert!(handled.is_some());
    assert_eq!(handled.expect("handled payload should exist"), vec![0xAA]);

    let captured_packets = captured
        .lock()
        .expect("captured lock should not be poisoned after handle_message");
    assert_eq!(captured_packets.as_slice(), &[b"payload".to_vec()]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn mtu_is_set_in_constructor_and_can_be_updated() {
    let mut transport = DtlsReliablePacketTransport::new(Box::new(MockDtls::new()), 1492);
    assert_eq!(transport.mtu(), 1492);

    transport.set_mtu(1200);
    assert_eq!(transport.mtu(), 1200);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_wraps_payload_as_data_single_and_increments_tx_id() {
    let (transport, sent_packets) = new_transport_with_sent_packets(1492);
    let to_addr: SocketAddr = "127.0.0.1:7001".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    transport
        .send(&to, b"hello")
        .expect("first DATA_SINGLE send should succeed");
    transport
        .send(&to, b"world")
        .expect("second DATA_SINGLE send should succeed");

    let packets = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned");
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].0, to_addr);
    assert_eq!(packets[1].0, to_addr);

    assert_eq!(
        packets[0].1,
        vec![0x11, 0x00, 0x00, 0x00, b'h', b'e', b'l', b'l', b'o']
    );
    assert_eq!(
        packets[1].1,
        vec![0x11, 0x00, 0x00, 0x01, b'w', b'o', b'r', b'l', b'd']
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_rejects_block_when_mtu_is_too_small_to_fragment() {
    let (transport, sent_packets) = new_transport_with_sent_packets(8);
    let to_addr: SocketAddr = "127.0.0.1:7002".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    let err = transport
        .send(&to, b"12345")
        .expect_err("a block over mtu-4 needs DATA_FRAG, which an 8-byte mtu cannot carry");
    assert!(err.contains("too small to fragment"), "got: {err}");
    assert!(sent_packets.lock().expect("sent_packets lock").is_empty());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_waits_for_ack_complete_before_returning() {
    let (transport, sent_packets) = new_transport_with_sent_packets_and_ack(1492, false);
    transport.set_retry_delays(vec![
        Duration::from_millis(300),
        Duration::from_millis(600),
        Duration::from_millis(1200),
    ]);

    let transport = Arc::new(transport);
    let to_addr: SocketAddr = "127.0.0.1:7005".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    let transport_for_ack = transport.clone();
    let ack_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        let from = NetworkEndpoint::new_direct(to_addr);
        let ack_complete_packet = vec![0x14, 0x00, 0x00, 0x00];
        let handled = transport_for_ack
            .dispatch_handle_message(&from, "issuer-ack", &ack_complete_packet)
            .expect("ACK_COMPLETE dispatch should succeed");
        assert!(handled.is_none());
    });

    let started = Instant::now();
    transport
        .send(&to, b"hello")
        .expect("send should succeed after ACK_COMPLETE arrives");
    let elapsed = started.elapsed();

    ack_thread
        .join()
        .expect("ack thread should complete without panic");

    assert!(
        elapsed >= Duration::from_millis(60),
        "send should wait for ACK_COMPLETE before returning; elapsed={elapsed:?}"
    );

    let packets = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned");
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0, to_addr);
    assert_eq!(
        packets[0].1,
        vec![0x11, 0x00, 0x00, 0x00, b'h', b'e', b'l', b'l', b'o']
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_succeeds_when_ack_arrives_after_first_retry() {
    let (transport, sent_packets, forgotten_peers) =
        new_transport_with_sent_and_forgotten(1492, false);
    transport.set_retry_delays(vec![
        Duration::from_millis(30),
        Duration::from_millis(300),
        Duration::from_millis(600),
    ]);

    let transport = Arc::new(transport);
    let to_addr: SocketAddr = "127.0.0.1:7007".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    // Deliver ACK 60ms after start: after the first 30ms timeout fires and the retry is sent
    let transport_for_ack = transport.clone();
    let ack_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        let from = NetworkEndpoint::new_direct(to_addr);
        let ack_complete_packet = vec![0x14, 0x00, 0x00, 0x00];
        let handled = transport_for_ack
            .dispatch_handle_message(&from, "issuer-ack", &ack_complete_packet)
            .expect("ACK_COMPLETE dispatch should succeed");
        assert!(handled.is_none());
    });

    let started = Instant::now();
    transport
        .send(&to, b"hello")
        .expect("send should succeed when ACK arrives during second attempt");
    let elapsed = started.elapsed();

    ack_thread
        .join()
        .expect("ack thread should complete without panic");

    assert!(
        elapsed >= Duration::from_millis(30),
        "send should have waited for at least the first retry delay; elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(280),
        "send should not have waited for the full second delay; elapsed={elapsed:?}"
    );

    // Two sends: initial + one retry
    let packets = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned");
    assert_eq!(
        packets.len(),
        2,
        "should have sent initial packet plus one retry"
    );
    assert!(packets.iter().all(|(addr, _)| *addr == to_addr));
    assert!(
        packets
            .iter()
            .all(|(_, pkt)| pkt == &vec![0x11, 0x00, 0x00, 0x00, b'h', b'e', b'l', b'l', b'o'])
    );
    // The retry went out on a fresh session, and the session that carried the ACK is kept.
    assert_eq!(
        forgotten_peers
            .lock()
            .expect("forgotten_peers lock should not be poisoned")
            .as_slice(),
        &[to_addr],
        "the retry should have dropped the session once"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_fails_after_all_retries_exhausted_with_no_ack() {
    let (transport, sent_packets) = new_transport_with_sent_packets_and_ack(1492, false);
    transport.set_retry_delays(vec![
        Duration::from_millis(20),
        Duration::from_millis(20),
        Duration::from_millis(20),
    ]);

    let to_addr: SocketAddr = "127.0.0.1:7006".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    let started = Instant::now();
    let result = transport.send(&to, b"hello");
    let elapsed = started.elapsed();

    assert!(
        result.is_err(),
        "send should fail after all retries are exhausted without an ACK"
    );
    let err = result.expect_err("error expected after retries exhausted");
    assert!(
        err.contains("no ACK_COMPLETE received after"),
        "error message should describe retry exhaustion; got: {err}"
    );
    assert!(
        elapsed >= Duration::from_millis(50),
        "send should have waited for all retry delays; elapsed={elapsed:?}"
    );

    // Initial send + 2 retries (not 3, because after the last delay we fail without re-sending)
    let packets = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned");
    assert_eq!(
        packets.len(),
        3,
        "should have sent initial packet plus 2 retries"
    );
    assert!(packets.iter().all(|(addr, _)| *addr == to_addr));
    assert!(
        packets
            .iter()
            .all(|(_, pkt)| pkt == &vec![0x11, 0x00, 0x00, 0x00, b'h', b'e', b'l', b'l', b'o'])
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn data_single_dispatch_acks_and_suppresses_duplicate_delivery() {
    let (transport, sent_packets) = new_transport_with_sent_packets(1492);

    let delivered_payloads: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(vec![]));
    let delivered_payloads_clone = delivered_payloads.clone();
    transport.set_handle_message(Some(Arc::new(move |_server, _from, _issuer, packet| {
        delivered_payloads_clone
            .lock()
            .expect("delivered_payloads lock should not be poisoned")
            .push(packet.to_vec());
        Ok(Some(packet.to_vec()))
    })));

    let from_addr: SocketAddr = "127.0.0.1:7003".parse().expect("valid socket address");
    let from = NetworkEndpoint::new_direct(from_addr);
    let data_single_packet = vec![0x11, 0x00, 0x12, 0x34, b'd', b'a', b't', b'a'];

    let first = transport
        .dispatch_handle_message(&from, "issuer-a", &data_single_packet)
        .expect("first DATA_SINGLE dispatch should succeed");
    assert_eq!(first, Some(b"data".to_vec()));

    let second = transport
        .dispatch_handle_message(&from, "issuer-a", &data_single_packet)
        .expect("duplicate DATA_SINGLE dispatch should succeed");
    assert!(second.is_none());

    let delivered = delivered_payloads
        .lock()
        .expect("delivered_payloads lock should not be poisoned after dispatch");
    assert_eq!(delivered.as_slice(), &[b"data".to_vec()]);

    let sent = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned after dispatch");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0, from_addr);
    assert_eq!(sent[1].0, from_addr);
    assert_eq!(sent[0].1, vec![0x14, 0x00, 0x12, 0x34]);
    assert_eq!(sent[1].1, vec![0x14, 0x00, 0x12, 0x34]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ack_complete_is_consumed_and_not_forwarded_to_handler() {
    let (transport, sent_packets) = new_transport_with_sent_packets(1492);

    let calls: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(vec![]));
    let calls_clone = calls.clone();
    transport.set_handle_message(Some(Arc::new(move |_server, _from, _issuer, packet| {
        calls_clone
            .lock()
            .expect("calls lock should not be poisoned")
            .push(packet.to_vec());
        Ok(Some(packet.to_vec()))
    })));

    let from_addr: SocketAddr = "127.0.0.1:7004".parse().expect("valid socket address");
    let from = NetworkEndpoint::new_direct(from_addr);
    let ack_complete_packet = vec![0x14, 0x00, 0x00, 0x07];

    let handled = transport
        .dispatch_handle_message(&from, "issuer-b", &ack_complete_packet)
        .expect("ACK_COMPLETE dispatch should succeed");
    assert!(handled.is_none());

    let forwarded_calls = calls
        .lock()
        .expect("calls lock should not be poisoned after ACK_COMPLETE");
    assert!(forwarded_calls.is_empty());

    let sent = sent_packets
        .lock()
        .expect("sent_packets lock should not be poisoned after ACK_COMPLETE");
    assert!(sent.is_empty());
}

// issue #46: after a network change the DTLS session to a non-home root relay can be silently
// dead — sends keep succeeding locally but no ACK_COMPLETE ever returns. When the reliable send
// exhausts all its ACK retries it must forget the peer so the caller's next retry re-handshakes
// instead of reusing the dead session forever. Each retry before that also starts on a fresh
// session (issue #483).
#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_starts_a_fresh_session_for_each_retry_and_forgets_the_peer_after_the_last() {
    let (transport, _sent_packets, forgotten_peers) =
        new_transport_with_sent_and_forgotten(1492, false);
    transport.set_retry_delays(vec![
        Duration::from_millis(20),
        Duration::from_millis(20),
        Duration::from_millis(20),
    ]);

    let to_addr: SocketAddr = "127.0.0.1:7008".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    let result = transport.send(&to, b"hello");
    assert!(
        result.is_err(),
        "send should fail after all retries are exhausted without an ACK"
    );

    let forgotten = forgotten_peers
        .lock()
        .expect("forgotten_peers lock should not be poisoned");
    assert_eq!(
        forgotten.as_slice(),
        &[to_addr, to_addr, to_addr],
        "the peer should be forgotten before each of the two retries and after the last attempt"
    );
}

// A send that is ACKed must NOT forget the peer — the healthy session should be reused.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn send_does_not_forget_peer_when_ack_arrives() {
    let (transport, _sent_packets, forgotten_peers) =
        new_transport_with_sent_and_forgotten(1492, true);

    let to_addr: SocketAddr = "127.0.0.1:7009".parse().expect("valid socket address");
    let to = NetworkEndpoint::new_direct(to_addr);

    transport
        .send(&to, b"hello")
        .expect("send should succeed when the peer auto-acks");

    let forgotten = forgotten_peers
        .lock()
        .expect("forgotten_peers lock should not be poisoned");
    assert!(
        forgotten.is_empty(),
        "a successfully ACKed send must not tear down the healthy session"
    );
}

// When the DTLS layer signals a fresh outbound session, the transport forwards it to the
// installed engine observer with the peer endpoint (issue #50, the DTLS-rebuild reconnect trigger).
#[test]
pub fn outbound_session_forwarded_to_installed_observer() {
    let outbound_session_handler: Arc<Mutex<Option<HandleNewSession>>> = Arc::new(Mutex::new(None));
    let dtls = MockDtls {
        handle_message: Mutex::new(None),
        sent_packets: Arc::new(Mutex::new(vec![])),
        forgotten_peers: Arc::new(Mutex::new(vec![])),
        auto_ack_on_send: false,
        outbound_session_handler: outbound_session_handler.clone(),
        send_hook: None,
    };
    let transport = DtlsReliablePacketTransport::new(Box::new(dtls), 1492);

    // Record endpoints the observer is called with.
    let observed: Arc<Mutex<Vec<SocketAddr>>> = Arc::new(Mutex::new(vec![]));
    let observed_for_cb = observed.clone();
    transport.set_new_outbound_session_observer(Some(Arc::new(move |ep| {
        if let Some(addr) = ep.inet_socket_address() {
            observed_for_cb.lock().unwrap().push(addr);
        }
    })));

    // The transport must have installed a forwarder into the DTLS layer during new().
    let forwarder = outbound_session_handler
        .lock()
        .unwrap()
        .clone()
        .expect("transport should install an outbound-session handler on the DTLS layer");

    // Simulate a fresh outbound session (a DTLS rebuild) to a peer.
    let relay_addr: SocketAddr = "127.0.0.1:7100".parse().expect("valid socket address");
    forwarder(&NetworkEndpoint::new_direct(relay_addr));

    let observed = observed.lock().unwrap();
    assert_eq!(
        &*observed,
        &vec![relay_addr],
        "the installed observer should be invoked with the rebuilt peer endpoint"
    );
}

// With no observer installed, forwarding an outbound-session event is a harmless no-op (it must
// not panic or affect reliable state) — a Dtls impl may fire it before the engine wires an observer.
#[test]
pub fn outbound_session_without_observer_is_noop() {
    let outbound_session_handler: Arc<Mutex<Option<HandleNewSession>>> = Arc::new(Mutex::new(None));
    let dtls = MockDtls {
        handle_message: Mutex::new(None),
        sent_packets: Arc::new(Mutex::new(vec![])),
        forgotten_peers: Arc::new(Mutex::new(vec![])),
        auto_ack_on_send: false,
        outbound_session_handler: outbound_session_handler.clone(),
        send_hook: None,
    };
    let _transport = DtlsReliablePacketTransport::new(Box::new(dtls), 1492);

    let forwarder = outbound_session_handler
        .lock()
        .unwrap()
        .clone()
        .expect("transport should install an outbound-session handler on the DTLS layer");

    // No observer installed; invoking the forwarder must simply do nothing.
    let addr: SocketAddr = "127.0.0.1:7101".parse().expect("valid socket address");
    forwarder(&NetworkEndpoint::new_direct(addr));
}
