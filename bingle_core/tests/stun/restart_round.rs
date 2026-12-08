// Issue #624: a network change restarts the STUN finder with the new network's servers. A plain
// stop and start reset both families to None without telling the handler, so the engine kept the
// old network's IPv4 state and never learnt that IPv4 was gone. A restart keeps the states it
// reported for one confirmation round: a family the new servers confirm is not reported again, one
// that changes is reported, and one with no answer by the end of the round is reported as None.

use std::net::SocketAddr;

use bingle_core::stun::{AddrFamily, StunEndpointFinder, StunState};

use super::repoll_round::{DualStack, addr, response_for};

/// A dual-stack finder settled on the old network, restarted with `servers` on the new one. It
/// searches every tick, so the confirmation round closes at the first poll a tick after an answer.
fn restarted(servers: Vec<SocketAddr>) -> DualStack {
    let mut d = DualStack::settled(50, None);
    d.finder.restart_for_tests(servers, 100, 5_000);
    d.finder.test_ticks(1); // the first poll of the new servers
    d
}

fn v6_only(d: &DualStack) -> Vec<SocketAddr> {
    d.v6s.to_vec()
}

fn all(d: &DualStack) -> Vec<SocketAddr> {
    d.v4s.iter().chain(d.v6s.iter()).copied().collect()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_without_answers_after_a_restart_is_reported_as_none() {
    let servers = v6_only(&DualStack::new(50, None));
    let mut d = restarted(servers);
    d.reply_v6(0);
    d.reply_v6(1);
    assert!(
        d.events().is_empty(),
        "IPv6 confirmed and IPv4 still held: nothing to report yet: {:?}",
        d.events()
    );

    d.finder.test_ticks(1); // the round closes

    assert_eq!(
        d.events(),
        vec![(AddrFamily::V4, StunState::None, None)],
        "only the lost family is reported"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_restart_that_confirms_both_families_reports_nothing() {
    let servers = all(&DualStack::new(50, None));
    let mut d = restarted(servers);
    d.reply_v6(0);
    d.reply_v6(1);
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(3);
    assert!(d.events().is_empty(), "{:?}", d.events());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_answering_after_ipv6_within_the_round_is_kept() {
    let servers = all(&DualStack::new(50, None));
    let mut d = restarted(servers);
    d.reply_v6(0);
    d.reply_v6(1);
    // IPv4 answers later than IPv6, but before the round closes.
    d.reply_v4(0);
    assert!(d.events().is_empty(), "one IPv4 answer keeps it held");
    d.reply_v4(1);
    d.finder.test_ticks(1);
    assert!(d.events().is_empty(), "{:?}", d.events());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_new_ipv4_endpoint_after_a_restart_is_reported() {
    let servers = all(&DualStack::new(50, None));
    let mut d = restarted(servers);
    let moved4 = addr("198.51.100.20:61000");
    d.reply_v6(0);
    d.reply_v6(1);
    d.finder.process_packet(d.v4s[0], &response_for(moved4));
    d.finder.process_packet(d.v4s[1], &response_for(moved4));
    assert_eq!(
        d.events(),
        vec![(AddrFamily::V4, StunState::Consistent, Some(moved4))]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_without_answers_after_a_restart_is_reported_as_none() {
    let d0 = DualStack::new(50, None);
    let servers = d0.v4s.to_vec();
    let mut d = restarted(servers);
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(1);
    assert_eq!(d.events(), vec![(AddrFamily::V6, StunState::None, None)]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_silent_new_network_reports_no_loss_until_it_looks_blocked() {
    let servers = all(&DualStack::new(50, None));
    let d = restarted(servers);
    d.finder.test_ticks(1);
    assert!(
        d.events().is_empty(),
        "with no answer at all the round stays open: {:?}",
        d.events()
    );
    d.finder.test_ticks(3);
    assert_eq!(
        d.events(),
        vec![
            (AddrFamily::V4, StunState::Blocked, None),
            (AddrFamily::V6, StunState::Blocked, None),
        ],
        "silence is reported as blocked, as on a first start"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_restart_before_anything_settled_starts_from_none() {
    let mut d = DualStack::new(50, None);
    let servers = all(&d);
    d.finder.restart_for_tests(servers, 100, 5_000);
    d.finder.test_ticks(1);
    d.reply_v6(0);
    assert_eq!(
        d.events(),
        vec![(AddrFamily::V6, StunState::Single, Some(d.mapped6))],
        "nothing was carried, so the first answers are reported as on a start"
    );
}
