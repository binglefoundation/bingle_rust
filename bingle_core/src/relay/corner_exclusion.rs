//! Which relays a triangle test must not use as its corner node (issue #347).
//!
//! The triangle test only proves a full cone NAT if the corner node's `TriangleTest3` reaches the
//! client over a path the client never opened. The client lists every endpoint it has sent to in
//! `do_not_use_endpoints`; a relay choosing the corner skips any candidate that one of those sends
//! could have opened a path for.

use std::net::{IpAddr, SocketAddr};

use crate::ddb::canonical_ip;
use crate::relay::relay_finder::RelayInfo;

/// True if a corner candidate at `candidate` must be skipped because the client has sent to an
/// endpoint in `exclude`.
///
/// Matches on the IP alone: an address-restricted NAT admits packets from any port of an IP the
/// client has sent to, so a candidate sharing that IP on another port would fake a full cone.
/// IPv6 matches on the /64 prefix (issue #499): hosts rotate privacy addresses within their /64,
/// so a relay host may answer from another address in it. Loopback is the exception: there is no
/// NAT between loopback endpoints and the port is what tells nodes apart (every localnet node
/// shares 127.0.0.1 or ::1), so both being loopback compares the full address.
pub fn is_excluded_corner(candidate: SocketAddr, exclude: &[SocketAddr]) -> bool {
    let candidate_ip = canonical_ip(candidate.ip());
    exclude.iter().any(|seen| {
        let seen_ip = canonical_ip(seen.ip());
        if seen_ip.is_loopback() && candidate_ip.is_loopback() {
            seen_ip == candidate_ip && seen.port() == candidate.port()
        } else {
            same_host(seen_ip, candidate_ip)
        }
    })
}

/// True if `relay` must be skipped as a corner: its endpoint or its usable `endpoint6` is excluded
/// by [`is_excluded_corner`].
pub fn is_excluded_relay(relay: &RelayInfo, exclude: &[SocketAddr]) -> bool {
    is_excluded_corner(relay.address(), exclude)
        || relay
            .advert_record
            .usable_endpoint6()
            .is_some_and(|endpoint6| is_excluded_corner(endpoint6, exclude))
}

fn same_host(left: IpAddr, right: IpAddr) -> bool {
    match (left, right) {
        (IpAddr::V6(left), IpAddr::V6(right)) => left.segments()[..4] == right.segments()[..4],
        _ => left == right,
    }
}
