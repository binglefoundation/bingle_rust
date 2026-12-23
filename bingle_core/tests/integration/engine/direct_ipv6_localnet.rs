// Localnet end-to-end tests for direct IPv6 between peers (issue #501, slice 4).
//
// Two root relays and two clients, all on loopback. Both relays publish an `endpoint6` of
// `[::1]:<port>`, so they can run the IPv6 triangle test. Each client's IPv4 STUN responders
// disagree (a symmetric NAT), so over IPv4 a client is reachable only through a relay. Over IPv6 a
// client is either:
// - `Open`: its IPv6 STUN responder reflects its real `[::1]:<port>`, the triangle test passes,
//   and it publishes that as `endpoint6` (the loopback test override lets a `::1` client do so);
// - firewalled: its IPv6 STUN responder reports a port that drops everything, so the triangle
//   test fails, IPv6 is `OpenFirewalled` and there is no `endpoint6`.
//
// A sender that can send over IPv6 tries the receiver's `endpoint6` first, then its relay. A
// relayed delivery allocates a channel on a relay; a direct one doesn't, which is how the tests
// tell the two apart.
//
// To run: cargo test -p bingle_core --test integration direct_ipv6_localnet -- --test-threads=1

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleApi, NetworkEndpoint, OnMessageHandler, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::engine::{BingleAccessUnsafeForTests, Ipv6Triangle, NatTypeV6};
use bingle_core::stun::{SimpleStunServer, SimpleStunStartOptions};
use serde_json::json;
use serial_test::serial;

use super::triangle_v6_localnet::{
    Cluster, FirewalledStun, Ipv6Stun, RelaysWithIpv6, client_port, family_results,
    ipv6_decision_window, start_cluster, start_reflecting_ipv6_stun, wait_until,
};
use crate::setup_localnet;
use crate::util::test_util;
use crate::util::test_util::register_client_on_blockchain;

/// How a client's IPv6 looks to the network.
#[derive(Clone, Copy, Debug, PartialEq)]
enum V6 {
    /// Reachable unsolicited: publishes `endpoint6`.
    Open,
    /// Behind a stateful firewall: can send, but publishes no `endpoint6`.
    Firewalled,
}

/// A started client, its IPv6 STUN responder and whether a message reached it.
struct Client {
    api: Arc<BingleApiImpl>,
    stun6: Ipv6Stun,
    /// The text of every message that reached this client.
    received: Arc<Mutex<Vec<String>>>,
}

impl Client {
    fn id(&self) -> String {
        self.api
            .access_unsafe_for_tests(|c: &mut BingleApiImpl| c.get_my_id())
            .expect("client id")
    }
}

/// Two IPv4 STUN responders on 127.0.0.1 that report different mappings: a symmetric NAT, so the
/// clients register through a relay.
fn start_symmetric_ipv4_stun() -> (SimpleStunServer, SimpleStunServer) {
    let start = || {
        SimpleStunServer::start(SimpleStunStartOptions {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            attach_to: None,
            broken_nat: true,
        })
        .expect("start an IPv4 STUN responder")
    };
    (start(), start())
}

fn start_client(
    cluster: &Cluster,
    handle: &str,
    (address, passphrase): (&str, &str),
    v6: V6,
    stun4: &(SimpleStunServer, SimpleStunServer),
) -> Client {
    register_client_on_blockchain(
        address,
        passphrase,
        handle,
        cluster.app_id,
        cluster.asset_id,
        &cluster.creator,
        cluster.cfg.clone(),
    );
    let stun6 = match v6 {
        V6::Open => start_reflecting_ipv6_stun(),
        V6::Firewalled => Ipv6Stun::Firewalled(FirewalledStun::start()),
    };
    let opts = StartOptions {
        handle: handle.into(),
        algo_passphrase: Some(passphrase.parse().unwrap()),
        static_ip: None,
        am_relay: false,
        stun_servers: Some(vec![
            stun4.0.local_addr(),
            stun4.1.local_addr(),
            stun6.local_addr(),
        ]),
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
    let api = BingleApiImpl::new(&opts);
    // A `::1` endpoint6 may be published, and a peer's connected to.
    api.engine_for_tests()
        .set_allow_loopback_endpoint6_for_tests(true);
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    let on_message: Arc<OnMessageHandler> = Arc::new(move |_sender, _handle, message| {
        let text = message
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string();
        tracing::info!("[Test] received {} bytes of text", text.len());
        if let Ok(mut r) = sink.lock() {
            r.push(text);
        }
    });
    api.access_unsafe_for_tests(|c: &mut BingleApiImpl| c.set_on_message(Some(on_message)));
    api.access_unsafe_for_tests(|c: &mut BingleApiImpl| c.start(&opts))
        .expect("client start");
    Client {
        api,
        stun6,
        received,
    }
}

/// Wait until the client is registered and its IPv6 triangle test is decided as `v6` means.
fn wait_for_ipv6_result(client: &Client, v6: V6) {
    assert!(
        test_util::wait_for_registered(&client.api, Duration::from_secs(120)),
        "client did not register: {:?}",
        family_results(&client.api)
    );
    let want = match v6 {
        V6::Open => Ipv6Triangle::Succeeded,
        V6::Firewalled => Ipv6Triangle::Failed,
    };
    assert!(
        wait_until(ipv6_decision_window(), || family_results(&client.api)
            .ipv6_triangle
            == want),
        "the IPv6 triangle did not reach {:?}: {:?}",
        want,
        family_results(&client.api)
    );
    let got = family_results(&client.api);
    match v6 {
        V6::Open => {
            let own = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), client_port(&client.api));
            assert_eq!(got.nat_type_v6, NatTypeV6::Open, "{got:?}");
            assert_eq!(got.ipv6_open_endpoint, Some(own), "{got:?}");
        }
        V6::Firewalled => {
            assert_eq!(got.nat_type_v6, NatTypeV6::OpenFirewalled, "{got:?}");
            assert_eq!(got.ipv6_open_endpoint, None, "{got:?}");
        }
    }
}

/// `from`'s candidates for reaching `to`, once they match `done` (the advert re-publish carrying
/// `endpoint6` happens in the background).
fn wait_for_candidates(
    from: &Client,
    to: &Client,
    done: impl Fn(&[NetworkEndpoint]) -> bool,
) -> Vec<NetworkEndpoint> {
    let to_id = to.id();
    let lookup = || {
        from.api
            .engine_for_tests()
            .ddb_client()
            .lookup_candidates(&to_id)
            .unwrap_or_default()
    };
    wait_until(Duration::from_secs(60), || done(&lookup()));
    lookup()
}

fn relay_channels(cluster: &Cluster) -> usize {
    [&cluster.relay1, &cluster.relay2]
        .iter()
        .map(|r| {
            r.engine_turn_relay_handler_for_tests()
                .channel_count_for_tests()
        })
        .sum()
}

fn received(client: &Client) -> Vec<String> {
    client
        .received
        .lock()
        .map(|r| r.clone())
        .unwrap_or_default()
}

/// Send from `from` to `to` and wait for it to arrive.
fn send_and_wait(from: &Client, to: &Client) {
    send_text_and_wait(from, to, "hello over IPv6");
}

/// Send `text` from `from` to `to` and wait for it to arrive.
fn send_text_and_wait(from: &Client, to: &Client, text: &str) {
    let to_id = to.id();
    let before = received(to).len();
    let sent = from
        .api
        .access_unsafe_for_tests(|c: &mut BingleApiImpl| {
            c.send_message_to_id(&to_id, json!({ "text": text }), None)
        })
        .expect("send_message_to_id");
    assert!(sent, "send_message_to_id returned false");
    assert!(
        wait_until(Duration::from_secs(60), || received(to).len() > before),
        "the message did not arrive"
    );
}

/// The direct IPv6 path `from` remembers for `to`, if any.
fn remembered_path(from: &Client, to: &Client) -> Option<bool> {
    from.api.engine_for_tests().direct_ipv6_worked(&to.id())
}

struct Topology {
    cluster: Cluster,
    stun4: (SimpleStunServer, SimpleStunServer),
    sender: Client,
    receiver: Client,
}

impl Topology {
    fn start(sender: V6, receiver: V6) -> Self {
        let cluster = start_cluster(RelaysWithIpv6::Both);
        setup_localnet::ensure_localnet_accounts_funded(
            &cluster.cfg,
            &[test_util::ADDRESS_CLIENT_B],
        )
        .expect("fund the second client account");
        let stun4 = start_symmetric_ipv4_stun();
        let sender_client = start_client(
            &cluster,
            "sender_v6",
            (test_util::ADDRESS_10MIL, test_util::PASSPHRASE_10MIL),
            sender,
            &stun4,
        );
        let receiver_client = start_client(
            &cluster,
            "receiver_v6",
            (test_util::ADDRESS_CLIENT_B, test_util::PASSPHRASE_CLIENT_B),
            receiver,
            &stun4,
        );
        wait_for_ipv6_result(&sender_client, sender);
        wait_for_ipv6_result(&receiver_client, receiver);
        Self {
            cluster,
            stun4,
            sender: sender_client,
            receiver: receiver_client,
        }
    }

    fn stop(mut self) {
        for c in [&mut self.sender, &mut self.receiver] {
            c.api
                .access_unsafe_for_tests(|a: &mut BingleApiImpl| a.stop());
            c.stun6.stop();
        }
        self.cluster.stop();
        self.stun4.0.stop();
        self.stun4.1.stop();
    }
}

/// Both peers are `Open`: the sender reaches the receiver at its `endpoint6`, with no relay
/// channel, and remembers that the direct path worked.
#[ntest::timeout(400_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn two_open_ipv6_peers_connect_directly() {
    let t = Topology::start(V6::Open, V6::Open);
    let receiver6 = family_results(&t.receiver.api)
        .ipv6_open_endpoint
        .expect("receiver endpoint6");
    let candidates = wait_for_candidates(&t.sender, &t.receiver, |c| c.len() == 2);
    assert_eq!(
        candidates.first(),
        Some(&NetworkEndpoint::new_direct(receiver6))
    );
    assert!(candidates[1].is_relay(), "then the relay: {candidates:?}");

    let channels = relay_channels(&t.cluster);
    send_and_wait(&t.sender, &t.receiver);
    assert_eq!(relay_channels(&t.cluster), channels, "no relayed channel");
    assert_eq!(remembered_path(&t.sender, &t.receiver), Some(true));

    t.stop();
}

/// Only the sender is firewalled. It can still open a connection to the `Open` receiver's
/// `endpoint6` (a stateful firewall lets the replies back in), so the message goes directly.
#[ntest::timeout(400_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_firewalled_sender_reaches_an_open_receiver_directly() {
    let t = Topology::start(V6::Firewalled, V6::Open);
    let receiver6 = family_results(&t.receiver.api)
        .ipv6_open_endpoint
        .expect("receiver endpoint6");
    let candidates = wait_for_candidates(&t.sender, &t.receiver, |c| c.len() == 2);
    assert_eq!(
        candidates.first(),
        Some(&NetworkEndpoint::new_direct(receiver6))
    );
    // The firewalled sender publishes no endpoint6, so only its relay reaches it.
    let back = wait_for_candidates(&t.receiver, &t.sender, |c| !c.is_empty());
    assert!(
        back.len() == 1 && back[0].is_relay(),
        "the sender is reachable only through its relay: {back:?}"
    );

    let channels = relay_channels(&t.cluster);
    send_and_wait(&t.sender, &t.receiver);
    assert_eq!(relay_channels(&t.cluster), channels, "no relayed channel");
    assert_eq!(remembered_path(&t.sender, &t.receiver), Some(true));

    t.stop();
}

/// The receiver is firewalled, so it publishes no `endpoint6`: the sender has only the relay and
/// the message goes through it.
#[ntest::timeout(400_000)]
#[serial(send_message_to_id)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_firewalled_receiver_is_reached_through_its_relay() {
    let t = Topology::start(V6::Open, V6::Firewalled);
    let candidates = wait_for_candidates(&t.sender, &t.receiver, |c| !c.is_empty());
    assert!(
        candidates.len() == 1 && candidates[0].is_relay(),
        "only the relay: {candidates:?}"
    );

    let channels = relay_channels(&t.cluster);
    send_and_wait(&t.sender, &t.receiver);
    assert!(
        relay_channels(&t.cluster) > channels,
        "the message went through a relay channel"
    );
    assert_eq!(
        remembered_path(&t.sender, &t.receiver),
        None,
        "no direct attempt"
    );

    // Issue #518: a block bigger than one packet crosses the relay as DATA_FRAG in TURN
    // ChannelData, and arrives once.
    let long = "x".repeat(4 * bingle_core::packet_transport::FRPT_MTU);
    send_text_and_wait(&t.sender, &t.receiver, &long);
    std::thread::sleep(Duration::from_secs(2));
    let got = received(&t.receiver);
    assert_eq!(got.len(), 2, "each message delivered once");
    assert_eq!(got[1], long, "the long message arrived intact");

    t.stop();
}
