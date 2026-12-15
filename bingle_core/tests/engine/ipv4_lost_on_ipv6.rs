// Issue #673: a client registered over IPv6 that then loses IPv4 stays registered, and tells the
// app IPv4 has no connection instead of keeping its old IPv4 NAT type. With `best_ip_family` on
// (#601) a client can register over IPv6 while IPv4 still works, so its IPv4 type is a real one
// (here `Restricted`) when IPv4 goes.

use bingle_core::api::bingle_api::{IpFamily, ListeningReport, StartOptions};
use bingle_core::engine::register_v6::Ipv4LossAction;
use bingle_core::engine::{Engine, EngineState, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::relay_family::{Network, RELAY_B, build_with, engine, relay, v4, v6};

const HOST: Ipv6Addr = Ipv6Addr::new(0x2406, 0x2d40, 0, 0, 0, 0, 0, 0x20);

struct HostIpv6;

impl LocalAddrSource for HostIpv6 {
    fn local_ipv6(&self) -> LocalIpv6 {
        LocalIpv6 {
            addrs: vec![HOST],
            route: true,
        }
    }
    fn local_ipv4(&self) -> Option<std::net::Ipv4Addr> {
        None
    }
}

/// Listening reports the engine sends the app itself, as against those registration sends
/// through the API (`Network::listening`).
pub type AppLog = Arc<Mutex<Vec<(bool, NatType)>>>;

fn record_app_reports(eng: &Engine) -> AppLog {
    let log: AppLog = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push((r.listening, r.nat_type));
    })));
    log
}

/// A client with `best_ip_family` on, IPv4 behind a cone NAT and native IPv6 behind a firewall,
/// registered with its relay over IPv6 (IPv6 ranks better) and listening. The app log starts
/// afresh from here.
pub fn registered_over_ipv6_with_ipv4_restricted() -> (
    Arc<Network>,
    bingle_core::api::bingle_api::BingleApiBothType,
    AppLog,
) {
    let mut options = StartOptions::new("ipv4-lost-on-ipv6".into());
    options.best_ip_family = true;
    options.ip_family = IpFamily::Auto;
    options.ipv6_triangle_test = false;
    let (network, api) = build_with(AddrFamily::V4, &options, |e| {
        e.set_local_addrs_for_tests(Arc::new(HostIpv6));
    });
    let eng = engine(&network);
    eng.test_set_rerank_debounce(Duration::from_millis(50));
    eng.set_nat_type(NatType::Restricted);
    let home = relay(RELAY_B, v4(4100), Some(v6(4100)));
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_v6_process(
        StunState::Consistent,
        Some(SocketAddr::new(HOST.into(), 5100)),
    );
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);

    eng.test_register_with_relay_direct(home);
    assert_eq!(eng.state(), EngineState::Registered);
    assert_eq!(eng.relay_family(), AddrFamily::V6);
    assert_eq!(eng.nat_type(), NatType::Restricted);

    // The real API sets the engine's listening flag when a registration reports it; this mock
    // API doesn't, so set it as a registered node has it.
    let app = record_app_reports(eng);
    eng.notify_listening(true);
    app.lock().unwrap().clear();
    (network, api, app)
}

/// IPv4 STUN stops answering, as the finder reports it.
fn lose_ipv4(eng: &Engine) {
    eng.test_note_stun_v4_state(StunState::None);
    eng.test_force_stun_none();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_lost_while_registered_over_ipv6_reports_no_connection_once() {
    let (network, _api, app) = registered_over_ipv6_with_ipv4_restricted();
    let eng = engine(&network);
    let listens_before = network.sent("Listen");
    let registrations_before = network.listening.lock().unwrap().len();
    assert_eq!(eng.ipv4_loss_action(), Ipv4LossAction::Stay);

    lose_ipv4(eng);

    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert_eq!(eng.state(), EngineState::Registered);
    assert_eq!(eng.relay_family(), AddrFamily::V6);
    assert_eq!(
        *app.lock().unwrap(),
        vec![(true, NatType::NoConnection)],
        "one listening event, still listening, carrying the new IPv4 type"
    );

    // Another silent round changes nothing and tells the app nothing more.
    lose_ipv4(eng);
    assert_eq!(app.lock().unwrap().len(), 1);

    // IPv6 still ranks best, so the registration doesn't move: no new Listen or registration
    // report after the re-rank debounce.
    assert_eq!(eng.best_relay_family(), Some(AddrFamily::V6));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(network.sent("Listen"), listens_before);
    assert_eq!(
        network.listening.lock().unwrap().len(),
        registrations_before
    );
    assert_eq!(eng.relay_family(), AddrFamily::V6);
    assert_eq!(app.lock().unwrap().len(), 1);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_lost_while_on_ipv6_and_not_listening_sends_no_event() {
    let (network, _api, app) = registered_over_ipv6_with_ipv4_restricted();
    let eng = engine(&network);
    // The app was last told the node isn't listening: the new type waits for the next report.
    eng.notify_listening(false);
    app.lock().unwrap().clear();

    lose_ipv4(eng);

    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert!(app.lock().unwrap().is_empty());
    eng.stop();
}
