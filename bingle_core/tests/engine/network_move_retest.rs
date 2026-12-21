// Issue #721: after the device moved to another network, the engine kept the old network's NAT
// classification until a restart. The STUN finder reports only a change of state or endpoint, so a
// new public IPv4 address that stays put was reported once and never reached the three polls the
// engine waited for before acting on it (#40); and when the change was acted on, the engine
// re-registered with its home relay without testing the new address. A new address that goes
// unchanged for PENDING_IP_CONFIRM_DELAY is now confirmed, and the IPv4 triangle test runs again
// through the home relay after re-registering.

use bingle_core::api::bingle_api::{NetworkEndpoint, StartOptions, UserId};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::relay_family::{Network, RELAY_A, build, build_with, engine, relay, v4, v6};

const OLD: &str = "198.51.100.7:40000";
const NEW: &str = "3.147.97.25:40000";

fn addr(text: &str) -> SocketAddrV4 {
    text.parse().unwrap()
}

type Sent = Arc<Mutex<Vec<serde_json::Value>>>;

/// A client over IPv4, registered with RELAY_A while its public address was OLD, with IPv4 STUN
/// consistent, recording what it sends through `send_via_bingle` (triangle tests).
fn registered_on_old_network() -> (Arc<Network>, Sent) {
    let (network, _api) = build(AddrFamily::V4);
    network.report_relay_v4(RELAY_A, v4(7000));
    let eng = engine(&network);
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    eng.set_send_via_bingle(Some(Arc::new(
        move |_nsk: &NetworkEndpoint, _uid: &UserId, json: serde_json::Value| {
            sink.lock().unwrap().push(json);
            true
        },
    )));
    let home = relay(RELAY_A, v4(7000), None);
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.test_register_with_relay_direct(home);
    eng.set_last_public_addr4(Some(addr(OLD)));
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_set_pending_ip_confirm_delay(Duration::from_millis(300));
    (network, sent)
}

/// The endpoints the recorded `TriangleTest1`s asked to be checked.
fn tested(sent: &Sent) -> Vec<String> {
    sent.lock()
        .unwrap()
        .iter()
        .filter(|m| m.get("type").and_then(|t| t.as_str()) == Some("TriangleTest1"))
        .filter_map(|m| m.get("checkingEndpoint").map(|e| e.to_string()))
        .collect()
}

fn wait_until(what: &str, timeout: Duration, done: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(done(), "timed out waiting for {what}");
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_new_address_reported_once_is_confirmed_and_tested_again() {
    let (network, sent) = registered_on_old_network();
    let eng = engine(&network);
    let listens = network.sent("Listen").len();

    // The finder reports the new network's address once; its later polls agree and aren't
    // reported.
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(SocketAddr::V4(addr(NEW)));
    assert_eq!(
        eng.last_public_addr4(),
        Some(addr(OLD)),
        "not confirmed yet"
    );
    sent.lock().unwrap().clear();

    wait_until(
        "the new address to be confirmed",
        Duration::from_secs(5),
        || eng.last_public_addr4() == Some(addr(NEW)),
    );
    wait_until(
        "re-registration and a triangle test of the new address",
        Duration::from_secs(5),
        || {
            network.sent("Listen").len() > listens
                && tested(&sent).iter().any(|ep| ep.contains("3.147.97.25"))
        },
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_move_while_registered_over_ipv6_still_tests_the_new_ipv4_address() {
    // The 0.4.6 natlab matrix (move-to-aws-open): the move reset IPv4 to Unknown, so ranking
    // re-registered over IPv6, which was classified, and the re-run was skipped: IPv4 stayed
    // unclassified while its STUN answered at the new address.
    let mut options = StartOptions::new("test_relay_family".into());
    options.best_ip_family = true;
    let (network, _api) = build_with(AddrFamily::V6, &options, |_| {});
    let eng = engine(&network);
    eng.test_stun_v6_process(
        StunState::Consistent,
        Some("[2001:db8::7]:40000".parse().unwrap()),
    );
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    eng.set_send_via_bingle(Some(Arc::new(
        move |_nsk: &NetworkEndpoint, _uid: &UserId, json: serde_json::Value| {
            sink.lock().unwrap().push(json);
            true
        },
    )));
    let home = relay(RELAY_A, v4(7000), Some(v6(7000)));
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.test_register_with_relay_direct(home);
    assert_eq!(eng.relay_family(), AddrFamily::V6);
    eng.set_last_public_addr4(Some(addr(OLD)));
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_set_pending_ip_confirm_delay(Duration::from_millis(300));

    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(SocketAddr::V4(addr(NEW)));
    wait_until(
        "a triangle test of the new address",
        Duration::from_secs(5),
        || tested(&sent).iter().any(|ep| ep.contains("3.147.97.25")),
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn another_report_before_the_delay_cancels_the_confirmation() {
    let (network, _sent) = registered_on_old_network();
    let eng = engine(&network);

    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(SocketAddr::V4(addr(NEW)));
    // A flap back: the finder reports again (the old address) before the delay ends.
    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(SocketAddr::V4(addr(OLD)));

    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(eng.last_public_addr4(), Some(addr(OLD)));
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_new_address_is_not_confirmed_once_ipv4_stun_is_lost() {
    let (network, _sent) = registered_on_old_network();
    let eng = engine(&network);

    eng.test_note_stun_v4_state(StunState::Consistent);
    eng.test_stun_consistent_process_with_addr(SocketAddr::V4(addr(NEW)));
    eng.test_note_stun_v4_state(StunState::None);

    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(eng.last_public_addr4(), Some(addr(OLD)));
    eng.stop();
}
