// Issue #551, slice 3: a dual-stack client that loses one family. IPv4 lost while IPv6 answers
// moves the registration to IPv6 without telling the app it stopped listening; IPv6 lost while
// registered over IPv6 resets; IPv4 returning puts relays back on IPv4.

use bingle_core::engine::register_v6::Ipv4LossAction;
use bingle_core::engine::{Engine, EngineState, NatType};
use bingle_core::relay::relay_finder::{AddrFamily, RelayInfo};
use bingle_core::stun::StunState;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::relay_family::{Network, RELAY_A, RELAY_B, build, engine, relay, v4, v6};

fn mapped6() -> SocketAddr {
    "[2001:db8:1::7]:40000".parse().unwrap()
}

fn wait_for(limit: Duration, done: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

fn registered(eng: &Engine) -> bool {
    eng.state() == EngineState::Registered
}

/// Listening reports the engine sends the app itself (a reset), as against those registration
/// sends through the API (`Network::listening`).
type AppLog = Arc<Mutex<Vec<(bool, NatType)>>>;

fn record_app_reports(eng: &Engine) -> AppLog {
    let log: AppLog = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    eng.set_on_listening_handler(Some(Arc::new(
        move |r: &bingle_core::api::bingle_api::ListeningReport| {
            let (listening, nat) = (r.listening, r.nat_type);
            sink.lock().unwrap().push((listening, nat));
        },
    )));
    log
}

/// No report, by either route, said the node stopped listening.
fn never_stopped_listening(network: &Network, app: &AppLog) -> bool {
    network.listening.lock().unwrap().iter().all(|(l, _)| *l)
        && app.lock().unwrap().iter().all(|(l, _)| *l)
}

fn last_app_report(app: &AppLog) -> Option<(bool, NatType)> {
    app.lock().unwrap().last().copied()
}

/// A dual-stack client registered over IPv4 with `home`, knowing `relays`, whose IPv6 STUN answers.
fn registered_over_ipv4(home: RelayInfo, relays: Vec<RelayInfo>) -> (Arc<Network>, AppLog) {
    let (network, _api) = build(AddrFamily::V4);
    let eng = engine(&network);
    let app = record_app_reports(eng);
    eng.test_set_ipv4_settle_grace(Duration::from_millis(50));
    eng.test_set_relay_finder_for_inconsistent(relays);
    eng.test_register_with_relay_direct(home);
    assert!(registered(eng), "registered over IPv4 first");
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    listening_from_here(eng, &app);
    (network, app)
}

/// The real API sets the engine's listening flag when a registration reports it; this mock API
/// doesn't. Set it as a registered node has it, and start the app log afresh from here.
fn listening_from_here(eng: &Engine, app: &AppLog) {
    eng.notify_listening(true);
    app.lock().unwrap().clear();
}

/// IPv4 STUN stops answering, as the finder reports it.
fn lose_ipv4(eng: &Engine) {
    eng.test_note_stun_v4_state(StunState::None);
    eng.test_force_stun_none();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_lost_moves_to_the_home_relay_ipv6_endpoint() {
    let home = relay(RELAY_B, v4(7201), Some(v6(7201)));
    let (network, app) = registered_over_ipv4(home.clone(), vec![home]);
    let eng = engine(&network);
    assert_eq!(eng.ipv4_loss_action(), Ipv4LossAction::MoveToIpv6);

    lose_ipv4(eng);

    assert!(wait_for(Duration::from_secs(10), || {
        registered(eng) && eng.relay_family() == AddrFamily::V6
    }));
    assert_eq!(network.sent("Listen"), vec![v4(7201), v6(7201)]);
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v6(7201)))
    );
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert!(never_stopped_listening(&network, &app));
    assert_eq!(
        network.listening.lock().unwrap().last(),
        Some(&(true, NatType::NoConnection))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_home_relay_without_ipv6_gives_way_to_one_with_it() {
    let home = relay(RELAY_A, v4(7202), None);
    let other = relay(RELAY_B, v4(7203), Some(v6(7203)));
    let (network, app) = registered_over_ipv4(home.clone(), vec![home, other]);
    let eng = engine(&network);

    lose_ipv4(eng);

    assert!(wait_for(Duration::from_secs(10), || {
        registered(eng) && eng.relay_family() == AddrFamily::V6
    }));
    assert_eq!(network.sent("Listen"), vec![v4(7202), v6(7203)]);
    assert!(never_stopped_listening(&network, &app));
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_no_ipv6_relay_ipv4_loss_resets_as_before() {
    let home = relay(RELAY_A, v4(7204), None);
    let (network, app) = registered_over_ipv4(home.clone(), vec![home]);
    let eng = engine(&network);

    lose_ipv4(eng);

    assert!(wait_for(Duration::from_secs(10), || {
        last_app_report(&app) == Some((false, NatType::Unknown))
    }));
    assert!(!registered(eng));
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(network.sent("Listen"), vec![v4(7204)]);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_lost_without_ipv6_resets_as_before() {
    let (network, _api) = build(AddrFamily::V4);
    let eng = engine(&network);
    let app = record_app_reports(eng);
    let home = relay(RELAY_B, v4(7205), Some(v6(7205)));
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.test_register_with_relay_direct(home);
    listening_from_here(eng, &app);

    assert_eq!(eng.ipv4_loss_action(), Ipv4LossAction::Reset);
    lose_ipv4(eng);

    assert!(!registered(eng));
    assert_eq!(eng.state(), EngineState::StunIdentify);
    assert_eq!(last_app_report(&app), Some((false, NatType::Unknown)));
    assert_eq!(network.sent("Listen"), vec![v4(7205)]);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_silence_while_registered_over_ipv6_changes_nothing() {
    let home = relay(RELAY_B, v4(7206), Some(v6(7206)));
    let (network, app) = registered_over_ipv4(home.clone(), vec![home]);
    let eng = engine(&network);
    lose_ipv4(eng);
    assert!(wait_for(Duration::from_secs(10), || {
        registered(eng) && eng.relay_family() == AddrFamily::V6
    }));

    assert_eq!(eng.ipv4_loss_action(), Ipv4LossAction::Stay);
    lose_ipv4(eng);
    std::thread::sleep(Duration::from_millis(200));

    assert!(registered(eng));
    assert_eq!(network.sent("Listen"), vec![v4(7206), v6(7206)]);
    assert!(never_stopped_listening(&network, &app));
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_while_registered_over_ipv6_resets() {
    let home = relay(RELAY_B, v4(7207), Some(v6(7207)));
    let (network, app) = registered_over_ipv4(home.clone(), vec![home]);
    let eng = engine(&network);
    lose_ipv4(eng);
    assert!(wait_for(Duration::from_secs(10), || {
        registered(eng) && eng.relay_family() == AddrFamily::V6
    }));

    eng.test_stun_v6_process(StunState::None, None);

    assert!(!registered(eng));
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(eng.relay_keep_alive_target_for_tests(), None);
    assert_eq!(last_app_report(&app), Some((false, NatType::Unknown)));
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_returning_puts_relays_back_on_ipv4() {
    let home = relay(RELAY_B, v4(7208), Some(v6(7208)));
    let (network, app) = registered_over_ipv4(home.clone(), vec![home]);
    let eng = engine(&network);
    lose_ipv4(eng);
    assert!(wait_for(Duration::from_secs(10), || {
        registered(eng) && eng.relay_family() == AddrFamily::V6
    }));

    assert!(never_stopped_listening(&network, &app));

    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(v4(40001));

    // The IPv6 registration is dropped, and the node registers with its home relay over IPv4
    // again at once, without waiting for the app to come to the foreground (issue #707).
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v4(7208)))
    );
    eng.stop();
}
