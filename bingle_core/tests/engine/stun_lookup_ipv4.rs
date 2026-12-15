// Issue #674: on a cold start with IPv6 but no IPv4 route and no NAT64, the engine sends nothing
// over IPv4 (the STUN names resolve to IPv6 addresses only, and the relay is reached over IPv6), so
// no failed IPv4 send ever marked IPv4 unreachable and the #659 fast path never fired: the client
// waited out the whole IPv4 settle grace. Now a STUN lookup that returns IPv6 addresses but no IPv4
// one, on a network with no NAT64 prefix, marks IPv4 unreachable as a failed send would. A lookup
// that returns nothing says nothing about IPv4, and one that returns IPv4 addresses clears it.

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::Engine;
use bingle_core::stun::StunState;
use bingle_core::stun::stun_endpoint_finder::{
    ErrorHandler, SendPacketHandler, StateChangeHandler, StunEndpointFinder,
};
use bingle_core::util::nat64::Nat64Resolver;
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ipv4_lost_network_change::{registered_over_ipv6, started_client_with_grace, wait_for};

// ── A cold start without IPv4 ───────────────────────────────────────────────

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_cold_start_whose_stun_names_resolve_to_ipv6_only_registers_without_the_wait() {
    // Started with no IPv4 and no NAT64: the STUN name resolves to IPv6 addresses only. The wait
    // for IPv4 is longer than the test allows, so only the shortcut can register in time; nothing
    // here notes IPv4 unreachable but the engine itself.
    let client = started_client_with_grace(None, false, Duration::from_secs(60));
    let eng = client.engine();

    wait_for(
        "the registration over IPv6",
        Duration::from_secs(15),
        || registered_over_ipv6(eng),
    );
    assert!(
        eng.nat64().ipv4_unreachable(),
        "the IPv6-only lookup marked IPv4 unreachable"
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_addresses_in_a_later_lookup_clear_the_finding() {
    // Short intervals, so the names are looked up again (the list lacks IPv4) every second.
    let client = started_client_with_grace(
        Some((Duration::from_millis(200), Duration::from_secs(1))),
        false,
        Duration::from_secs(60),
    );
    let eng = client.engine();
    wait_for(
        "IPv4 to be marked unreachable",
        Duration::from_secs(10),
        || eng.nat64().ipv4_unreachable(),
    );

    // IPv4 comes up with no network change: the next lookup returns IPv4 addresses.
    client.restore_ipv4();
    wait_for(
        "IPv4 to be reachable again and IPv4 STUN to answer",
        Duration::from_secs(15),
        || !eng.nat64().ipv4_unreachable() && eng.stun_v4_state() == StunState::Consistent,
    );
    eng.stop();
}

// ── Lookups on a network change ─────────────────────────────────────────────

const STUN_HOST: &str = "stun.lookup-ipv4.test:3478";

/// What the fake DNS returns for the STUN name.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Answer {
    Nothing,
    Ipv6Only,
}

/// The STUN name resolves as `answer` says; `lookups` counts the lookups.
struct ScriptedStun {
    answer: Arc<Mutex<Answer>>,
    lookups: Arc<AtomicUsize>,
}

impl StunResolver for ScriptedStun {
    fn resolve(&self, entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        assert_eq!(entry, STUN_HOST);
        let answer = *self.answer.lock().expect("answer");
        let out = match answer {
            Answer::Nothing => {
                return Err(std::io::Error::other(
                    "failed to lookup address information",
                ));
            }
            Answer::Ipv6Only => vec!["[2001:db8::3478]:3478".parse().expect("addr")],
        };
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(out)
    }
}

/// No NAT64 on this network; `discoveries` counts the discoveries.
struct CountingNoNat64 {
    discoveries: Arc<AtomicUsize>,
}

impl Nat64Resolver for CountingNoNat64 {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        self.discoveries.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// Records how many times the finder is restarted.
struct RecordingFinder {
    restarts: Arc<AtomicUsize>,
}

impl StunEndpointFinder for RecordingFinder {
    fn init(&mut self, _servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {}
    fn start(&mut self, _servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {}
    fn restart(&mut self, _servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {
        self.restarts.fetch_add(1, Ordering::SeqCst);
    }
    fn servers(&self) -> Vec<SocketAddr> {
        Vec::new()
    }
    fn add_servers(&mut self, _servers: Vec<SocketAddr>) {}
    fn stop(&mut self) {}
    fn process_packet(&mut self, _from: SocketAddr, _data: &[u8]) {}
    fn set_state_change_handler(&mut self, _handler: Option<StateChangeHandler>) {}
    fn set_error_handler(&mut self, _handler: Option<ErrorHandler>) {}
    fn set_send_packet_handler(&mut self, _handler: Option<SendPacketHandler>) {}
    fn reset_state(&mut self) {}
}

#[ntest::timeout(20_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lookup_that_returns_nothing_does_not_mark_ipv4_unreachable() {
    let options = StartOptions {
        handle: "test".to_string(),
        stun_hosts: Some(vec![STUN_HOST.to_string()]),
        ..StartOptions::new("".into())
    };
    let answer = Arc::new(Mutex::new(Answer::Nothing));
    let lookups = Arc::new(AtomicUsize::new(0));
    let discoveries = Arc::new(AtomicUsize::new(0));
    let restarts = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::new(&options, crate::util::mock_bingle_api::mock_api_weak());
    engine.set_network_resolvers_for_tests(
        Box::new(CountingNoNat64 {
            discoveries: discoveries.clone(),
        }),
        Arc::new(ScriptedStun {
            answer: answer.clone(),
            lookups: lookups.clone(),
        }),
    );
    engine.set_stun_finder_for_tests(Box::new(RecordingFinder {
        restarts: restarts.clone(),
    }));
    let nat64 = engine.nat64();

    // No network, or DNS down: the name resolves to nothing in either family.
    engine.network_change();
    wait_for("NAT64 discovery", Duration::from_secs(5), || {
        discoveries.load(Ordering::SeqCst) >= 1
    });
    // The failed lookup is not counted and doesn't restart the finder; give it time to finish.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(restarts.load(Ordering::SeqCst), 0, "the old list is kept");
    assert!(
        !nat64.ipv4_unreachable(),
        "a lookup that returned nothing says nothing about IPv4"
    );

    // The same path with an IPv6-only answer does mark it.
    *answer.lock().expect("answer") = Answer::Ipv6Only;
    engine.network_change();
    wait_for(
        "IPv4 to be marked unreachable",
        Duration::from_secs(5),
        || nat64.ipv4_unreachable(),
    );
    assert!(lookups.load(Ordering::SeqCst) >= 1);
}
