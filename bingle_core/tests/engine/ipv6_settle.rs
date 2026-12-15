// Issue #676: on a network where the device has IPv6 addresses but no route out over IPv6 (the
// Mac's NAT64 share numbers it from the unrouted benchmarking prefix 2001:2::/48), no IPv6 STUN
// server ever answers. The IPv6 type stayed Unknown, which the app shows as still checking. Now a
// STUN round that closes with no IPv6 answer (the finder reports IPv6 None) settles it as
// NoConnection, and the app is told once while listening, as IPv4 losing its connection is
// (#673). An IPv6 answer later is classified as usual.

use bingle_core::api::bingle_api::{ListeningReport, StartOptions};
use bingle_core::engine::{Engine, EngineState, Ipv6Triangle, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use super::relay_family::{Network, RELAY_B, build_with, engine, relay, v4, v6};

/// An address in 2001:2::/48, as the Mac's NAT64 share gives the phone: global unicast to the
/// host, so it has an IPv6 "route", but nothing beyond the share routes it.
const HOST: Ipv6Addr = Ipv6Addr::new(0x2001, 0x2, 0, 0xaab1, 0, 0, 0, 0x10);

struct UnroutedIpv6;

impl LocalAddrSource for UnroutedIpv6 {
    fn local_ipv6(&self) -> LocalIpv6 {
        LocalIpv6 {
            addrs: vec![HOST],
            route: true,
        }
    }
    fn local_ipv4(&self) -> Option<Ipv4Addr> {
        None
    }
}

/// The listening reports the engine sends the app, as (listening, IPv6 type).
type AppLog = Arc<Mutex<Vec<(bool, NatTypeV6)>>>;

fn record_app_reports(eng: &Engine) -> AppLog {
    let log: AppLog = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push((r.listening, r.nat_type_v6));
    })));
    log
}

/// A client registered with its relay over IPv4 (IPv4 behind a cone NAT) and listening, whose
/// IPv6 hasn't answered yet. The app log starts afresh from here.
fn registered_over_ipv4_with_ipv6_unknown() -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
    AppLog,
) {
    let mut options = StartOptions::new("ipv6-settle".into());
    options.ipv6_triangle_test = false;
    let (network, api) = build_with(AddrFamily::V4, &options, |e| {
        e.set_local_addrs_for_tests(Arc::new(UnroutedIpv6));
    });
    let eng = engine(&network);
    eng.set_nat_type(NatType::Restricted);
    let home = relay(RELAY_B, v4(4200), Some(v6(4200)));
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_register_with_relay_direct(home);
    assert_eq!(eng.state(), EngineState::Registered);
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Unknown);

    // The real API sets the engine's listening flag when a registration reports it; this mock
    // API doesn't, so set it as a registered node has it.
    let app = record_app_reports(eng);
    eng.notify_listening(true);
    app.lock().unwrap().clear();
    (network, api, app)
}

/// A STUN round closes with no IPv6 answer, as the finder reports it.
fn ipv6_round_unanswered(eng: &Engine) {
    eng.test_stun_v6_process(StunState::None, None);
}

/// Reclassify IPv6 without a new STUN state, as an IPv4 STUN change or a triangle result does.
fn reclassify(eng: &Engine) {
    eng.set_ipv6_triangle_result(Ipv6Triangle::Untested);
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_unanswered_ipv6_round_settles_ipv6_as_no_connection_once() {
    let (network, _api, app) = registered_over_ipv4_with_ipv6_unknown();
    let eng = engine(&network);
    let listens_before = network.sent("Listen");

    // Other events reclassify IPv6 too; before any round has closed it stays Unknown.
    reclassify(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Unknown);
    assert!(app.lock().unwrap().is_empty());

    ipv6_round_unanswered(eng);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(
        *app.lock().unwrap(),
        vec![(true, NatTypeV6::NoConnection)],
        "one listening event, still listening, carrying the settled IPv6 type"
    );

    // More unanswered rounds, and other reclassifications, change nothing and tell nothing more.
    ipv6_round_unanswered(eng);
    reclassify(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(app.lock().unwrap().len(), 1);

    // The registration over IPv4 is untouched.
    assert_eq!(eng.state(), EngineState::Registered);
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(eng.nat_type(), NatType::Restricted);
    assert_eq!(network.sent("Listen"), listens_before);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_answer_after_settling_is_classified_as_usual() {
    let (network, _api, app) = registered_over_ipv4_with_ipv6_unknown();
    let eng = engine(&network);
    ipv6_round_unanswered(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    app.lock().unwrap().clear();

    // IPv6 gets a route out: the servers answer with the host's own address.
    eng.test_stun_v6_process(
        StunState::Consistent,
        Some(SocketAddr::new(HOST.into(), 5200)),
    );
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(
        app.lock().unwrap().last(),
        Some(&(true, NatTypeV6::OpenFirewalled))
    );

    // Losing it again settles it again.
    ipv6_round_unanswered(eng);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(
        app.lock().unwrap().last(),
        Some(&(true, NatTypeV6::NoConnection))
    );
    assert_eq!(eng.state(), EngineState::Registered);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn settling_while_not_listening_sends_no_event() {
    let (network, _api, app) = registered_over_ipv4_with_ipv6_unknown();
    let eng = engine(&network);
    // The app was last told the node isn't listening: the new type waits for the next report.
    eng.notify_listening(false);
    app.lock().unwrap().clear();

    ipv6_round_unanswered(eng);

    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert!(app.lock().unwrap().is_empty());
    eng.stop();
}
