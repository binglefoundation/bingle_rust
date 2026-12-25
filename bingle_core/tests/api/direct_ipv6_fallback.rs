// Issue #501, slice 2: a send tries the peer's direct IPv6 endpoint first, with a short connect
// deadline, and falls back to the next path when it fails. The engine remembers per peer whether
// direct IPv6 worked, and forgets on network_change().

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleApi, BingleError, NetworkEndpoint, SendFailureKind};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::ddb::DdbClient;
use bingle_core::dtls::{Dtls, HandleMessage, HandlePeerCertificate, Result};

const PEER: &str = crate::util::test_util::ADDRESS_RECEIVE;
const SHORT: Duration = Duration::from_millis(250);

fn v6() -> SocketAddr {
    "[2606:4700::1111]:4434".parse().unwrap()
}
fn v4() -> SocketAddr {
    "203.0.113.9:4433".parse().unwrap()
}

/// Every send attempt: where it went and the connect deadline it carried.
type Attempts = Arc<Mutex<Vec<(SocketAddr, Option<Duration>)>>>;

/// Records every send. Fails those to `unreachable` (no connection), takes those to `unacked`
/// without an acknowledgement (sent, then lost), and acknowledges the rest as a peer would.
struct PathDtls {
    attempts: Attempts,
    unreachable: HashSet<SocketAddr>,
    unacked: HashSet<SocketAddr>,
    handle_message: Arc<Mutex<Option<HandleMessage>>>,
}

impl Dtls for PathDtls {
    fn start(&self, _mux: Arc<bingle_core::dtls::UdpNetworkMux>) -> Result<()> {
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        Ok(())
    }
    fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> Result<()> {
        let addr = to.inet_socket_address().expect("a direct endpoint");
        self.attempts
            .lock()
            .unwrap()
            .push((addr, to.connect_deadline()));
        if self.unreachable.contains(&addr) {
            return Err("dtls client connect timeout".to_string());
        }
        if self.unacked.contains(&addr) {
            return Ok(());
        }
        if data.len() >= 4
            && (data[0] & 0x0F) == 0x01
            && let Some(h) = self.handle_message.lock().unwrap().clone()
        {
            h(self, to, "mock-auto-ack", &[0x14, 0x00, data[2], data[3]]);
        }
        Ok(())
    }
    // An unacknowledged send is retried on a fresh session (issue #46).
    fn forget_peer(&self, _endpoint: &NetworkEndpoint) {}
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

/// A DDB client that returns fixed candidates for the peer.
struct Candidates(Vec<NetworkEndpoint>);

impl DdbClient for Candidates {
    fn register_ip(
        &self,
        _endpoint: SocketAddr,
        _am_relay: bool,
        _endpoint6: Option<SocketAddr>,
    ) -> std::result::Result<(), BingleError> {
        Ok(())
    }
    fn register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
        _endpoint6: Option<SocketAddr>,
    ) -> std::result::Result<(), BingleError> {
        Ok(())
    }
    fn lookup(&self, _id: &str) -> std::result::Result<NetworkEndpoint, BingleError> {
        Ok(self.0.last().cloned().expect("a candidate"))
    }
    fn lookup_candidates(
        &self,
        _id: &str,
    ) -> std::result::Result<Vec<NetworkEndpoint>, BingleError> {
        Ok(self.0.clone())
    }
    fn signoff(&self) -> std::result::Result<(), BingleError> {
        Ok(())
    }
    fn start_load_from_peer(&self, _peer_id: &str) -> std::result::Result<usize, BingleError> {
        Ok(0)
    }
}

/// An API whose DDB lists `candidates` for the peer and whose DTLS fails sends to `unreachable`.
fn api_with(
    candidates: Vec<SocketAddr>,
    unreachable: &[SocketAddr],
) -> (Arc<BingleApiImpl>, Attempts) {
    api_with_lost_acks(candidates, unreachable, &[])
}

/// As `api_with`, with sends to `unacked` going out but never acknowledged.
fn api_with_lost_acks(
    candidates: Vec<SocketAddr>,
    unreachable: &[SocketAddr],
    unacked: &[SocketAddr],
) -> (Arc<BingleApiImpl>, Attempts) {
    let attempts: Attempts = Arc::new(Mutex::new(Vec::new()));
    let dtls = PathDtls {
        attempts: attempts.clone(),
        unreachable: unreachable.iter().copied().collect(),
        unacked: unacked.iter().copied().collect(),
        handle_message: Arc::new(Mutex::new(None)),
    };
    let api = BingleApiImpl::new_with_dtls(Box::new(dtls));
    let engine = api.engine_for_tests();
    engine.set_ddb_client_for_tests(Arc::new(Candidates(
        candidates
            .into_iter()
            .map(NetworkEndpoint::new_direct)
            .collect(),
    )));
    engine.test_set_direct_ipv6_deadline(SHORT);
    engine.set_retry_delays_for_packet_transport(vec![
        Duration::from_millis(20),
        Duration::from_millis(20),
    ]);
    (api, attempts)
}

fn send(api: &Arc<BingleApiImpl>) -> std::result::Result<bool, BingleError> {
    api.send_message_to_id(&PEER.to_string(), serde_json::json!({"k": 1}), None)
}

fn taken(attempts: &Attempts) -> Vec<(SocketAddr, Option<Duration>)> {
    std::mem::take(&mut *attempts.lock().unwrap())
}

#[test]
#[cfg(not(target_os = "ios"))]
fn direct_ipv6_is_tried_first_with_the_short_deadline() {
    let (api, attempts) = api_with(vec![v6(), v4()], &[]);
    assert!(send(&api).unwrap());
    assert_eq!(taken(&attempts), vec![(v6(), Some(SHORT))]);
    assert_eq!(api.engine_for_tests().direct_ipv6_worked(PEER), Some(true));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_direct_ipv6_that_worked_keeps_the_usual_deadline() {
    let (api, attempts) = api_with(vec![v6(), v4()], &[]);
    send(&api).unwrap();
    taken(&attempts);
    assert!(send(&api).unwrap());
    assert_eq!(taken(&attempts), vec![(v6(), None)]);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_failed_direct_ipv6_falls_back_to_the_next_path() {
    let (api, attempts) = api_with(vec![v6(), v4()], &[v6()]);
    assert!(send(&api).unwrap());
    assert_eq!(taken(&attempts), vec![(v6(), Some(SHORT)), (v4(), None)]);
    assert_eq!(api.engine_for_tests().direct_ipv6_worked(PEER), Some(false));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn after_a_failure_later_sends_go_straight_to_the_next_path() {
    let (api, attempts) = api_with(vec![v6(), v4()], &[v6()]);
    send(&api).unwrap();
    taken(&attempts);
    assert!(send(&api).unwrap());
    assert_eq!(taken(&attempts), vec![(v4(), None)]);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn network_change_tries_direct_ipv6_again() {
    let (api, attempts) = api_with(vec![v6(), v4()], &[v6()]);
    send(&api).unwrap();
    taken(&attempts);
    api.engine_for_tests().network_change();
    assert_eq!(api.engine_for_tests().direct_ipv6_worked(PEER), None);
    send(&api).unwrap();
    assert_eq!(taken(&attempts), vec![(v6(), Some(SHORT)), (v4(), None)]);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_lone_direct_ipv6_path_keeps_the_usual_deadline_and_its_error() {
    // An IPv6-only node with a direct peer: there is nothing to fall back to.
    let (api, attempts) = api_with(vec![v6()], &[v6()]);
    match send(&api) {
        Err(BingleError::Send {
            kind: SendFailureKind::PeerUnreachable,
            ..
        }) => {}
        other => panic!("expected PeerUnreachable, got {:?}", other),
    }
    assert_eq!(taken(&attempts), vec![(v6(), None)]);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn without_endpoint6_the_send_is_as_before() {
    let (api, attempts) = api_with(vec![v4()], &[]);
    assert!(send(&api).unwrap());
    assert_eq!(taken(&attempts), vec![(v4(), None)]);
    assert_eq!(api.engine_for_tests().direct_ipv6_worked(PEER), None);
}

// The data went out, so the peer may have it: falling back to the next path could deliver the
// message twice. The error is returned as for any send, and bingle_local retries it.
#[test]
#[cfg(not(target_os = "ios"))]
fn a_direct_send_that_went_out_unacknowledged_doesnt_fall_back() {
    let (api, attempts) = api_with_lost_acks(vec![v6(), v4()], &[], &[v6()]);
    match send(&api) {
        Err(BingleError::Send {
            kind: SendFailureKind::PeerUnreachable,
            ..
        }) => {}
        other => panic!("expected PeerUnreachable, got {:?}", other),
    }
    let tried = taken(&attempts);
    assert!(!tried.is_empty());
    assert!(
        tried.iter().all(|(addr, _)| *addr == v6()),
        "never sent to the next path: {:?}",
        tried
    );
    // The connection opened, so direct IPv6 works on this network.
    assert_eq!(api.engine_for_tests().direct_ipv6_worked(PEER), Some(true));
}
