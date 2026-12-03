// A client behind a symmetric NAT (STUN Inconsistent) has no public address. It must still hand
// up channel data from its relay, or nothing reaches it live through the relay (issue #600).
//
// Relays advertise an IPv4 endpoint and may advertise an IPv6 one (#500). A client reaches the
// IPv4 one natively or, on an IPv6-only network, through NAT64 (the #205 device run), and will
// reach the IPv6 one once it registers over IPv6 (#551). Each path is covered here, both
// directions, with and without a public address.

use crate::util::test_util::EndpointPacketLog;
use bingle_core::api::bingle_api::{IpFamily, StartOptions};
use bingle_core::api::network_endpoint::NetworkEndpoint;
use bingle_core::dtls::network_mux_trait::NetworkMux;
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::engine::Engine;
use bingle_core::turn::turn_handler::TurnClientHandler;
use bingle_core::util::nat64::{Nat64, Nat64Prefix, Nat64Resolver};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHANNEL: u16 = 0x4123;
// Starts with a DTLS content type (22, handshake), so the mux hands it to the DTLS handler.
const DTLS_PAYLOAD: [u8; 6] = [22, 0xfe, 0xfd, 0, 1, 2];
const DTLS_REPLY: [u8; 5] = [23, 0xfe, 0xfd, 9, 9];
const CONE_PUBLIC: &str = "203.0.113.7:40000";

fn channel_data(channel: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len() + (4 - payload.len() % 4) % 4, 0);
    out
}

fn relay_endpoint(relay_addr: SocketAddr) -> NetworkEndpoint {
    NetworkEndpoint::new_relay("RELAY1".to_string(), Some(relay_addr), Some(CHANNEL))
}

// A client engine registered with RELAY1 at `relay_addr` (its ListenResponse) and called on
// CHANNEL (its RelayCalled), with `public_addr` from STUN, or none behind a symmetric NAT.
fn client_engine(public_addr: Option<SocketAddr>, relay_addr: SocketAddr) -> Engine {
    let eng = Engine::new(
        &StartOptions::new("symmetric_client".into()),
        crate::util::mock_bingle_api::mock_api_weak(),
    );
    eng.set_last_public_addr4(public_addr.map(crate::util::test_util::ipv4));
    eng.turn_client_handler_for_tests()
        .handle_listen_response(&relay_addr, "RELAY1");
    let placeholder = if relay_addr.is_ipv4() {
        SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
    } else {
        SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
    };
    eng.turn_client_handle_called(relay_addr, public_addr.unwrap_or(placeholder), CHANNEL);
    eng
}

// --- the engine's TURN handler, called directly ---

fn handed_up(public_addr: Option<SocketAddr>, relay_addr: SocketAddr) {
    let eng = client_engine(public_addr, relay_addr);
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

    let got = received.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![(relay_endpoint(relay_addr), DTLS_PAYLOAD.to_vec())]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_client_hands_up_relayed_dtls() {
    handed_up(None, "198.51.100.9:12121".parse().unwrap());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cone_nat_client_hands_up_relayed_dtls() {
    handed_up(
        Some(CONE_PUBLIC.parse().unwrap()),
        "198.51.100.9:12121".parse().unwrap(),
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_client_hands_up_dtls_from_an_ipv6_relay() {
    handed_up(None, "[2001:db8::9]:12121".parse().unwrap());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cone_nat_client_hands_up_dtls_from_an_ipv6_relay() {
    handed_up(
        Some(CONE_PUBLIC.parse().unwrap()),
        "[2001:db8::9]:12121".parse().unwrap(),
    );
}

// A relay that only the relay registration knows is still refused: the fix doesn't open the
// client to channel data from anyone.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_client_drops_channel_data_from_an_unknown_relay() {
    let eng = client_engine(None, "198.51.100.9:12121".parse().unwrap());
    let mut mux = UdpNetworkMux::bind(("127.0.0.1", 0)).expect("bind mux");
    let received: Arc<EndpointPacketLog> = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    mux.set_handle_dtls(Some(Arc::new(
        move |_source: &dyn NetworkMux, from: &NetworkEndpoint, data: &[u8]| {
            sink.lock().unwrap().push((from.clone(), data.to_vec()));
        },
    )));
    let stranger: SocketAddr = "198.51.100.66:12121".parse().unwrap();
    eng.turn_handler_for_tests()(&mux, &stranger, &channel_data(CHANNEL, &DTLS_PAYLOAD));
    assert!(received.lock().unwrap().is_empty());
}

// --- a round trip over real sockets: relay -> client mux -> DTLS, then the reply back ---

// NAT64 on loopback with the test prefix `::/96`: IPv4 `0.0.0.1` is synthesised as `::1`.
struct NoResolver;
impl Nat64Resolver for NoResolver {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

enum Path {
    // An IPv4 relay endpoint on an IPv4 network.
    Ipv4,
    // An IPv4 relay endpoint from an IPv6-only network, through NAT64 (the #205 device run).
    Nat64,
    // The relay's IPv6 endpoint (#500), as registration over IPv6 (#551) will use it.
    Ipv6,
}

fn round_trip(path: Path, public_addr: Option<SocketAddr>) {
    // The relay's socket, and the address the client knows the relay by.
    let (relay, relay_addr) = match path {
        Path::Ipv4 => {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            let a = s.local_addr().unwrap();
            (s, a)
        }
        Path::Nat64 => {
            let s = UdpSocket::bind("[::1]:0").unwrap();
            let port = s.local_addr().unwrap().port();
            (s, SocketAddr::new(Ipv4Addr::new(0, 0, 0, 1).into(), port))
        }
        Path::Ipv6 => {
            let s = UdpSocket::bind("[::1]:0").unwrap();
            let a = s.local_addr().unwrap();
            (s, a)
        }
    };
    relay
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let eng = client_engine(public_addr, relay_addr);
    let family = match path {
        Path::Ipv4 => IpFamily::V4,
        Path::Nat64 | Path::Ipv6 => IpFamily::V6,
    };
    let mut mux = UdpNetworkMux::bind_all(0, family).expect("bind client mux");
    let received: Arc<EndpointPacketLog> = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    mux.set_handle_dtls(Some(Arc::new(
        move |_source: &dyn NetworkMux, from: &NetworkEndpoint, data: &[u8]| {
            sink.lock().unwrap().push((from.clone(), data.to_vec()));
        },
    )));
    let turn = eng.turn_handler_for_tests();
    mux.set_handle_turn(Some(&turn));
    if let Path::Nat64 = path {
        let prefix: Nat64Prefix = "::/96".parse().unwrap();
        mux.set_nat64(Arc::new(Nat64::new(Box::new(NoResolver), Some(prefix))));
    }
    let mux = Arc::new(mux);
    mux.start().expect("start client mux");
    let port = mux.local_addr().unwrap().port();
    let client_addr: SocketAddr = match path {
        Path::Ipv4 => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        Path::Nat64 | Path::Ipv6 => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port),
    };

    // The relay forwards the caller's DTLS on CHANNEL.
    relay
        .send_to(&channel_data(CHANNEL, &DTLS_PAYLOAD), client_addr)
        .unwrap();
    let start = Instant::now();
    while received.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = received.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![(relay_endpoint(relay_addr), DTLS_PAYLOAD.to_vec())],
        "the relayed DTLS reaches the client, from the relay as the client knows it"
    );

    // The client's DTLS layer replies to that endpoint: back to the relay on the same channel.
    mux.write(&got[0].0, &DTLS_REPLY).expect("reply");
    let mut buf = [0u8; 64];
    let (n, _) = relay.recv_from(&mut buf).expect("the relay gets the reply");
    mux.stop();
    assert_eq!(&buf[..n], channel_data(CHANNEL, &DTLS_REPLY).as_slice());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_round_trip_through_an_ipv4_relay() {
    round_trip(Path::Ipv4, None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_round_trip_through_an_ipv4_relay_over_nat64() {
    round_trip(Path::Nat64, None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn symmetric_nat_round_trip_through_an_ipv6_relay() {
    round_trip(Path::Ipv6, None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cone_nat_round_trip_through_an_ipv4_relay() {
    round_trip(Path::Ipv4, Some(CONE_PUBLIC.parse().unwrap()));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cone_nat_round_trip_through_an_ipv6_relay() {
    round_trip(Path::Ipv6, Some(CONE_PUBLIC.parse().unwrap()));
}
