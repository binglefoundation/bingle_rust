// Issue #626: after an iPhone left a NAT64 network for a dual-stack one, NAT64 discovery made
// mid-switch returned the old network's prefix, and the STUN lookup returned DNS64 addresses
// synthesised under it. The engine routed IPv4 through a NAT64 that no longer existed and kept
// polling STUN servers it could never reach, until a later network change.
//
// What runs for real: `Engine::start` (its dual-stack mux on loopback and the STUN finder), NAT64
// discovery and its handling of a stale prefix, the mux's send path, `network_change`, and STUN
// servers on 127.0.0.1 and ::1. What is faked: the discovery and STUN lookups' answers (the first
// NAT64 lookup returns the old prefix, as a cached DNS64 answer would, and the STUN name also
// resolves to an address synthesised under it), and the routes (the old prefix has none, and in
// the first test IPv4 isn't up yet when the engine starts).

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::{Engine, NatType};
use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use bingle_core::util::nat64::{IPV4ONLY_ARPA, Nat64Prefix, Nat64Resolver};
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::ipv4_lost_network_change::{SETTLE_GRACE, StunServers, wait_for};
use super::relay_family::{Network, build_with, engine};

const STUN_HOST: &str = "stun.nat64-switch.test:3478";

/// The NAT64 network's prefix, which has no route on the dual-stack network.
fn old_prefix() -> Nat64Prefix {
    "2001:db8:64::/96".parse().unwrap()
}

/// The STUN address the old network's DNS64 synthesised.
fn synthesised_stun() -> SocketAddr {
    SocketAddr::new(
        old_prefix().embed(Ipv4Addr::new(192, 0, 2, 10)).into(),
        3478,
    )
}

fn under_old_prefix(a: &SocketAddr) -> bool {
    match a {
        SocketAddr::V6(v6) => old_prefix().extract(*v6.ip()).is_some(),
        SocketAddr::V4(_) => false,
    }
}

/// NAT64 discovery that returns the old prefix once, after `stale` is set, and nothing otherwise.
struct Discovery {
    stale: Arc<AtomicBool>,
}

impl Nat64Resolver for Discovery {
    fn aaaa(&self, host: &str) -> Vec<Ipv6Addr> {
        assert_eq!(host, IPV4ONLY_ARPA);
        if self.stale.swap(false, Ordering::SeqCst) {
            vec![old_prefix().embed(Ipv4Addr::new(192, 0, 0, 170))]
        } else {
            Vec::new()
        }
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// The STUN name resolves to the loopback servers, plus the stale synthesised address while
/// `stale` is set.
struct Dns {
    servers: Vec<SocketAddr>,
    stale: Arc<AtomicBool>,
}

impl StunResolver for Dns {
    fn resolve(&self, entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        assert_eq!(entry, STUN_HOST);
        let mut out = self.servers.clone();
        if self.stale.load(Ordering::SeqCst) {
            out.push(synthesised_stun());
        }
        Ok(out)
    }
}

struct Switch {
    network: Arc<Network>,
    stale_discovery: Arc<AtomicBool>,
    stale_dns: Arc<AtomicBool>,
    _stun: StunServers,
}

impl Switch {
    fn engine(&self) -> &Arc<Engine> {
        engine(&self.network)
    }
}

/// A started dual-stack client. With `stale_at_start`, its first NAT64 discovery and STUN lookup
/// return the old network's answers, and IPv4 isn't up yet.
fn client(stale_at_start: bool) -> Switch {
    crate::util::test_util::init_test_logging();
    let stun = StunServers::start();
    let stale_discovery = Arc::new(AtomicBool::new(stale_at_start));
    let stale_dns = Arc::new(AtomicBool::new(stale_at_start));
    let options = StartOptions {
        handle: "test_nat64_switch".to_string(),
        stun_hosts: Some(vec![STUN_HOST.to_string()]),
        ..StartOptions::new("".into())
    };
    let mut servers = stun.of(true);
    servers.extend(stun.of(false));
    let discovery = Discovery {
        stale: stale_discovery.clone(),
    };
    let dns = Arc::new(Dns {
        servers,
        stale: stale_dns.clone(),
    });
    let (network, _api) = build_with(AddrFamily::V4, &options, |e| {
        e.set_network_resolvers_for_tests(Box::new(discovery), dns);
    });
    let eng = engine(&network);
    eng.test_set_ipv4_settle_grace(SETTLE_GRACE);
    eng.test_set_stun_intervals(Duration::from_millis(200), Duration::from_secs(1));
    eng.test_set_nat64_recheck_delay(Duration::from_secs(2));
    let ipv4_up = Arc::new(AtomicBool::new(!stale_at_start));
    let up = ipv4_up.clone();
    // The routes hold from the moment the mux is bound, before the first STUN poll.
    eng.test_set_no_route(Some(Arc::new(move |a: SocketAddr| {
        under_old_prefix(&a) || (a.is_ipv4() && !up.load(Ordering::SeqCst))
    })));
    eng.start(&options).expect("engine start");
    if stale_at_start {
        // IPv4 comes up a moment later, as on the device.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            ipv4_up.store(true, Ordering::SeqCst);
        });
    }
    Switch {
        network,
        stale_discovery,
        stale_dns,
        _stun: stun,
    }
}

/// The switch is over: no NAT64 prefix, no synthesised STUN address, and IPv4 STUN answering from
/// plain IPv4 servers, so the NAT type is the new network's.
fn settled_on_dual_stack(eng: &Engine) -> bool {
    eng.nat64().prefixes().is_empty()
        && !eng.stun_servers_for_tests().iter().any(under_old_prefix)
        && eng.stun_v4_state() == StunState::Consistent
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_send_through_a_stale_prefix_drops_it_and_its_stun_addresses() {
    let switch = client(true);
    let eng = switch.engine();
    // The stale prefix can be discovered and dropped within a few hundred milliseconds, so the
    // test doesn't watch for it in use; that it is retired at the end shows it was (issue #635).

    // IPv4 STUN polls fail for lack of an IPv4 route, go through the stale prefix, and find no
    // route there either. With no network change here, the prefix goes only after more than
    // `STALE_PREFIX_FAILURES` failures in a row.
    wait_for(
        "the switch to settle on dual-stack",
        Duration::from_secs(20),
        || settled_on_dual_stack(eng),
    );
    assert!(eng.nat64().is_retired_synthesis(&synthesised_stun()));
    assert_ne!(eng.nat_type(), NatType::Symmetric);
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_mid_switch_discovery_is_corrected_without_a_failing_send() {
    let switch = client(false);
    let eng = switch.engine();
    wait_for("IPv4 STUN to settle", Duration::from_secs(10), || {
        eng.stun_v4_state() == StunState::Consistent
    });

    // A network change whose lookups run before the new network settles: the old prefix, and a
    // STUN address synthesised under it. IPv4 works natively, so no send shows the prefix stale.
    switch.stale_discovery.store(true, Ordering::SeqCst);
    switch.stale_dns.store(true, Ordering::SeqCst);
    eng.network_change();
    wait_for(
        "the stale STUN address to be polled",
        Duration::from_secs(5),
        || eng.stun_servers_for_tests().contains(&synthesised_stun()),
    );
    assert_eq!(eng.nat64().prefixes(), vec![old_prefix()]);

    // The re-check after the network change finds no NAT64 and drops the stale STUN address,
    // although the DNS cache still answers with it.
    wait_for(
        "the switch to settle on dual-stack",
        Duration::from_secs(10),
        || settled_on_dual_stack(eng),
    );
    assert_ne!(eng.nat_type(), NatType::Symmetric);
    eng.stop();
}
