//! NAT64 at the UDP mux (issue #496), exercised on loopback with the test prefix `::/96`, under
//! which IPv4 `0.0.0.1` is synthesised as `::1`: a send to `0.0.0.1:p` must reach `[::1]:p`, and a
//! datagram from `[::1]:p` must be reported as `0.0.0.1:p`.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bingle_core::api::bingle_api::{IpFamily, NetworkEndpoint};
use bingle_core::dtls::{NetworkMux, UdpNetworkMux};
use bingle_core::util::nat64::{Nat64, Nat64Prefix, Nat64Resolver};

struct NoResolver;
impl Nat64Resolver for NoResolver {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

fn loopback_nat64() -> Arc<Nat64> {
    let prefix: Nat64Prefix = "::/96".parse().unwrap();
    Arc::new(Nat64::new(Box::new(NoResolver), Some(prefix)))
}

fn v4_peer(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::new(0, 0, 0, 1).into(), port)
}

fn mux_with_nat64(
    family: IpFamily,
) -> (Arc<UdpNetworkMux>, Arc<Nat64>, Arc<Mutex<Vec<SocketAddr>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let mux = UdpNetworkMux::bind_all(0, family)
        .expect("bind")
        .with_handle_stun(Arc::new(move |_src, from, _data| {
            s.lock().unwrap().push(*from);
        }));
    let nat64 = loopback_nat64();
    mux.set_nat64(nat64.clone());
    let mux = Arc::new(mux);
    mux.start().expect("start");
    (mux, nat64, seen)
}

fn ipv6_receiver() -> UdpSocket {
    let r = UdpSocket::bind("[::1]:0").unwrap();
    r.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    r
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_only_socket_reaches_an_ipv4_peer_through_nat64() {
    let (mux, _nat64, _seen) = mux_with_nat64(IpFamily::V6);
    let r = ipv6_receiver();
    let port = r.local_addr().unwrap().port();

    mux.write(&NetworkEndpoint::new_direct(v4_peer(port)), &[0, 64])
        .expect("send through NAT64");
    let mut buf = [0u8; 8];
    let (n, _) = r
        .recv_from(&mut buf)
        .expect("the synthesised address received it");
    assert_eq!(&buf[..n], &[0, 64]);
    mux.stop();
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn dual_stack_socket_uses_nat64_once_ipv4_has_no_route() {
    let (mux, nat64, _seen) = mux_with_nat64(IpFamily::Auto);
    nat64.mark_no_ipv4_route();
    let r = ipv6_receiver();
    let port = r.local_addr().unwrap().port();

    mux.write(&NetworkEndpoint::new_direct(v4_peer(port)), &[0, 46])
        .expect("send");
    let mut buf = [0u8; 8];
    let (n, _) = r.recv_from(&mut buf).expect("received via NAT64");
    assert_eq!(&buf[..n], &[0, 46]);
    mux.stop();
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn datagrams_from_a_synthesised_address_are_reported_as_ipv4() {
    let (mux, _nat64, seen) = mux_with_nat64(IpFamily::V6);
    let port = mux.local_addr().unwrap().port();
    let sender = UdpSocket::bind("[::1]:0").unwrap();
    sender
        .send_to(&[0, 1], SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port))
        .unwrap();

    let start = Instant::now();
    while seen.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = seen.lock().unwrap().clone();
    mux.stop();
    assert_eq!(got, vec![v4_peer(sender.local_addr().unwrap().port())]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_socket_ignores_nat64() {
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V4).expect("bind");
    mux.set_nat64(loopback_nat64());
    let err = mux
        .write(
            &NetworkEndpoint::new_direct("[::1]:9".parse().unwrap()),
            &[0],
        )
        .expect_err("still IPv4-only");
    assert!(err.contains("IPv6"), "{err}");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_socket_records_a_send_with_no_route() {
    // An IPv4-only node losing every network: the send fails for lack of a local route, and the
    // mux records it, so the keep-alive reports IPv4 as no connection at once (#706). It doesn't
    // try a translator, which an IPv4 socket can't reach.
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V4).expect("bind");
    let nat64 = loopback_nat64();
    mux.set_nat64(nat64.clone());
    mux.set_no_route_for_tests(Some(Arc::new(|_a: SocketAddr| true)));
    let relay: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let started = Instant::now();

    let err = mux
        .write(&NetworkEndpoint::new_direct(relay), &[0])
        .expect_err("no route");

    assert!(
        !err.contains("NAT64"),
        "not sent through a translator: {err}"
    );
    assert!(
        nat64.no_route_to_since(relay, started),
        "the failure is recorded as no local route"
    );
    assert!(nat64.ipv4_unreachable(), "IPv4 is noted as unreachable");
    assert!(
        !nat64.no_ipv4_route(),
        "an IPv4 socket doesn't mark the network IPv6-only"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_socket_sends_ipv4_natively_with_nat64_attached() {
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V4).expect("bind");
    let nat64 = loopback_nat64();
    mux.set_nat64(nat64.clone());
    let r = UdpSocket::bind("127.0.0.1:0").unwrap();
    r.set_read_timeout(Some(Duration::from_secs(1))).unwrap();

    mux.write(
        &NetworkEndpoint::new_direct(r.local_addr().unwrap()),
        &[0, 7],
    )
    .expect("native IPv4 send");
    let mut buf = [0u8; 8];
    let (n, _) = r.recv_from(&mut buf).expect("received over IPv4");
    assert_eq!(&buf[..n], &[0, 7]);
    assert!(!nat64.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn socket_recovery_clears_the_no_route_finding() {
    let mux = UdpNetworkMux::bind_all(0, IpFamily::Auto).expect("bind");
    let nat64 = loopback_nat64();
    mux.set_nat64(nat64.clone());
    assert!(nat64.mark_no_ipv4_route());
    mux.drop_socket_for_tests();
    mux.rebind_for_tests().expect("rebind");
    assert!(
        !nat64.no_ipv4_route(),
        "a recovered socket tries IPv4 natively again"
    );
}

/// NAT64 state for a network with no translator: no prefix configured or discovered.
fn no_translator() -> Arc<Nat64> {
    Arc::new(Nat64::new(Box::new(NoResolver), None))
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_send_with_no_route_and_no_nat64_notes_ipv4_unreachable() {
    // An IPv6-only socket has no IPv4 route; with no NAT64 prefix nothing can carry the send
    // (issue #624).
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V6).expect("bind");
    let nat64 = no_translator();
    mux.set_nat64(nat64.clone());
    assert!(!nat64.ipv4_unreachable());

    let err = mux
        .write(&NetworkEndpoint::new_direct(v4_peer(9)), &[0])
        .expect_err("no route to IPv4");
    assert!(err.contains("no NAT64 prefix"), "{err}");
    assert!(nat64.ipv4_unreachable());

    nat64.rediscover();
    assert!(
        !nat64.ipv4_unreachable(),
        "a network change forgets the finding"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_send_that_goes_out_clears_ipv4_unreachable() {
    let mux = UdpNetworkMux::bind_all(0, IpFamily::Auto).expect("bind");
    let nat64 = no_translator();
    mux.set_nat64(nat64.clone());
    nat64.note_ipv4_unreachable();
    let r = UdpSocket::bind("127.0.0.1:0").unwrap();

    mux.write(
        &NetworkEndpoint::new_direct(r.local_addr().unwrap()),
        &[0, 4],
    )
    .expect("IPv4 loopback send");

    assert!(!nat64.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_send_through_nat64_is_not_ipv4_unreachable() {
    let (mux, nat64, _seen) = mux_with_nat64(IpFamily::V6);
    let r = ipv6_receiver();
    mux.write(
        &NetworkEndpoint::new_direct(v4_peer(r.local_addr().unwrap().port())),
        &[0, 6],
    )
    .expect("send through NAT64");
    assert!(!nat64.ipv4_unreachable());
    mux.stop();
}

/// Discovery that answers with `prefix` the first time and with nothing after.
struct OnceNat64 {
    first: Mutex<Option<Nat64Prefix>>,
}

impl Nat64Resolver for OnceNat64 {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        self.first
            .lock()
            .unwrap()
            .take()
            .map(|p| vec![p.embed(Ipv4Addr::new(192, 0, 0, 170))])
            .unwrap_or_default()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn without_a_network_change_one_no_route_through_nat64_keeps_the_prefix() {
    let prefix: Nat64Prefix = "2001:db8:64::/96".parse().unwrap();
    let nat64 = Arc::new(Nat64::new(
        Box::new(OnceNat64 {
            first: Mutex::new(Some(prefix)),
        }),
        None,
    ));
    nat64.rediscover();
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V6).expect("bind");
    mux.set_nat64(nat64.clone());
    mux.set_no_route_for_tests(Some(Arc::new(|_a: SocketAddr| true)));
    mux.write(&NetworkEndpoint::new_direct(v4_peer(9)), &[0])
        .expect_err("a brief drop");
    assert_eq!(
        nat64.prefixes(),
        vec![prefix],
        "a Wi-Fi blip keeps the translator"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_route_through_nat64_drops_the_stale_prefix_and_discovers_again() {
    // Issue #626: discovery returned the NAT64 network's prefix after the device had left it.
    let stale: Nat64Prefix = "2001:db8:64::/96".parse().unwrap();
    let nat64 = Arc::new(Nat64::new(
        Box::new(OnceNat64 {
            first: Mutex::new(Some(stale)),
        }),
        None,
    ));
    assert_eq!(nat64.rediscover(), vec![stale]);
    let mux = UdpNetworkMux::bind_all(0, IpFamily::V6).expect("bind");
    mux.set_nat64(nat64.clone());
    mux.set_no_route_for_tests(Some(Arc::new(move |a: SocketAddr| match a {
        SocketAddr::V6(v6) => stale.extract(*v6.ip()).is_some(),
        SocketAddr::V4(_) => false,
    })));

    // Just after a network change, one failure is enough.
    nat64.note_network_change();
    mux.write(&NetworkEndpoint::new_direct(v4_peer(9)), &[0])
        .expect_err("no route through the stale prefix");

    assert!(nat64.prefixes().is_empty(), "the stale prefix is dropped");
    // Discovery runs again in the background and finds no NAT64 on this network.
    std::thread::sleep(Duration::from_millis(200));
    assert!(nat64.prefixes().is_empty());
    let synthesised = SocketAddr::new(stale.embed(Ipv4Addr::new(192, 0, 2, 10)).into(), 3478);
    assert!(nat64.is_retired_synthesis(&synthesised));
}
