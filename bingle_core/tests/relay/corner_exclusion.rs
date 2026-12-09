//! Triangle-test corner exclusion (issue #347): a corner candidate sharing an IP the client has
//! sent to is skipped on any port, except between loopback endpoints (localnet), where the port
//! tells nodes apart. IPv6 compares the /64 prefix (issue #499).

use std::net::SocketAddr;

use crate::util::test_util::signed_root_relay;
use bingle_core::ddb::InetSocketAddress;
use bingle_core::relay::corner_exclusion::{is_excluded_corner, is_excluded_relay, self_corner};
use bingle_core::relay::relay_finder::{RelayFinderTrait, RelayInfo, RelayInfoCache};

fn sa(text: &str) -> SocketAddr {
    text.parse().expect("socket address")
}

fn relay_with_endpoint6(id: &str, endpoint: &str, endpoint6: &str) -> RelayInfo {
    let mut relay = signed_root_relay(id, sa(endpoint));
    relay.advert_record = relay
        .advert_record
        .with_endpoint6(Some(InetSocketAddress::from(sa(endpoint6))));
    relay
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn public_candidate_on_a_seen_ip_is_excluded_on_any_port() {
    let seen = [sa("203.0.113.5:9000")];
    assert!(is_excluded_corner(sa("203.0.113.5:9000"), &seen));
    assert!(
        is_excluded_corner(sa("203.0.113.5:9001"), &seen),
        "an address-restricted NAT admits any port from a seen IP"
    );
    assert!(!is_excluded_corner(sa("203.0.113.6:9000"), &seen));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn loopback_candidates_are_told_apart_by_port() {
    let seen = [sa("127.0.0.1:9000")];
    assert!(is_excluded_corner(sa("127.0.0.1:9000"), &seen));
    assert!(
        !is_excluded_corner(sa("127.0.0.1:9001"), &seen),
        "localnet nodes all share 127.0.0.1"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn nothing_is_excluded_by_an_empty_list() {
    assert!(!is_excluded_corner(sa("203.0.113.5:9000"), &[]));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_candidate_on_a_seen_ip_is_excluded_on_any_port() {
    let seen = [sa("[2001:db8::1]:9000")];
    assert!(is_excluded_corner(sa("[2001:db8::1]:9500"), &seen));
    assert!(!is_excluded_corner(sa("[2001:db8:0:1::1]:9000"), &seen));
}

/// Issue #499: hosts rotate IPv6 privacy addresses within their /64, so a candidate anywhere in a
/// /64 the client has sent to is skipped.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_candidate_in_a_seen_64_is_excluded() {
    let seen = [sa("[2001:db8:1:2::1]:9000")];
    assert!(is_excluded_corner(sa("[2001:db8:1:2::abcd]:9000"), &seen));
    assert!(is_excluded_corner(
        sa("[2001:db8:1:2:ffff:ffff:ffff:ffff]:9001"),
        &seen
    ));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_candidate_in_another_64_is_allowed() {
    let seen = [sa("[2001:db8:1:2::1]:9000")];
    assert!(!is_excluded_corner(sa("[2001:db8:1:3::1]:9000"), &seen));
    assert!(!is_excluded_corner(sa("[2001:db8:2:2::1]:9000"), &seen));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_and_ipv6_never_match() {
    assert!(!is_excluded_corner(
        sa("[2001:db8::1]:9000"),
        &[sa("203.0.113.5:9000")]
    ));
    assert!(!is_excluded_corner(
        sa("203.0.113.5:9000"),
        &[sa("[2001:db8::1]:9000")]
    ));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_loopback_candidates_are_told_apart_by_port() {
    let seen = [sa("[::1]:9000")];
    assert!(is_excluded_corner(sa("[::1]:9000"), &seen));
    assert!(!is_excluded_corner(sa("[::1]:9001"), &seen));
}

/// A relay's IPv6 endpoint counts too: a client that has sent to it over IPv6 has opened a path
/// that relay's `TriangleTest3` could use.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_is_excluded_through_its_endpoint6() {
    let relay = relay_with_endpoint6("RID_A", "198.51.100.1:9000", "[2001:db8:5:6::1]:9000");
    assert!(is_excluded_relay(&relay, &[sa("[2001:db8:5:6::99]:4000")]));
    assert!(is_excluded_relay(&relay, &[sa("198.51.100.1:4000")]));
    assert!(!is_excluded_relay(&relay, &[sa("[2001:db8:5:7::1]:9000")]));
    assert!(!is_excluded_relay(&relay, &[]));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cache_skips_a_corner_relay_whose_endpoint6_was_seen() {
    let cache = RelayInfoCache::new(vec![
        relay_with_endpoint6("RID_A", "198.51.100.1:9000", "[2001:db8:5:6::1]:9000"),
        signed_root_relay("RID_B", sa("198.51.100.2:9000")),
    ]);
    let corner = cache
        .find_relay_excluding("SELF", &[sa("[2001:db8:5:6::2]:9000")])
        .expect("the other relay is left");
    assert_eq!(corner.id(), "RID_B");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cache_skips_a_corner_relay_sharing_a_seen_ip() {
    // two relays behind one public IP; the client has sent to one of them
    let cache = RelayInfoCache::new(vec![
        signed_root_relay("RID_A", sa("203.0.113.5:9000")),
        signed_root_relay("RID_B", sa("203.0.113.5:9001")),
        signed_root_relay("RID_C", sa("203.0.113.9:9000")),
    ]);
    let corner = cache
        .find_relay_excluding("SELF", &[sa("203.0.113.5:9000")])
        .expect("a relay on another IP is left");
    assert_eq!(
        corner.id(),
        "RID_C",
        "both relays on the seen IP are skipped"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn cache_has_no_corner_when_every_relay_shares_a_seen_ip() {
    let cache = RelayInfoCache::new(vec![
        signed_root_relay("RID_A", sa("203.0.113.5:9000")),
        signed_root_relay("RID_B", sa("203.0.113.5:9001")),
    ]);
    assert!(
        cache
            .find_relay_excluding("SELF", &[sa("203.0.113.5:9000")])
            .is_err(),
        "no corner node rather than one the client's NAT may already admit"
    );
}

/// A relay whose IPv6 endpoint comes only from its on-chain record (issue #500), not its advert.
fn relay_with_chain_endpoint6(id: &str, endpoint: &str, endpoint6: &str) -> RelayInfo {
    signed_root_relay(id, sa(endpoint)).with_endpoint6(Some(sa(endpoint6)))
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_corner_can_come_from_the_on_chain_record_alone() {
    let cache = RelayInfoCache::new(vec![
        signed_root_relay("RID_A", sa("198.51.100.1:9000")),
        relay_with_chain_endpoint6("RID_B", "198.51.100.2:9000", "[2001:db8:7::1]:9000"),
    ]);
    let corner = cache
        .find_ipv6_corner_excluding("SELF", &[])
        .expect("RID_B advertises IPv6 on chain");
    assert_eq!(corner.id(), "RID_B");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relay_is_excluded_through_its_on_chain_endpoint6() {
    let relay = relay_with_chain_endpoint6("RID_A", "198.51.100.1:9000", "[2001:db8:5:6::1]:9000");
    assert!(is_excluded_relay(&relay, &[sa("[2001:db8:5:6::99]:4000")]));
    assert!(!is_excluded_relay(&relay, &[sa("[2001:db8:5:7::1]:9000")]));
}

// #642: a relay may be its own corner for a test 1 that came in the other address family.

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_cross_family_test_1_lets_the_relay_be_its_own_corner() {
    // IPv6 checked, test 1 over IPv4: the relay sends test 3 from its IPv6 address.
    assert_eq!(
        self_corner(
            sa("198.51.100.7:4000"),
            sa("[2a01:4f8::42]:40000"),
            Some(sa("[2600:1f11:6be:8600::1]:12121")),
            &[sa("[2a00:1450::1]:3478")],
        ),
        Some(sa("[2600:1f11:6be:8600::1]:12121"))
    );
    // IPv4 checked, test 1 over IPv6: from its IPv4 address.
    assert_eq!(
        self_corner(
            sa("[2a01:4f8::42]:40000"),
            sa("198.51.100.7:4000"),
            Some(sa("203.0.113.9:12121")),
            &[sa("192.0.2.1:3478")],
        ),
        Some(sa("203.0.113.9:12121"))
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_same_family_test_1_never_lets_the_relay_be_its_own_corner() {
    assert_eq!(
        self_corner(
            sa("[2a01:4f8::42]:40000"),
            sa("[2a01:4f8::42]:40000"),
            Some(sa("[2600:1f11:6be:8600::1]:12121")),
            &[],
        ),
        None
    );
    assert_eq!(
        self_corner(
            sa("198.51.100.7:4000"),
            sa("198.51.100.7:4000"),
            Some(sa("203.0.113.9:12121")),
            &[],
        ),
        None
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relay_address_the_client_sent_to_is_never_its_own_corner() {
    // A pinhole the client opened would let test 3 through and fake an Open result.
    let own = sa("[2600:1f11:6be:8600::1]:12121");
    for seen in [own, sa("[2600:1f11:6be:8600::99]:5000")] {
        assert_eq!(
            self_corner(
                sa("198.51.100.7:4000"),
                sa("[2a01:4f8::42]:40000"),
                Some(own),
                &[seen],
            ),
            None,
            "seen {seen}"
        );
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relay_without_an_address_in_the_checked_family_is_not_its_own_corner() {
    assert_eq!(
        self_corner(
            sa("198.51.100.7:4000"),
            sa("[2a01:4f8::42]:40000"),
            None,
            &[],
        ),
        None
    );
    assert_eq!(
        self_corner(
            sa("198.51.100.7:4000"),
            sa("[2a01:4f8::42]:40000"),
            Some(sa("203.0.113.9:12121")),
            &[],
        ),
        None,
        "an IPv4 own address can't test an IPv6 one"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv4_mapped_source_counts_as_ipv4() {
    assert_eq!(
        self_corner(
            sa("[::ffff:198.51.100.7]:4000"),
            sa("[2a01:4f8::42]:40000"),
            Some(sa("[2600:1f11:6be:8600::1]:12121")),
            &[],
        ),
        Some(sa("[2600:1f11:6be:8600::1]:12121"))
    );
}
