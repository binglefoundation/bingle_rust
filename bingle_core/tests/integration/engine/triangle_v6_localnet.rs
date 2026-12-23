// Localnet end-to-end test for the IPv6 triangle test (issue #499, slice D, acceptance criterion 2):
// two root relays and a client, all on loopback, give a per-family result.
//
// - Both relays run on a dual-stack socket and publish a signed on-chain `endpoint6` record of
//   `[::1]:<port>`, so each counts as able to run an IPv6 triangle test (#499 decision 1).
// - The client queries two IPv4 Session Traversal Utilities for NAT (STUN) responders on
//   127.0.0.1 and one IPv6 responder on ::1. The IPv6 responder reports the client's source,
//   `[::1]:<client port>`, which is one of the host's own addresses, so the IPv6 STUN result shows
//   no NAT and the client (with `ipv6_triangle_test` on) sends the tagged IPv6 `TriangleTest1`.
// - The client sends the IPv6 test over IPv4, so the first relay may be its own IPv6 corner
//   (#642): it sends `TriangleTest3` to the client over IPv6, in a new DTLS session from its
//   dual-stack socket. Otherwise it picks the other relay as the corner, which does the same.
//
// The IPv4 triangle runs beside it through the same relays and decides the IPv4 NAT type alone.
//
// To run: cargo test -p bingle_core --test integration triangle_v6_localnet -- --test-threads=1

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bingle_core::api::bingle_api::{BingleApi, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::registration_group::signing_key;
use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;
use bingle_core::engine::triangle_v6::IPV6_TRIANGLE_TEST3_GRACE;
use bingle_core::engine::{BingleAccessUnsafeForTests, Ipv6Triangle, NatType, NatTypeV6};
use bingle_core::messages::handlers::TRIANGLE_TEST_1_DELAY;
use bingle_core::relay::discovery::relay_infos_from_static_entries;
use bingle_core::stun::{SimpleStunServer, SimpleStunStartOptions};
use serial_test::serial;

use super::send_message_to_id_integration::register_relays;
use crate::setup_localnet;
use crate::util::test_util;
use crate::util::test_util::register_client_on_blockchain;

const CLIENT_HANDLE: &str = "client_v6";

/// Which relays publish an `endpoint6` record.
#[derive(Clone, Copy)]
pub enum RelaysWithIpv6 {
    Both,
    /// Only the first relay: no other relay can be its IPv6 corner, so it must be its own (#642).
    FirstOnly,
}

/// How the IPv6 STUN responder answers the client.
pub enum Ipv6Stun {
    /// [`SimpleStunServer`] on ::1: reports the client's real source address.
    Reflect(SimpleStunServer),
    /// Reports `[::1]:<port of a socket that drops everything>`: the address is the host's own,
    /// but nothing unsolicited sent to it reaches the client, as behind a stateful firewall.
    Firewalled(FirewalledStun),
}

impl Ipv6Stun {
    pub fn local_addr(&self) -> SocketAddr {
        match self {
            Ipv6Stun::Reflect(s) => s.local_addr(),
            Ipv6Stun::Firewalled(s) => s.local_addr,
        }
    }

    pub fn stop(&mut self) {
        match self {
            Ipv6Stun::Reflect(s) => s.stop(),
            Ipv6Stun::Firewalled(s) => s.stop(),
        }
    }
}

/// A STUN responder on ::1 that answers every Binding Request with a fixed mapped address.
pub struct FirewalledStun {
    pub local_addr: SocketAddr,
    /// The address it reports: ::1 at the port of `_sink`, which never reads.
    pub mapped: SocketAddr,
    _sink: UdpSocket,
    running: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FirewalledStun {
    pub fn start() -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let sink = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).expect("bind the sink on ::1");
        let mapped = sink.local_addr().expect("sink address");
        let sock = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).expect("bind the STUN socket on ::1");
        let local_addr = sock.local_addr().expect("STUN address");
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .expect("set read timeout");
        let running = Arc::new(AtomicBool::new(true));
        let running_thread = running.clone();
        let thread = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while running_thread.load(Ordering::SeqCst) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                let request = &buf[..n];
                if n >= 20 && request[..2] == [0x00, 0x01] && request[4..8] == STUN_COOKIE {
                    let _ = sock.send_to(&binding_success(&request[8..20], mapped), from);
                }
            }
        });
        Self {
            local_addr,
            mapped,
            _sink: sink,
            running,
            thread: Some(thread),
        }
    }

    fn stop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FirewalledStun {
    fn drop(&mut self) {
        self.stop();
    }
}

const STUN_COOKIE: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];

/// A STUN Binding Success Response for `transaction_id` carrying only an IPv6
/// XOR-MAPPED-ADDRESS of `mapped` (RFC 8489 section 14.2).
fn binding_success(transaction_id: &[u8], mapped: SocketAddr) -> Vec<u8> {
    let IpAddr::V6(ip) = mapped.ip() else {
        panic!("the firewalled STUN responder reports IPv6 only");
    };
    let mut addr = ip.octets();
    for (b, m) in addr
        .iter_mut()
        .zip(STUN_COOKIE.iter().chain(transaction_id))
    {
        *b ^= *m;
    }
    let mut out = vec![0x01, 0x01, 0x00, 24];
    out.extend_from_slice(&STUN_COOKIE);
    out.extend_from_slice(transaction_id);
    out.extend_from_slice(&[0x00, 0x20, 0x00, 20, 0x00, 0x02]);
    out.extend_from_slice(&(mapped.port() ^ 0x2112).to_be_bytes());
    out.extend_from_slice(&addr);
    out
}

/// Two root relays on loopback, both on-chain, with IPv6 `endpoint6` records as asked.
pub struct Cluster {
    pub relay1: Arc<BingleApiImpl>,
    pub relay2: Arc<BingleApiImpl>,
    pub app_id: u64,
    pub asset_id: u64,
    pub creator: algo_ops::AlgoOps,
    pub cfg: algo_ops::AlgoChainConfig,
}

impl Cluster {
    pub fn stop(&self) {
        self.relay1
            .access_unsafe_for_tests(|r: &mut BingleApiImpl| r.stop());
        self.relay2
            .access_unsafe_for_tests(|r: &mut BingleApiImpl| r.stop());
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs()
}

/// Publish a signed `endpoint6` record of `[::1]:<port of relay_addr>` for the relay account.
fn publish_loopback_endpoint6(
    address: &str,
    passphrase: &str,
    relay_addr: SocketAddr,
    app_id: u64,
    cfg: &algo_ops::AlgoChainConfig,
) -> SocketAddr {
    let ops = test_util::ops_from_mnemonic(address, passphrase, cfg.clone());
    let key = signing_key(passphrase).expect("relay signing key");
    let endpoint6 = SocketAddrV6::new(Ipv6Addr::LOCALHOST, relay_addr.port(), 0, 0);
    let record = SignedRelayEndpoint6::new_signed(endpoint6, now_unix_secs(), app_id, &key)
        .expect("sign the ::1 endpoint6 record");
    AlgoBingle::new(ops, app_id, 0)
        .register_endpoint6(app_id, Some(&record))
        .expect("register_endpoint6");
    SocketAddr::V6(endpoint6)
}

/// Wait until relay discovery (the indexer scan the client and the relays use) returns every
/// relay in `want` with that IPv6 endpoint.
fn wait_for_endpoint6_visible(
    ab: &AlgoBingle,
    app_id: u64,
    want: &[(&str, SocketAddr)],
    timeout: Duration,
) -> bool {
    wait_until(timeout, || {
        let Ok(entries) = ab.list_relay_endpoint_entries_via_indexer_sync(app_id) else {
            return false;
        };
        let relays = relay_infos_from_static_entries(entries);
        want.iter().all(|(id, endpoint6)| {
            relays
                .iter()
                .any(|r| r.id() == *id && r.usable_endpoint6() == Some(*endpoint6))
        })
    })
}

pub fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

pub fn start_cluster(with_ipv6: RelaysWithIpv6) -> Cluster {
    test_util::init_test_logging_with_filter("info,bingle_core::dtls=info");
    test_util::assert_localnet_available();
    let cfg = test_util::localnet_config();
    setup_localnet::ensure_localnet_accounts_funded(
        &cfg,
        &[
            test_util::ADDRESS_SPEND,
            test_util::ADDRESS_RECEIVE,
            test_util::ADDRESS_10MIL,
        ],
    )
    .expect("fund the localnet test accounts; install algokit and start localnet");

    let relay1_addr = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        test_util::find_unused_loopback_port(),
    );
    let relay2_addr = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        test_util::find_unused_loopback_port(),
    );
    let creator = test_util::ops_from_mnemonic(
        test_util::ADDRESS_SPEND,
        test_util::PASSPHRASE_SPEND,
        cfg.clone(),
    );
    let (app_id, asset_id) = test_util::deploy_bingle_app_and_asset(&creator, "BINGLE$", 1_000_000);
    register_relays(app_id, asset_id, relay1_addr, relay2_addr);

    // The relays' IPv6 endpoints: the same port on ::1, which their dual-stack sockets serve.
    let mut want = vec![(
        test_util::ADDRESS_SPEND,
        publish_loopback_endpoint6(
            test_util::ADDRESS_SPEND,
            test_util::PASSPHRASE_SPEND,
            relay1_addr,
            app_id,
            &cfg,
        ),
    )];
    if matches!(with_ipv6, RelaysWithIpv6::Both) {
        want.push((
            test_util::ADDRESS_RECEIVE,
            publish_loopback_endpoint6(
                test_util::ADDRESS_RECEIVE,
                test_util::PASSPHRASE_RECEIVE,
                relay2_addr,
                app_id,
                &cfg,
            ),
        ));
    }
    let ab_creator = AlgoBingle::new(creator.clone(), app_id, 0);
    assert!(
        wait_for_endpoint6_visible(&ab_creator, app_id, &want, Duration::from_secs(60)),
        "relay discovery did not return the ::1 endpoint6 records within 60s"
    );

    let relay1 = test_util::start_root_relay(
        "relay1",
        relay1_addr,
        test_util::PASSPHRASE_SPEND,
        app_id,
        cfg.clone(),
    );
    let relay2 = test_util::start_root_relay(
        "relay2",
        relay2_addr,
        test_util::PASSPHRASE_RECEIVE,
        app_id,
        cfg.clone(),
    );
    Cluster {
        relay1,
        relay2,
        app_id,
        asset_id,
        creator,
        cfg,
    }
}

/// Two IPv4 STUN responders on 127.0.0.1 (a consistent mapping, so the IPv4 triangle runs).
fn start_ipv4_stun() -> (SimpleStunServer, SimpleStunServer) {
    let start = || {
        SimpleStunServer::start(SimpleStunStartOptions {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            attach_to: None,
            broken_nat: false,
        })
        .expect("start an IPv4 STUN responder")
    };
    (start(), start())
}

pub fn start_reflecting_ipv6_stun() -> Ipv6Stun {
    Ipv6Stun::Reflect(
        SimpleStunServer::start(SimpleStunStartOptions {
            bind_addr: SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
            attach_to: None,
            broken_nat: false,
        })
        .expect("start the IPv6 STUN responder on ::1"),
    )
}

/// Register and start the client with the IPv6 triangle test on.
fn start_client(cluster: &Cluster, stun_servers: Vec<SocketAddr>) -> Arc<BingleApiImpl> {
    register_client_on_blockchain(
        test_util::ADDRESS_10MIL,
        test_util::PASSPHRASE_10MIL,
        CLIENT_HANDLE,
        cluster.app_id,
        cluster.asset_id,
        &cluster.creator,
        cluster.cfg.clone(),
    );
    let opts = StartOptions {
        handle: CLIENT_HANDLE.into(),
        algo_passphrase: Some(test_util::PASSPHRASE_10MIL.parse().unwrap()),
        static_ip: None,
        am_relay: false,
        stun_servers: Some(stun_servers),
        algo_provider_config: Some(cluster.cfg.clone()),
        algo_network: None,
        app_id: Some(cluster.app_id),
        asset_id: None,
        log_level: None,
        handle_cache_expiry: None,
        dangerous_debug: false,
        log_mode: bingle_core::util::logging::LogMode::Plain,
        wait_response_timeout: Some(Duration::from_secs(20)),
        advert_ttl: None,
        ip_family: Default::default(),
        stun_hosts: None,
        nat64_prefix: None,
        reject_legacy_advert_dates: false,
        ipv6_triangle_test: true,
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
    };
    let client = BingleApiImpl::new(&opts);
    client
        .access_unsafe_for_tests(|c: &mut BingleApiImpl| c.start(&opts))
        .expect("client start");
    client
}

/// The client's state for both families, read in one go for the assertions and their messages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FamilyResults {
    pub nat_type: Option<NatType>,
    pub ipv6_triangle: Ipv6Triangle,
    pub nat_type_v6: NatTypeV6,
    pub last_public_addr6: Option<SocketAddr>,
    pub ipv6_open_endpoint: Option<SocketAddr>,
}

pub fn family_results(client: &Arc<BingleApiImpl>) -> FamilyResults {
    client.access_unsafe_for_tests(|c: &mut BingleApiImpl| {
        let e = c.engine_for_tests();
        FamilyResults {
            nat_type: c.engine_nat_type_for_tests(),
            ipv6_triangle: e.ipv6_triangle_result(),
            nat_type_v6: e.nat_type_v6(),
            last_public_addr6: e.last_public_addr6(),
            ipv6_open_endpoint: e.ipv6_open_endpoint(),
        }
    })
}

/// The client's own port: the IPv6 mapped address the reflecting responder reports.
pub fn client_port(client: &Arc<BingleApiImpl>) -> u16 {
    client
        .access_unsafe_for_tests(|c: &mut BingleApiImpl| c.engine_mux_for_tests())
        .expect("client mux")
        .local_addr()
        .expect("client mux address")
        .port()
}

/// Wait for the client's IPv4 triangle to make it full cone (a direct endpoint), which happens
/// independently of the IPv6 test.
fn wait_for_ipv4_full_cone(client: &Arc<BingleApiImpl>) {
    assert!(
        test_util::wait_for_registered(client, Duration::from_secs(120)),
        "client did not register (state={:?}, results={:?})",
        client.access_unsafe_for_tests(|c: &mut BingleApiImpl| c.engine_state_for_tests()),
        family_results(client)
    );
    assert!(
        wait_until(Duration::from_secs(30), || family_results(client).nat_type
            == Some(NatType::FullCone)),
        "the IPv4 triangle did not make the client FullCone: {:?}",
        family_results(client)
    );
}

/// How long an IPv6 test can take to be decided: the relay answers `TRIANGLE_TEST_1_DELAY` after
/// test 2, and the client then waits `IPV6_TRIANGLE_TEST3_GRACE` for test 3, plus margin.
pub fn ipv6_decision_window() -> Duration {
    TRIANGLE_TEST_1_DELAY + IPV6_TRIANGLE_TEST3_GRACE + Duration::from_secs(20)
}

fn stop_all(
    cluster: &Cluster,
    client: &Arc<BingleApiImpl>,
    stun: &mut (SimpleStunServer, SimpleStunServer),
    stun6: &mut Ipv6Stun,
) {
    client.access_unsafe_for_tests(|c: &mut BingleApiImpl| c.stop());
    cluster.stop();
    stun.0.stop();
    stun.1.stop();
    stun6.stop();
}

/// An IPv6 relay and corner reach the client at `[::1]:<port>`: the IPv6 triangle succeeds and
/// IPv6 is `Open` at that address, while IPv4 gets its own result (FullCone) from its own test.
#[ntest::timeout(300_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_on_loopback_succeeds_beside_the_ipv4_result() {
    let cluster = start_cluster(RelaysWithIpv6::Both);
    let mut stun = start_ipv4_stun();
    let mut stun6 = start_reflecting_ipv6_stun();
    let client = start_client(
        &cluster,
        vec![stun.0.local_addr(), stun.1.local_addr(), stun6.local_addr()],
    );

    wait_for_ipv4_full_cone(&client);
    assert!(
        wait_until(ipv6_decision_window(), || family_results(&client)
            .ipv6_triangle
            != Ipv6Triangle::Untested),
        "the IPv6 triangle was not decided: {:?}",
        family_results(&client)
    );

    let expected6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), client_port(&client));
    let got = family_results(&client);
    tracing::info!("[Test] per-family results: {:?}", got);
    assert_eq!(
        got,
        FamilyResults {
            nat_type: Some(NatType::FullCone),
            ipv6_triangle: Ipv6Triangle::Succeeded,
            nat_type_v6: NatTypeV6::Open,
            last_public_addr6: Some(expected6),
            ipv6_open_endpoint: Some(expected6),
        }
    );

    stop_all(&cluster, &client, &mut stun, &mut stun6);
}

/// The client's IPv6 address is its own but unsolicited traffic to it is dropped: the corner's
/// test 3 never arrives, so the IPv6 triangle fails and IPv6 is `OpenFirewalled` with no
/// `endpoint6`, while IPv4 is still FullCone.
#[ntest::timeout(300_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_on_loopback_fails_when_the_corner_cannot_reach_the_client() {
    let cluster = start_cluster(RelaysWithIpv6::Both);
    let mut stun = start_ipv4_stun();
    let firewalled = FirewalledStun::start();
    let mapped = firewalled.mapped;
    let mut stun6 = Ipv6Stun::Firewalled(firewalled);
    let client = start_client(
        &cluster,
        vec![stun.0.local_addr(), stun.1.local_addr(), stun6.local_addr()],
    );

    wait_for_ipv4_full_cone(&client);
    assert!(
        wait_until(ipv6_decision_window(), || family_results(&client)
            .ipv6_triangle
            != Ipv6Triangle::Untested),
        "the IPv6 triangle was not decided: {:?}",
        family_results(&client)
    );

    let got = family_results(&client);
    tracing::info!("[Test] per-family results: {:?}", got);
    assert_eq!(
        got,
        FamilyResults {
            nat_type: Some(NatType::FullCone),
            ipv6_triangle: Ipv6Triangle::Failed,
            nat_type_v6: NatTypeV6::OpenFirewalled,
            last_public_addr6: Some(mapped),
            ipv6_open_endpoint: None,
        }
    );

    stop_all(&cluster, &client, &mut stun, &mut stun6);
}

/// Only one relay advertises IPv6, so no other relay can be its IPv6 corner (#642). The client
/// sends the IPv6 test over IPv4, so it has never sent to that relay's IPv6 address, and the relay
/// answers as its own corner: the IPv6 triangle succeeds with a single IPv6 relay. Before #642 the
/// relay answered `noCornerNode` and the result stayed `Untested`.
///
/// The client tests through relay1: relays are ranked by id (relay1's sorts first) and the client
/// account's first address byte picks the first. A client testing through relay2, which has no
/// `endpoint6`, would never send an IPv6 test (see tests/engine/triangle_v6.rs).
#[ntest::timeout(300_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_on_loopback_succeeds_with_one_ipv6_relay_as_its_own_corner() {
    let cluster = start_cluster(RelaysWithIpv6::FirstOnly);
    let mut stun = start_ipv4_stun();
    let mut stun6 = start_reflecting_ipv6_stun();
    let client = start_client(
        &cluster,
        vec![stun.0.local_addr(), stun.1.local_addr(), stun6.local_addr()],
    );

    wait_for_ipv4_full_cone(&client);
    assert!(
        wait_until(ipv6_decision_window(), || family_results(&client)
            .ipv6_triangle
            != Ipv6Triangle::Untested),
        "the IPv6 triangle was not decided: {:?}",
        family_results(&client)
    );

    let expected6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), client_port(&client));
    let got = family_results(&client);
    tracing::info!("[Test] per-family results: {:?}", got);
    assert_eq!(
        got,
        FamilyResults {
            nat_type: Some(NatType::FullCone),
            ipv6_triangle: Ipv6Triangle::Succeeded,
            nat_type_v6: NatTypeV6::Open,
            last_public_addr6: Some(expected6),
            ipv6_open_endpoint: Some(expected6),
        }
    );

    stop_all(&cluster, &client, &mut stun, &mut stun6);
}
