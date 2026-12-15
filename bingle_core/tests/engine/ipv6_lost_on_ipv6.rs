// Issue #689: a client registered over IPv6 that loses IPv6. With `best_ip_family` on (#601) a
// client can register over IPv6 while IPv4 still works, because IPv6 ranks better. When IPv6 then
// stops answering, the client used to reset: the app was told it stopped listening although IPv4
// could carry messages, and as the STUN finder kept its settled IPv4 state, IPv4 raised no new
// state change and re-registering waited for a re-poll or longer.
//
// Now the client moves its registration to IPv4 when IPv4 is consistent with a known NAT type,
// natively or through NAT64 (including the device's own translator, #676), without telling the app
// it stopped listening. With no usable IPv4 it resets as before, and resets the STUN finder too,
// so the next IPv4 answer registers it again within one search round.

use bingle_core::api::bingle_api::ListeningReport;
use bingle_core::engine::family_in_use::IpFamilyInUse;
use bingle_core::engine::register_v6::Ipv6LossAction;
use bingle_core::engine::{EngineState, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ipv4_lost_network_change::{
    registered_dual_stack_client, registered_over_ipv6, wait_for,
};
use super::ipv4_lost_on_ipv6::{AppLog, registered_over_ipv6_with_ipv4_restricted};
use super::relay_family::{Network, RELAY_B, engine, v4};
use super::reregister_after_reset::{registered_and_listening, relays_answer_the_triangle_test};

/// The home relay's IPv4 endpoint in `registered_over_ipv6_with_ipv4_restricted`.
const HOME_V4_PORT: u16 = 4100;

/// The host's IPv6 address, and the address iOS gives its IPv4-to-IPv6 translator.
struct HostBehindTranslator;

impl LocalAddrSource for HostBehindTranslator {
    fn local_ipv6(&self) -> LocalIpv6 {
        LocalIpv6 {
            addrs: vec![Ipv6Addr::new(0x2406, 0x2d40, 0, 0, 0, 0, 0, 0x20)],
            route: true,
        }
    }
    fn local_ipv4(&self) -> Option<Ipv4Addr> {
        Some(Ipv4Addr::new(192, 0, 0, 2))
    }
}

/// Every report the app got, and every registration report, said the node was listening.
fn never_stopped_listening(network: &Network, app: &AppLog) -> bool {
    network.listening.lock().unwrap().iter().all(|(l, _)| *l)
        && app.lock().unwrap().iter().all(|(l, _)| *l)
}

/// IPv6 STUN stops answering, as the finder reports it when a round closes with no IPv6 answer.
fn lose_ipv6(eng: &bingle_core::engine::Engine) {
    eng.test_stun_v6_process(StunState::None, None);
}

/// The registration moved to the home relay's IPv4 endpoint without the app being told it
/// stopped listening, and the app is told IPv4 is in use and IPv6 has no connection.
fn assert_moved_to_ipv4(network: &Network, app: &AppLog) {
    let eng = engine(network);
    wait_for(
        "the registration to move to IPv4",
        Duration::from_secs(10),
        || eng.state() == EngineState::Registered && eng.relay_family() == AddrFamily::V4,
    );
    let home4 = v4(HOME_V4_PORT);
    assert_eq!(network.sent("Listen").last(), Some(&home4));
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), home4))
    );
    assert_eq!(eng.nat_type(), NatType::Restricted);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::NoConnection);
    assert_eq!(eng.ip_family_in_use(), IpFamilyInUse::V4);
    assert_eq!(
        network.listening.lock().unwrap().last(),
        Some(&(true, NatType::Restricted)),
        "the registration over IPv4 is reported"
    );
    assert!(
        never_stopped_listening(network, app),
        "the app is never told it stopped listening: {:?} {:?}",
        network.listening.lock().unwrap(),
        app.lock().unwrap()
    );
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_with_ipv4_consistent_moves_the_registration_to_ipv4() {
    let (network, _api, app) = registered_over_ipv6_with_ipv4_restricted();
    let eng = engine(&network);
    network.listening.lock().unwrap().clear();
    assert_eq!(eng.ipv6_loss_action(), Ipv6LossAction::Stay, "IPv6 answers");

    lose_ipv6(eng);

    assert_moved_to_ipv4(&network, &app);
    // The re-rank the IPv6 reclassification scheduled finds IPv4 best already: nothing moves.
    let listens = network.sent("Listen").len();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(network.sent("Listen").len(), listens);
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_with_ipv4_through_the_device_translator_moves_the_registration_to_ipv4() {
    let (network, _api, app) = registered_over_ipv6_with_ipv4_restricted();
    let eng = engine(&network);
    eng.set_local_addrs_for_tests(Arc::new(HostBehindTranslator));
    eng.check_ipv4_translator();
    assert!(eng.nat64().ipv4_through_nat64());
    assert_eq!(eng.relay_family(), AddrFamily::V6, "IPv6 still ranks best");
    network.listening.lock().unwrap().clear();
    app.lock().unwrap().clear();

    lose_ipv6(eng);

    assert_moved_to_ipv4(&network, &app);
    assert!(eng.ipv4_via_nat64());
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_while_ipv4_is_lost_too_resets() {
    let (network, _api, app) = registered_over_ipv6_with_ipv4_restricted();
    let eng = engine(&network);
    // IPv4 went first: the finder reported it None, and the registration stayed on IPv6 (#673).
    eng.test_note_stun_v4_state(StunState::None);
    eng.test_force_stun_none();
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    let listens = network.sent("Listen").len();

    lose_ipv6(eng);

    assert_eq!(eng.state(), EngineState::StunIdentify);
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(
        app.lock().unwrap().last().map(|(l, _)| *l),
        Some(false),
        "the app is told it stopped listening"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        network.sent("Listen").len(),
        listens,
        "no registration tried"
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_lost_with_no_usable_ipv4_resets_and_the_next_ipv4_answer_registers_again() {
    // A re-poll far longer than the wait below: the engine must not depend on one.
    let client =
        registered_dual_stack_client(Some((Duration::from_millis(200), Duration::from_secs(60))));
    let eng = client.engine();
    relays_answer_the_triangle_test(&client);
    // A relay reports its IPv4 endpoint in a status response, even one asked for over IPv6.
    client
        .network
        .report_relay_v4(client.home.id(), client.home.address());

    // Registered over IPv6 with IPv4 given up, as when relay sends showed IPv4 unreachable
    // (#624): the STUN finder still holds IPv4 consistent, and keeps getting the same answers.
    assert!(eng.move_registration_to_ipv6());
    assert!(registered_over_ipv6(eng));
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert_eq!(eng.stun_v4_state(), StunState::Consistent);
    let reports: Arc<Mutex<Vec<ListeningReport>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push(*r);
    })));
    client.network.listening.lock().unwrap().clear();

    lose_ipv6(eng);

    assert_eq!(eng.state(), EngineState::StunIdentify, "the engine reset");
    assert_eq!(
        reports.lock().unwrap().last().map(|r| r.listening),
        Some(false),
        "the app is told it stopped listening"
    );

    // The finder was reset, so its next IPv4 answer is a state change: the engine identifies
    // and registers over IPv4 again within a search round, long before the re-poll.
    wait_for(
        "the engine to register over IPv4 again",
        Duration::from_secs(10),
        || registered_and_listening(&client),
    );
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(
        client.network.sent("Listen").last(),
        Some(&client.home.address()),
        "registered with the relay over IPv4"
    );
    eng.stop();
}
