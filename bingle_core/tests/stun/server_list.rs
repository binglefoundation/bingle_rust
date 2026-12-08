// Issue #625: the STUN finder's server list can gain a family it was built without, and a restart
// keeps servers that answered before, so a family that is down isn't pruned away and is noticed
// when it comes back.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bingle_core::stun::{AddrFamily, StunEndpointFinder, StunEndpointFinderImpl, StunState};

use super::repoll_round::{DualStack, addr, response_for};

/// Every server a poll sent to, in order.
fn record_polls(finder: &mut StunEndpointFinderImpl) -> Arc<Mutex<Vec<SocketAddr>>> {
    let polled = Arc::new(Mutex::new(Vec::new()));
    let sink = polled.clone();
    finder.set_send_packet_handler(Some(Arc::new(move |host, port, _pkt| {
        let ip: std::net::IpAddr = host.parse().unwrap();
        sink.lock().unwrap().push(SocketAddr::new(ip, port));
    })));
    polled
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn added_servers_of_a_missing_family_are_polled_and_reported() {
    // Built from IPv6 servers only, as when the lookup ran with no IPv4 route.
    let mut d = DualStack::new(2, None);
    let v6s = d.v6s.to_vec();
    d.finder.init(v6s, 100, 200);
    d.finder.test_ticks(1);
    d.reply_v6(0);
    d.reply_v6(1);
    d.log.lock().unwrap().clear();

    let polled = record_polls(&mut d.finder);
    let v4s = d.v4s.to_vec();
    d.finder.add_servers(v4s.clone());
    d.finder.add_servers(v4s.clone());
    assert_eq!(d.finder.servers().len(), 4, "an address is added once");

    d.finder.test_ticks(2); // the next re-poll
    let sent = polled.lock().unwrap().clone();
    assert!(
        v4s.iter().all(|a| sent.contains(a)),
        "the IPv4 servers are polled: {sent:?}"
    );
    d.reply_v6(0);
    d.reply_v6(1);
    d.reply_v4(0);
    d.reply_v4(1);
    assert_eq!(
        d.last(AddrFamily::V4),
        Some((StunState::Consistent, Some(d.mapped4)))
    );
    assert_eq!(d.last(AddrFamily::V6), None, "IPv6 unchanged");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_restart_keeps_servers_that_answered_while_their_family_is_down() {
    let mut d = DualStack::settled(2, None);
    let fresh_v4 = addr("198.51.100.7:3478");
    let mut servers: Vec<SocketAddr> = d.v4s.iter().chain(d.v6s.iter()).copied().collect();
    servers.push(fresh_v4);
    d.finder.restart_for_tests(servers, 100, 200);

    // IPv4 stays down for many polls; only IPv6 answers.
    for _ in 0..8 {
        d.finder.test_ticks(1);
        d.reply_v6(0);
        d.reply_v6(1);
    }

    let kept = d.finder.servers();
    assert!(
        d.v4s.iter().all(|a| kept.contains(a)),
        "IPv4 servers that answered before are kept: {kept:?}"
    );
    assert!(
        !kept.contains(&fresh_v4),
        "a server that never answered is still pruned: {kept:?}"
    );

    // IPv4 comes back: the kept servers answer and IPv4 is reported again.
    d.finder.test_ticks(2);
    d.reply_v6(0);
    d.reply_v6(1);
    d.finder.process_packet(d.v4s[0], &response_for(d.mapped4));
    d.finder.process_packet(d.v4s[1], &response_for(d.mapped4));
    assert_eq!(
        d.last(AddrFamily::V4),
        Some((StunState::Consistent, Some(d.mapped4)))
    );
}
