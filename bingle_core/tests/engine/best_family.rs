// Issue #601: with `best_ip_family` on, a client registers with its relay over the IP family with
// the best connectivity, moves the registration when the ranking changes, and keeps `listening`
// throughout. The `ip_family` setting pins the family. Whatever the family, the keep-alive to the
// relay is short while a NAT or a stateful firewall on the path can forget the flow (#658): a
// firewalled IPv6 path needs it as much as a NATed IPv4 one.

use bingle_core::api::bingle_api::{IpFamily, StartOptions};
use bingle_core::engine::best_family::{best_family, ipv4_rank, ipv6_rank};
use bingle_core::engine::{Engine, Ipv6Triangle, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::{AddrFamily, RelayInfo};
use bingle_core::relay::relay_keep_alive::path_expires_idle_flows;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use super::ipv4_lost_network_change::wait_for;
use super::relay_family::{Network, RELAY_B, build_with, engine, relay, v4, v6};

// ── The ranking ─────────────────────────────────────────────────────────────

#[test]
pub fn each_family_is_ranked_by_its_connectivity() {
    assert_eq!(ipv4_rank(NatType::FullCone, false), Some(1));
    assert_eq!(ipv6_rank(NatTypeV6::Open), Some(1));
    assert_eq!(ipv6_rank(NatTypeV6::OpenFirewalled), Some(2));
    assert_eq!(ipv4_rank(NatType::Restricted, false), Some(3));
    assert_eq!(ipv4_rank(NatType::Symmetric, false), Some(4));
    // IPv4 through NAT64 ranks last, whatever STUN made of it.
    assert_eq!(ipv4_rank(NatType::FullCone, true), Some(4));
    assert_eq!(ipv4_rank(NatType::Restricted, true), Some(4));
    for unusable in [NatType::Unknown, NatType::NoConnection] {
        assert_eq!(ipv4_rank(unusable, false), None);
    }
    for unusable in [NatTypeV6::Unknown, NatTypeV6::None, NatTypeV6::NoConnection] {
        assert_eq!(ipv6_rank(unusable), None);
    }
}

#[test]
pub fn the_better_ranked_family_wins_and_ipv6_wins_a_tie() {
    let auto = |nat, nat64, nat6| best_family(IpFamily::Auto, nat, nat64, nat6);
    // Symmetric or CGNAT IPv4 with native IPv6: IPv6 (the story's first criterion).
    assert_eq!(
        auto(NatType::Symmetric, false, NatTypeV6::OpenFirewalled),
        Some(AddrFamily::V6)
    );
    // A cone NAT ranks below firewalled IPv6.
    assert_eq!(
        auto(NatType::Restricted, false, NatTypeV6::OpenFirewalled),
        Some(AddrFamily::V6)
    );
    // A full cone beats firewalled IPv6 (its second criterion).
    assert_eq!(
        auto(NatType::FullCone, false, NatTypeV6::OpenFirewalled),
        Some(AddrFamily::V4)
    );
    // Both reachable unsolicited: a tie, so IPv6.
    assert_eq!(
        auto(NatType::FullCone, false, NatTypeV6::Open),
        Some(AddrFamily::V6)
    );
    // NAT64 makes IPv4 last.
    assert_eq!(
        auto(NatType::FullCone, true, NatTypeV6::OpenFirewalled),
        Some(AddrFamily::V6)
    );
    // Only one family usable.
    assert_eq!(
        auto(NatType::Restricted, false, NatTypeV6::None),
        Some(AddrFamily::V4)
    );
    assert_eq!(
        auto(NatType::NoConnection, false, NatTypeV6::OpenFirewalled),
        Some(AddrFamily::V6)
    );
    assert_eq!(auto(NatType::NoConnection, false, NatTypeV6::None), None);
}

#[test]
pub fn the_ip_family_setting_pins_the_family() {
    assert_eq!(
        best_family(IpFamily::V4, NatType::Symmetric, false, NatTypeV6::Open),
        Some(AddrFamily::V4)
    );
    assert_eq!(
        best_family(IpFamily::V6, NatType::FullCone, false, NatTypeV6::None),
        Some(AddrFamily::V6)
    );
}

#[test]
pub fn only_an_unsolicited_reachable_path_keeps_no_state_that_expires() {
    use AddrFamily::{V4, V6};
    // IPv4 behind any NAT, or through NAT64, expires idle flows.
    for nat in [
        NatType::Restricted,
        NatType::Symmetric,
        NatType::NoConnection,
    ] {
        assert!(path_expires_idle_flows(V4, nat, false, NatTypeV6::Open));
    }
    assert!(path_expires_idle_flows(
        V4,
        NatType::FullCone,
        true,
        NatTypeV6::Open
    ));
    assert!(!path_expires_idle_flows(
        V4,
        NatType::FullCone,
        false,
        NatTypeV6::None
    ));
    // IPv6 behind a firewall that drops unsolicited traffic tracks flows too.
    assert!(path_expires_idle_flows(
        V6,
        NatType::FullCone,
        false,
        NatTypeV6::OpenFirewalled
    ));
    assert!(!path_expires_idle_flows(
        V6,
        NatType::Restricted,
        false,
        NatTypeV6::Open
    ));
}

// ── Registration on an engine ───────────────────────────────────────────────

const HOST: Ipv6Addr = Ipv6Addr::new(0x2406, 0x2d40, 0, 0, 0, 0, 0, 0x10);
const OPEN_INTERVAL: Duration = Duration::from_secs(3600);
const STATEFUL_INTERVAL: Duration = Duration::from_secs(1800);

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

struct Client {
    network: Arc<Network>,
    _api: bingle_core::api::bingle_api::BingleApiBothType,
    home: RelayInfo,
}

impl Client {
    fn engine(&self) -> &Arc<Engine> {
        engine(&self.network)
    }

    fn last_listen(&self) -> Option<SocketAddr> {
        self.network.sent("Listen").last().copied()
    }
}

/// A client (not started) with IPv4 classified as `nat_type`, and a home relay with an IPv4
/// endpoint and, when `home_has_ipv6`, an IPv6 one. The keep-alive intervals are long and
/// distinct, so none fires and the chosen one can be told apart.
fn client(best_ip_family: bool, pin: IpFamily, nat_type: NatType, home_has_ipv6: bool) -> Client {
    client_with(best_ip_family, pin, nat_type, home_has_ipv6, None)
}

/// As [`client`], with a configured NAT64 prefix when `nat64_prefix` is given.
fn client_with(
    best_ip_family: bool,
    pin: IpFamily,
    nat_type: NatType,
    home_has_ipv6: bool,
    nat64_prefix: Option<&str>,
) -> Client {
    let mut options = StartOptions::new("best-family".into());
    options.best_ip_family = best_ip_family;
    options.ip_family = pin;
    options.ipv6_triangle_test = false;
    options.nat64_prefix = nat64_prefix.map(str::to_string);
    let (network, api) = build_with(AddrFamily::V4, &options, |e| {
        e.set_local_addrs_for_tests(Arc::new(HostIpv6));
    });
    let eng = engine(&network);
    eng.test_set_relay_keep_alive_intervals(OPEN_INTERVAL, STATEFUL_INTERVAL);
    eng.set_nat_type(nat_type);
    let home = relay(RELAY_B, v4(4000), home_has_ipv6.then(|| v6(4000)));
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    Client {
        network,
        _api: api,
        home,
    }
}

/// Native IPv6 behind a firewall: a consistent mapping at the host's own address, the triangle
/// test not passed.
fn ipv6_firewalled(eng: &Engine) {
    eng.test_stun_v6_process(
        StunState::Consistent,
        Some(SocketAddr::new(HOST.into(), 5000)),
    );
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
}

#[test]
pub fn ranking_on_registers_over_firewalled_ipv6_rather_than_a_cone_nat() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    ipv6_firewalled(eng);

    eng.test_register_with_relay_direct(client.home.clone());

    assert_eq!(eng.relay_family(), AddrFamily::V6);
    assert_eq!(client.last_listen(), Some(v6(4000)));
    // IPv4 still works, so it keeps its own type rather than NoConnection.
    assert_eq!(
        client.network.listening.lock().unwrap().last(),
        Some(&(true, NatType::Restricted))
    );
    // The firewall tracks the flow to the relay, so the keep-alive is the short one.
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v6(4000)))
    );
    assert_eq!(
        eng.relay_keep_alive_interval_for_tests(),
        Some(STATEFUL_INTERVAL)
    );
    eng.stop();
}

/// The case that motivated the short keep-alive on IPv6: registered over IPv6 behind a home
/// firewall, the client keeps sending keep-alives to the relay's IPv6 address at the short
/// interval, so the firewall never forgets the flow the relay forwards messages on.
#[ntest::timeout(20_000)]
#[test]
pub fn a_firewalled_ipv6_registration_keeps_its_flow_to_the_relay_alive() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    eng.test_set_relay_keep_alive_intervals(OPEN_INTERVAL, Duration::from_millis(100));
    ipv6_firewalled(eng);

    eng.test_register_with_relay_direct(client.home.clone());
    assert_eq!(client.last_listen(), Some(v6(4000)));

    wait_for(
        "three keep-alives to the relay's IPv6 address",
        Duration::from_secs(10),
        || client.network.sent("KeepAlive").len() >= 3,
    );
    assert!(
        client
            .network
            .sent("KeepAlive")
            .iter()
            .all(|addr| *addr == v6(4000)),
        "every keep-alive goes to the relay's IPv6 address: {:?}",
        client.network.sent("KeepAlive")
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
pub fn an_open_ipv6_registration_sends_no_frequent_keep_alives() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    eng.test_set_relay_keep_alive_intervals(OPEN_INTERVAL, Duration::from_millis(100));
    ipv6_firewalled(eng);
    eng.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);

    eng.test_register_with_relay_direct(client.home.clone());
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        client.network.sent("KeepAlive").is_empty(),
        "an unsolicited-reachable path has nothing to keep alive"
    );
    eng.stop();
}

#[test]
pub fn an_open_ipv6_path_gets_the_long_keep_alive() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    ipv6_firewalled(eng);
    eng.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Open);

    eng.test_register_with_relay_direct(client.home.clone());

    assert_eq!(client.last_listen(), Some(v6(4000)));
    assert_eq!(
        eng.relay_keep_alive_interval_for_tests(),
        Some(OPEN_INTERVAL)
    );
    eng.stop();
}

#[test]
pub fn ranking_off_registers_over_ipv4_with_the_short_keep_alive() {
    let client = client(false, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    ipv6_firewalled(eng);

    eng.test_register_with_relay_direct(client.home.clone());

    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(client.last_listen(), Some(v4(4000)));
    // A cone NAT forgets idle flows: the short keep-alive, with or without ranking (#658).
    assert_eq!(
        eng.relay_keep_alive_interval_for_tests(),
        Some(STATEFUL_INTERVAL)
    );
    eng.stop();
}

#[test]
pub fn the_v4_setting_keeps_the_registration_on_ipv4() {
    let client = client(true, IpFamily::V4, NatType::Symmetric, true);
    let eng = client.engine();
    ipv6_firewalled(eng);

    eng.test_register_with_relay_direct(client.home.clone());

    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(client.last_listen(), Some(v4(4000)));
    eng.stop();
}

#[test]
pub fn a_relay_without_ipv6_falls_back_to_ipv4() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, false);
    let eng = client.engine();
    ipv6_firewalled(eng);

    eng.test_register_with_relay_direct(client.home.clone());

    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(client.last_listen(), Some(v4(4000)));
    assert_eq!(
        client.network.listening.lock().unwrap().last(),
        Some(&(true, NatType::Restricted))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
pub fn ipv6_becoming_usable_moves_the_registration_without_dropping_listening() {
    let client = client(true, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    eng.test_set_rerank_debounce(Duration::from_millis(50));

    // No IPv6 yet: registered over IPv4.
    eng.test_register_with_relay_direct(client.home.clone());
    assert_eq!(client.last_listen(), Some(v4(4000)));
    client.network.listening.lock().unwrap().clear();

    // IPv6 STUN settles on native IPv6: after the debounce, the registration moves.
    ipv6_firewalled(eng);
    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(10),
        || eng.relay_family() == AddrFamily::V6 && client.last_listen() == Some(v6(4000)),
    );
    wait_for("the move to be reported", Duration::from_secs(5), || {
        client
            .network
            .listening
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(l, _)| *l)
    });
    assert!(
        client
            .network
            .listening
            .lock()
            .unwrap()
            .iter()
            .all(|(l, _)| *l),
        "listening is never reported false during the move"
    );
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), v6(4000)))
    );
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
pub fn ranking_off_never_moves_the_registration() {
    let client = client(false, IpFamily::Auto, NatType::Restricted, true);
    let eng = client.engine();
    eng.test_set_rerank_debounce(Duration::from_millis(50));
    eng.test_register_with_relay_direct(client.home.clone());

    ipv6_firewalled(eng);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(eng.relay_family(), AddrFamily::V4);
    assert_eq!(client.network.sent("Listen"), vec![v4(4000)]);
    eng.stop();
}

/// Wait until the registration has moved to IPv6, with `listening` never reported false.
fn wait_moved_to_ipv6(client: &Client) {
    let eng = client.engine();
    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(10),
        || eng.relay_family() == AddrFamily::V6 && client.last_listen() == Some(v6(4000)),
    );
    assert!(
        client
            .network
            .listening
            .lock()
            .unwrap()
            .iter()
            .all(|(l, _)| *l),
        "listening is never reported false during the move"
    );
}

#[ntest::timeout(20_000)]
#[test]
pub fn an_ipv4_nat_type_change_moves_the_registration() {
    // A full cone ranks above firewalled IPv6, so the client registers over IPv4.
    let client = client(true, IpFamily::Auto, NatType::FullCone, true);
    let eng = client.engine();
    eng.test_set_rerank_debounce(Duration::from_millis(50));
    ipv6_firewalled(eng);
    eng.test_register_with_relay_direct(client.home.clone());
    assert_eq!(client.last_listen(), Some(v4(4000)));
    client.network.listening.lock().unwrap().clear();

    // The network's NAT turns symmetric: IPv6 now ranks better, with no IPv6 change at all.
    eng.set_nat_type(NatType::Symmetric);
    wait_moved_to_ipv6(&client);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
pub fn ipv4_going_through_nat64_moves_the_registration_at_the_next_relay_exchange() {
    let client = client_with(
        true,
        IpFamily::Auto,
        NatType::FullCone,
        true,
        Some("64:ff9b::/96"),
    );
    let eng = client.engine();
    eng.test_set_rerank_debounce(Duration::from_millis(50));
    ipv6_firewalled(eng);
    eng.test_register_with_relay_direct(client.home.clone());
    assert_eq!(client.last_listen(), Some(v4(4000)));
    client.network.listening.lock().unwrap().clear();

    // A native IPv4 send finds no route, so IPv4 goes through NAT64 and ranks last. Nothing in
    // the classification changes; the next keep-alive to the home relay notices.
    assert!(eng.nat64().mark_no_ipv4_route());
    eng.note_relay_exchange(AddrFamily::V4, true);
    wait_moved_to_ipv6(&client);
    eng.stop();
}

#[ntest::timeout(20_000)]
#[test]
pub fn a_relay_exchange_with_nothing_changed_schedules_no_move() {
    let client = client(true, IpFamily::Auto, NatType::FullCone, true);
    let eng = client.engine();
    eng.test_set_rerank_debounce(Duration::from_millis(50));
    ipv6_firewalled(eng);
    eng.test_register_with_relay_direct(client.home.clone());

    for _ in 0..5 {
        eng.note_relay_exchange(AddrFamily::V4, true);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(client.network.sent("Listen"), vec![v4(4000)]);
    eng.stop();
}
