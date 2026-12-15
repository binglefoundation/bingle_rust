// A handler that needs the sender's address must use the address of the message it handles
// (#682). The address travels with the message into its handler as `FromStruct`'s endpoint; the
// router keeps no address of its own, so a message routed while a handler is still working can't
// change the address that handler records.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::Duration;

use crate::util::reusable_mock_api::{
    InnerBingleApi, InnerBingleApiInternal, MockApiBoth, to_weak_api_both,
};
use bingle_core::api::bingle_api::{NetworkEndpoint, UserId};
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::{RelayCall, RelayCalled, RelayKeepAlive, RelayListen};
use bingle_core::messages::{Message, RelayMessage};
use bingle_core::turn::turn_handler::{TurnHandler, TurnHandlerImpl, TurnRelayHandler};

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

fn message_type(json: &serde_json::Value) -> Option<&str> {
    json.get("type").and_then(|v| v.as_str())
}

struct RelayInternal {
    turn: Arc<TurnHandlerImpl>,
}

impl InnerBingleApiInternal for RelayInternal {
    fn turn_lookup_addr_by_id(&self, id: String) -> Option<SocketAddr> {
        self.turn.lookup_addr_by_id(&id)
    }
    fn turn_handle_call(
        &self,
        source_id: String,
        dest_id: String,
        source: SocketAddr,
        dest: SocketAddr,
    ) -> i32 {
        TurnRelayHandler::handle_call(&*self.turn, &source_id, &dest_id, &source, &dest)
    }
    fn turn_handle_listen(&self, id: String, source: SocketAddr) -> bool {
        self.turn.handle_listen(&id, &source)
    }
    fn get_relay_state(&self) -> String {
        "available".to_string()
    }
}

struct ApiWithId;

impl InnerBingleApi for ApiWithId {
    fn get_my_id(&self) -> Option<String> {
        Some("RELAYID".to_string())
    }
}

/// A router acting as a relay, with no client listening on it yet.
fn relay_router() -> (Arc<Router>, Arc<TurnHandlerImpl>) {
    let turn = Arc::new(TurnHandlerImpl::new());
    let internal = Arc::new(RelayInternal { turn: turn.clone() });
    let router = Arc::new(Router::new(to_weak_api_both(
        MockApiBoth::new_with_both_overrides(Arc::new(ApiWithId), internal),
    )));
    router.set_am_relay(true);
    (router, turn)
}

fn listen() -> Message {
    Message::Relay(RelayMessage::Listen(RelayListen {
        app: None,
        tag: None,
    }))
}

fn keep_alive() -> Message {
    Message::Relay(RelayMessage::KeepAlive(RelayKeepAlive { app: None }))
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn call_records_its_own_source_when_a_message_arrives_during_relay_called() {
    let (router, turn) = relay_router();
    let caller = addr(9301);
    let callee = addr(9302);
    let other = addr(9303);
    assert!(turn.handle_listen("CALLERID", &caller));
    assert!(turn.handle_listen("CALLEEID", &callee));

    // The sender stands in for the network. While the relay sends RelayCalled to the callee (in
    // production it then waits for the callee's ACK), a Listen from another node at another
    // address arrives and is routed on its own thread. The RelayCalled send waits until that
    // Listen has been handled, so it is handled before the Call records its channel.
    let (listened_tx, listened_rx) = mpsc::channel::<()>();
    let listened_tx = Mutex::new(listened_tx);
    let listened_rx = Mutex::new(listened_rx);
    let (reply_tx, reply_rx) = mpsc::channel::<serde_json::Value>();
    let reply_tx = Mutex::new(reply_tx);
    let weak_router: Weak<Router> = Arc::downgrade(&router);
    router.set_sender(Some(Arc::new(
        move |_nsk: &NetworkEndpoint, _uid: &UserId, json: serde_json::Value| {
            match message_type(&json) {
                Some("RelayCalled") => {
                    if let Some(r) = weak_router.upgrade() {
                        r.route_with_network(
                            DefaultPrintingHandler,
                            &listen(),
                            "OTHERID",
                            &NetworkEndpoint::new_direct(other),
                        );
                    }
                    if let Ok(rx) = listened_rx.lock() {
                        let _ = rx.recv_timeout(Duration::from_secs(5));
                    }
                }
                Some("ListenResponse") => {
                    if let Ok(tx) = listened_tx.lock() {
                        let _ = tx.send(());
                    }
                }
                _ => {
                    if let Ok(tx) = reply_tx.lock() {
                        let _ = tx.send(json);
                    }
                }
            }
            true
        },
    )));

    let call = Message::Relay(RelayMessage::Call(RelayCall {
        app: None,
        called_id: "CALLEEID".to_string(),
        tag: None,
    }));
    router.route_with_network(
        DefaultPrintingHandler,
        &call,
        "CALLERID",
        &NetworkEndpoint::new_direct(caller),
    );

    let relay_response = loop {
        let json = reply_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timed out waiting for the RelayResponse");
        if message_type(&json) == Some("RelayResponse") {
            break json;
        }
    };
    let channel = relay_response
        .get("channel")
        .and_then(|v| v.as_u64())
        .expect("channel") as u16;

    // The Listen from the other node was handled during the Call, at its own address.
    assert_eq!(turn.lookup_addr_by_id("OTHERID"), Some(other));
    // The Call's channel joins the caller's address, not the other node's, to the callee.
    assert_eq!(
        turn.lookup_addr_by_channel_for_tests(channel),
        Some((caller, callee))
    );
    assert_eq!(
        turn.lookup_channel_for_pair_for_tests(&caller, &callee),
        Some(channel)
    );
    assert_eq!(turn.lookup_addr_by_id("CALLERID"), Some(caller));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn listen_registers_the_address_of_its_own_message() {
    let (router, turn) = relay_router();
    let a = addr(9311);
    let b = addr(9312);
    router.route(
        &DefaultPrintingHandler,
        &listen(),
        "AID",
        &NetworkEndpoint::new_direct(a),
    );
    router.route(
        &DefaultPrintingHandler,
        &listen(),
        "BID",
        &NetworkEndpoint::new_direct(b),
    );
    assert_eq!(turn.lookup_addr_by_id("AID"), Some(a));
    assert_eq!(turn.lookup_addr_by_id("BID"), Some(b));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn keep_alive_refreshes_to_the_address_of_its_own_message() {
    let (router, turn) = relay_router();
    let a = addr(9321);
    let b = addr(9322);
    let a_rebound = addr(9323);
    router.route(
        &DefaultPrintingHandler,
        &listen(),
        "AID",
        &NetworkEndpoint::new_direct(a),
    );
    router.route(
        &DefaultPrintingHandler,
        &listen(),
        "BID",
        &NetworkEndpoint::new_direct(b),
    );

    // A's NAT rebinds after B was last heard from: A's keep-alive carries A's new address.
    let responses = router.route(
        &DefaultPrintingHandler,
        &keep_alive(),
        "AID",
        &NetworkEndpoint::new_direct(a_rebound),
    );
    assert!(responses.is_empty());
    assert_eq!(turn.lookup_addr_by_id("AID"), Some(a_rebound));
    assert_eq!(turn.lookup_addr_by_id("BID"), Some(b));
}

type Called = Arc<Mutex<Vec<(SocketAddr, SocketAddr, u16)>>>;

struct ClientInternal {
    public_addr: SocketAddr,
    called: Called,
}

impl InnerBingleApiInternal for ClientInternal {
    fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
        Some(crate::util::test_util::ipv4(self.public_addr))
    }
    fn turn_handle_called(&self, source: SocketAddr, dest: SocketAddr, channel: u16) {
        self.called.lock().unwrap().push((source, dest, channel));
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_called_registers_the_relay_it_came_from() {
    let my_pub = addr(9331);
    let relay1 = addr(9332);
    let relay2 = addr(9333);
    let called: Called = Arc::new(Mutex::new(Vec::new()));
    let router = Arc::new(Router::new(to_weak_api_both(
        MockApiBoth::new_with_internal_override(Arc::new(ClientInternal {
            public_addr: my_pub,
            called: called.clone(),
        })),
    )));
    let relay_called = |channel: u16| {
        Message::Relay(RelayMessage::RelayCalled(RelayCalled {
            app: None,
            channel,
        }))
    };

    // Each RelayCalled registers its channel with the relay that sent it, even though the other
    // relay's message was routed in between.
    router.route(
        &DefaultPrintingHandler,
        &relay_called(0x4101),
        "RELAY1",
        &NetworkEndpoint::new_direct(relay1),
    );
    router.route(
        &DefaultPrintingHandler,
        &relay_called(0x4102),
        "RELAY2",
        &NetworkEndpoint::new_direct(relay2),
    );
    assert_eq!(
        called.lock().unwrap().clone(),
        vec![(relay1, my_pub, 0x4101), (relay2, my_pub, 0x4102)]
    );
}
