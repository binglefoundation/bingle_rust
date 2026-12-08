//! A network change rediscovers the NAT64 prefix, forgets the "no IPv4 route" finding and
//! re-resolves the STUN server names (issues #496, #526). The resolvers are fakes whose answers
//! the test switches from one "network" to the next, so nothing depends on the real network.

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::Engine;
use bingle_core::stun::stun_endpoint_finder::{
    ErrorHandler, SendPacketHandler, StateChangeHandler, StunEndpointFinder,
};
use bingle_core::util::nat64::{IPV4ONLY_ARPA, Nat64Prefix, Nat64Resolver};
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const STUN_HOST: &str = "stun.network-change.test:3478";

/// Which network the fakes answer for: `false` before the change, `true` after it.
type Moved = Arc<AtomicBool>;

fn old_prefix() -> Nat64Prefix {
    "2001:db8:64::/96".parse().expect("prefix")
}

fn new_prefix() -> Nat64Prefix {
    "64:ff9b::/96".parse().expect("prefix")
}

fn old_stun() -> SocketAddr {
    "192.0.2.10:3478".parse().expect("addr")
}

fn new_stun() -> SocketAddr {
    "[64:ff9b::c000:20a]:3478".parse().expect("addr")
}

/// A local NAT64 prefix on the first network; the well-known prefix on the second.
struct FakeNat64 {
    moved: Moved,
}

impl Nat64Resolver for FakeNat64 {
    fn aaaa(&self, host: &str) -> Vec<Ipv6Addr> {
        assert_eq!(host, IPV4ONLY_ARPA);
        let prefix = if self.moved.load(Ordering::SeqCst) {
            new_prefix()
        } else {
            old_prefix()
        };
        vec![prefix.embed(Ipv4Addr::new(192, 0, 0, 170))]
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// The STUN host resolves to an IPv4 address on the first network and to a DNS64-synthesised
/// address on the second.
struct FakeStun {
    moved: Moved,
}

impl StunResolver for FakeStun {
    fn resolve(&self, entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        assert_eq!(entry, STUN_HOST);
        Ok(vec![if self.moved.load(Ordering::SeqCst) {
            new_stun()
        } else {
            old_stun()
        }])
    }
}

/// Records the servers each `start` or `restart` is given.
struct RecordingFinder {
    starts: Arc<Mutex<Vec<Vec<SocketAddr>>>>,
}

impl StunEndpointFinder for RecordingFinder {
    fn init(&mut self, _servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {}
    fn start(&mut self, servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {
        self.starts.lock().expect("starts").push(servers);
    }
    fn restart(&mut self, servers: Vec<SocketAddr>, _search_time_ms: u64, _repeat_time_ms: u64) {
        self.starts.lock().expect("starts").push(servers);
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

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn network_change_rediscovers_nat64_and_re_resolves_stun() {
    let options = StartOptions {
        handle: "test".to_string(),
        stun_hosts: Some(vec![STUN_HOST.to_string()]),
        ..StartOptions::new("".into())
    };
    let moved: Moved = Arc::new(AtomicBool::new(false));
    let mut engine = Engine::new(&options, crate::util::mock_bingle_api::mock_api_weak());
    engine.set_network_resolvers_for_tests(
        Box::new(FakeNat64 {
            moved: moved.clone(),
        }),
        Arc::new(FakeStun {
            moved: moved.clone(),
        }),
    );
    let starts = Arc::new(Mutex::new(Vec::new()));
    engine.set_stun_finder_for_tests(Box::new(RecordingFinder {
        starts: starts.clone(),
    }));

    // The first network: its own NAT64 prefix, and a send has shown there is no IPv4 route.
    let nat64 = engine.nat64();
    assert_eq!(nat64.rediscover(), vec![old_prefix()]);
    assert!(nat64.mark_no_ipv4_route());
    assert!(nat64.no_ipv4_route());

    moved.store(true, Ordering::SeqCst);
    engine.network_change();

    wait_until("the NAT64 prefix to be rediscovered", || {
        nat64.prefixes() == vec![new_prefix()]
    });
    assert!(
        !nat64.no_ipv4_route(),
        "the old network's no-route finding is forgotten"
    );
    wait_until("the STUN finder to restart", || {
        !starts.lock().expect("starts").is_empty()
    });
    assert_eq!(
        *starts.lock().expect("starts"),
        vec![vec![new_stun()]],
        "the STUN finder restarts with the names resolved on the new network"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn network_change_keeps_explicit_stun_servers() {
    let explicit: SocketAddr = "192.0.2.99:3478".parse().expect("addr");
    let options = StartOptions {
        handle: "test".to_string(),
        stun_servers: Some(vec![explicit]),
        ..StartOptions::new("".into())
    };
    let moved: Moved = Arc::new(AtomicBool::new(true));
    let mut engine = Engine::new(&options, crate::util::mock_bingle_api::mock_api_weak());
    engine.set_network_resolvers_for_tests(
        Box::new(FakeNat64 {
            moved: moved.clone(),
        }),
        Arc::new(FakeStun { moved }),
    );
    let starts = Arc::new(Mutex::new(Vec::new()));
    engine.set_stun_finder_for_tests(Box::new(RecordingFinder {
        starts: starts.clone(),
    }));

    engine.network_change();

    let nat64 = engine.nat64();
    wait_until("the NAT64 prefix to be rediscovered", || {
        nat64.prefixes() == vec![new_prefix()]
    });
    // The STUN restart would run on its own thread; give it time to show up if it were wrong.
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        starts.lock().expect("starts").is_empty(),
        "explicit STUN server addresses are never re-resolved"
    );
}
