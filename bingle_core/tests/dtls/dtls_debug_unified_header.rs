// Issue #772: DTLS 1.3 encrypts records under a unified header (RFC 9147 section 4) whose first
// byte is 001CSLEE, not the 13-byte DTLS 1.2 header, so dtls_debug logged a `<parse error>` for
// every encrypted DTLS 1.3 datagram. It now reads the unified header, in the debug summary and the
// JSON form, and the JSON converts back to the same bytes.

use crate::dtls::dtls13_switches::{delivered_within, peers};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::Dtls;
use bingle_core::dtls::dtls_debug::{
    DtlsUdpPacketJson, dtls_udp_to_json_with_level, json_to_dtls_udp,
};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::Level;

/// The header's first byte: 001, then C (connection ID), S (16-bit sequence number), L (length
/// present), and the epoch's low two bits.
fn first_byte(seq16: bool, length: bool, epoch_bits: u8) -> u8 {
    0x20 | (u8::from(seq16) << 3) | (u8::from(length) << 2) | (epoch_bits & 0x03)
}

fn parse(datagram: &[u8]) -> DtlsUdpPacketJson {
    let json = dtls_udp_to_json_with_level(datagram, Level::TRACE).expect("parses at trace");
    assert_eq!(
        json_to_dtls_udp(&json).expect("converts back"),
        datagram,
        "the JSON converts back to the same bytes"
    );
    serde_json::from_str(&json).expect("JSON form")
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_unified_header_with_a_length_and_a_16_bit_sequence_number_parses() {
    let mut datagram = vec![first_byte(true, true, 2), 0x12, 0x34, 0x00, 0x05];
    datagram.extend_from_slice(b"crypt");
    let packet = parse(&datagram);
    assert_eq!(packet.records.len(), 1);
    let record = &packet.records[0];
    assert_eq!(
        record.content_type_name.as_deref(),
        Some("dtls13_ciphertext")
    );
    assert_eq!(record.epoch, 2);
    assert_eq!(record.sequence_number, 0x1234);
    assert_eq!(record.length, 5);
    let header = record.unified_header.as_ref().expect("a unified header");
    assert_eq!(header.sequence_number_bytes, 2);
    assert!(header.length_present);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_unified_header_without_a_length_runs_to_the_end_of_the_datagram() {
    let mut datagram = vec![first_byte(false, false, 1), 0x07];
    datagram.extend_from_slice(b"rest of the datagram");
    let packet = parse(&datagram);
    assert_eq!(packet.records.len(), 1);
    assert_eq!(packet.records[0].sequence_number, 7);
    assert_eq!(packet.records[0].length, 20);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_plaintext_record_followed_by_a_unified_one_parses_as_two_records() {
    // A DTLS 1.2-style handshake record (as a ServerHello travels), then an encrypted one.
    let mut datagram = vec![22, 0xFE, 0xFD, 0, 0, 0, 0, 0, 0, 0, 1, 0, 3, 9, 9, 9];
    datagram.extend_from_slice(&[first_byte(true, true, 2), 0, 1, 0, 2, 0xAA, 0xBB]);
    let packet = parse(&datagram);
    assert_eq!(packet.records.len(), 2);
    assert!(packet.records[0].unified_header.is_none());
    assert!(packet.records[1].unified_header.is_some());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_unified_header_with_a_connection_id_is_a_parse_error() {
    // We never negotiate connection IDs, and their length isn't in the record.
    let datagram = [first_byte(true, true, 2) | 0x10, 0, 1, 0, 0];
    assert!(dtls_udp_to_json_with_level(&datagram, Level::TRACE).is_err());
    assert!(dtls_udp_to_json_with_level(&datagram, Level::DEBUG).is_err());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_truncated_unified_record_is_a_parse_error() {
    let datagram = [first_byte(true, true, 2), 0, 1, 0, 9, 1, 2];
    assert!(dtls_udp_to_json_with_level(&datagram, Level::TRACE).is_err());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_debug_summary_names_a_unified_record() {
    let mut datagram = vec![first_byte(true, true, 3), 0x12, 0x34, 0x00, 0x05];
    datagram.extend_from_slice(b"crypt");
    let summary = dtls_udp_to_json_with_level(&datagram, Level::DEBUG).expect("summary");
    assert_eq!(
        summary,
        "DTLS 10 bytes [len=5 ct=dtls13_ciphertext epoch_bits=3 seq_bytes=2]"
    );
}

/// Record every datagram `mux` sends, without dropping any.
fn capture(mux: &bingle_core::dtls::UdpNetworkMux) -> Arc<Mutex<Vec<Vec<u8>>>> {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    mux.set_drop_for_tests(Some(Arc::new(move |_to: SocketAddr, datagram: &[u8]| {
        if let Ok(mut g) = log.lock() {
            g.push(datagram.to_vec());
        }
        false
    })));
    sent
}

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn every_datagram_of_a_dtls13_session_parses() {
    let p = peers(true, true);
    let client_sent = capture(&p.client_mux);
    let server_sent = capture(&p.server_mux);
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);
    for _ in 0..3 {
        p.client.send(&endpoint, b"hello").expect("send");
    }
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    let negotiated = p.client.negotiated_protocol(&endpoint).expect("protocol");
    assert_eq!(negotiated.version, "DTLSv1.3");
    // Let the server's acknowledgements arrive.
    std::thread::sleep(Duration::from_millis(300));

    let mut datagrams = client_sent.lock().expect("client capture").clone();
    datagrams.extend(server_sent.lock().expect("server capture").iter().cloned());
    let mut unified = 0;
    for datagram in &datagrams {
        dtls_udp_to_json_with_level(datagram, Level::DEBUG)
            .unwrap_or_else(|e| panic!("summary failed ({e}) for {datagram:02x?}"));
        let packet = parse(datagram);
        unified += packet
            .records
            .iter()
            .filter(|r| r.unified_header.is_some())
            .count();
    }
    assert!(
        unified > 0,
        "the session sent encrypted DTLS 1.3 records, {} datagrams in all",
        datagrams.len()
    );
}
