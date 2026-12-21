// Issue #676: on an IPv6-only network with NAT64, iOS translates the app's IPv4 packets to IPv6
// itself (CLAT, part of 464XLAT) and gives the translator the IPv4 address 192.0.0.2 (RFC 7335
// reserves 192.0.0.0/29 for it). The engine sends to plain IPv4 addresses and never synthesised a
// NAT64 address, so it told the app IPv4 wasn't going through NAT64. It now reads the device's
// IPv4 address at start and on each network change, and a translator address means IPv4 goes
// through NAT64.

use bingle_core::api::bingle_api::{ListeningReport, StartOptions};
use bingle_core::engine::Engine;
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use bingle_core::util::nat64::Nat64Resolver;
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use super::relay_family::{Network, build_with, engine};

/// The address iOS gives its translator.
const IOS_CLAT: Ipv4Addr = Ipv4Addr::new(192, 0, 0, 2);

/// The device's IPv4 address, as the test sets it; no IPv6 addresses.
struct DeviceIpv4(Arc<Mutex<Option<Ipv4Addr>>>);

impl LocalAddrSource for DeviceIpv4 {
    fn local_ipv6(&self) -> LocalIpv6 {
        LocalIpv6::default()
    }
    fn local_ipv4(&self) -> Option<Ipv4Addr> {
        *self.0.lock().expect("device IPv4")
    }
}

/// No NAT64 prefix is discovered (the Mac's NAT64 share has no DNS64 answer for
/// `ipv4only.arpa` in this test), and STUN names don't resolve: neither is under test.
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

fn record_reports(eng: &Engine) -> Reports {
    let reports: Reports = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push(*r);
    })));
    reports
}

/// A client registered with its relay over IPv4 and listening, whose device IPv4 address is
/// `device`'s, not yet read.
fn registered_over_ipv4(
    device: Arc<Mutex<Option<Ipv4Addr>>>,
) -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
    Reports,
) {
    registered_over(AddrFamily::V4, device)
}

/// A client registered with its relay over `family` and listening, whose device IPv4 address is
/// `device`'s, not yet read.
fn registered_over(
    family: AddrFamily,
    device: Arc<Mutex<Option<Ipv4Addr>>>,
) -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
    Reports,
) {
    let options = StartOptions::new("ipv4-translator".into());
    let (network, api) = build_with(family, &options, |e| {
        e.set_local_addrs_for_tests(Arc::new(DeviceIpv4(device)));
        e.set_network_resolvers_for_tests(Box::new(NoNetworkLookups), Arc::new(NoNetworkLookups));
    });
    let eng = engine(&network);
    // A successful exchange with the home relay, as a registration or keep-alive makes.
    eng.note_relay_exchange(family, true);
    let reports = record_reports(eng);
    eng.notify_listening(true);
    assert!(!reports.lock().unwrap()[0].ipv4_via_nat64);
    reports.lock().unwrap().clear();
    (network, api, reports)
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_translator_address_reports_ipv4_through_nat64() {
    let device = Arc::new(Mutex::new(Some(IOS_CLAT)));
    let (network, _api, reports) = registered_over_ipv4(device);
    let eng = engine(&network);

    eng.network_change();

    assert!(eng.nat64().ipv4_translator());
    assert!(eng.ipv4_via_nat64());
    let last = *reports.lock().unwrap().last().expect("the app is told");
    assert!(last.listening);
    assert!(last.ipv4_via_nat64);
    // The app is told once; asking again changes nothing.
    eng.check_ipv4_translator();
    assert_eq!(reports.lock().unwrap().len(), 1);
    eng.stop();
}

/// Issue #723: on joining an IPv6-only network while registered over IPv6, the app is told IPv4
/// goes through NAT64 as soon as the translator is found, not once the registration moves to IPv4.
#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_translator_found_while_registered_over_ipv6_is_reported_at_once() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, _api, reports) = registered_over(AddrFamily::V6, device.clone());
    let eng = engine(&network);
    eng.check_ipv4_translator();
    assert!(reports.lock().unwrap().is_empty(), "nothing changed yet");

    *device.lock().unwrap() = Some(IOS_CLAT);
    eng.check_ipv4_translator();

    assert_eq!(
        eng.relay_family(),
        AddrFamily::V6,
        "still registered over IPv6"
    );
    let last = *reports.lock().unwrap().last().expect("the app is told");
    assert!(last.listening);
    assert!(last.ipv4_via_nat64);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn any_other_address_reports_ipv4_not_through_nat64() {
    for other in [
        Some(Ipv4Addr::new(192, 168, 1, 20)),
        Some(Ipv4Addr::new(192, 0, 0, 8)),
        Some(Ipv4Addr::new(10, 0, 0, 2)),
        None,
    ] {
        let device = Arc::new(Mutex::new(other));
        let (network, _api, reports) = registered_over_ipv4(device);
        let eng = engine(&network);

        eng.network_change();

        assert!(!eng.nat64().ipv4_translator(), "{other:?}");
        assert!(!eng.ipv4_via_nat64(), "{other:?}");
        assert!(
            reports.lock().unwrap().is_empty(),
            "nothing changed for the app: {other:?}"
        );
        eng.stop();
    }
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn each_network_change_checks_the_address_again() {
    let device = Arc::new(Mutex::new(Some(Ipv4Addr::new(192, 168, 1, 20))));
    let (network, _api, reports) = registered_over_ipv4(device.clone());
    let eng = engine(&network);
    eng.network_change();
    assert!(!eng.ipv4_via_nat64());

    // The device joins the NAT64 share.
    *device.lock().unwrap() = Some(IOS_CLAT);
    eng.network_change();
    assert!(eng.ipv4_via_nat64());
    assert!(
        reports
            .lock()
            .unwrap()
            .last()
            .is_some_and(|r| r.ipv4_via_nat64)
    );

    // And leaves it for a dual-stack network.
    *device.lock().unwrap() = Some(Ipv4Addr::new(192, 168, 1, 20));
    eng.network_change();
    assert!(!eng.ipv4_via_nat64());
    assert!(
        reports
            .lock()
            .unwrap()
            .last()
            .is_some_and(|r| !r.ipv4_via_nat64)
    );
    assert_eq!(reports.lock().unwrap().len(), 2, "one report per change");
    eng.stop();
}
