// Localnet integration test for register_endpoint6 (issue #500): a static-allowed relay account
// publishes its signed IPv6 endpoint record into rsvd_l_b0, reads it back and verifies it, and clears
// it; the IPv4 record is untouched; revoking allow_static deletes it; an account without the static
// bit has its write refused. Reads go straight to algod local state (no indexer).

use std::net::{Ipv6Addr, SocketAddrV6};
use std::thread;
use std::time::{Duration, Instant};

use algo_ops::AlgoChainConfig;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::registration_group::signing_key;
use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;

use crate::setup_localnet;
use crate::util::test_util;

use test_util::{
    ADDRESS_RECEIVE, ADDRESS_SPEND, PASSPHRASE_RECEIVE, PASSPHRASE_SPEND, localnet_config,
    ops_from_mnemonic,
};

/// Poll the on-chain record until it matches `want`, up to ~10s.
fn wait_for_endpoint6(
    ab: &AlgoBingle,
    app_id: u64,
    address: &str,
    want: Option<SignedRelayEndpoint6>,
) -> Option<SignedRelayEndpoint6> {
    let start = Instant::now();
    loop {
        let got = ab.get_endpoint6(app_id, address).expect("get_endpoint6");
        if got == want || start.elapsed() > Duration::from_secs(10) {
            return got;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn static_relay_publishes_verifies_and_clears_its_ipv6_endpoint() {
    test_util::init_test_logging();
    test_util::assert_localnet_available();
    let cfg: AlgoChainConfig = localnet_config();

    setup_localnet::ensure_localnet_accounts_funded(&cfg, &[ADDRESS_SPEND, ADDRESS_RECEIVE])
        .expect(
            "Failed to ensure localnet test accounts funded; install algokit and start localnet",
        );

    // Creator (== initial admin) deploys; the relay account opts in for local state.
    let creator = ops_from_mnemonic(ADDRESS_SPEND, PASSPHRASE_SPEND, cfg.clone());
    let relay = ops_from_mnemonic(ADDRESS_RECEIVE, PASSPHRASE_RECEIVE, cfg.clone());
    let app_id = test_util::deploy_bingle_app(&creator);
    relay.opt_in_app(app_id).expect("relay opt-in app");

    let ab_admin = AlgoBingle::new(creator.clone(), app_id, 0);
    let ab_relay = AlgoBingle::new(relay.clone(), app_id, 0);

    let key = signing_key(PASSPHRASE_RECEIVE).expect("relay signing key");
    let endpoint = SocketAddrV6::new(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1), 12121, 0, 0);
    let record = SignedRelayEndpoint6::new_signed(endpoint, 1_764_460_800, app_id, &key)
        .expect("sign record");

    // Not yet static-allowed: the write must be refused on-chain.
    let refused = ab_relay.register_endpoint6(app_id, Some(&record));
    assert!(
        refused.is_err(),
        "an account without the allow_static bit must not be able to publish: {refused:?}"
    );
    assert_eq!(
        ab_admin
            .get_endpoint6(app_id, ADDRESS_RECEIVE)
            .expect("read after refused write"),
        None
    );

    // Grant static, then the relay publishes its IPv4 CSV and its IPv6 record.
    ab_admin
        .set_allow_static(app_id, ADDRESS_RECEIVE, true)
        .expect("set_allow_static");
    let ipv4_record = "203.0.113.7:12121,T,,,2026-11-30T00:00:00Z,c2ln";
    ab_relay
        .register_endpoint(app_id, ipv4_record)
        .expect("register_endpoint");
    ab_relay
        .register_endpoint6(app_id, Some(&record))
        .expect("register_endpoint6");

    let got = wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, Some(record));
    assert_eq!(
        got,
        Some(record),
        "published record should read back and verify"
    );

    // A record signed for another app id is stored by the contract but not accepted by readers.
    let other_app = SignedRelayEndpoint6::new_signed(endpoint, 1_764_460_801, app_id + 1, &key)
        .expect("sign other-app record");
    ab_relay
        .register_endpoint6(app_id, Some(&other_app))
        .expect("register_endpoint6 for another app");
    let ignored = wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, None);
    assert_eq!(
        ignored, None,
        "a record signed for another app must not verify"
    );

    // Clearing (None) removes the key and leaves the IPv4 record.
    ab_relay
        .register_endpoint6(app_id, Some(&record))
        .expect("register_endpoint6 again");
    wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, Some(record));
    ab_relay
        .register_endpoint6(app_id, None)
        .expect("clear endpoint6");
    assert_eq!(
        wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, None),
        None,
        "record should be gone after a clear"
    );
    assert_eq!(
        ab_admin
            .get_static_endpoint(app_id, ADDRESS_RECEIVE)
            .expect("get_static_endpoint")
            .as_deref(),
        Some(ipv4_record),
        "clearing the IPv6 record must leave the IPv4 record"
    );

    // Revoking allow_static deletes the IPv6 record along with the IPv4 one.
    ab_relay
        .register_endpoint6(app_id, Some(&record))
        .expect("register_endpoint6 before revoke");
    wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, Some(record));
    ab_admin
        .set_allow_static(app_id, ADDRESS_RECEIVE, false)
        .expect("revoke allow_static");
    assert_eq!(
        wait_for_endpoint6(&ab_admin, app_id, ADDRESS_RECEIVE, None),
        None,
        "revoking allow_static must delete the IPv6 record"
    );
    assert_eq!(
        ab_admin
            .get_static_endpoint(app_id, ADDRESS_RECEIVE)
            .expect("get_static_endpoint after revoke"),
        None
    );
}
