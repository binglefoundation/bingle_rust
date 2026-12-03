// A client behind a symmetric NAT (STUN Inconsistent) has no public address. It must still hand
// up channel data from its relay, or nothing reaches it live through the relay (issue #600).

use crate::util::test_util::EndpointPacketLog;
use bingle_core::api::bingle_api::StartOptions;
use bingle_core::api::network_endpoint::NetworkEndpoint;
use bingle_core::dtls::network_mux_trait::NetworkMux;
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::engine::Engine;
use bingle_core::turn::turn_handler::TurnClientHandler;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

const CHANNEL: u16 = 0x4123;
// Starts with a DTLS content type (22, handshake), so the mux hands it to the DTLS handler.
const DTLS_PAYLOAD: [u8; 6] = [22, 0xfe, 0xfd, 0, 1, 2];

fn channel_data(channel: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len() + (4 - payload.len() % 4) % 4, 0);
    out
}

// Feeds one relayed DTLS packet to a client engine's TURN handler, after a ListenResponse and a
// RelayCalled from the relay, and returns what reached the DTLS layer.
fn relayed_packet_reaches_dtls(public_addr: Option<SocketAddr>) -> Vec<(NetworkEndpoint, Vec<u8>)> {
    let eng = Engine::new(
        &StartOptions::new("symmetric_client".into()),
        crate::util::mock_bingle_api::mock_api_weak(),
    );
    eng.set_last_public_addr(public_addr);
    let relay_addr: SocketAddr = "198.51.100.9:12121".parse().unwrap();
    let client = eng.turn_client_handler_for_tests();
    client.handle_listen_response(&relay_addr, "RELAY1");
    let unspecified: SocketAddr = "0.0.0.0:0".parse().unwrap();
    eng.turn_client_handle_called(relay_addr, public_addr.unwrap_or(unspecified), CHANNEL);

    let mut mux = UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind mux");
    let received: Arc<EndpointPacketLog> = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    mux.set_handle_dtls(Some(Arc::new(
        move |_source: &dyn NetworkMux, from: &NetworkEndpoint, data: &[u8]| {
            sink.lock().unwrap().push((from.clone(), data.to_vec()));
        },
    )));

    let turn = eng.turn_handler_for_tests();
    turn(&mux, &relay_addr, &channel_data(CHANNEL, &DTLS_PAYLOAD));

    received.lock().unwrap().clone()
}

fn assert_from_relay(got: &[(NetworkEndpoint, Vec<u8>)]) {
    assert_eq!(got.len(), 1, "one DTLS packet handed up, got {:?}", got);
    let (from, data) = &got[0];
    assert_eq!(data.as_slice(), &DTLS_PAYLOAD);
    assert_eq!(
        *from,
        NetworkEndpoint::new_relay(
            "RELAY1".to_string(),
            Some("198.51.100.9:12121".parse().unwrap()),
            Some(CHANNEL)
        )
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_client_hands_up_relayed_dtls() {
    assert_from_relay(&relayed_packet_reaches_dtls(None));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cone_nat_client_hands_up_relayed_dtls() {
    assert_from_relay(&relayed_packet_reaches_dtls(Some(
        "203.0.113.7:40000".parse().unwrap(),
    )));
}
