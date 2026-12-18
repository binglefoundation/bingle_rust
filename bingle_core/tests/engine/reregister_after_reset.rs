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
// loopback, `Engine::network_change` and `move_registration_to_ipv6`, the triangle test's
// TriangleTest1, the client's TriangleTest1Response handler (`DefaultPrintingHandler`), and the
// registration it starts. What is faked: the relays, which refuse every Listen during the outage
// and answer each TriangleTest1 at once with no corner node.

use crate::util::message_mocks::unknown_endpoint;
use bingle_core::engine::{EngineState, NatType};
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::marshal::from_json_value;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::{Message, RelayMessage, RelayTriangleTest1Response};
use bingle_core::stun::StunState;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::ipv4_lost_network_change::{Client, registered_dual_stack_client, wait_for};

const SEARCH: Duration = Duration::from_millis(200);
const REPOLL: Duration = Duration::from_secs(1);

/// A registered client whose relays refused a registration over IPv6, so the engine reset to
/// StunIdentify while its STUN finder still holds both families as they were. The relays accept
/// again on return, and answer the triangle test.
fn client_reset_by_an_outage() -> Client {
    let client = registered_dual_stack_client(Some((SEARCH, REPOLL)));
    let eng = client.engine();
    relays_answer_the_triangle_test(&client);
    // A relay reports its IPv4 endpoint in a status response, even one asked for over IPv6.
    client
        .network
        .report_relay_v4(client.home.id(), client.home.address());

    client.network.refuse_listen.store(true, Ordering::SeqCst);
    assert!(
        !eng.move_registration_to_ipv6(),
        "no relay accepts during the outage"
    );
    assert_eq!(eng.state(), EngineState::StunIdentify, "the engine reset");
    client.network.listening.lock().unwrap().clear();
    client.network.refuse_listen.store(false, Ordering::SeqCst);
    client
}

/// A relay answers the IPv4 TriangleTest1 (the one checking an IPv4 endpoint) with an untagged
/// TriangleTest1Response saying it has no corner node, as a relay alone on its network, older than
/// 0.4.4, would. The client's handler then falls back to Restricted and registers with a relay at
/// once, as it does after its 10 s wait for a TriangleTest3 when there is a corner.
pub fn relays_answer_the_triangle_test(client: &Client) {
    let router = Arc::new(Router::new(client.api.clone()));
    client
        .engine()
        .set_send_via_bingle(Some(Arc::new(move |_nsk, _uid, json| {
            let Ok(Message::Relay(RelayMessage::TriangleTest1(test))) = from_json_value(json)
            else {
                return true;
            };
            let checks_ipv4 = std::net::SocketAddr::try_from(test.checking_endpoint.clone())
                .is_ok_and(|a| a.is_ipv4());
            if !checks_ipv4 {
                return true;
            }
            let response = Message::Relay(RelayMessage::TriangleTest1Response(
                RelayTriangleTest1Response {
                    app: None,
                    no_corner_node: true,
                    response_tag: None,
                },
            ));
            let router = router.clone();
            std::thread::spawn(move || {
                Router::with_current_router(router.clone(), || {
                    router.route(
                        &DefaultPrintingHandler,
                        &response,
                        "relay",
                        &unknown_endpoint(),
                    );
                });
            });
            true
        })));
}

/// The engine registered again and told the app it is listening, behind a Restricted NAT.
pub fn registered_and_listening(client: &Client) -> bool {
    let eng = client.engine();
    eng.state() == EngineState::Registered
        && eng.stun_v4_state() == StunState::Consistent
        && client
            .network
            .listening
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(listening, nat)| *listening && *nat == NatType::Restricted)
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_network_change_after_a_reset_registers_again() {
    let client = client_reset_by_an_outage();
    let eng = client.engine();

    // The network comes back with the same mappings, and the app reports the change.
    eng.network_change();
    wait_for(
        "the engine to register and listen again after the network change",
        Duration::from_secs(20),
        || registered_and_listening(&client),
    );
    assert_eq!(
        client.network.sent("Listen").last(),
        Some(&client.home.address()),
        "registered with the relay over IPv4"
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_next_stun_poll_after_a_reset_registers_again() {
    let client = client_reset_by_an_outage();
    let eng = client.engine();

    // No network change reaches the engine: only the finder's own polling can recover it.
    wait_for(
        "the engine to register and listen again on a STUN poll",
        Duration::from_secs(20),
        || registered_and_listening(&client),
    );
    assert_eq!(
        client.network.sent("Listen").last(),
        Some(&client.home.address()),
        "registered with the relay over IPv4"
    );
    eng.stop();
}
