use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bingle_core::api::bingle_api::{BingleApi, BingleError, Handle, NetworkEndpoint, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::engine::BingleAccessUnsafeForTests;

use crate::util::test_util;

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

fn setup_node(name: &str, port: u16, passphrase: &str) -> Arc<BingleApiImpl> {
    let node_addr = addr(port);
    let opts = StartOptions {
        handle: Handle::from(name),
        algo_passphrase: Some(passphrase.to_string()),
        static_ip: Some(node_addr),
        dangerous_debug: false,
        ..StartOptions::new("".into())
    };
    let api = BingleApiImpl::new(&opts);

    api.access_unsafe_for_tests(|a| a.start(&opts))
        .unwrap_or_else(|_| panic!("start api for {}", name));
    api
}

/// How long to wait for the receiver to act on a message.
const WAIT: Duration = Duration::from_secs(10);

fn wait_until(what: &str, done: impl Fn() -> bool) {
    test_util::wait_until(what, WAIT, done);
}

fn send(
    sender: &BingleApiImpl,
    receiver_port: u16,
    payload: &serde_json::Value,
) -> Result<bool, BingleError> {
    sender.send_message_to_network(
        &NetworkEndpoint::new_direct(addr(receiver_port)),
        &test_util::ADDRESS_RECEIVE.to_string(),
        payload.clone(),
        None,
    )
}

#[test]
fn dtls_unregistered_identity_is_rejected_in_engine() {
    test_util::init_test_logging();

    // 1) Setup receiver (server) on an OS-assigned loopback port; resolve its real address after
    // start (no allocate-then-bind race). The sender's own port is irrelevant, so it binds to 0 too.
    let receiver_api = setup_node("identity_receiver", 0, test_util::PASSPHRASE_RECEIVE);
    let receiver_port = test_util::node_loopback_addr(&receiver_api).port();

    // Track received messages on the receiver
    let received_messages = Arc::new(Mutex::new(Vec::new()));
    let received_messages_clone = received_messages.clone();
    receiver_api.access_unsafe_for_tests(|a| {
        a.set_on_message(Some(Arc::new(move |_user_id, _handle, message| {
            received_messages_clone.lock().unwrap().push(message);
        })));
    });

    // 2) Setup sender (client)
    let sender_api = setup_node("identity_sender", 0, test_util::PASSPHRASE_SPEND);

    // 3) The receiver's identity lookup rejects the sender, and counts the lookups of it.
    let rejections = Arc::new(AtomicUsize::new(0));
    let counted = rejections.clone();
    receiver_api.set_id_to_handle_lookup_mock_for_tests(Box::new(move |id| {
        if id == &test_util::ADDRESS_SPEND.to_string() {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        } else {
            Ok(Some(Handle::from("other")))
        }
    }));

    // 4) Send a message
    let payload = json!({ "hello": "world" });
    test_util::first_send_to(
        &sender_api,
        addr(receiver_port),
        test_util::ADDRESS_RECEIVE,
        &payload,
    );

    // 5) Once the receiver has looked the sender up and rejected it, the message must not have
    // been delivered: watch for a moment after the rejection to be sure.
    wait_until("the receiver to look up the sender", || {
        rejections.load(Ordering::SeqCst) > 0
    });
    let watch_until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < watch_until {
        assert!(
            received_messages.lock().unwrap().is_empty(),
            "Message should NOT have been received because identity was rejected by mock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 6) Now the lookup accepts the sender
    receiver_api.set_id_to_handle_lookup_mock_for_tests(Box::new(move |id| {
        if id == &test_util::ADDRESS_SPEND.to_string() {
            Ok(Some(Handle::from("valid_user")))
        } else {
            Ok(None)
        }
    }));

    // 7) Send another message over the session the first one opened
    match send(&sender_api, receiver_port, &payload) {
        Ok(sent) => assert!(sent, "second send was refused"),
        Err(e) => panic!("second send_message_to_network failed: {e:?}"),
    }

    // 8) It is delivered
    wait_until("the accepted message to be delivered", || {
        !received_messages.lock().unwrap().is_empty()
    });
}
