// Spike for issue #737: DTLS 1.3 with the X25519MLKEM768 hybrid post-quantum group, beside
// DTLS 1.2. Two `DtlsOpenSsl` nodes on loopback, with the app's own PKI (an Ed25519 CA from the
// account key, a P-256 leaf) and its peer certificate check. Each node's UDP mux records every
// datagram it sends, so the tests can read the handshake: the protocol and group negotiated, the
// HelloRetryRequest cookie, how the first ClientHello is fragmented, and what the handshake costs.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::dtls_forged_ca_rejection::{Creds, genuine};
use crate::util::pki;
use crate::util::test_util::{
    ADDRESS_10MIL, ADDRESS_SPEND, PASSPHRASE_10MIL, PASSPHRASE_SPEND, init_test_logging,
};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::dtls13::{NegotiatedProtocol, allow_dtls13};
use bingle_core::dtls::{Dtls, DtlsOpenSsl, UdpNetworkMux};
use bingle_core::protocol::cert_verify::peer_certificate_handler;

const HANDSHAKE_RECORD: u8 = 22;
const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const EXT_COOKIE: u16 = 0x002c;
const EXT_KEY_SHARE: u16 = 0x0033;
const GROUP_X25519MLKEM768: u16 = 0x11ec;
/// The ServerHello random that marks a HelloRetryRequest (RFC 8446, section 4.1.3).
const HRR_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// A datagram one node sent, and when.
#[derive(Clone)]
struct Sent {
    by: &'static str,
    datagram: Vec<u8>,
}

type Capture = Arc<Mutex<Vec<Sent>>>;
type Loss = Arc<Mutex<Option<Box<dyn Fn(&[u8]) -> bool + Send>>>>;

/// A started node, recording what it receives and every datagram it sends.
struct Node {
    dtls: DtlsOpenSsl,
    mux: Arc<UdpNetworkMux>,
    addr: SocketAddr,
    received: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Loses the first datagram this rule matches, when set.
    loss: Loss,
}

impl Node {
    fn start(
        name: &'static str,
        creds: &Creds,
        dtls13: bool,
        port: u16,
        capture: &Capture,
    ) -> Node {
        let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        let dtls = DtlsOpenSsl::new(name.to_string())
            .with_dtls13(dtls13)
            .with_handle_peer_certificate(peer_certificate_handler())
            .with_client_cert(creds.client_crt.clone())
            .with_client_private_key(creds.client_key.clone())
            .with_server_signing_cert(creds.server_crt.clone())
            .with_server_signing_private_key(creds.server_key.clone())
            .with_ca_cert(creds.ca.clone())
            .with_handle_message(Arc::new(move |d: &dyn Dtls, from, _issuer, data: &[u8]| {
                if let Ok(mut r) = sink.lock() {
                    r.push(data.to_vec());
                }
                if data.starts_with(b"ping") {
                    let mut reply = b"pong:".to_vec();
                    reply.extend_from_slice(data);
                    let _ = d.send(from, &reply);
                }
            }));
        let mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", port)).expect("bind mux"));
        let addr = mux.local_addr().expect("mux addr");
        let loss: Loss = Arc::new(Mutex::new(None));
        {
            let (capture, loss) = (capture.clone(), loss.clone());
            mux.set_drop_for_tests(Some(Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
                let mut rule = loss.lock().unwrap();
                if rule.as_ref().is_some_and(|lose| lose(datagram)) {
                    *rule = None;
                    return true;
                }
                capture.lock().unwrap().push(Sent {
                    by: name,
                    datagram: datagram.to_vec(),
                });
                false
            })));
        }
        mux.start().expect("mux start");
        dtls.start(mux.clone()).expect("dtls start");
        Node {
            dtls,
            mux,
            addr,
            received,
            loss,
        }
    }

    fn got(&self, payload: &[u8], timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.received.lock().unwrap().iter().any(|p| p == payload) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn lose_first(&self, rule: impl Fn(&[u8]) -> bool + Send + 'static) {
        *self.loss.lock().unwrap() = Some(Box::new(rule));
    }

    fn protocol_with(&self, other: &Node) -> Option<NegotiatedProtocol> {
        self.dtls
            .negotiated_protocol(&NetworkEndpoint::new_direct(other.addr))
    }

    fn stop(&self) {
        let _ = self.dtls.stop();
        self.mux.stop();
    }
}

fn server_creds() -> Creds {
    genuine(PASSPHRASE_10MIL, ADDRESS_10MIL)
}

fn client_creds() -> Creds {
    genuine(PASSPHRASE_SPEND, ADDRESS_SPEND)
}

/// Start a server and a client sharing one capture. The client expects the server's id, so the
/// app's identity check (the CA key is the peer's account key) runs on every session.
fn pair(server13: bool, client13: bool) -> (Node, Node, Capture) {
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let server = Node::start("server", &server_creds(), server13, 0, &capture);
    let client = Node::start("client", &client_creds(), client13, 0, &capture);
    client
        .dtls
        .expect_peer_id(&NetworkEndpoint::new_direct(server.addr), ADDRESS_10MIL);
    (server, client, capture)
}

/// Client sends "ping"; check the server gets it and the client gets the reply.
fn ping(server: &Node, client: &Node) {
    client
        .dtls
        .send(&NetworkEndpoint::new_direct(server.addr), b"ping")
        .expect("client send");
    assert!(
        server.got(b"ping", Duration::from_secs(5)),
        "server got no ping"
    );
    assert!(
        client.got(b"pong:ping", Duration::from_secs(5)),
        "client got no reply"
    );
}

// ---- reading plaintext handshake messages out of the capture ----

/// One plaintext handshake fragment.
struct Fragment {
    msg_type: u8,
    length: usize,
    seq: u16,
    offset: usize,
    body: Vec<u8>,
}

/// The plaintext handshake fragments in `datagram`, stopping at the first record that isn't a
/// plaintext DTLS record (a DTLS 1.3 encrypted record has a unified header).
fn fragments(datagram: &[u8]) -> Vec<Fragment> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 13 <= datagram.len() {
        let content_type = datagram[at];
        if !(20..=23).contains(&content_type) {
            break;
        }
        let len = usize::from(u16::from_be_bytes([datagram[at + 11], datagram[at + 12]]));
        let epoch = u16::from_be_bytes([datagram[at + 3], datagram[at + 4]]);
        let record = &datagram[(at + 13).min(datagram.len())..(at + 13 + len).min(datagram.len())];
        if content_type == HANDSHAKE_RECORD && epoch == 0 {
            let mut h = 0;
            while h + 12 <= record.len() {
                let length = u32::from_be_bytes([0, record[h + 1], record[h + 2], record[h + 3]]);
                let seq = u16::from_be_bytes([record[h + 4], record[h + 5]]);
                let offset = u32::from_be_bytes([0, record[h + 6], record[h + 7], record[h + 8]]);
                let frag_len =
                    u32::from_be_bytes([0, record[h + 9], record[h + 10], record[h + 11]]) as usize;
                let end = (h + 12 + frag_len).min(record.len());
                out.push(Fragment {
                    msg_type: record[h],
                    length: length as usize,
                    seq,
                    offset: offset as usize,
                    body: record[h + 12..end].to_vec(),
                });
                h += 12 + frag_len;
            }
        }
        at += 13 + len;
    }
    out
}

/// A handshake message reassembled from its fragments, with how many datagrams carried it.
struct Message {
    msg_type: u8,
    body: Vec<u8>,
    datagrams: usize,
    fragment_sizes: Vec<usize>,
}

/// The plaintext handshake messages `by` sent, reassembled, in message sequence order. A
/// retransmitted fragment counts once.
fn messages(capture: &Capture, by: &str) -> Vec<Message> {
    struct Building {
        msg_type: u8,
        body: Vec<u8>,
        offsets: BTreeSet<usize>,
        datagrams: usize,
        fragment_sizes: Vec<usize>,
    }
    let mut by_seq: BTreeMap<(u16, u8), Building> = BTreeMap::new();
    for sent in capture.lock().unwrap().iter().filter(|s| s.by == by) {
        let mut counted = BTreeSet::new();
        for f in fragments(&sent.datagram) {
            let b = by_seq
                .entry((f.seq, f.msg_type))
                .or_insert_with(|| Building {
                    msg_type: f.msg_type,
                    body: vec![0; f.length],
                    offsets: BTreeSet::new(),
                    datagrams: 0,
                    fragment_sizes: Vec::new(),
                });
            if !b.offsets.insert(f.offset) {
                continue;
            }
            let end = (f.offset + f.body.len()).min(b.body.len());
            b.body[f.offset..end].copy_from_slice(&f.body[..end - f.offset]);
            b.fragment_sizes.push(f.body.len());
            if counted.insert((f.seq, f.msg_type)) {
                b.datagrams += 1;
            }
        }
    }
    by_seq
        .into_values()
        .map(|b| Message {
            msg_type: b.msg_type,
            body: b.body,
            datagrams: b.datagrams,
            fragment_sizes: b.fragment_sizes,
        })
        .collect()
}

/// What a ClientHello carries that the tests look at.
#[derive(Debug)]
struct Hello {
    legacy_cookie_len: usize,
    cookie_extension_len: Option<usize>,
    key_share_groups: Vec<u16>,
    len: usize,
}

fn parse_client_hello(body: &[u8]) -> Option<Hello> {
    let mut p = 2 + 32;
    let sid = *body.get(p)? as usize;
    p += 1 + sid;
    let legacy_cookie_len = *body.get(p)? as usize;
    p += 1 + legacy_cookie_len;
    let cs = u16::from_be_bytes([*body.get(p)?, *body.get(p + 1)?]) as usize;
    p += 2 + cs;
    let comp = *body.get(p)? as usize;
    p += 1 + comp;
    let ext_end = p + 2 + u16::from_be_bytes([*body.get(p)?, *body.get(p + 1)?]) as usize;
    p += 2;
    let mut hello = Hello {
        legacy_cookie_len,
        cookie_extension_len: None,
        key_share_groups: Vec::new(),
        len: body.len(),
    };
    while p + 4 <= ext_end.min(body.len()) {
        let ty = u16::from_be_bytes([body[p], body[p + 1]]);
        let len = u16::from_be_bytes([body[p + 2], body[p + 3]]) as usize;
        let ext = body.get(p + 4..p + 4 + len)?;
        match ty {
            EXT_COOKIE => hello.cookie_extension_len = Some(len),
            EXT_KEY_SHARE => {
                let mut q = 2;
                while q + 4 <= ext.len() {
                    hello
                        .key_share_groups
                        .push(u16::from_be_bytes([ext[q], ext[q + 1]]));
                    q += 4 + u16::from_be_bytes([ext[q + 2], ext[q + 3]]) as usize;
                }
            }
            _ => {}
        }
        p += 4 + len;
    }
    Some(hello)
}

fn client_hellos(capture: &Capture) -> Vec<(Hello, usize, Vec<usize>)> {
    messages(capture, "client")
        .into_iter()
        .filter(|m| m.msg_type == CLIENT_HELLO)
        .filter_map(|m| parse_client_hello(&m.body).map(|h| (h, m.datagrams, m.fragment_sizes)))
        .collect()
}

fn server_sent_hello_retry_request(capture: &Capture) -> bool {
    messages(capture, "server")
        .iter()
        .any(|m| m.msg_type == SERVER_HELLO && m.body.get(2..34) == Some(&HRR_RANDOM[..]))
}

/// Bytes, datagrams and flights (runs of datagrams from one side) in the capture.
fn cost(capture: &Capture) -> (usize, usize, usize) {
    let sent = capture.lock().unwrap();
    let mut flights = 0;
    let mut last = "";
    for s in sent.iter() {
        if s.by != last {
            flights += 1;
            last = s.by;
        }
    }
    (
        sent.iter().map(|s| s.datagram.len()).sum(),
        sent.len(),
        flights,
    )
}

// ---- negotiation ----

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_peers_negotiate_x25519mlkem768() {
    init_test_logging();
    let (server, client, _capture) = pair(true, true);
    ping(&server, &client);
    let expected = NegotiatedProtocol {
        version: "DTLSv1.3".to_string(),
        group: "X25519MLKEM768".to_string(),
    };
    assert_eq!(client.protocol_with(&server), Some(expected.clone()));
    assert_eq!(server.protocol_with(&client), Some(expected));
    client.stop();
    server.stop();
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls13_client_falls_back_to_dtls12_with_a_dtls12_server() {
    init_test_logging();
    let (server, client, _capture) = pair(false, true);
    ping(&server, &client);
    let p = client.protocol_with(&server).expect("client protocol");
    assert_eq!(p.version, "DTLSv1.2");
    // DTLS 1.2 reports the classical group in lower case.
    assert!(p.group.eq_ignore_ascii_case("X25519"), "group {}", p.group);
    client.stop();
    server.stop();
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls12_client_falls_back_to_dtls12_with_a_dtls13_server() {
    init_test_logging();
    let (server, client, _capture) = pair(true, false);
    ping(&server, &client);
    let p = client.protocol_with(&server).expect("client protocol");
    assert_eq!(p.version, "DTLSv1.2");
    assert_eq!(
        server
            .protocol_with(&client)
            .expect("server protocol")
            .version,
        "DTLSv1.2"
    );
    client.stop();
    server.stop();
}

// ---- identity ----

/// The app's identity check still runs under DTLS 1.3: a peer that verifies as another id fails
/// the send, and a CA whose key isn't the claimed account's key fails the handshake.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_sessions_keep_the_identity_checks() {
    init_test_logging();
    let (server, client, _capture) = pair(true, true);
    let to = NetworkEndpoint::new_direct(server.addr);
    client
        .dtls
        .expect_peer_id(&to, crate::util::test_util::ADDRESS_RECEIVE);
    assert!(
        client.dtls.send(&to, b"wrong id").is_err(),
        "send to the wrong id succeeded"
    );
    assert!(!server.got(b"wrong id", Duration::from_millis(500)));
    client.stop();
    server.stop();

    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let honest = Node::start("server", &server_creds(), true, 0, &capture);
    let f = pki::generate_forged_test_certs(ADDRESS_SPEND);
    let forged = Creds {
        ca: f.ca_crt,
        server_crt: f.server_crt,
        server_key: f.server_key,
        client_crt: f.client_crt,
        client_key: f.client_key,
    };
    let liar = Node::start("client", &forged, true, 0, &capture);
    let _ = liar
        .dtls
        .send(&NetworkEndpoint::new_direct(honest.addr), b"forged");
    assert!(
        !honest.got(b"forged", Duration::from_secs(2)),
        "a forged CA's message was delivered over DTLS 1.3"
    );
    liar.stop();
    honest.stop();
}

// ---- cookie (address validation) ----

/// Our per-connection cookie callbacks drive the DTLS 1.3 HelloRetryRequest cookie without the
/// listener API: the first ClientHello is answered with a HelloRetryRequest, and the second
/// ClientHello carries the cookie in its `cookie` extension (its legacy cookie field is empty).
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_cookie_exchange_uses_a_hello_retry_request() {
    init_test_logging();
    let (server, client, capture) = pair(true, true);
    ping(&server, &client);
    assert!(
        server_sent_hello_retry_request(&capture),
        "the server sent no HelloRetryRequest"
    );
    let hellos = client_hellos(&capture);
    assert_eq!(
        hellos.len(),
        2,
        "client hellos: {:?}",
        hellos.iter().map(|h| &h.0).collect::<Vec<_>>()
    );
    assert_eq!(hellos[0].0.cookie_extension_len, None);
    assert!(
        hellos[1].0.cookie_extension_len.is_some(),
        "second hello has no cookie extension"
    );
    assert_eq!(hellos[1].0.legacy_cookie_len, 0);
    client.stop();
    server.stop();
}

// ---- fragmentation ----

/// The first ClientHello carries the hybrid key share (1216 bytes for X25519MLKEM768), and the
/// handshake completes however OpenSSL fragments it.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_first_client_hello_carries_the_hybrid_key_share() {
    init_test_logging();
    let (server, client, capture) = pair(true, true);
    ping(&server, &client);
    let hellos = client_hellos(&capture);
    let (first, datagrams, sizes) = &hellos[0];
    eprintln!(
        "[#737] first ClientHello: {} bytes in {} datagram(s), fragments {:?}, key shares {:04x?}",
        first.len, datagrams, sizes, first.key_share_groups
    );
    assert!(first.key_share_groups.contains(&GROUP_X25519MLKEM768));
    assert!(first.len > 1216);
    client.stop();
    server.stop();
}

/// OpenSSL already sends the first ClientHello in fragments of about 230 bytes (the custom BIO
/// under tokio-openssl reports no MTU, so OpenSSL uses its minimum). Splitting them again, into
/// 100-byte fragments one per datagram, still completes. A relay in the middle (see `api::dtls_via_relay_integration`) is checked there.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_client_hello_fragmented_by_a_small_mtu_completes() {
    init_test_logging();
    let (server, client, capture) = pair(true, true);
    let splitter = Splitter::new(server.addr, 100);
    let to = NetworkEndpoint::new_direct(splitter.addr());
    client.dtls.expect_peer_id(&to, ADDRESS_10MIL);
    client
        .dtls
        .send(&to, b"ping")
        .expect("send through splitter");
    assert!(server.got(b"ping", Duration::from_secs(5)));
    let p = client.dtls.negotiated_protocol(&to).expect("protocol");
    assert_eq!(p.version, "DTLSv1.3");
    assert_eq!(p.group, "X25519MLKEM768");
    eprintln!(
        "[#737] through a 100-byte splitter: {} datagrams re-fragmented",
        splitter.split_count()
    );
    assert!(splitter.split_count() > 0, "nothing needed splitting");
    let _ = capture;
    client.stop();
    server.stop();
}

/// A UDP relay that re-fragments every DTLS handshake fragment bigger than `max` bytes into
/// pieces of at most `max` bytes, one record per datagram, as a path with a small MTU forces a
/// sender to. Datagrams that aren't plaintext handshake records pass unchanged.
struct Splitter {
    inside: Arc<UdpSocket>,
    split: Arc<std::sync::atomic::AtomicUsize>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl Splitter {
    fn new(server: SocketAddr, max: usize) -> Splitter {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let inside = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("bind inside"));
        let outside = Arc::new(UdpSocket::bind("127.0.0.1:0").expect("bind outside"));
        for s in [&inside, &outside] {
            s.set_read_timeout(Some(Duration::from_millis(50)))
                .expect("timeout");
        }
        let running = Arc::new(AtomicBool::new(true));
        let split = Arc::new(AtomicUsize::new(0));
        let client: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
        {
            let (inside, outside, client, running, split) = (
                inside.clone(),
                outside.clone(),
                client.clone(),
                running.clone(),
                split.clone(),
            );
            thread::spawn(move || {
                let mut buf = [0u8; 65536];
                // Every plaintext record forwarded gets the next number, so the pieces never
                // repeat a record number and the server's replay check keeps them all.
                let mut next_seq = 0u64;
                while running.load(Ordering::SeqCst) {
                    if let Ok((n, from)) = inside.recv_from(&mut buf) {
                        *client.lock().unwrap() = Some(from);
                        let pieces = refragment(&buf[..n], max, &mut next_seq);
                        if pieces.len() > 1 {
                            split.fetch_add(1, Ordering::SeqCst);
                        }
                        for piece in pieces {
                            let _ = outside.send_to(&piece, server);
                        }
                    }
                }
            });
        }
        {
            let (inside, running) = (inside.clone(), running.clone());
            thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while running.load(Ordering::SeqCst) {
                    if let Ok((n, _)) = outside.recv_from(&mut buf)
                        && let Some(to) = *client.lock().unwrap()
                    {
                        let _ = inside.send_to(&buf[..n], to);
                    }
                }
            });
        }
        Splitter {
            inside,
            split,
            running,
        }
    }

    fn addr(&self) -> SocketAddr {
        self.inside.local_addr().expect("inside addr")
    }

    fn split_count(&self) -> usize {
        self.split.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for Splitter {
    fn drop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Split each plaintext handshake fragment in `datagram` into fragments of at most `max` body
/// bytes, each in its own record and datagram, numbering the records from `next_seq`. A datagram
/// with anything else is returned whole.
fn refragment(datagram: &[u8], max: usize, next_seq: &mut u64) -> Vec<Vec<u8>> {
    let frags = fragments(datagram);
    let all_plain_handshake = !frags.is_empty() && {
        let mut at = 0;
        let mut ok = true;
        while at + 13 <= datagram.len() {
            let len = usize::from(u16::from_be_bytes([datagram[at + 11], datagram[at + 12]]));
            let epoch = u16::from_be_bytes([datagram[at + 3], datagram[at + 4]]);
            ok &= datagram[at] == HANDSHAKE_RECORD && epoch == 0;
            at += 13 + len;
        }
        ok && at == datagram.len()
    };
    if !all_plain_handshake {
        return vec![datagram.to_vec()];
    }
    let version = [datagram[1], datagram[2]];
    let mut out = Vec::new();
    for f in frags {
        for (i, chunk) in f.body.chunks(max).enumerate() {
            let offset = f.offset + i * max;
            let mut hs = vec![f.msg_type];
            hs.extend_from_slice(&(f.length as u32).to_be_bytes()[1..]);
            hs.extend_from_slice(&f.seq.to_be_bytes());
            hs.extend_from_slice(&(offset as u32).to_be_bytes()[1..]);
            hs.extend_from_slice(&(chunk.len() as u32).to_be_bytes()[1..]);
            hs.extend_from_slice(chunk);
            let mut rec = vec![HANDSHAKE_RECORD, version[0], version[1], 0, 0];
            rec.extend_from_slice(&next_seq.to_be_bytes()[2..]);
            rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
            rec.extend_from_slice(&hs);
            out.push(rec);
            *next_seq += 1;
        }
    }
    out
}

// ---- loss and retransmission (the #647 timer) ----

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_first_client_hello_datagram_is_sent_again() {
    init_test_logging();
    let (server, client, _capture) = pair(true, true);
    client.lose_first(|d| fragments(d).iter().any(|f| f.msg_type == CLIENT_HELLO));
    let start = Instant::now();
    ping(&server, &client);
    eprintln!(
        "[#737] lost ClientHello datagram: delivered in {:?}",
        start.elapsed()
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    client.stop();
    server.stop();
}

#[ntest::timeout(30_000)]
#[test]
#[ignore = "#737 finding: our DTLS 1.3 client stalls after a lost server-flight datagram"]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_server_flight_is_sent_again() {
    init_test_logging();
    let (server, client, capture) = pair(true, true);
    // The server's first datagram after its HelloRetryRequest: its ServerHello flight.
    let seen_hrr = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = seen_hrr.clone();
    server.lose_first(move |d| {
        let is_server_hello = fragments(d).iter().any(|f| f.msg_type == SERVER_HELLO);
        if is_server_hello && !flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return false; // the HelloRetryRequest
        }
        is_server_hello
    });
    let start = Instant::now();
    let sent = client
        .dtls
        .send(&NetworkEndpoint::new_direct(server.addr), b"ping");
    // Is each retransmitted ServerHello fragment the same bytes as the original at that offset?
    // (The capture skips the lost datagram.)
    let mut by_offset: BTreeMap<usize, Vec<Vec<u8>>> = BTreeMap::new();
    for s in capture.lock().unwrap().iter().filter(|s| s.by == "server") {
        for f in fragments(&s.datagram) {
            if f.msg_type == SERVER_HELLO && f.seq == 1 {
                by_offset.entry(f.offset).or_default().push(f.body);
            }
        }
    }
    for (offset, copies) in &by_offset {
        eprintln!(
            "[#737] ServerHello offset {offset}: {} copies, identical: {}",
            copies.len(),
            copies.windows(2).all(|w| w[0] == w[1])
        );
    }
    sent.expect("client send");
    assert!(server.got(b"ping", Duration::from_secs(5)));
    eprintln!(
        "[#737] lost ServerHello flight: delivered in {:?}",
        start.elapsed()
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    client.stop();
    server.stop();
}

// ---- a restarted client (the accept handover) ----

/// Under DTLS 1.2, a client that restarts on the same port replaces its session once it returns a
/// valid HelloVerifyRequest cookie (`dtls_accept_handover`). The same under DTLS 1.3, where the
/// cookie travels in a HelloRetryRequest and the second ClientHello's `cookie` extension.
#[ntest::timeout(30_000)]
#[test]
#[ignore = "#737 finding: the accept handover reads only the DTLS 1.2 cookie"]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_restarted_client_on_the_same_port_replaces_its_session() {
    init_test_logging();
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let server = Node::start("server", &server_creds(), true, 0, &capture);
    let first = Node::start("client", &client_creds(), true, 0, &capture);
    let port = first.addr.port();
    let to_server = NetworkEndpoint::new_direct(server.addr);
    first.dtls.send(&to_server, b"one").expect("first send");
    assert!(server.got(b"one", Duration::from_secs(5)));
    first.stop();
    drop(first);

    let second = Node::start("client", &client_creds(), true, port, &capture);
    let start = Instant::now();
    let sent = second.dtls.send(&to_server, b"two");
    eprintln!(
        "[#737] restarted client send: {:?} after {:?}",
        sent,
        start.elapsed()
    );
    assert!(sent.is_ok(), "send after restart failed: {sent:?}");
    assert!(
        server.got(b"two", Duration::from_secs(5)),
        "the restarted client's new session was not accepted"
    );
    second.stop();
    server.stop();
}

// ---- cost ----

/// Handshake cost for DTLS 1.2 and 1.3: bytes, datagrams and flights (one side's run of
/// datagrams) until the first message is delivered and answered. Printed for the spike report.
#[ntest::timeout(60_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls_handshake_cost_report() {
    init_test_logging();
    for (label, dtls13) in [("DTLS 1.2", false), ("DTLS 1.3 + X25519MLKEM768", true)] {
        let (server, client, capture) = pair(dtls13, dtls13);
        let start = Instant::now();
        ping(&server, &client);
        let took = start.elapsed();
        let (bytes, datagrams, flights) = cost(&capture);
        let client_bytes: usize = capture
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.by == "client")
            .map(|s| s.datagram.len())
            .sum();
        eprintln!(
            "[#737] {label}: {bytes} bytes ({client_bytes} from the client) in {datagrams} datagrams, {flights} flights, {took:?} on loopback, protocol {:?}",
            client.protocol_with(&server)
        );
        client.stop();
        server.stop();
    }
}

// ---- KeyUpdate, on raw OpenSSL ----

/// A UDP socket connected to one peer, as blocking I/O for an `SslStream`.
#[derive(Debug)]
struct Udp(UdpSocket);

impl std::io::Read for Udp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.recv(buf)
    }
}

impl std::io::Write for Udp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.send(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `SSL_key_update(ssl, SSL_KEY_UPDATE_REQUESTED)`: rust-openssl binds neither.
fn request_key_update(ssl: &openssl::ssl::SslRef) -> bool {
    use foreign_types::ForeignTypeRef;
    unsafe extern "C" {
        fn SSL_key_update(s: *mut openssl_sys::SSL, updatetype: std::ffi::c_int)
        -> std::ffi::c_int;
    }
    // SAFETY: `ssl` is a live, connected SSL; 1 is SSL_KEY_UPDATE_REQUESTED.
    unsafe { SSL_key_update(ssl.as_ptr(), 1) == 1 }
}

/// DTLS 1.3 KeyUpdate in both directions keeps the session carrying data. Our code never
/// requests a KeyUpdate, but a peer may, and OpenSSL 4.1.0 has a KeyUpdate bug fixed in 4.1.1
/// (openssl/openssl#32878). Runs on raw OpenSSL over a connected UDP pair, with our DTLS 1.3
/// context settings, since `DtlsOpenSsl` doesn't expose its streams.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_key_update_keeps_the_session_working() {
    use openssl::pkey::PKey;
    use openssl::ssl::{SslAcceptor, SslConnector, SslMethod, SslVerifyMode, SslVersion};
    use openssl::x509::X509;
    use std::io::{Read, Write};

    let creds = server_creds();
    let a = UdpSocket::bind("127.0.0.1:0").expect("bind a");
    let b = UdpSocket::bind("127.0.0.1:0").expect("bind b");
    a.connect(b.local_addr().unwrap()).unwrap();
    b.connect(a.local_addr().unwrap()).unwrap();
    for s in [&a, &b] {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    }

    let mut acceptor = SslAcceptor::mozilla_intermediate_v5(SslMethod::dtls()).expect("acceptor");
    acceptor
        .set_certificate(&X509::from_pem(&creds.server_crt).unwrap())
        .unwrap();
    acceptor
        .set_private_key(&PKey::private_key_from_pem(&creds.server_key).unwrap())
        .unwrap();
    acceptor
        .set_min_proto_version(Some(SslVersion::DTLS1_2))
        .unwrap();
    allow_dtls13(&mut acceptor).expect("server allows 1.3");
    let acceptor = acceptor.build();

    let server = thread::spawn(move || -> Result<(), String> {
        let mut s = acceptor
            .accept(Udp(b))
            .map_err(|e| format!("accept: {e}"))?;
        let mut buf = [0u8; 2048];
        for round in 0..3 {
            let n = s
                .read(&mut buf)
                .map_err(|e| format!("server read {round}: {e}"))?;
            let mut reply = b"re:".to_vec();
            reply.extend_from_slice(&buf[..n]);
            if round == 1 && !request_key_update(s.ssl()) {
                return Err("server key update failed".into());
            }
            s.write_all(&reply)
                .map_err(|e| format!("server write {round}: {e}"))?;
        }
        Ok(())
    });

    let mut connector = SslConnector::builder(SslMethod::dtls()).expect("connector");
    connector.set_verify(SslVerifyMode::NONE);
    connector
        .set_min_proto_version(Some(SslVersion::DTLS1_2))
        .unwrap();
    allow_dtls13(&mut connector).expect("client allows 1.3");
    let mut c = connector
        .build()
        .configure()
        .unwrap()
        .verify_hostname(false)
        .connect("peer", Udp(a))
        .expect("connect");
    assert_eq!(c.ssl().version_str(), "DTLSv1.3");
    let mut buf = [0u8; 2048];
    for round in 0..3 {
        if round == 0 {
            assert!(request_key_update(c.ssl()), "client key update failed");
        }
        let msg = format!("msg{round}");
        c.write_all(msg.as_bytes()).expect("client write");
        let n = c
            .read(&mut buf)
            .unwrap_or_else(|e| panic!("client read {round}: {e}"));
        assert_eq!(&buf[..n], format!("re:{msg}").as_bytes());
    }
    server.join().expect("server thread").expect("server side");
}

// ---- a lost server flight, on raw OpenSSL ----

/// Picks the one outgoing datagram a `LossyUdp` loses.
type LoseRule = Box<dyn FnMut(&[u8]) -> bool + Send>;

/// A connected UDP socket that can lose one outgoing datagram, chosen by a rule.
struct LossyUdp {
    sock: UdpSocket,
    lose: Option<LoseRule>,
    lost: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for LossyUdp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LossyUdp")
    }
}

impl std::io::Read for LossyUdp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.sock.recv(buf)
    }
}

impl std::io::Write for LossyUdp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(rule) = self.lose.as_mut()
            && rule(buf)
        {
            self.lose = None;
            self.lost.store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(buf.len());
        }
        self.sock.send(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `DTLSv1_handle_timeout`: retransmit the current flight if its timer has expired.
fn dtls_handle_timeout(ssl: &openssl::ssl::SslRef) {
    use foreign_types::ForeignTypeRef;
    // SAFETY: `ssl` is live; DTLS_CTRL_HANDLE_TIMEOUT (74) takes no argument.
    unsafe {
        openssl_sys::SSL_ctrl(ssl.as_ptr(), 74, 0, std::ptr::null_mut());
    }
}

/// Drive a handshake to completion over a socket with a short read timeout, handling OpenSSL's
/// retransmission timer whenever a read times out.
fn drive<S: std::io::Read + std::io::Write + std::fmt::Debug>(
    mut step: Result<openssl::ssl::SslStream<S>, openssl::ssl::HandshakeError<S>>,
    deadline: Instant,
    handle_timeout: bool,
) -> Result<openssl::ssl::SslStream<S>, String> {
    loop {
        match step {
            Ok(s) => return Ok(s),
            Err(openssl::ssl::HandshakeError::WouldBlock(mid)) => {
                if Instant::now() > deadline {
                    return Err("handshake deadline".into());
                }
                // With `handle_timeout` off, only poll again, as `DtlsRetransmitTimer` does, and
                // leave retransmission to OpenSSL's read path.
                if handle_timeout {
                    dtls_handle_timeout(mid.ssl());
                }
                step = mid.handshake();
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The same loss as `dtls13_a_lost_server_flight_is_sent_again` (the first datagram of the
/// ServerHello flight after the HelloRetryRequest), between two raw OpenSSL endpoints with our
/// context settings and a cookie exchange, so `DtlsOpenSsl` is out of the picture.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn raw_openssl_dtls13_recovers_a_lost_server_flight() {
    raw_lost_server_flight(true, false);
}

/// The same, but the client only polls its handshake again when it would block, as
/// `DtlsRetransmitTimer` does, instead of calling `DTLSv1_handle_timeout`.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn raw_openssl_dtls13_recovers_a_lost_server_flight_by_polling_only() {
    raw_lost_server_flight(false, false);
}

/// With mutual authentication, as our sessions use: the server's flight carries a
/// CertificateRequest and the client's carries its Certificate and CertificateVerify.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn raw_openssl_dtls13_recovers_a_lost_server_flight_with_mutual_auth() {
    raw_lost_server_flight(false, true);
}

/// Polling only when a datagram arrives or after 3 s, like a driver that relies on
/// `DTLSv1_get_timeout` alone.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn raw_openssl_dtls13_recovers_a_lost_server_flight_polled_rarely() {
    raw_lost_server_flight_polled(false, true, Duration::from_secs(3), false);
}

/// With `read_ahead` on the client, as `configure_dtls12_connector` sets.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn raw_openssl_dtls13_recovers_a_lost_server_flight_with_read_ahead() {
    raw_lost_server_flight_polled(false, true, Duration::from_millis(50), true);
}

fn raw_lost_server_flight(client_handles_timeout: bool, mutual_auth: bool) {
    raw_lost_server_flight_polled(
        client_handles_timeout,
        mutual_auth,
        Duration::from_millis(50),
        false,
    );
}

/// `client_poll` is the client's socket read timeout: how long its handshake can sit between
/// polls when no datagram arrives.
fn raw_lost_server_flight_polled(
    client_handles_timeout: bool,
    mutual_auth: bool,
    client_poll: Duration,
    read_ahead: bool,
) {
    use openssl::pkey::PKey;
    use openssl::ssl::{
        SslAcceptor, SslConnector, SslMethod, SslOptions, SslVerifyMode, SslVersion,
    };
    use openssl::x509::X509;
    use std::io::{Read, Write};

    let creds = server_creds();
    let a = UdpSocket::bind("127.0.0.1:0").expect("bind a");
    let b = UdpSocket::bind("127.0.0.1:0").expect("bind b");
    a.connect(b.local_addr().unwrap()).unwrap();
    b.connect(a.local_addr().unwrap()).unwrap();
    a.set_read_timeout(Some(client_poll)).unwrap();
    b.set_read_timeout(Some(Duration::from_millis(50))).unwrap();

    let mut acceptor = SslAcceptor::mozilla_intermediate_v5(SslMethod::dtls()).expect("acceptor");
    acceptor
        .set_certificate(&X509::from_pem(&creds.server_crt).unwrap())
        .unwrap();
    acceptor
        .set_private_key(&PKey::private_key_from_pem(&creds.server_key).unwrap())
        .unwrap();
    acceptor
        .set_min_proto_version(Some(SslVersion::DTLS1_2))
        .unwrap();
    allow_dtls13(&mut acceptor).expect("server allows 1.3");
    acceptor.set_options(SslOptions::COOKIE_EXCHANGE);
    if mutual_auth {
        // As our acceptor does with a peer certificate handler: ask for the client's
        // certificate and accept it (the app checks it).
        acceptor.set_verify_callback(
            SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT,
            |_ok, _ctx| true,
        );
    }
    acceptor.set_cookie_generate_cb(|_ssl, cookie| {
        cookie[..8].copy_from_slice(b"cookie!!");
        Ok(8)
    });
    acceptor.set_cookie_verify_cb(|_ssl, cookie| cookie == b"cookie!!");
    let acceptor = acceptor.build();

    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut server_hellos = 0;
    let server_io = LossyUdp {
        sock: b,
        lose: Some(Box::new(move |d: &[u8]| {
            if fragments(d).iter().any(|f| f.msg_type == SERVER_HELLO) {
                server_hellos += 1;
                return server_hellos == 2; // the first is the HelloRetryRequest
            }
            false
        })),
        lost: lost.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    let server = thread::spawn(move || -> Result<(), String> {
        let mut s = drive(acceptor.accept(server_io), deadline, true)?;
        let mut buf = [0u8; 2048];
        loop {
            match s.read(&mut buf) {
                Ok(n) => {
                    s.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    return Ok(());
                }
                Err(_) if Instant::now() < deadline => dtls_handle_timeout(s.ssl()),
                Err(e) => return Err(format!("server read: {e}")),
            }
        }
    });

    let mut connector = SslConnector::builder(SslMethod::dtls()).expect("connector");
    connector.set_verify(SslVerifyMode::NONE);
    connector
        .set_min_proto_version(Some(SslVersion::DTLS1_2))
        .unwrap();
    allow_dtls13(&mut connector).expect("client allows 1.3");
    // As `configure_dtls12_connector` does.
    connector.set_read_ahead(read_ahead);
    if mutual_auth {
        let client = client_creds();
        connector
            .set_certificate(&X509::from_pem(&client.client_crt).unwrap())
            .unwrap();
        connector
            .set_private_key(&PKey::private_key_from_pem(&client.client_key).unwrap())
            .unwrap();
    }
    let ssl = connector
        .build()
        .configure()
        .unwrap()
        .verify_hostname(false)
        .into_ssl("peer")
        .unwrap();
    let start = Instant::now();
    let client = drive(
        ssl.connect(LossyUdp {
            sock: a,
            lose: None,
            lost: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }),
        deadline,
        client_handles_timeout,
    );
    eprintln!(
        "[#737] raw OpenSSL {} (client handles timeout: {client_handles_timeout}, mutual auth: {mutual_auth}, client polls every {client_poll:?}, read_ahead: {read_ahead}): lost server flight datagram={}, handshake {:?} after {:?}",
        openssl::version::version(),
        lost.load(std::sync::atomic::Ordering::SeqCst),
        client.as_ref().map(|c| c.ssl().version_str()),
        start.elapsed()
    );
    let mut c = client.expect("client handshake");
    c.write_all(b"hello").expect("client write");
    let mut buf = [0u8; 64];
    let n = loop {
        match c.read(&mut buf) {
            Ok(n) => break n,
            Err(_) if Instant::now() < deadline => dtls_handle_timeout(c.ssl()),
            Err(e) => panic!("client read: {e}"),
        }
    };
    assert_eq!(&buf[..n], b"hello");
    server.join().expect("server thread").expect("server side");
}

/// Like `dtls13_a_lost_server_flight_is_sent_again`, but loses the ServerHello's second
/// fragment instead of its first, to narrow down which loss stalls the handshake.
#[ntest::timeout(30_000)]
#[test]
#[ignore = "#737 finding: our DTLS 1.3 client stalls after a lost server-flight datagram"]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_a_lost_middle_server_hello_fragment_is_sent_again() {
    init_test_logging();
    let (server, client, _capture) = pair(true, true);
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    server.lose_first(move |d| {
        fragments(d).iter().any(|f| f.msg_type == SERVER_HELLO)
            && seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2
    });
    let start = Instant::now();
    let sent = client
        .dtls
        .send(&NetworkEndpoint::new_direct(server.addr), b"ping");
    eprintln!(
        "[#737] lost middle ServerHello fragment: send {:?} after {:?}",
        sent,
        start.elapsed()
    );
    assert!(sent.is_ok());
    client.stop();
    server.stop();
}

/// Control for the DTLS 1.3 loss tests: the same pair with DTLS 1.2 (and real encryption) loses
/// the first datagram of the server's ServerHello flight.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls12_a_lost_server_flight_is_sent_again_with_the_spike_pair() {
    init_test_logging();
    let (server, client, _capture) = pair(false, false);
    server.lose_first(|d| fragments(d).iter().any(|f| f.msg_type == SERVER_HELLO));
    let start = Instant::now();
    ping(&server, &client);
    eprintln!(
        "[#737] DTLS 1.2 lost ServerHello flight: delivered in {:?}",
        start.elapsed()
    );
    client.stop();
    server.stop();
}

/// Our `DtlsOpenSsl` client against a raw OpenSSL server (cookie exchange, mutual
/// authentication), losing the first datagram of the server's ServerHello flight. Tells whether
/// the DTLS 1.3 loss stall is on our client side or our server side.
#[ntest::timeout(30_000)]
#[test]
#[ignore = "#737 finding: our DTLS 1.3 client stalls after a lost server-flight datagram"]
#[cfg(not(target_os = "ios"))]
pub fn our_dtls13_client_recovers_a_lost_flight_from_a_raw_server() {
    our_client_with_raw_server(true);
}

/// Control for the test above: no loss.
#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn our_dtls13_client_completes_with_a_raw_server() {
    our_client_with_raw_server(false);
}

fn our_client_with_raw_server(lose: bool) {
    use openssl::pkey::PKey;
    use openssl::ssl::{SslAcceptor, SslMethod, SslOptions, SslVerifyMode, SslVersion};
    use openssl::x509::X509;
    use std::io::{Read, Write};

    init_test_logging();
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let client = Node::start("client", &client_creds(), true, 0, &capture);
    let creds = server_creds();
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind server");
    let server_addr = sock.local_addr().unwrap();
    sock.connect(client.addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();

    let mut acceptor = SslAcceptor::mozilla_intermediate_v5(SslMethod::dtls()).expect("acceptor");
    acceptor
        .set_certificate(&X509::from_pem(&creds.server_crt).unwrap())
        .unwrap();
    acceptor
        .set_private_key(&PKey::private_key_from_pem(&creds.server_key).unwrap())
        .unwrap();
    // Our client checks the server's chain, so send the CA too, as our acceptor does.
    acceptor
        .add_extra_chain_cert(X509::from_pem(&creds.ca).unwrap())
        .unwrap();
    acceptor
        .set_min_proto_version(Some(SslVersion::DTLS1_2))
        .unwrap();
    allow_dtls13(&mut acceptor).expect("server allows 1.3");
    acceptor.set_options(SslOptions::COOKIE_EXCHANGE);
    acceptor.set_cookie_generate_cb(|_ssl, cookie| {
        cookie[..8].copy_from_slice(b"cookie!!");
        Ok(8)
    });
    acceptor.set_cookie_verify_cb(|_ssl, cookie| cookie == b"cookie!!");
    acceptor.set_verify_callback(
        SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT,
        |_ok, _ctx| true,
    );
    let acceptor = acceptor.build();
    let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut server_hellos = 0;
    let io = LossyUdp {
        sock,
        lose: Some(Box::new(move |d: &[u8]| {
            if fragments(d).iter().any(|f| f.msg_type == SERVER_HELLO) {
                server_hellos += 1;
                return lose && server_hellos == 2;
            }
            false
        })),
        lost: lost.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(9);
    let server = thread::spawn(move || -> Result<Vec<u8>, String> {
        let mut s = drive(acceptor.accept(io), deadline, true)?;
        let mut buf = [0u8; 2048];
        loop {
            match s.read(&mut buf) {
                Ok(n) => {
                    let _ = s.write_all(b"ok");
                    return Ok(buf[..n].to_vec());
                }
                Err(_) if Instant::now() < deadline => dtls_handle_timeout(s.ssl()),
                Err(e) => return Err(format!("server read: {e}")),
            }
        }
    });
    let start = Instant::now();
    let sent = client
        .dtls
        .send(&NetworkEndpoint::new_direct(server_addr), b"ping");
    eprintln!(
        "[#737] our client vs raw server, lost flight datagram={}: send {:?} after {:?}",
        lost.load(std::sync::atomic::Ordering::SeqCst),
        sent,
        start.elapsed()
    );
    let got = server.join().expect("server thread");
    eprintln!(
        "[#737] raw server got {:?}",
        got.as_ref()
            .map(|g| String::from_utf8_lossy(g).into_owned())
    );
    assert!(sent.is_ok());
    client.stop();
}
