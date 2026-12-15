// Each reply must carry the tag of the request it answers (#675). The tag travels with the
// parsed request into its handler; the router keeps no tag of its own, so a message routed while
// a handler is still working can't replace or clear the tag of the reply.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::Duration;

use crate::util::reusable_mock_api::{
    InnerBingleApi, InnerBingleApiInternal, MockApiBoth, to_weak_api_both,
};
use bingle_core::api::bingle_api::{NetworkEndpoint, UserId};
use bingle_core::messages::handlers::DefaultPrintingHandler;
use bingle_core::messages::router::Router;
use bingle_core::messages::types::{
    DdbGetRelaysStatus, DdbMessage, PingPing, RelayCall, RelayCheck, RelayKeepAlive, RelayListen,
};
use bingle_core::messages::{Message, PingMessage, RelayMessage};
use bingle_core::turn::turn_handler::{TurnHandler, TurnHandlerImpl, TurnRelayHandler};

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

fn response_tag(json: &serde_json::Value) -> Option<&str> {
    json.get("responseTag").and_then(|v| v.as_str())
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

/// A router acting as a relay, with the caller and callee both listening on it.
fn relay_router() -> (Arc<Router>, Arc<TurnHandlerImpl>) {
    let turn = Arc::new(TurnHandlerImpl::new());
    let internal = Arc::new(RelayInternal { turn: turn.clone() });
    let router = Arc::new(Router::new(to_weak_api_both(
        MockApiBoth::new_with_both_overrides(Arc::new(ApiWithId), internal),
    )));
    router.set_am_relay(true);
    assert!(turn.handle_listen("CALLERID", &addr(9201)));
    assert!(turn.handle_listen("CALLEEID", &addr(9202)));
    (router, turn)
}

/// The endpoint the caller's messages arrive from.
fn caller_endpoint() -> NetworkEndpoint {
    NetworkEndpoint::new_direct(addr(9201))
}

/// Install a sender that records everything the handlers send.
fn capture_sent(router: &Arc<Router>) -> Arc<Mutex<Vec<serde_json::Value>>> {
    let sent: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = sent.clone();
    router.set_sender(Some(Arc::new(
        move |_nsk: &NetworkEndpoint, _uid: &UserId, json: serde_json::Value| {
            sent_clone.lock().unwrap().push(json);
            true
        },
    )));
    sent
}

fn call(tag: Option<&str>) -> Message {
    Message::Relay(RelayMessage::Call(RelayCall {
        app: None,
        called_id: "CALLEEID".to_string(),
        tag: tag.map(str::to_string),
    }))
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn call_reply_keeps_its_tag_when_messages_arrive_during_relay_called() {
    let (router, _turn) = relay_router();
    let endpoint = caller_endpoint();

    // The sender stands in for the network. While the relay sends RelayCalled to the callee (in
    // production it then waits for the callee's ACK), other messages arrive and are routed on
    // their own threads: an untagged KeepAlive, and a Check with a tag of its own.
    let (reply_tx, reply_rx) = mpsc::channel::<serde_json::Value>();
    let reply_tx = Mutex::new(reply_tx);
    let weak_router: Weak<Router> = Arc::downgrade(&router);
    let endpoint_for_sender = endpoint.clone();
    router.set_sender(Some(Arc::new(
        move |_nsk: &NetworkEndpoint, _uid: &UserId, json: serde_json::Value| {
            match message_type(&json) {
                Some("RelayCalled") => {
                    if let Some(r) = weak_router.upgrade() {
                        let keep_alive =
                            Message::Relay(RelayMessage::KeepAlive(RelayKeepAlive { app: None }));
                        r.route_with_network(
                            DefaultPrintingHandler,
                            &keep_alive,
                            "CALLEEID",
                            &endpoint_for_sender,
                        );
                        let check = Message::Relay(RelayMessage::Check(RelayCheck {
                            app: None,
                            tag: Some("check-tag".to_string()),
                        }));
                        r.route_with_network(
                            DefaultPrintingHandler,
                            &check,
                            "CALLEEID",
                            &endpoint_for_sender,
                        );
                    }
                    // Stand in for the wait for the callee's ACK, so the other messages are
                    // handled before the Call's reply is built.
                    std::thread::sleep(Duration::from_millis(300));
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

    router.route_with_network(
        DefaultPrintingHandler,
        &call(Some("call-tag")),
        "CALLERID",
        &endpoint,
    );

    let mut relay_response = None;
    let mut check_response = None;
    while relay_response.is_none() || check_response.is_none() {
        let json = reply_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timed out waiting for the RelayResponse and CheckResponse");
        match message_type(&json) {
            Some("RelayResponse") => relay_response = Some(json),
            Some("CheckResponse") => check_response = Some(json),
            _ => {}
        }
    }
    let relay_response = relay_response.expect("RelayResponse");
    let check_response = check_response.expect("CheckResponse");
    assert!(relay_response.get("channel").is_some());
    assert_eq!(response_tag(&relay_response), Some("call-tag"));
    assert_eq!(response_tag(&check_response), Some("check-tag"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn call_reply_echoes_the_call_tag() {
    let (router, _turn) = relay_router();
    let _sent = capture_sent(&router);
    let responses = router.route(
        &DefaultPrintingHandler,
        &call(Some("call-tag")),
        "CALLERID",
        &caller_endpoint(),
    );
    let reply = responses.first().expect("RelayResponse");
    assert_eq!(message_type(reply), Some("RelayResponse"));
    assert_eq!(response_tag(reply), Some("call-tag"));

    let untagged = router.route(
        &DefaultPrintingHandler,
        &call(None),
        "CALLERID",
        &caller_endpoint(),
    );
    let reply = untagged.first().expect("RelayResponse");
    assert_eq!(response_tag(reply), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn listen_reply_echoes_the_listen_tag() {
    let (router, _turn) = relay_router();
    let listen = Message::Relay(RelayMessage::Listen(RelayListen {
        app: None,
        tag: Some("listen-tag".to_string()),
    }));
    let responses = router.route(
        &DefaultPrintingHandler,
        &listen,
        "CALLERID",
        &caller_endpoint(),
    );
    let reply = responses.first().expect("ListenResponse");
    assert_eq!(message_type(reply), Some("ListenResponse"));
    assert_eq!(response_tag(reply), Some("listen-tag"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn check_reply_echoes_the_check_tag() {
    let check = Message::Relay(RelayMessage::Check(RelayCheck {
        app: None,
        tag: Some("check-tag".to_string()),
    }));

    // With a sender, the CheckResponse goes out through it.
    let (router, _turn) = relay_router();
    let sent = capture_sent(&router);
    router.route(
        &DefaultPrintingHandler,
        &check,
        "CALLERID",
        &caller_endpoint(),
    );
    let sent = sent.lock().unwrap();
    let reply = sent.first().expect("CheckResponse");
    assert_eq!(message_type(reply), Some("CheckResponse"));
    assert_eq!(response_tag(reply), Some("check-tag"));

    // With no sender, the handler replies with a fail carrying the same tag.
    let (router, _turn) = relay_router();
    let responses = router.route(
        &DefaultPrintingHandler,
        &check,
        "CALLERID",
        &caller_endpoint(),
    );
    let reply = responses.first().expect("fail");
    assert_eq!(message_type(reply), Some("fail"));
    assert_eq!(response_tag(reply), Some("check-tag"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ping_reply_echoes_the_ping_tag() {
    let (router, _turn) = relay_router();
    let sent = capture_sent(&router);
    let ping = Message::Ping(PingMessage::Ping(PingPing {
        app: "ping".to_string(),
        tag: Some("ping-tag".to_string()),
        response_tag: None,
        text: Some("hello".to_string()),
        data: None,
    }));
    router.route(
        &DefaultPrintingHandler,
        &ping,
        "CALLERID",
        &caller_endpoint(),
    );
    let sent = sent.lock().unwrap();
    let reply = sent.first().expect("ping response");
    assert_eq!(message_type(reply), Some("response"));
    assert_eq!(response_tag(reply), Some("ping-tag"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn get_relays_status_fails_echo_the_request_tag() {
    let get = Message::Ddb(DdbMessage::GetRelaysStatus(DdbGetRelaysStatus {
        app: "ddb".into(),
        epoch_id: 0,
        tag: Some("status-tag".to_string()),
        text: None,
        data: None,
    }));

    // Not a relay.
    let (router, _turn) = relay_router();
    router.set_am_relay(false);
    let responses = router.route(&DefaultPrintingHandler, &get, "SENDER.", &caller_endpoint());
    let reply = responses.first().expect("fail");
    assert_eq!(message_type(reply), Some("fail"));
    assert_eq!(response_tag(reply), Some("status-tag"));

    // A relay in the Available state, but with no DDB backend.
    let (router, _turn) = relay_router();
    let responses = router.route(&DefaultPrintingHandler, &get, "SENDER.", &caller_endpoint());
    let reply = responses.first().expect("fail");
    assert_eq!(message_type(reply), Some("fail"));
    assert_eq!(
        reply.get("text").and_then(|v| v.as_str()),
        Some("no ddb backend")
    );
    assert_eq!(response_tag(reply), Some("status-tag"));
}
