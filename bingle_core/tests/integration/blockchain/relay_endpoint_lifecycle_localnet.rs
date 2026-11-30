// Localnet integration test for a static relay's endpoint lifecycle (issue #500, slice 3): start
// writes the IPv4 and IPv6 static endpoint records in one atomic group, a start without an IPv6
// address clears a stale IPv6 record, and shutdown clears only the records that are still ours.

use std::net::{Ipv6Addr, SocketAddrV6};

use algo_ops::AlgoChainConfig;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::registration_group::signing_key;
use bingle_core::blockchain::relay_endpoint_lifecycle::{
    Endpoint6Write, OnChainEndpoints, RegisteredEndpoints, RelayEndpointsAtStart,
    clear_at_shutdown, register_at_start,
};
use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;

use crate::setup_localnet;
use crate::util::test_util;

use test_util::{
    ADDRESS_RECEIVE, ADDRESS_SPEND, PASSPHRASE_RECEIVE, PASSPHRASE_SPEND, localnet_config,
    ops_from_mnemonic,
};

const IPV4: &str = "203.0.113.7:12121";

fn ipv6() -> Ipv6Addr {
    Ipv6Addr::new(0x2600, 0x1f18, 0, 0, 0, 0, 0, 7)
}

/// A fresh app with the relay account opted in and allowed a static endpoint. Returns the relay's
/// `AlgoBingle` and the app id.
fn setup() -> (AlgoBingle, u64) {
    test_util::init_test_logging();
    test_util::assert_localnet_available();
    let cfg: AlgoChainConfig = localnet_config();
    setup_localnet::ensure_localnet_accounts_funded(&cfg, &[ADDRESS_SPEND, ADDRESS_RECEIVE])
        .expect(
            "Failed to ensure localnet test accounts funded; install algokit and start localnet",
        );
    let creator = ops_from_mnemonic(ADDRESS_SPEND, PASSPHRASE_SPEND, cfg.clone());
    let relay = ops_from_mnemonic(ADDRESS_RECEIVE, PASSPHRASE_RECEIVE, cfg);
    let app_id = test_util::deploy_bingle_app(&creator);
    relay.opt_in_app(app_id).expect("relay opt-in app");
    AlgoBingle::new(creator, app_id, 0)
        .set_allow_static(app_id, ADDRESS_RECEIVE, true)
        .expect("set_allow_static");
    (AlgoBingle::new(relay, app_id, 0), app_id)
}

fn start(
    relay: &AlgoBingle,
    app_id: u64,
    static_ip6: Option<Ipv6Addr>,
    unix_secs: u64,
) -> RegisteredEndpoints {
    let key = signing_key(PASSPHRASE_RECEIVE).expect("relay signing key");
    register_at_start(
        relay,
        &RelayEndpointsAtStart {
            app_id,
            address: ADDRESS_RECEIVE,
            signing_key: &key,
            static_ip: IPV4.parse().unwrap(),
            static_ip6,
            am_relay: true,
            unix_secs,
        },
    )
}

fn on_chain(relay: &AlgoBingle, app_id: u64) -> OnChainEndpoints {
    relay
        .relay_endpoints(app_id, ADDRESS_RECEIVE)
        .expect("read relay endpoints")
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_registers_both_records_and_shutdown_clears_them() {
    let (relay, app_id) = setup();

    let registered = start(&relay, app_id, Some(ipv6()), 1_764_460_800);
    let ipv6_record = registered.ipv6.expect("IPv6 record registered");
    assert_eq!(
        ipv6_record.endpoint,
        SocketAddrV6::new(ipv6(), 12121, 0, 0),
        "the IPv6 record shares the --static-ip port"
    );
    let ipv4_record = registered.ipv4.clone().expect("IPv4 record registered");
    assert!(ipv4_record.contains(IPV4), "{ipv4_record}");
    assert_eq!(
        on_chain(&relay, app_id),
        OnChainEndpoints {
            ipv4: Some(ipv4_record),
            ipv6: Some(ipv6_record),
        }
    );

    clear_at_shutdown(&relay, app_id, Some(ADDRESS_RECEIVE), &registered);
    assert_eq!(on_chain(&relay, app_id), OnChainEndpoints::default());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_writes_both_records_atomically() {
    let (relay, app_id) = setup();

    // An IPv4 record too long for the contract to store fails its leg; the IPv6 leg alone would
    // succeed, but the group is rejected as a whole, so neither record is written.
    let key = signing_key(PASSPHRASE_RECEIVE).expect("relay signing key");
    let record = SignedRelayEndpoint6::new_signed(
        SocketAddrV6::new(ipv6(), 12121, 0, 0),
        1_764_460_800,
        app_id,
        &key,
    )
    .expect("sign record");
    let too_long = "x".repeat(250);
    let refused =
        relay.write_relay_endpoints(app_id, Some(&too_long), &Endpoint6Write::Set(record));
    let err = format!("{:#}", refused.expect_err("the group should be rejected"));
    assert!(
        err.contains("transaction group"),
        "rejected by the network, not before sending: {err}"
    );
    assert_eq!(on_chain(&relay, app_id), OnChainEndpoints::default());

    // The same IPv6 leg in a group with a valid IPv4 leg is written.
    relay
        .write_relay_endpoints(app_id, Some("ipv4-csv"), &Endpoint6Write::Set(record))
        .expect("group with a valid IPv4 record");
    assert_eq!(
        on_chain(&relay, app_id),
        OnChainEndpoints {
            ipv4: Some("ipv4-csv".to_string()),
            ipv6: Some(record),
        }
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_without_static_ip6_clears_a_stale_ipv6_record() {
    let (relay, app_id) = setup();

    // A previous run published an IPv6 record and did not clear it (for example, it was killed).
    let previous = start(&relay, app_id, Some(ipv6()), 1_764_460_800);
    assert!(on_chain(&relay, app_id).ipv6.is_some());

    let registered = start(&relay, app_id, None, 1_764_460_900);
    assert_eq!(registered.ipv6, None);
    let now = on_chain(&relay, app_id);
    assert_eq!(now.ipv6, None, "the stale IPv6 record is cleared");
    assert_eq!(now.ipv4, registered.ipv4, "the new IPv4 record is written");
    assert_ne!(now.ipv4, previous.ipv4);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_clears_only_records_that_are_still_ours() {
    let (relay, app_id) = setup();

    // The old task registers, then a replacement task under the same account registers newer
    // records before the old task shuts down (the redeploy race).
    let old_task = start(&relay, app_id, Some(ipv6()), 1_764_460_800);
    let new_task = start(&relay, app_id, Some(ipv6()), 1_764_460_900);
    let newer = on_chain(&relay, app_id);
    assert_eq!(newer.ipv4, new_task.ipv4);
    assert_eq!(newer.ipv6, new_task.ipv6);

    // The old task's shutdown leaves the replacement's records alone.
    clear_at_shutdown(&relay, app_id, Some(ADDRESS_RECEIVE), &old_task);
    assert_eq!(on_chain(&relay, app_id), newer);

    // The replacement's own shutdown clears both.
    clear_at_shutdown(&relay, app_id, Some(ADDRESS_RECEIVE), &new_task);
    assert_eq!(on_chain(&relay, app_id), OnChainEndpoints::default());

    // A start that did not publish IPv6 leaves an IPv6 record it never wrote at shutdown.
    let other = SignedRelayEndpoint6::new_signed(
        SocketAddrV6::new(ipv6(), 12121, 0, 0),
        1_764_461_000,
        app_id,
        &signing_key(PASSPHRASE_RECEIVE).expect("relay signing key"),
    )
    .expect("sign record");
    let ipv4_only = start(&relay, app_id, None, 1_764_461_100);
    relay
        .register_endpoint6(app_id, Some(&other))
        .expect("another writer's IPv6 record");
    clear_at_shutdown(&relay, app_id, Some(ADDRESS_RECEIVE), &ipv4_only);
    let after = on_chain(&relay, app_id);
    assert_eq!(after.ipv4, None, "our IPv4 record is cleared");
    assert_eq!(
        after.ipv6,
        Some(other),
        "an IPv6 record we did not write stays"
    );
}
