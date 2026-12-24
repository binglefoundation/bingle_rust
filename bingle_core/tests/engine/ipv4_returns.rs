// Issue #625: the STUN server list was only looked up at start and on a network change. A lookup
// made while the host had no IPv4 route returned IPv6 servers only, IPv4 was never polled again,
// and IPv4 coming back went unseen until the next network change. Now a network change keeps a
// family's last known servers when it resolves none, and while the list has no servers in a
// family the engine looks the names up again once per re-poll interval.
//
// These run the same real pieces as `ipv4_lost_network_change` (engine start, the dual-stack mux on
// loopback, STUN servers on 127.0.0.1 and ::1, the real finder and resolver path), with the STUN
// intervals shortened so a re-poll round takes a second. IPv4 lookups fail while IPv4 is gone and
// succeed once it is back; there is no network change when it comes back.

use bingle_core::relay::relay_finder::AddrFamily;
use bingle_core::stun::StunState;
use std::time::Duration;

use super::ipv4_lost_network_change::{
    registered_dual_stack_client, registered_over_ipv6, started_client, wait_for,
};

const SEARCH: Duration = Duration::from_millis(200);
const REPOLL: Duration = Duration::from_secs(1);

#[ntest::timeout(60_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_returning_after_a_network_change_without_it_is_noticed() {
    let client = registered_dual_stack_client(Some((SEARCH, REPOLL)));
    let eng = client.engine();

    // The network change looks the servers up while IPv4 is gone: IPv6 addresses only.
    client.lose_ipv4();
    eng.network_change();
    // The move takes about 1.5 s; the margin is for an overloaded machine (issue #778).
    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(30),
        || registered_over_ipv6(eng),
    );

    // IPv4 comes back with no network change. The finder still polls the old IPv4 servers.
    client.restore_ipv4();
    wait_for(
        "IPv4 STUN to answer and relays to go back to IPv4",
        Duration::from_secs(15),
        || eng.stun_v4_state() == StunState::Consistent && eng.relay_family() == AddrFamily::V4,
    );
    eng.stop();
}

#[ntest::timeout(60_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_coming_up_after_a_start_without_it_is_noticed() {
    // Started with no IPv4: the server list is built from IPv6 addresses only, so there are no
    // old IPv4 servers to keep polling.
    let client = started_client(Some((SEARCH, REPOLL)), false);
    let eng = client.engine();
    wait_for(
        "registration over IPv6 with IPv4 never settled",
        Duration::from_secs(15),
        || registered_over_ipv6(eng),
    );
    assert_eq!(eng.stun_v4_state(), StunState::None);

    // IPv4 comes up with no network change: the names are looked up again and the IPv4 servers
    // added, polled and answered.
    client.restore_ipv4();
    wait_for(
        "IPv4 STUN to answer and relays to go back to IPv4",
        Duration::from_secs(15),
        || eng.stun_v4_state() == StunState::Consistent && eng.relay_family() == AddrFamily::V4,
    );
    eng.stop();
}
