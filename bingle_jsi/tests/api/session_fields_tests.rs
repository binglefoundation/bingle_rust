//! A message received over a live session carries the session's cipher suite (issue #292),
//! DTLS (Datagram Transport Layer Security) version and key exchange group (issue #773), as the
//! engine set them, to the host's message callback and to the stored message `getMessages` returns.

use super::message_queue_integration_tests::mock_api;
use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
use bingle_jsi::api::bingle_jsi_api_impl::BingleJsiApiImpl;
use bingle_jsi::api::callback::MessageCallback;
use bingle_jsi::api::types::BingleMessage;
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::bingle_local_api_impl::{BingleApiLocalImpl, LocalApiConfig};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Records the messages the host is given.
struct RecordingCallback {
    received: Arc<Mutex<Vec<BingleMessage>>>,
}

impl MessageCallback for RecordingCallback {
    fn on_message(&self, _sender_id: String, _sender_handle: String, message: BingleMessage) {
        self.received.lock().expect("received lock").push(message);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_live_message_carries_the_session_fields_to_the_host_and_the_store() {
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let boxed: Arc<Mutex<Box<dyn BingleLocalApi>>> = Arc::new(Mutex::new(Box::new(local)));
    let jsi: Arc<BingleJsiApiImpl> =
        BingleJsiApiImpl::init_for_tests(mock_api(vec![], 0), Some(boxed));
    let received = Arc::new(Mutex::new(Vec::new()));
    jsi.set_message_callback(Box::new(RecordingCallback {
        received: received.clone(),
    }));

    // The message as the engine routes it, with the session fields it set.
    jsi.receive_live_message_for_tests(
        "ALICEID".to_string(),
        "alice".to_string(),
        json!({
            "text": "hello",
            "cipher_suite": "TLS_AES_256_GCM_SHA384",
            "protocol_version": "DTLSv1.3",
            "key_exchange_group": "X25519MLKEM768",
        }),
    );

    let received = received.lock().expect("received lock");
    assert_eq!(received.len(), 1, "the host is told once");
    let shown = &received[0];
    assert_eq!(
        shown.cipher_suite.as_deref(),
        Some("TLS_AES_256_GCM_SHA384")
    );
    assert_eq!(shown.protocol_version.as_deref(), Some("DTLSv1.3"));
    assert_eq!(shown.key_exchange_group.as_deref(), Some("X25519MLKEM768"));

    let stored = jsi.get_messages().expect("messages");
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].cipher_suite.as_deref(),
        Some("TLS_AES_256_GCM_SHA384")
    );
    assert_eq!(stored[0].protocol_version.as_deref(), Some("DTLSv1.3"));
    assert_eq!(
        stored[0].key_exchange_group.as_deref(),
        Some("X25519MLKEM768")
    );
}
