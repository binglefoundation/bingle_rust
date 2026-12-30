// Issue #790: every DTLS session fixes its MTU (maximum transmission unit) at DTLS_MTU, 1,225
// bytes, instead of OpenSSL's 256-byte fallback when tokio-openssl's BIO can't report one. A
// handshake's datagrams then fit any IPv6 path, relayed or not, and there are far fewer of them:
// at 256 bytes the #737 spike counted 20 for a DTLS 1.2 handshake and 37 for DTLS 1.3.

use crate::dtls::dtls13_switches::{delivered_within, peers_receiving};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::Dtls;
use bingle_core::dtls::dtls_mtu::{CHANNEL_DATA_OVERHEAD, DTLS_MTU, UDP_PAYLOAD_BUDGET};
use bingle_core::packet_transport::{FRPT_MTU, LEGACY_FRPT_MTU};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Datagrams of each handshake at the 256-byte fallback (#737).
const DTLS12_DATAGRAMS_AT_256: usize = 20;
const DTLS13_DATAGRAMS_AT_256: usize = 37;

/// A DTLS 1.2 AES-GCM record's overhead: 13-byte header, 8-byte explicit nonce, 16-byte tag.
const DTLS12_AES_GCM_OVERHEAD: usize = 13 + 8 + 16;

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_mtu_fits_a_relayed_datagram_in_the_ipv6_budget() {
    assert_eq!(DTLS_MTU, 1225);
    assert_eq!(
        DTLS_MTU as usize + CHANNEL_DATA_OVERHEAD,
        UDP_PAYLOAD_BUDGET,
        "a relayed handshake datagram, with its ChannelData header and padding, fills the budget"
    );
    assert!(
        FRPT_MTU + DTLS12_AES_GCM_OVERHEAD <= DTLS_MTU as usize,
        "an FRPT packet in its largest DTLS record fits the MTU too"
    );
}

/// Record every datagram `mux` sends.
fn capture(mux: &bingle_core::dtls::UdpNetworkMux) -> Arc<Mutex<Vec<usize>>> {
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let log = sizes.clone();
    mux.set_drop_for_tests(Some(Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
        if let Ok(mut g) = log.lock() {
            g.push(datagram.len());
        }
        false
    })));
    sizes
}

/// Run one handshake with the given switches and return its version and the sizes of every
/// datagram both sides sent, up to the first message.
fn handshake_datagrams(dtls13: bool) -> (String, Vec<usize>) {
    let p = peers_receiving(dtls13, dtls13, |_server, _from, _data| {});
    let client_sent = capture(&p.client_mux);
    let server_sent = capture(&p.server_mux);
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);
    p.client.send(&endpoint, b"hello").expect("send");
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    // Let the last acknowledgements arrive.
    std::thread::sleep(Duration::from_millis(300));
    let version = p
        .client
        .negotiated_protocol(&endpoint)
        .expect("protocol")
        .version;
    let mut sizes = client_sent.lock().expect("client capture").clone();
    sizes.extend(server_sent.lock().expect("server capture").iter());
    (version, sizes)
}

fn check_handshake(dtls13: bool, version: &str, at_256: usize) {
    let (negotiated, sizes) = handshake_datagrams(dtls13);
    assert_eq!(negotiated, version);
    let largest = sizes.iter().copied().max().unwrap_or(0);
    assert!(
        largest <= DTLS_MTU as usize,
        "no datagram exceeds the MTU: {sizes:?}"
    );
    assert!(
        largest > 2 * 256,
        "the MTU is in effect, not OpenSSL's 256-byte fallback: {sizes:?}"
    );
    assert!(
        sizes.len() * 2 <= at_256,
        "at most half the {at_256} datagrams of the 256-byte fallback: {} ({sizes:?})",
        sizes.len()
    );
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls12_handshake_uses_the_mtu() {
    check_handshake(false, "DTLSv1.2", DTLS12_DATAGRAMS_AT_256);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls13_handshake_uses_the_mtu() {
    check_handshake(true, "DTLSv1.3", DTLS13_DATAGRAMS_AT_256);
}

/// The MTU sizes handshake datagrams only: a message as large as the legacy FRPT packet, which a
/// peer before 0.4.0 still receives, is delivered whole.
fn delivers_a_legacy_sized_message(dtls13: bool) {
    let largest_received = Arc::new(AtomicUsize::new(0));
    let seen = largest_received.clone();
    let p = peers_receiving(dtls13, dtls13, move |_server, _from, data| {
        seen.fetch_max(data.len(), Ordering::SeqCst);
    });
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);
    p.client.send(&endpoint, b"hello").expect("send");
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    let message = vec![0x5a; LEGACY_FRPT_MTU];
    p.client
        .send(&endpoint, &message)
        .expect("send a large message");
    let deadline = Instant::now() + Duration::from_secs(5);
    while largest_received.load(Ordering::SeqCst) < LEGACY_FRPT_MTU && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(largest_received.load(Ordering::SeqCst), LEGACY_FRPT_MTU);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls12_session_delivers_a_message_larger_than_the_mtu() {
    delivers_a_legacy_sized_message(false);
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_dtls13_session_delivers_a_message_larger_than_the_mtu() {
    delivers_a_legacy_sized_message(true);
}
