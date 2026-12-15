// Issue #676: a host with IPv6 addresses but no route out over IPv6 never gets an IPv6 STUN answer.
// Its IPv6 state starts at None and stays None, so the finder never reported it, and the engine
// couldn't tell "not answered yet" from "doesn't answer". A round that closes with no IPv6 answer
// now reports IPv6 None once, even when it was None already. IPv4 gets no such report: an IPv4
// None means STUN went silent to the engine.

use bingle_core::stun::{AddrFamily, StunEndpointFinder, StunState};

use super::repoll_round::DualStack;

fn v6_events(d: &DualStack) -> Vec<(StunState, Option<std::net::SocketAddr>)> {
    d.events()
        .into_iter()
        .filter(|(f, _, _)| *f == AddrFamily::V6)
        .map(|(_, st, ep)| (st, ep))
        .collect()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_that_never_answers_is_reported_none_once_the_round_closes() {
    let mut d = DualStack::new(2, None);
    d.finder.test_ticks(1); // search: every server polled
    d.reply_v4(0);
    d.reply_v4(1);
    assert_eq!(
        d.last(AddrFamily::V4),
        Some((StunState::Consistent, Some(d.mapped4)))
    );
    assert!(
        v6_events(&d).is_empty(),
        "not before the round closes: {:?}",
        d.events()
    );

    d.finder.test_ticks(2); // the re-poll closes the round
    assert_eq!(v6_events(&d), vec![(StunState::None, None)]);
    d.log.lock().unwrap().clear();

    // Later rounds without an IPv6 answer, with IPv4 still answering, report nothing more.
    for _ in 0..3 {
        d.reply_v4(0);
        d.reply_v4(1);
        d.finder.test_ticks(2);
    }
    assert!(d.events().is_empty(), "{:?}", d.events());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_answering_later_is_reported_and_losing_it_again_reports_none() {
    let mut d = DualStack::new(2, None);
    d.finder.test_ticks(1);
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(2);
    assert_eq!(v6_events(&d), vec![(StunState::None, None)]);
    d.log.lock().unwrap().clear();

    // IPv6 comes up during the next round.
    d.reply_v4(0);
    d.reply_v6(0);
    d.reply_v4(1);
    d.reply_v6(1);
    assert_eq!(
        d.last(AddrFamily::V6),
        Some((StunState::Consistent, Some(d.mapped6)))
    );

    // And goes again: the round after reports None, once.
    d.finder.test_ticks(2);
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(2);
    assert_eq!(d.last(AddrFamily::V6), Some((StunState::None, None)));
    d.log.lock().unwrap().clear();
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(2);
    assert!(v6_events(&d).is_empty(), "{:?}", d.events());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_that_never_answers_is_not_reported() {
    let mut d = DualStack::new(2, None);
    d.finder.test_ticks(1);
    d.reply_v6(0);
    d.reply_v6(1);
    for _ in 0..3 {
        d.finder.test_ticks(2);
        d.reply_v6(0);
        d.reply_v6(1);
    }
    assert_eq!(
        d.last(AddrFamily::V4),
        None,
        "an IPv4 None would read as STUN gone silent: {:?}",
        d.events()
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_reset_reports_unanswered_ipv6_again() {
    let mut d = DualStack::new(2, None);
    d.finder.test_ticks(1);
    d.reply_v4(0);
    d.reply_v4(1);
    d.finder.test_ticks(2);
    assert_eq!(v6_events(&d).len(), 1);

    // After a reset the engine starts over, so it is told again once IPv4 settles.
    d.finder.reset_state();
    d.log.lock().unwrap().clear();
    d.reply_v4(0);
    d.reply_v4(1);
    // The reset restarts the tick count, so give the next poll room to come round.
    d.finder.test_ticks(8);
    assert_eq!(v6_events(&d), vec![(StunState::None, None)]);
}
