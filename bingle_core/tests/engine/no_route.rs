// Issue #659: a send this device has no route for (no IPv4 route and no NAT64, or no network at
// all) is the device's problem, not the peer's. It isn't put on the engine's send backoff, it
// isn't reported against a relay, IPv4 isn't tried for a relay when IPv4 is known unreachable,
// and the engine doesn't wait for IPv4 that can't come before registering over IPv6.

use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, SendFailureKind, StartOptions};
use bingle_core::dtls::network_mux_trait::NetworkMux;
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::dtls::{Dtls, HandleMessage, HandlePeerCertificate};
use bingle_core::engine::{Engine, SendToPeerError};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::relay::relay_updater::ProbeFailure;
use bingle_core::util::nat64::Nat64Resolver;
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::ipv4_lost_network_change::{registered_over_ipv6, started_client_with_grace, wait_for};
use super::relay_family::{RELAY_B, relay, v4, v6};

// ── The route record ────────────────────────────────────────────────────────

#[test]
pub fn a_no_route_failure_is_remembered_until_a_send_goes_out() {
    let nat64 = bingle_core::util::nat64::Nat64::new(Box::new(NoNat64), None);
    let to = v4(4000);
    let before = Instant::now();
    assert!(!nat64.no_route_to_since(to, before));

    nat64.note_no_route_to(to);
    assert!(nat64.no_route_to_since(to, before));
    assert!(
        !nat64.no_route_to_since(to, Instant::now()),
        "only a failure since the send started counts"
    );
    assert!(
        !nat64.no_route_to_since(v6(4000), before),
        "per destination"
    );

    nat64.note_route_to(to);
    assert!(!nat64.no_route_to_since(to, before));
}

#[test]
pub fn a_relay_probe_that_couldnt_leave_the_device_is_not_reported() {
    let err = BingleError::Send {
        kind: SendFailureKind::NotReady,
        detail: "no local route".into(),
    };
    let failure = ProbeFailure::from_send_error(&err);
    assert_eq!(failure, ProbeFailure::NotAttempted);
    assert_eq!(failure.report_fail_type(), None);
}

// ── Sends on an engine ──────────────────────────────────────────────────────

/// No NAT64 on this network.
struct NoNat64;

impl Nat64Resolver for NoNat64 {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// One STUN server, at an IPv6 loopback port nothing listens on: the engine starts, and its polls
/// get no answer and never touch IPv4.
struct SilentStun;

impl StunResolver for SilentStun {
    fn resolve(&self, _entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        Ok(vec!["[::1]:9".parse().expect("address")])
    }
}

/// The peer this test pretends is offline: sends to it go out, but fail as a peer that never
/// answers would.
fn offline_peer() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 9))
}

/// A DTLS layer that writes each packet straight through the engine's mux, as the real one
/// does, so the mux's route handling runs; a send to [`offline_peer`] fails as a connect
/// timeout would. Otherwise as `NullDtls`.
#[derive(Default)]
struct MuxDtls {
    mux: OnceLock<Arc<UdpNetworkMux>>,
}

impl Dtls for MuxDtls {
    fn start(&self, mux: Arc<UdpNetworkMux>) -> bingle_core::dtls::Result<()> {
        let _ = self.mux.set(mux);
        Ok(())
    }
    fn stop(&self) -> bingle_core::dtls::Result<()> {
        Ok(())
    }
    fn send(&self, to: &NetworkEndpoint, data: &[u8]) -> bingle_core::dtls::Result<()> {
        let mux = self.mux.get().ok_or("not started")?;
        mux.write(to, data)?;
        if to.inet_socket_address() == Some(offline_peer()) {
            return Err("dtls client connect timeout".to_string());
        }
        Ok(())
    }
    fn get_handle_message(&self) -> Option<HandleMessage> {
        None
    }
    fn set_handle_message(&self, _handler: Option<HandleMessage>) {}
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
    fn set_public_endpoint(&self, _family: AddrFamily, _addr: Option<SocketAddr>) {}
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
    fn expect_peer_id(&self, _endpoint: &NetworkEndpoint, _id: &str) {}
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
}

/// A started engine with no IPv4 route and no NAT64, sending through [`MuxDtls`].
fn engine_without_ipv4() -> Engine {
    let options = StartOptions {
        handle: "no-route".into(),
        stun_hosts: Some(vec!["stun.no-route.test:3478".into()]),
        ipv6_triangle_test: false,
        ..StartOptions::new("".into())
    };
    let mut eng = Engine::new_with_dtls(
        &options,
        crate::util::mock_bingle_api::mock_api_weak(),
        Box::new(MuxDtls::default()),
    );
    eng.set_network_resolvers_for_tests(Box::new(NoNat64), Arc::new(SilentStun));
    eng.start(&options).expect("engine start");
    eng.mux_for_tests()
        .expect("started")
        .set_ipv4_down_for_tests(true);
    eng
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_send_with_no_local_route_is_not_put_on_backoff() {
    let eng = engine_without_ipv4();
    let relay4 = NetworkEndpoint::new_direct(v4(4000));

    for attempt in 1..=2 {
        match eng.send_to_peer(&relay4, b"probe") {
            Err(SendToPeerError::NoRoute(_)) => {}
            other => panic!("attempt {attempt}: expected NoRoute, got {other:?}"),
        }
    }
    assert!(eng.nat64().ipv4_unreachable());
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_peer_that_doesnt_answer_is_still_put_on_backoff() {
    let eng = engine_without_ipv4();
    eng.mux_for_tests()
        .expect("started")
        .set_ipv4_down_for_tests(false);
    let peer = NetworkEndpoint::new_direct(offline_peer());

    match eng.send_to_peer(&peer, b"hello") {
        Err(SendToPeerError::NotConnected(_)) | Err(SendToPeerError::Failed(_)) => {}
        other => panic!("expected a peer failure, got {other:?}"),
    }
    assert!(matches!(
        eng.send_to_peer(&peer, b"hello"),
        Err(SendToPeerError::Backoff)
    ));
    eng.stop();
}

// ── Choosing a relay's address ──────────────────────────────────────────────

#[test]
pub fn a_relay_is_reached_over_ipv6_once_ipv4_is_known_unreachable() {
    let eng = Engine::new(
        &StartOptions::new("no-route".into()),
        crate::util::mock_bingle_api::mock_api_weak(),
    );
    let dual = relay(RELAY_B, v4(4000), Some(v6(4000)));
    let v4_only = relay(RELAY_B, v4(4000), None);
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(eng.routable_relay_addr(&dual), Some(v4(4000)));

    eng.nat64().note_ipv4_unreachable();
    assert_eq!(eng.routable_relay_addr(&dual), Some(v6(4000)));
    assert_eq!(
        eng.routable_relay_addr(&v4_only),
        Some(v4(4000)),
        "a relay without IPv6 keeps its IPv4 address"
    );

    eng.nat64().note_ipv4_reached();
    assert_eq!(eng.routable_relay_addr(&dual), Some(v4(4000)));
}

// ── Not waiting for IPv4 that can't come ────────────────────────────────────

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_known_unreachable_registers_over_ipv6_without_the_wait() {
    // A wait for IPv4 longer than the test allows: only the shortcut can register in time.
    let client = started_client_with_grace(None, false, Duration::from_secs(60));
    let eng = client.engine();

    // A send has shown there is no IPv4 route and no NAT64.
    eng.nat64().note_ipv4_unreachable();
    wait_for(
        "the registration over IPv6",
        Duration::from_secs(15),
        || registered_over_ipv6(eng),
    );
    eng.stop();
}
