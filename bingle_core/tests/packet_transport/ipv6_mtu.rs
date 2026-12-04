//! FRPT packets that fit IPv6 (issue #518, second release): the sending packet size is
//! `FRPT_MTU`, so every datagram fits the 1,232 bytes that always cross an IPv6 path, and a peer
//! that predates `DATA_FRAG` still gets blocks up to the legacy packet size as `DATA_SINGLE`.

use super::fragmented_send::{DropRule, Link, accept_any_peer, data_frag_count, lose_nothing};
use super::reassembly::test_block;
use crate::util::pki;
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::{Dtls, DtlsOpenSsl, NetworkMux, UdpNetworkMux};
use bingle_core::packet_transport::frame::{FRPT_HEADER_LEN, Frame, parse};
use bingle_core::packet_transport::{
    DtlsReliablePacketTransport, FRPT_MTU, LEGACY_FRPT_MTU, PacketTransport,
};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The UDP payload that always crosses an IPv6 path: the 1,280-byte minimum MTU less 40 bytes of
/// IPv6 header and 8 of UDP header.
const IPV6_SAFE_UDP_PAYLOAD: usize = 1232;

/// A block between the new packet size and the legacy one: one legacy packet, two new ones.
const LEGACY_SIZED_BLOCK: usize = 1400;

// The legacy-sized block needs two new packets but fits one legacy packet.
const _: () = assert!(LEGACY_SIZED_BLOCK + FRPT_HEADER_LEN > FRPT_MTU);
const _: () = assert!(LEGACY_SIZED_BLOCK + FRPT_HEADER_LEN <= LEGACY_FRPT_MTU);

/// Loses every `DATA_FRAG`, as a receiver that predates it drops them unacknowledged.
fn lose_data_frags() -> DropRule {
    Arc::new(|packet| matches!(parse(packet), Some(Frame::DataFrag { .. })))
}

fn data_singles(packets: &[Vec<u8>]) -> Vec<Vec<u8>> {
    packets
        .iter()
        .filter_map(|p| match parse(p) {
            Some(Frame::DataSingle { payload, .. }) => Some(payload.to_vec()),
            _ => None,
        })
        .collect()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_packet_sizes_fit_ipv6_and_the_legacy_size_is_unchanged() {
    assert_eq!(FRPT_MTU, 1188);
    assert_eq!(LEGACY_FRPT_MTU, 1492);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_engine_sends_at_the_ipv6_safe_packet_size() {
    let api = bingle_core::api::bingle_api_impl::BingleApiImpl::new(
        &bingle_core::api::bingle_api::StartOptions::new("mtu".to_string()),
    );
    assert_eq!(api.engine_for_tests().packet_transport_mtu(), FRPT_MTU);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_block_that_fits_the_new_packet_size_is_still_data_single() {
    let link = Link::new(FRPT_MTU, lose_nothing(), lose_nothing());
    let block = test_block(FRPT_MTU - FRPT_HEADER_LEN);
    link.send(&block).expect("send");
    let packets = link.sender_packets();
    assert_eq!(data_singles(&packets), vec![block.clone()]);
    assert_eq!(data_frag_count(&packets), 0);
    assert_eq!(packets[0].len(), FRPT_MTU);
    assert_eq!(link.delivered(), vec![block]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_legacy_sized_block_goes_as_data_frag_to_a_current_peer() {
    let link = Link::new(FRPT_MTU, lose_nothing(), lose_nothing());
    let block = test_block(LEGACY_SIZED_BLOCK);
    link.send(&block).expect("send");
    let packets = link.sender_packets();
    assert_eq!(data_frag_count(&packets), 2);
    assert!(data_singles(&packets).is_empty());
    assert!(packets.iter().all(|p| p.len() <= FRPT_MTU));
    assert_eq!(link.delivered(), vec![block]);
    let receiver = NetworkEndpoint::new_direct(link.receiver_addr);
    assert!(!link.sender.is_legacy_peer(&receiver));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_peer_that_drops_data_frag_gets_data_single_once_then_directly() {
    let link = Link::new(FRPT_MTU, lose_data_frags(), lose_nothing());
    let receiver = NetworkEndpoint::new_direct(link.receiver_addr);

    let first = test_block(LEGACY_SIZED_BLOCK);
    link.send(&first).expect("falls back to DATA_SINGLE");
    let packets = link.sender_packets();
    assert_eq!(data_frag_count(&packets), 2, "the fragments went once");
    assert_eq!(
        data_singles(&packets),
        vec![first.clone()],
        "then one DATA_SINGLE"
    );
    assert!(
        link.sender.is_legacy_peer(&receiver),
        "the peer is remembered"
    );

    link.clear_sender_packets();
    let second = test_block(LEGACY_SIZED_BLOCK - 1);
    link.send(&second).expect("send to a legacy peer");
    let packets = link.sender_packets();
    assert_eq!(
        data_frag_count(&packets),
        0,
        "no DATA_FRAG to a remembered peer"
    );
    assert_eq!(data_singles(&packets), vec![second.clone()]);
    assert_eq!(link.delivered(), vec![first, second]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_block_over_the_legacy_size_still_fails_to_a_legacy_peer() {
    let link = Link::new(FRPT_MTU, lose_data_frags(), lose_nothing());
    link.send(&test_block(LEGACY_SIZED_BLOCK))
        .expect("falls back to DATA_SINGLE");
    link.clear_sender_packets();

    let big = test_block(LEGACY_FRPT_MTU);
    let err = link.send(&big).expect_err("too big for one legacy packet");
    assert!(err.contains("no ACK_COMPLETE"), "{err}");
    assert!(data_singles(&link.sender_packets()).is_empty());
    assert_eq!(link.delivered().len(), 1, "only the first block arrived");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_legacy_peer_is_forgotten_on_a_new_session_or_a_network_change() {
    let link = Link::new(FRPT_MTU, lose_data_frags(), lose_nothing());
    let receiver = NetworkEndpoint::new_direct(link.receiver_addr);
    link.send(&test_block(LEGACY_SIZED_BLOCK))
        .expect("falls back");
    assert!(link.sender.is_legacy_peer(&receiver));

    // The peer opens a new session to us: it may have restarted on a newer release.
    link.sender.on_new_session(&receiver).expect("new session");
    assert!(!link.sender.is_legacy_peer(&receiver));

    link.send(&test_block(LEGACY_SIZED_BLOCK))
        .expect("falls back again");
    assert!(link.sender.is_legacy_peer(&receiver));
    link.sender.forget_legacy_peers();
    assert!(!link.sender.is_legacy_peer(&receiver));
}

/// A started reliable transport over real, encrypted DTLS on loopback at the FRPT packet size.
fn encrypted_node(name: &str) -> (DtlsReliablePacketTransport, SocketAddr) {
    let certs = pki::generate_ed25519_test_certs();
    let dtls = DtlsOpenSsl::new(name.to_string())
        .with_client_cert(certs.client_crt.clone())
        .with_client_private_key(certs.client_key.clone())
        .with_server_signing_cert(certs.server_crt.clone())
        .with_server_signing_private_key(certs.server_key.clone())
        .with_ca_cert(certs.ca_crt.clone())
        .with_handle_peer_certificate(accept_any_peer);
    let transport = DtlsReliablePacketTransport::new(Box::new(dtls), FRPT_MTU);
    transport.set_handle_message(Some(Arc::new(|_d, _from, _issuer, _block| Ok(None))));
    transport.set_retry_delays(vec![
        Duration::from_millis(500),
        Duration::from_secs(1),
        Duration::from_secs(2),
    ]);
    let mux = Arc::new(UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind mux"));
    let addr = mux.local_addr().expect("mux addr");
    mux.start().expect("mux start");
    transport.dtls().start(mux).expect("dtls start");
    (transport, addr)
}

/// A UDP proxy between `a` and `b` that records the size of every datagram it forwards.
struct Proxy {
    addr: SocketAddr,
    largest: Arc<Mutex<Vec<u8>>>,
    running: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Proxy {
    fn start(a: SocketAddr, b: SocketAddr) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind proxy");
        let addr = sock.local_addr().expect("proxy addr");
        sock.set_read_timeout(Some(Duration::from_millis(50)))
            .expect("read timeout");
        let largest: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicBool::new(true));
        let (keep, record) = (running.clone(), largest.clone());
        let thread = thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            while keep.load(Ordering::SeqCst) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                let to = if from == a { b } else { a };
                if let Ok(mut l) = record.lock()
                    && n > l.len()
                {
                    *l = buf[..n].to_vec();
                }
                let _ = sock.send_to(&buf[..n], to);
            }
        });
        Self {
            addr,
            largest,
            running,
            thread: Some(thread),
        }
    }

    fn largest(&self) -> Vec<u8> {
        self.largest.lock().expect("largest lock").clone()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Every datagram of a real, encrypted FRPT transfer fits IPv6: directly, and wrapped in TURN
/// ChannelData by the mux for a relay. The sends are a full DATA_SINGLE, a legacy-sized block and
/// a many-fragment block; the largest datagram either way carried is checked.
#[ntest::timeout(60_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn every_frpt_datagram_fits_ipv6_directly_and_through_a_relay() {
    let (receiver, receiver_addr) = encrypted_node("mtu-receiver");
    let (sender, sender_addr) = encrypted_node("mtu-sender");
    let proxy = Proxy::start(sender_addr, receiver_addr);
    let to = NetworkEndpoint::new_direct(proxy.addr);

    for block in [
        test_block(FRPT_MTU - FRPT_HEADER_LEN),
        test_block(LEGACY_SIZED_BLOCK),
        test_block(64 * 1024),
    ] {
        sender.send(&to, &block).expect("send over DTLS");
    }
    let cipher = sender
        .dtls()
        .get_cipher_suite(&to)
        .expect("a negotiated cipher suite");
    assert!(
        cipher.contains("GCM") || cipher.contains("CHACHA20"),
        "an AEAD suite, as every server offers: {cipher}"
    );

    // Directly, a datagram is one DTLS record.
    let record = proxy.largest();
    println!(
        "largest DTLS record: {} bytes ({cipher}); FRPT_MTU {FRPT_MTU}",
        record.len()
    );
    assert!(
        record.len() <= IPV6_SAFE_UDP_PAYLOAD,
        "a direct datagram of {} bytes",
        record.len()
    );

    // Through a relay, the mux wraps that record in TURN ChannelData.
    let relay = UdpSocket::bind("127.0.0.1:0").expect("bind relay");
    relay
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let relay_addr = relay.local_addr().expect("relay addr");
    let mux = UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind client mux");
    let via_relay = NetworkEndpoint::new_relay("relay".to_string(), Some(relay_addr), Some(0x4000));
    mux.write(&via_relay, &record)
        .expect("write through the relay");
    let mut buf = vec![0u8; 65536];
    let started = Instant::now();
    let (n, _) = relay.recv_from(&mut buf).expect("the relay gets it");
    assert!(started.elapsed() < Duration::from_secs(2));
    println!("largest relayed datagram: {n} bytes");
    assert!(
        n <= IPV6_SAFE_UDP_PAYLOAD,
        "a relayed datagram of {n} bytes"
    );

    let _ = sender.dtls().stop();
    let _ = receiver.dtls().stop();
}
