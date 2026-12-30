// Issue #647: DTLS runs over UDP, so a lost handshake flight must be sent again. The handshake was
// only woken by an incoming datagram, so after a loss it waited out the 10 s connect deadline and
// the send failed. Now it wakes when OpenSSL's retransmission timer is due, and the flight is sent
// again in about a second. Each test loses one datagram of the handshake, once, through the UDP
// mux's test loss hook, and sends once with no retry.

use crate::dtls::test_handlers::mock_peer_cert_handler;
use crate::util::pki;
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::{Dtls, DtlsOpenSsl, UdpNetworkMux};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Well within the 10 s connect deadline: the first retransmission is due after about 1 s.
const RECOVERED_WITHIN: Duration = Duration::from_secs(5);

const HANDSHAKE_RECORD: u8 = 22;
const CHANGE_CIPHER_SPEC_RECORD: u8 = 20;
const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;

/// The handshake message type of a plaintext DTLS handshake record, if `datagram` starts with one.
fn handshake_type(datagram: &[u8]) -> Option<u8> {
    (datagram.len() > 13 && datagram[0] == HANDSHAKE_RECORD).then(|| datagram[13])
}

/// Whether any DTLS record in `datagram` is a ChangeCipherSpec. A datagram can carry several
/// records, each with a 13-byte header whose last two bytes are the record's length.
fn has_change_cipher_spec(datagram: &[u8]) -> bool {
    let mut at = 0;
    while at + 13 <= datagram.len() {
        if datagram[at] == CHANGE_CIPHER_SPEC_RECORD {
            return true;
        }
        let len = usize::from(u16::from_be_bytes([datagram[at + 11], datagram[at + 12]]));
        at += 13 + len;
    }
    false
}

/// A drop rule that loses the first datagram `matches` picks, and nothing else.
fn lose_first(
    matches: impl Fn(&[u8]) -> bool + Send + Sync + 'static,
) -> (
    bingle_core::dtls::network_mux_udp::DropForTests,
    Arc<AtomicBool>,
) {
    let lost = Arc::new(AtomicBool::new(false));
    let flag = lost.clone();
    let rule = Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
        matches(datagram) && !flag.swap(true, Ordering::SeqCst)
    });
    (rule, lost)
}

struct Pair {
    client: DtlsOpenSsl,
    client_mux: Arc<UdpNetworkMux>,
    server_mux: Arc<UdpNetworkMux>,
    server_addr: SocketAddr,
    delivered: Arc<AtomicBool>,
    _server: DtlsOpenSsl,
}

/// A server and a client on loopback; `dtls13` lets both negotiate DTLS 1.3.
fn pair(dtls13: bool) -> Pair {
    let certs = pki::generate_ed25519_test_certs();
    let server_mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind server mux"));
    let server_addr = server_mux.local_addr().expect("server addr");
    let delivered = Arc::new(AtomicBool::new(false));
    let seen = delivered.clone();
    let server = DtlsOpenSsl::new("server".to_string())
        .with_dtls13(dtls13)
        .with_null_encryption()
        .with_server_signing_cert(certs.server_crt.clone())
        .with_server_signing_private_key(certs.server_key.clone())
        .with_ca_cert(certs.ca_crt.clone())
        .with_handle_peer_certificate(mock_peer_cert_handler)
        .with_handle_message(Arc::new(move |_server, _from, _issuer, data| {
            if data == b"after loss" {
                seen.store(true, Ordering::SeqCst);
            }
        }));
    server_mux.start().expect("server mux start");
    server.start(server_mux.clone()).expect("server start");

    let certs_b = pki::generate_ed25519_test_certs();
    let client = DtlsOpenSsl::new("client".to_string())
        .with_dtls13(dtls13)
        .with_null_encryption()
        .with_client_cert(certs_b.client_crt.clone())
        .with_client_private_key(certs_b.client_key.clone())
        .with_server_signing_cert(certs_b.server_crt.clone())
        .with_server_signing_private_key(certs_b.server_key.clone())
        .with_ca_cert(certs_b.ca_crt.clone())
        .with_handle_peer_certificate(mock_peer_cert_handler);
    let client_mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind client mux"));
    client_mux.start().expect("client mux start");
    client.start(client_mux.clone()).expect("client start");
    Pair {
        client,
        client_mux,
        server_mux,
        server_addr,
        delivered,
        _server: server,
    }
}

/// Send once, with no retry, and check the message arrived well within the connect deadline,
/// after the chosen datagram was lost.
fn send_recovers(p: &Pair, lost: &AtomicBool) {
    let start = Instant::now();
    let result = p
        .client
        .send(&NetworkEndpoint::new_direct(p.server_addr), b"after loss");
    let took = start.elapsed();
    assert!(lost.load(Ordering::SeqCst), "the datagram was lost");
    assert!(result.is_ok(), "send failed after {took:?}: {result:?}");
    let deadline = start + RECOVERED_WITHIN;
    while !p.delivered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        p.delivered.load(Ordering::SeqCst),
        "the message was not delivered within {RECOVERED_WITHIN:?}"
    );
    assert!(
        start.elapsed() < RECOVERED_WITHIN,
        "recovery took {:?}",
        start.elapsed()
    );
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lost_client_hello_is_sent_again() {
    let p = pair(false);
    let (rule, lost) = lose_first(|d| handshake_type(d) == Some(CLIENT_HELLO));
    p.client_mux.set_drop_for_tests(Some(rule));
    send_recovers(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lost_server_flight_is_sent_again() {
    let p = pair(false);
    let (rule, lost) = lose_first(|d| handshake_type(d) == Some(SERVER_HELLO));
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lost_client_second_flight_is_sent_again() {
    let p = pair(false);
    // The client's first datagram after its ClientHello starts its second flight (its certificate
    // and key exchange).
    let (rule, lost) = lose_first(|d| handshake_type(d).is_some_and(|t| t != CLIENT_HELLO));
    p.client_mux.set_drop_for_tests(Some(rule));
    send_recovers(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lost_server_final_flight_is_sent_again() {
    let p = pair(false);
    // The server's handshake is complete once it has sent its final flight (its session ticket,
    // ChangeCipherSpec and Finished, in one datagram), so the accept side is already reading
    // application data when it is lost. The client's timer resends the client's final flight,
    // and reading it makes the server send its own again.
    let (rule, lost) = lose_first(has_change_cipher_spec);
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers(&p, &lost);
}

// ---- DTLS 1.3 (issue #760) ----
//
// A DTLS 1.3 handshake here is: the client's ClientHello (in about seven fragments, with the
// X25519MLKEM768 key share), the server's HelloRetryRequest carrying the cookie, the second
// ClientHello, then the server's flight (ServerHello in several plaintext fragments, then
// encrypted records) and the client's encrypted flight. Losing a fragment of the server's flight
// used to stall the client until its connect deadline: OpenSSL returned WANT_READ after records
// it couldn't use yet without reading again, so the handshake slept until its next timer.

/// A drop rule that loses the `nth` (from 1) datagram `matches` picks, and nothing else.
fn lose_nth(
    nth: usize,
    matches: impl Fn(&[u8]) -> bool + Send + Sync + 'static,
) -> (
    bingle_core::dtls::network_mux_udp::DropForTests,
    Arc<AtomicBool>,
) {
    let lost = Arc::new(AtomicBool::new(false));
    let flag = lost.clone();
    let seen = std::sync::atomic::AtomicUsize::new(0);
    let rule = Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
        matches(datagram)
            && seen.fetch_add(1, Ordering::SeqCst) + 1 == nth
            && !flag.swap(true, Ordering::SeqCst)
    });
    (rule, lost)
}

/// The handshake message sequence number of a plaintext handshake record's first message.
fn message_seq(datagram: &[u8]) -> Option<u16> {
    handshake_type(datagram)?;
    Some(u16::from_be_bytes([*datagram.get(17)?, *datagram.get(18)?]))
}

/// Whether `datagram` starts with a DTLS 1.3 encrypted record (unified header, 0b001xxxxx).
fn is_encrypted_dtls13(datagram: &[u8]) -> bool {
    datagram.first().is_some_and(|b| b & 0xe0 == 0x20)
}

/// As `send_recovers`, and check the session is DTLS 1.3 with the hybrid group.
fn send_recovers_dtls13(p: &Pair, lost: &AtomicBool) {
    send_recovers(p, lost);
    let protocol = p
        .client
        .negotiated_protocol(&NetworkEndpoint::new_direct(p.server_addr))
        .expect("negotiated protocol");
    assert_eq!(protocol.version, "DTLSv1.3");
    assert_eq!(protocol.group, "X25519MLKEM768");
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_client_hello_fragment_is_sent_again() {
    let p = pair(true);
    let (rule, lost) = lose_nth(1, |d| handshake_type(d) == Some(CLIENT_HELLO));
    p.client_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_hello_retry_request_is_sent_again() {
    let p = pair(true);
    // The server's first ServerHello-type message is the HelloRetryRequest.
    let (rule, lost) = lose_nth(1, |d| handshake_type(d) == Some(SERVER_HELLO));
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_second_client_hello_fragment_is_sent_again() {
    let p = pair(true);
    let (rule, lost) = lose_nth(1, |d| {
        handshake_type(d) == Some(CLIENT_HELLO) && message_seq(d) == Some(1)
    });
    p.client_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_first_server_hello_fragment_is_sent_again() {
    let p = pair(true);
    // The second ServerHello-type datagram: the first fragment of the real ServerHello.
    let (rule, lost) = lose_nth(2, |d| handshake_type(d) == Some(SERVER_HELLO));
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_later_fragment_of_the_server_flight_is_sent_again() {
    let p = pair(true);
    // At the 1,225-byte MTU (#790) the ServerHello fits one datagram, and the server's encrypted
    // flight (EncryptedExtensions, CertificateRequest, Certificate, CertificateVerify, Finished)
    // takes two: lose the second.
    let (rule, lost) = lose_nth(2, is_encrypted_dtls13);
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_encrypted_server_datagram_is_sent_again() {
    let p = pair(true);
    let (rule, lost) = lose_nth(1, is_encrypted_dtls13);
    p.server_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_client_second_flight_is_sent_again() {
    let p = pair(true);
    // The client's first encrypted datagram starts its second flight (Certificate,
    // CertificateVerify, Finished).
    let (rule, lost) = lose_nth(1, is_encrypted_dtls13);
    p.client_mux.set_drop_for_tests(Some(rule));
    send_recovers_dtls13(&p, &lost);
}
