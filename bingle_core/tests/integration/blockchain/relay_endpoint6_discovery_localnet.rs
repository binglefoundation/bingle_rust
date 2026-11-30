// Localnet integration test for relay discovery with an IPv6 static endpoint (issue #500, AC2): a
// relay account publishes its IPv4 CSV record and its signed IPv6 record, and the indexer scan that
// client discovery uses returns the relay with both addresses. Needs the localnet indexer.

use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::thread;
use std::time::{Duration, Instant};

use algo_ops::AlgoChainConfig;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::registration_group::signing_key;
use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;
use bingle_core::relay::discovery::relay_infos_from_static_entries;
use bingle_core::relay::relay_finder::RelayInfo;

use crate::setup_localnet;
use crate::util::test_util;

use test_util::{
    ADDRESS_RECEIVE, ADDRESS_SPEND, PASSPHRASE_RECEIVE, PASSPHRASE_SPEND, localnet_config,
    ops_from_mnemonic,
};

/// Poll the discovery scan until the relay at `address` shows up with `want` as its IPv6 endpoint,
/// up to ~60s (the indexer trails algod).
fn wait_for_relay(
    ab: &AlgoBingle,
    app_id: u64,
    address: &str,
    want: Option<SocketAddr>,
) -> Option<RelayInfo> {
    let start = Instant::now();
    loop {
        let relay = ab
            .list_relay_endpoint_entries_via_indexer_sync(app_id)
            .ok()
            .map(relay_infos_from_static_entries)
            .and_then(|relays| relays.into_iter().find(|relay| relay.id() == address));
        let done = relay.as_ref().is_some_and(|relay| relay.endpoint6 == want);
        if done || start.elapsed() > Duration::from_secs(60) {
            return relay;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn discovery_returns_both_addresses_of_a_relay_with_an_ipv6_record() {
    test_util::init_test_logging();
    test_util::assert_localnet_available();
    let cfg: AlgoChainConfig = localnet_config();

    setup_localnet::ensure_localnet_accounts_funded(&cfg, &[ADDRESS_SPEND, ADDRESS_RECEIVE])
        .expect(
            "Failed to ensure localnet test accounts funded; install algokit and start localnet",
        );

    // Creator (== initial admin) deploys; the relay account opts in and is made a static relay.
    let creator = ops_from_mnemonic(ADDRESS_SPEND, PASSPHRASE_SPEND, cfg.clone());
    let relay = ops_from_mnemonic(ADDRESS_RECEIVE, PASSPHRASE_RECEIVE, cfg.clone());
    let app_id = test_util::deploy_bingle_app(&creator);
    relay.opt_in_app(app_id).expect("relay opt-in app");

    let ab_admin = AlgoBingle::new(creator.clone(), app_id, 0);
    let ab_relay = AlgoBingle::new(relay.clone(), app_id, 0);
    ab_admin
        .set_allow_static(app_id, ADDRESS_RECEIVE, true)
        .expect("set_allow_static");
    ab_admin
        .set_allow_relay(app_id, ADDRESS_RECEIVE, true)
        .expect("set_allow_relay");

    let ipv4_record = "203.0.113.7:12121,T,,,2026-11-30T00:00:00Z,c2ln";
    ab_relay
        .register_endpoint(app_id, ipv4_record)
        .expect("register_endpoint");

    // IPv4 only first: discovered, with no IPv6 endpoint.
    let ipv4_only = wait_for_relay(&ab_admin, app_id, ADDRESS_RECEIVE, None)
        .expect("relay discovered over IPv4");
    assert_eq!(ipv4_only.endpoint6, None);

    // Publish the IPv6 record: discovery now returns both addresses.
    let key = signing_key(PASSPHRASE_RECEIVE).expect("relay signing key");
    let endpoint6 = SocketAddrV6::new(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7), 12121, 0, 0);
    let record = SignedRelayEndpoint6::new_signed(endpoint6, 1_764_460_800, app_id, &key)
        .expect("sign record");
    ab_relay
        .register_endpoint6(app_id, Some(&record))
        .expect("register_endpoint6");

    let both = wait_for_relay(
        &ab_admin,
        app_id,
        ADDRESS_RECEIVE,
        Some(SocketAddr::V6(endpoint6)),
    )
    .expect("relay still discovered");
    assert_eq!(
        both.address(),
        "203.0.113.7:12121".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(both.endpoint6, Some(SocketAddr::V6(endpoint6)));
    assert_eq!(both.usable_endpoint6(), Some(SocketAddr::V6(endpoint6)));

    // A record signed for another app is stored by the contract but dropped by discovery, and the
    // relay is still discovered over IPv4.
    let other_app = SignedRelayEndpoint6::new_signed(endpoint6, 1_764_460_801, app_id + 1, &key)
        .expect("sign other-app record");
    ab_relay
        .register_endpoint6(app_id, Some(&other_app))
        .expect("register_endpoint6 for another app");
    let dropped = wait_for_relay(&ab_admin, app_id, ADDRESS_RECEIVE, None)
        .expect("relay still discovered over IPv4");
    assert_eq!(dropped.endpoint6, None);
}
