// Issue #657: after the engine resets to StunIdentify (no relay accepted a registration during an
// outage), it must identify again and register once the network is back, even when STUN answers
// with the same mappings as before the outage.
//
// On the device, the outage was too short for the STUN finder to give up on its servers, so the
// finder still held both families Consistent when the engine reset. The network change that
// followed restarted the finder holding those states, the new answers confirmed them, and no
// state change reached the engine, which waits for one in StunIdentify. It never registered.
//
// What runs for real: engine start, the dual-stack mux, the STUN finder and its servers on
// loopback, `Engine::network_change` and `move_registration_to_ipv6`. What is faked: the relays,
// which refuse every Listen during the outage.

use bingle_core::engine::EngineState;
use bingle_core::stun::StunState;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::ipv4_lost_network_change::{Client, registered_dual_stack_client, wait_for};

const SEARCH: Duration = Duration::from_millis(200);
const REPOLL: Duration = Duration::from_secs(1);

/// A registered client whose relays refused a registration over IPv6, so the engine reset to
/// StunIdentify while its STUN finder still holds both families as they were. The relays accept
/// again on return.
fn client_reset_by_an_outage() -> Client {
    let client = registered_dual_stack_client(Some((SEARCH, REPOLL)));
    let eng = client.engine();

    client.network.refuse_listen.store(true, Ordering::SeqCst);
    assert!(
        !eng.move_registration_to_ipv6(),
        "no relay accepts during the outage"
    );
    assert_eq!(eng.state(), EngineState::StunIdentify, "the engine reset");
    client.network.refuse_listen.store(false, Ordering::SeqCst);
    client
}

/// The engine has left StunIdentify: STUN reported a settled IPv4 mapping and the engine started
/// identifying its NAT again on the way to registering.
fn identifying_again(client: &Client) -> bool {
    let eng = client.engine();
    eng.state() != EngineState::StunIdentify && eng.stun_v4_state() == StunState::Consistent
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_network_change_after_a_reset_starts_registration_again() {
    let client = client_reset_by_an_outage();
    let eng = client.engine();

    // The network comes back with the same mappings, and the app reports the change.
    eng.network_change();
    wait_for(
        "the engine to identify again after the network change",
        Duration::from_secs(15),
        || identifying_again(&client),
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_next_stun_poll_after_a_reset_starts_registration_again() {
    let client = client_reset_by_an_outage();
    let eng = client.engine();

    // No network change reaches the engine: only the finder's own polling can recover it.
    wait_for(
        "the engine to identify again on a STUN poll",
        Duration::from_secs(15),
        || identifying_again(&client),
    );
    eng.stop();
}
