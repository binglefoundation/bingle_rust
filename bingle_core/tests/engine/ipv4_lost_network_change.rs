// Issue #624: a dual-stack client that loses IPv4 must move its registration to IPv6, both when
// the loss comes with a network change and when only its relay sends show it.
//
// What runs for real: `Engine::start` (its dual-stack UDP mux on loopback, the STUN endpoint
// finder and the handlers that wire them to the engine), STUN servers on 127.0.0.1 and ::1,
// `Engine::network_change` (re-resolving the STUN names and restarting the finder), the mux's send
// path that notes IPv4 as unreachable, and the engine's IPv4-loss handling.
//
// What is faked: the OS refusing IPv4 (`set_ipv4_down_for_tests` fails native IPv4 sends with
// "network unreachable" before the system call), DNS (the STUN name resolves to IPv6 only after the
// change, as on the device), and the relays' answers (relay messages to IPv4 are written through
// the engine's mux, as DTLS would write them, then answered by the recording network).

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::register_v6::Ipv4LossAction;
use bingle_core::engine::{Engine, EngineState, NatType};
use bingle_core::relay::relay_finder::{AddrFamily, RelayInfo};
use bingle_core::stun::StunState;
use bingle_core::stun::simple_stun_server::{self, SimpleStunServer};
use bingle_core::util::nat64::Nat64Resolver;
use bingle_core::util::stun_servers::StunResolver;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::relay_family::{Network, RELAY_B, build_with, engine, relay, v6};

const STUN_HOST: &str = "stun.ipv4-lost.test:3478";

/// The IPv4 settle grace the end-to-end clients use (see `started_client`).
pub const SETTLE_GRACE: Duration = Duration::from_secs(2);

/// No NAT64 on either network.
struct NoNat64;

impl Nat64Resolver for NoNat64 {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// The STUN name resolves to every server while IPv4 is up, and to the IPv6 servers only once it
/// is gone: with no IPv4 route, only AAAA answers come back.
struct Dns {
    v4: Vec<SocketAddr>,
    v6: Vec<SocketAddr>,
    ipv4_gone: Arc<AtomicBool>,
}

impl StunResolver for Dns {
    fn resolve(&self, entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        assert_eq!(entry, STUN_HOST);
        let mut out = self.v6.clone();
        if !self.ipv4_gone.load(Ordering::SeqCst) {
            out.extend(self.v4.iter().copied());
        }
        Ok(out)
    }
}

/// Two STUN servers in each family on loopback.
pub struct StunServers {
    servers: Vec<SimpleStunServer>,
}

impl StunServers {
    pub fn start() -> StunServers {
        let bind = |a: &str| {
            SimpleStunServer::start(simple_stun_server::StartOptions {
                bind_addr: a.parse().unwrap(),
                ..Default::default()
            })
            .expect("STUN server")
        };
        StunServers {
            servers: vec![
                bind("127.0.0.1:0"),
                bind("127.0.0.1:0"),
                bind("[::1]:0"),
                bind("[::1]:0"),
            ],
        }
    }

    pub fn of(&self, ipv4: bool) -> Vec<SocketAddr> {
        self.servers
            .iter()
            .map(|s| s.local_addr())
            .filter(|a| a.is_ipv4() == ipv4)
            .collect()
    }
}

impl Drop for StunServers {
    fn drop(&mut self) {
        for s in self.servers.iter_mut() {
            s.stop();
        }
    }
}

pub type AppLog = Arc<Mutex<Vec<(bool, NatType)>>>;

pub struct Client {
    pub network: Arc<Network>,
    pub app: AppLog,
    ipv4_gone: Arc<AtomicBool>,
    pub home: RelayInfo,
    // The API the engine was built with, for a test that routes relay messages to the engine's
    // handlers (issue #657).
    pub api: bingle_core::api::bingle_api::BingleApiBothType,
    _stun: StunServers,
    _relay_sink: UdpSocket,
}

impl Client {
    pub fn engine(&self) -> &Arc<Engine> {
        engine(&self.network)
    }

    /// Take IPv4 away: native IPv4 sends fail, and DNS returns IPv6 addresses only.
    pub fn lose_ipv4(&self) {
        self.set_ipv4(false);
    }

    /// Give IPv4 back: native IPv4 sends go out again, and DNS returns IPv4 addresses again.
    pub fn restore_ipv4(&self) {
        self.set_ipv4(true);
    }

    fn set_ipv4(&self, up: bool) {
        self.ipv4_gone.store(!up, Ordering::SeqCst);
        self.engine()
            .mux_for_tests()
            .expect("started")
            .set_ipv4_down_for_tests(!up);
    }

    pub fn never_stopped_listening(&self) -> bool {
        self.network
            .listening
            .lock()
            .unwrap()
            .iter()
            .all(|(l, _)| *l)
            && self.app.lock().unwrap().iter().all(|(l, _)| *l)
    }
}

pub fn wait_for(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A started client with a home relay that has IPv4 and IPv6 endpoints, the STUN finder polling
/// at `intervals` (search, re-poll) when given. With `ipv4_up` false, IPv4 is gone from the start:
/// DNS returns IPv6 addresses only, and native IPv4 sends fail.
pub fn started_client(intervals: Option<(Duration, Duration)>, ipv4_up: bool) -> Client {
    started_client_with_grace(intervals, ipv4_up, SETTLE_GRACE)
}

/// As [`started_client`], waiting `grace` for IPv4 to settle before registering over IPv6.
pub fn started_client_with_grace(
    intervals: Option<(Duration, Duration)>,
    ipv4_up: bool,
    grace: Duration,
) -> Client {
    let stun = StunServers::start();
    let ipv4_gone = Arc::new(AtomicBool::new(!ipv4_up));
    let options = StartOptions {
        handle: "test_ipv4_lost_network_change".to_string(),
        stun_hosts: Some(vec![STUN_HOST.to_string()]),
        // These clients register over IPv4 first and test how they leave it (#624). Ranking (#601,
        // on by default) would register over IPv6 straight away; `ipv4_lost_on_ipv6` covers it.
        best_ip_family: false,
        ..StartOptions::new("".into())
    };
    let dns = Arc::new(Dns {
        v4: stun.of(true),
        v6: stun.of(false),
        ipv4_gone: ipv4_gone.clone(),
    });
    let (network, api) = build_with(AddrFamily::V4, &options, |e| {
        e.set_network_resolvers_for_tests(Box::new(NoNat64), dns);
    });
    // The home relay's IPv4 endpoint is a loopback socket, so the writes while IPv4 is up go
    // somewhere; its IPv6 endpoint is only ever answered by the recording network.
    let relay_sink = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = relay_sink.local_addr().unwrap().port();
    let home = relay(RELAY_B, relay_sink.local_addr().unwrap(), Some(v6(port)));

    let eng = engine(&network);
    // When IPv6 settles before IPv4, the engine waits this grace before registering over IPv6,
    // and holds the check pending meanwhile. Short, so the check ends soon after IPv4 settles; not
    // so short that, under a full parallel test run, it registers over IPv6 before IPv4 has
    // answered (issue #635).
    eng.test_set_ipv4_settle_grace(grace);
    // Search often, so a STUN reply lost under a full parallel test run (loopback drops datagrams
    // when a receive buffer fills) is asked for again quickly, well within the settle grace. The
    // re-poll stays at its default unless a test sets it (issue #635).
    let (search, repoll) = intervals.unwrap_or((
        Duration::from_millis(200),
        Duration::from_millis(bingle_core::engine::STUN_REPOLL_MS),
    ));
    eng.test_set_stun_intervals(search, repoll);
    eng.test_set_relay_finder_for_inconsistent(vec![home.clone()]);
    eng.start(&options).expect("engine start");
    let mux = eng.mux_for_tests().expect("started");
    mux.set_ipv4_down_for_tests(!ipv4_up);
    network.send_ipv4_through(mux);

    let app: AppLog = Arc::new(Mutex::new(Vec::new()));
    let sink = app.clone();
    eng.set_on_listening_handler(Some(Arc::new(
        move |r: &bingle_core::api::bingle_api::ListeningReport| {
            let (listening, nat) = (r.listening, r.nat_type);
            sink.lock().unwrap().push((listening, nat));
        },
    )));

    Client {
        network,
        app,
        ipv4_gone,
        home,
        api,
        _stun: stun,
        _relay_sink: relay_sink,
    }
}

/// A started dual-stack client whose real STUN finder has settled IPv4 and IPv6, registered over
/// IPv4 with a home relay that also has an IPv6 endpoint.
pub fn registered_dual_stack_client(intervals: Option<(Duration, Duration)>) -> Client {
    let client = started_client(intervals, true);
    let eng = client.engine();
    wait_for(
        "IPv4 and IPv6 STUN to settle",
        Duration::from_secs(15),
        || {
            eng.stun_v4_state() == StunState::Consistent
                && eng.ipv4_loss_action() == Ipv4LossAction::MoveToIpv6
        },
    );
    eng.test_register_with_relay_direct(client.home.clone());
    assert_eq!(eng.state(), EngineState::Registered, "registered over IPv4");
    assert_eq!(eng.relay_family(), AddrFamily::V4);

    eng.notify_listening(true);
    client.app.lock().unwrap().clear();
    client.network.listening.lock().unwrap().clear();
    client
}

pub fn registered_over_ipv6(eng: &Engine) -> bool {
    eng.state() == EngineState::Registered && eng.relay_family() == AddrFamily::V6
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn losing_ipv4_with_a_network_change_moves_the_registration_to_ipv6() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    let home6 = client.home.usable_endpoint6().expect("home relay IPv6");

    client.lose_ipv4();
    eng.network_change();

    // The restarted finder holds IPv4 for one round, sees IPv6 answer and IPv4 not, and reports
    // IPv4 as lost: the engine moves to the home relay's IPv6 endpoint.
    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(20),
        || registered_over_ipv6(eng),
    );
    assert_eq!(eng.stun_v4_state(), StunState::None);
    assert_eq!(client.network.sent("Listen").last(), Some(&home6));
    assert_eq!(
        eng.relay_keep_alive_target_for_tests(),
        Some((RELAY_B.to_string(), home6))
    );
    assert_eq!(eng.nat_type(), NatType::NoConnection);
    assert!(
        client.never_stopped_listening(),
        "the app is never told it stopped listening: {:?} {:?}",
        client.network.listening.lock().unwrap(),
        client.app.lock().unwrap()
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_sends_failing_for_lack_of_an_ipv4_route_move_the_registration_to_ipv6() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    let home4 = client.home.address();
    let home6 = client.home.usable_endpoint6().expect("home relay IPv6");

    // No network change: the finder still reports IPv4 as it was, and only the relay sends fail.
    client.lose_ipv4();
    let status_checks_before = client.network.sent("getRelaysStatus").len();
    eng.on_foreground(); // refreshes the home relay registration

    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(20),
        || registered_over_ipv6(eng),
    );
    assert!(
        eng.nat64().ipv4_unreachable(),
        "the mux noted that IPv4 can't be reached"
    );
    let listens = client.network.sent("Listen");
    assert_eq!(listens.last(), Some(&home6));
    assert!(
        listens.contains(&home4),
        "the IPv4 listen was tried first: {listens:?}"
    );
    assert_eq!(
        client.network.sent("getRelaysStatus").len(),
        status_checks_before,
        "no search for another IPv4 relay"
    );
    assert!(client.never_stopped_listening());
    eng.stop();
}
