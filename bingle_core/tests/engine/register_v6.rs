// Issue #551, slice 2: when IPv6 STUN answers and IPv4 never does, the engine registers through
// a relay over IPv6, once, and reports listening with IPv4 NoConnection. An IPv4 answer stops it,
// or puts the relay family back to IPv4 after it registered. Relayed sends reach the peer's relay
// at its IPv6 endpoint.

use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, SendFailureKind};
use bingle_core::ddb::DdbClientImpl;
use bingle_core::engine::register_v6::Ipv6Registration;
use bingle_core::engine::{Engine, EngineState, NatType};
use bingle_core::relay::relay_client::RelayClient;
use bingle_core::relay::relay_finder::{AddrFamily, RelayInfo};
use bingle_core::stun::StunState;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::relay_family::{Network, RELAY_A, RELAY_B, build, engine, relay, v4, v6};

const GRACE: Duration = Duration::from_millis(50);

fn mapped6() -> SocketAddr {
    "[2001:db8:1::7]:40000".parse().unwrap()
}

/// An engine reaching relays over IPv4 (the default), knowing `relays`, with a short IPv4 grace.
fn setup(relays: Vec<RelayInfo>) -> Arc<Network> {
    let (network, _api) = build(AddrFamily::V4);
    let eng = engine(&network);
    eng.test_set_ipv4_settle_grace(GRACE);
    eng.test_set_relay_finder_for_inconsistent(relays);
    network
}

/// Wait up to `limit` for `done`.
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

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_no_ipv4_answer_ipv6_registers_through_the_relay_ipv6_endpoint() {
    let network = setup(vec![relay(RELAY_B, v4(7101), Some(v6(7101)))]);
    let eng = engine(&network);

    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));

    assert!(wait_for(Duration::from_secs(10), || registered(eng)));
    assert_eq!(eng.relay_family(), AddrFamily::V6);
    assert_eq!(network.sent("Listen"), vec![v6(7101)]);
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v6(7101)))
    );
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert_eq!(
        network.listening.lock().unwrap().last(),
        Some(&(true, NatType::NoConnection))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn repeated_ipv6_polls_register_once() {
    let network = setup(vec![relay(RELAY_B, v4(7102), Some(v6(7102)))]);
    let eng = engine(&network);

    for _ in 0..5 {
        eng.test_stun_v6_process(StunState::Single, Some(mapped6()));
        eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    }
    assert!(wait_for(Duration::from_secs(10), || registered(eng)));
    for _ in 0..5 {
        eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    }
    std::thread::sleep(GRACE * 4);

    assert_eq!(network.sent("Listen"), vec![v6(7102)]);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_answer_means_no_ipv6_registration() {
    let network = setup(vec![relay(RELAY_B, v4(7103), Some(v6(7103)))]);
    let eng = engine(&network);

    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    std::thread::sleep(GRACE * 4);

    assert!(!eng.ipv6_registration_wanted());
    assert_eq!(eng.try_register_over_ipv6(), Ipv6Registration::NotWanted);
    assert!(network.sent("Listen").is_empty());
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_no_ipv6_relay_the_family_stays_ipv4() {
    let network = setup(vec![relay(RELAY_A, v4(7104), None)]);
    let eng = engine(&network);
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));

    assert_eq!(eng.try_register_over_ipv6(), Ipv6Registration::Failed);

    assert!(!registered(eng));
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert!(network.sent("Listen").is_empty());
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_later_ipv4_answer_puts_relays_back_on_ipv4() {
    let network = setup(vec![relay(RELAY_B, v4(7105), Some(v6(7105)))]);
    let eng = engine(&network);
    eng.test_stun_v6_process(StunState::Consistent, Some(mapped6()));
    assert!(wait_for(Duration::from_secs(10), || registered(eng)));

    eng.test_stun_consistent_process_with_addr(v4(40001));

    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_ne!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v6(7105)))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_a_relayed_send_calls_the_relay_at_its_ipv6_endpoint() {
    let (network, api) = build(AddrFamily::V6);
    let eng = engine(&network);
    let roots = vec![relay(RELAY_B, v4(7106), Some(v6(7106)))];
    eng.test_set_relay_finder_for_inconsistent(roots.clone());
    let ddb = Arc::new(DdbClientImpl::with_discovery(
        api.clone(),
        Arc::new(move || roots.clone()),
    ));
    let client = RelayClient::new(api, ddb);

    let ep = client
        .call(
            &NetworkEndpoint::new_relay(RELAY_B.to_string(), None, None),
            "target",
        )
        .expect("relay call");

    assert_eq!(network.sent("Call"), vec![v6(7106)]);
    assert_eq!(ep.relay_address(), Some(v6(7106)));
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn over_ipv6_a_relayed_send_to_a_relay_without_ipv6_fails_clearly() {
    let (network, api) = build(AddrFamily::V6);
    let eng = engine(&network);
    let roots = vec![relay(RELAY_A, v4(7107), None)];
    eng.test_set_relay_finder_for_inconsistent(roots.clone());
    let ddb = Arc::new(DdbClientImpl::with_discovery(
        api.clone(),
        Arc::new(move || roots.clone()),
    ));
    let client = RelayClient::new(api, ddb);

    let err = client
        .call(
            &NetworkEndpoint::new_relay(RELAY_A.to_string(), Some(v4(7107)), None),
            "target",
        )
        .expect_err("no IPv6 endpoint");

    assert!(matches!(
        err,
        BingleError::Send {
            kind: SendFailureKind::NoRelayAvailable,
            ..
        }
    ));
    assert!(network.sent("Call").is_empty());
    eng.stop();
}
