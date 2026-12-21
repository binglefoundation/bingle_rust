// Issue #720: when every network went while registered over IPv6, the engine reported no
// connection only after the IPv6 STUN check gave up, about a minute later. A keep-alive to the
// home relay over IPv6 that fails for lack of any route now sets IPv6 to `NoConnection` at once,
// and IPv4 too when the device has no IPv4 address, as #706 does for IPv4.

use bingle_core::api::bingle_api::{ListeningReport, StartOptions};
use bingle_core::engine::nat_v6::no_route_nat_v6;
use bingle_core::engine::{Engine, IpFamilyInUse, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use bingle_core::util::nat64::Nat64Resolver;
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use super::relay_family::{Network, build_with, engine};

/// The device's IPv4 address, as the test sets it, and a global IPv6 route.
struct Device(Arc<Mutex<Option<Ipv4Addr>>>);

impl LocalAddrSource for Device {
    fn local_ipv6(&self) -> LocalIpv6 {
        LocalIpv6 {
            addrs: vec!["2001:db8:5::7".parse().unwrap()],
            route: true,
        }
    }
    fn local_ipv4(&self) -> Option<Ipv4Addr> {
        *self.0.lock().expect("device IPv4")
    }
}

/// No NAT64 prefix and no STUN names: neither is under test.
struct NoNetworkLookups;

impl Nat64Resolver for NoNetworkLookups {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

impl StunResolver for NoNetworkLookups {
    fn resolve(&self, _entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        Ok(Vec::new())
    }
}

type Reports = Arc<Mutex<Vec<ListeningReport>>>;

fn mapped6() -> SocketAddr {
    "[2001:db8:5::7]:40000".parse().unwrap()
}

/// A client registered with its relay over IPv6 and listening, with IPv4 `Restricted` and IPv6
/// `OpenFirewalled`, whose device IPv4 address is `device`'s. Returns the reports from then on.
fn registered_over_ipv6(device: Arc<Mutex<Option<Ipv4Addr>>>) -> (Arc<Network>, Reports) {
    let options = StartOptions::new("ipv6-no-route".into());
    let (network, _api) = build_with(AddrFamily::V6, &options, |e| {
        e.set_local_addrs_for_tests(Arc::new(Device(device)));
        e.set_network_resolvers_for_tests(Box::new(NoNetworkLookups), Arc::new(NoNetworkLookups));
    });
    let eng = engine(&network);
    eng.set_nat_type(NatType::Restricted);
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    eng.note_relay_exchange(AddrFamily::V6, true);
    let reports: Reports = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push(*r);
    })));
    eng.notify_listening(true);
    reports.lock().unwrap().clear();
    (network, reports)
}

/// What the keep-alive does when a send to the home relay over IPv6 fails for lack of a route.
fn keep_alive_fails_with_no_route(eng: &Engine) {
    eng.note_relay_no_route(AddrFamily::V6);
    eng.note_relay_exchange(AddrFamily::V6, false);
}

fn last(reports: &Reports) -> ListeningReport {
    *reports.lock().unwrap().last().expect("a report")
}

#[test]
pub fn a_no_route_finding_overrides_every_ipv6_type_but_none() {
    for classified in [
        NatTypeV6::Unknown,
        NatTypeV6::NoConnection,
        NatTypeV6::OpenFirewalled,
        NatTypeV6::Open,
    ] {
        assert_eq!(
            no_route_nat_v6(classified, true),
            NatTypeV6::NoConnection,
            "{classified:?}"
        );
        assert_eq!(no_route_nat_v6(classified, false), classified);
    }
    assert_eq!(no_route_nat_v6(NatTypeV6::None, true), NatTypeV6::None);
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn every_network_gone_while_registered_over_ipv6_reports_no_connection_at_once() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, reports) = registered_over_ipv6(device.clone());
    let eng = engine(&network);

    // Wi-Fi off, no mobile data: no IPv4 address, and no route to the relay over IPv6.
    *device.lock().unwrap() = None;
    keep_alive_fails_with_no_route(eng);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    let report = last(&reports);
    assert!(report.listening, "listening is unchanged");
    assert_eq!(report.nat_type_v6, NatTypeV6::NoConnection);
    assert_eq!(report.nat_type, NatType::NoConnection);
    assert_eq!(report.ip_family_in_use, IpFamilyInUse::None);

    // A stale IPv6 STUN state reclassified meanwhile doesn't bring the old type back.
    eng.test_stun_v6_process(StunState::None, None);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);

    // The network comes back and the next keep-alive over IPv6 succeeds.
    *device.lock().unwrap() = Some(Ipv4Addr::new(192, 168, 1, 20));
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    eng.note_relay_exchange(AddrFamily::V6, true);
    // (The IPv6 answer with IPv4 down also schedules a registration over IPv6, which reports the
    // family in use itself, so that isn't checked here.)
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(last(&reports).nat_type_v6, NatTypeV6::OpenFirewalled);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_home_relay_answering_over_ipv6_restores_the_ipv6_type() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, reports) = registered_over_ipv6(device);
    let eng = engine(&network);

    keep_alive_fails_with_no_route(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);

    // No new STUN answer: the relay's answer alone restores the classification.
    eng.note_relay_exchange(AddrFamily::V6, true);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(last(&reports).nat_type_v6, NatTypeV6::OpenFirewalled);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_stun_answer_restores_the_ipv6_type() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, _reports) = registered_over_ipv6(device);
    let eng = engine(&network);

    keep_alive_fails_with_no_route(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);

    // As when the registration has moved to IPv4 and IPv6 comes back.
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));

    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_with_an_ipv4_address_keeps_the_ipv4_type() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, _reports) = registered_over_ipv6(device);
    let eng = engine(&network);

    keep_alive_fails_with_no_route(eng);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(eng.nat_type(), NatType::Restricted, "IPv4 may still work");
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_failed_exchange_with_a_route_keeps_the_ipv6_type() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, _reports) = registered_over_ipv6(device);
    let eng = engine(&network);

    // The relay didn't answer, but the device had a route: not a lost connection.
    eng.note_relay_exchange(AddrFamily::V6, false);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    eng.stop();
}
