// Issue #770: DTLS 1.3 is accepted and originated by separate switches. A session is DTLS 1.3 with
// the X25519MLKEM768 group only when the side that connects originates it and the side that
// answers accepts it, and DTLS 1.2 otherwise, in one handshake: an originating client offers 1.3
// with 1.2 as the minimum, and a peer that doesn't accept 1.3 answers 1.2. The other switch on
// each side (accept on the client, originate on the server) is set the opposite way, to show it
// plays no part.
//
// An on-path attacker who strips the DTLS 1.3 offer from the ClientHello must not get a DTLS 1.2
// session between two peers that would have negotiated 1.3: the handshake fails instead. A server
// that supports DTLS 1.3 but negotiates 1.2 marks its ServerHello random (the downgrade sentinel
// of RFC 8446, which RFC 9147 applies to DTLS 1.3), and an originating client rejects it with
// "inappropriate fallback".

use crate::dtls::test_handlers::mock_peer_cert_handler;
use crate::util::pki;
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::{Dtls, DtlsOpenSsl, UdpNetworkMux};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const HANDSHAKE_RECORD: u8 = 22;
const CLIENT_HELLO: u8 = 1;

/// A ClientHello's supported_versions extension offering DTLS 1.3 (0xFEFC) then 1.2 (0xFEFD):
/// extension type 43, length 5, list length 4.
const OFFERS_DTLS13: [u8; 9] = [0x00, 0x2b, 0x00, 0x05, 0x04, 0xfe, 0xfc, 0xfe, 0xfd];
/// The same extension with the DTLS 1.3 entry replaced by a reserved (GREASE) value a server
/// ignores, so the ClientHello offers DTLS 1.2 alone and keeps its length.
const OFFERS_DTLS12_ONLY: [u8; 9] = [0x00, 0x2b, 0x00, 0x05, 0x04, 0x0a, 0x0a, 0xfe, 0xfd];

pub struct Peers {
    pub client: DtlsOpenSsl,
    pub client_mux: Arc<UdpNetworkMux>,
    pub server_addr: SocketAddr,
    /// Set when the server receives "hello".
    pub delivered: Arc<AtomicBool>,
    _server: DtlsOpenSsl,
    pub server_mux: Arc<UdpNetworkMux>,
}

/// A server that accepts DTLS 1.3 when `accept` is on, and a client that originates it when
/// `originate` is on, on loopback.
pub fn peers(originate: bool, accept: bool) -> Peers {
    peers_seeing_hello(originate, accept, |_server, _from| {})
}

/// As [`peers`], also calling `on_hello` on the server's receive path with the `Dtls` its message
/// handler is given and the sender's endpoint, when "hello" arrives.
pub fn peers_seeing_hello(
    originate: bool,
    accept: bool,
    on_hello: impl Fn(&dyn Dtls, &NetworkEndpoint) + Send + Sync + 'static,
) -> Peers {
    peers_receiving(originate, accept, move |server, from, data| {
        if data == b"hello" {
            on_hello(server, from);
        }
    })
}

/// As [`peers`], also calling `on_message` on the server's receive path with every message it
/// receives (`delivered` is still set by "hello" alone).
pub fn peers_receiving(
    originate: bool,
    accept: bool,
    on_message: impl Fn(&dyn Dtls, &NetworkEndpoint, &[u8]) + Send + Sync + 'static,
) -> Peers {
    let certs = pki::generate_ed25519_test_certs();
    let server_mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind server mux"));
    let server_addr = server_mux.local_addr().expect("server addr");
    let delivered = Arc::new(AtomicBool::new(false));
    let seen = delivered.clone();
    let server = DtlsOpenSsl::new("server".to_string())
        .with_dtls13_accept(accept)
        .with_dtls13_originate(!accept)
        .with_server_signing_cert(certs.server_crt.clone())
        .with_server_signing_private_key(certs.server_key.clone())
        .with_ca_cert(certs.ca_crt.clone())
        .with_handle_peer_certificate(mock_peer_cert_handler)
        .with_handle_message(Arc::new(move |server, from, _issuer, data| {
            on_message(server, from, data);
            if data == b"hello" {
                seen.store(true, Ordering::SeqCst);
            }
        }));
    server_mux.start().expect("server mux start");
    server.start(server_mux.clone()).expect("server start");

    let certs_b = pki::generate_ed25519_test_certs();
    let client = DtlsOpenSsl::new("client".to_string())
        .with_dtls13_originate(originate)
        .with_dtls13_accept(!originate)
        .with_client_cert(certs_b.client_crt.clone())
        .with_client_private_key(certs_b.client_key.clone())
        .with_server_signing_cert(certs_b.server_crt.clone())
        .with_server_signing_private_key(certs_b.server_key.clone())
        .with_ca_cert(certs_b.ca_crt.clone())
        .with_handle_peer_certificate(mock_peer_cert_handler);
    let client_mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind client mux"));
    client_mux.start().expect("client mux start");
    client.start(client_mux.clone()).expect("client start");
    Peers {
        client,
        client_mux,
        server_addr,
        delivered,
        _server: server,
        server_mux,
    }
}

/// Whether `datagram` starts with the first fragment of a first ClientHello: message sequence 0,
/// fragment offset 0. A second ClientHello, after a cookie, has message sequence 1.
fn is_first_client_hello(datagram: &[u8]) -> bool {
    datagram.len() > 24
        && datagram[0] == HANDSHAKE_RECORD
        && datagram[13] == CLIENT_HELLO
        && datagram[17..19] == [0, 0]
        && datagram[19..22] == [0, 0, 0]
}

/// Count the handshakes the client starts, by its first ClientHellos.
fn count_handshakes(mux: &UdpNetworkMux) -> Arc<AtomicUsize> {
    let started = Arc::new(AtomicUsize::new(0));
    let counter = started.clone();
    mux.set_drop_for_tests(Some(Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
        if is_first_client_hello(datagram) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        false
    })));
    started
}

/// Wait for the server to receive the message, up to `within`.
pub fn delivered_within(delivered: &AtomicBool, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while !delivered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    delivered.load(Ordering::SeqCst)
}

/// Connect with the given switches and check the session's protocol and group, and that it took
/// one handshake.
fn negotiates(originate: bool, accept: bool) {
    let p = peers(originate, accept);
    let handshakes = count_handshakes(&p.client_mux);
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);
    let result = p.client.send(&endpoint, b"hello");
    assert!(result.is_ok(), "send failed: {result:?}");
    assert!(
        delivered_within(&p.delivered, Duration::from_secs(5)),
        "the message was not delivered"
    );
    let negotiated = p
        .client
        .negotiated_protocol(&endpoint)
        .expect("a completed handshake records its protocol");
    if originate && accept {
        assert_eq!(negotiated.version, "DTLSv1.3");
        assert_eq!(negotiated.group, "X25519MLKEM768");
    } else {
        assert_eq!(negotiated.version, "DTLSv1.2", "{negotiated:?}");
    }
    assert_eq!(
        handshakes.load(Ordering::SeqCst),
        1,
        "the session took one handshake, with no retry"
    );
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn originate_and_accept_negotiate_dtls13_with_ml_kem() {
    negotiates(true, true);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn originate_to_a_peer_that_does_not_accept_falls_back_to_dtls12_in_one_handshake() {
    negotiates(true, false);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn accept_without_originate_negotiates_dtls12() {
    negotiates(false, true);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn neither_switch_negotiates_dtls12() {
    negotiates(false, false);
}

/// A UDP proxy between one client and `server`, standing in for an on-path attacker. When
/// `strip_dtls13` is on, it rewrites each ClientHello's DTLS 1.3 offer so the server sees DTLS 1.2
/// alone; it counts the datagrams it rewrote.
struct Proxy {
    addr: SocketAddr,
    rewritten: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    fn start(server: SocketAddr, strip_dtls13: bool) -> Proxy {
        let socket = UdpSocket::bind(("127.0.0.1", 0)).expect("bind proxy");
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("proxy read timeout");
        let addr = socket.local_addr().expect("proxy addr");
        let rewritten = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (count, stopped) = (rewritten.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut client: Option<SocketAddr> = None;
            let mut buf = [0u8; 65536];
            while !stopped.load(Ordering::SeqCst) {
                let Ok((len, from)) = socket.recv_from(&mut buf) else {
                    continue;
                };
                let datagram = &mut buf[..len];
                if from == server {
                    if let Some(to) = client {
                        let _ = socket.send_to(datagram, to);
                    }
                    continue;
                }
                client = Some(from);
                if strip_dtls13 && rewrite(datagram, &OFFERS_DTLS13, &OFFERS_DTLS12_ONLY) {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                let _ = socket.send_to(datagram, server);
            }
        });
        Proxy {
            addr,
            rewritten,
            stop,
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Replace the first `from` in `datagram` with `to`, the same length; whether it was found.
fn rewrite(datagram: &mut [u8], from: &[u8], to: &[u8]) -> bool {
    let Some(at) = datagram.windows(from.len()).position(|w| w == from) else {
        return false;
    };
    datagram[at..at + to.len()].copy_from_slice(to);
    true
}

/// Two peers that originate and accept DTLS 1.3, connected through the proxy.
fn through_proxy(strip_dtls13: bool) -> (Peers, Proxy) {
    let p = peers(true, true);
    let proxy = Proxy::start(p.server_addr, strip_dtls13);
    (p, proxy)
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_proxy_passes_dtls13_through_unchanged() {
    let (p, proxy) = through_proxy(false);
    let endpoint = NetworkEndpoint::new_direct(proxy.addr);
    let result = p.client.send(&endpoint, b"hello");
    assert!(result.is_ok(), "send failed: {result:?}");
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    let negotiated = p
        .client
        .negotiated_protocol(&endpoint)
        .expect("a completed handshake");
    assert_eq!(negotiated.version, "DTLSv1.3");
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn stripping_the_dtls13_offer_in_flight_fails_the_handshake_rather_than_downgrading() {
    let (p, proxy) = through_proxy(true);
    let endpoint = NetworkEndpoint::new_direct(proxy.addr);
    let result = p.client.send(&endpoint, b"hello");
    assert!(
        proxy.rewritten.load(Ordering::SeqCst) > 0,
        "the proxy found the DTLS 1.3 offer to strip"
    );
    let negotiated = p.client.negotiated_protocol(&endpoint);
    assert!(
        negotiated.is_none(),
        "a stripped DTLS 1.3 offer completed a session: {negotiated:?}"
    );
    // The client rejects the server's DTLS 1.2 answer at the ServerHello, from the downgrade
    // sentinel in its random, before the Finished messages would have caught the change.
    let error = result.expect_err("a stripped DTLS 1.3 offer let the send succeed");
    assert!(
        error.contains("inappropriate fallback"),
        "failed for another reason than the downgrade sentinel: {error}"
    );
    assert!(
        !delivered_within(&p.delivered, Duration::from_millis(500)),
        "the message was delivered over a downgraded session"
    );
}
