//! Log formatting leaves out what the user wrote (issue #558).
use std::sync::{Arc, Mutex};

use crate::util::message_mocks::unknown_endpoint;
use crate::util::reusable_mock_api::{MockApiBoth, to_weak_api_both};
use bingle_core::messages::handlers::{DefaultPrintingHandler, MessageHandler};
use bingle_core::messages::marshal::{from_json_value, to_json_value};
use bingle_core::messages::router::Router;
use bingle_core::util::logging::LogMessage;
use serde_json::{Value, json};

/// Every message carries this word in each field a user's content can reach.
const PRIVATE: &str = "xyzzy";

fn private_messages() -> Vec<Value> {
    vec![
        json!({"text": "xyzzy plain", "sent_time": 5, "signature": "xyzzy sig"}),
        json!({"app": null, "type": null, "text": "xyzzy nulls"}),
        json!({"app": "ping", "type": "ping", "text": "xyzzy ping", "responseTag": "t1",
               "data": {"deep": ["xyzzy"]}}),
        json!({"app": "ping", "type": "response", "verifiedId": "ID", "text": "ACK: xyzzy"}),
        json!({"app": "custom", "type": "note", "body": "xyzzy body", "xyzzy_key": 1}),
        json!({"nested": [{"text": "xyzzy"}]}),
        json!("xyzzy bare string"),
        json!(["xyzzy"]),
    ]
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything `f` logs on this thread, at every level.
fn logged(f: impl FnOnce()) -> String {
    let logs = LogCapture::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = logs.0.lock().unwrap().clone();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
pub fn neither_display_nor_debug_shows_user_content() {
    for value in private_messages() {
        let msg = from_json_value(value.clone()).expect("a message");
        for line in [
            format!("{}", LogMessage(&value)),
            format!("{:?}", LogMessage(&value)),
            format!("{:?}", Some(LogMessage(&value))),
            format!("{:?}", msg),
            format!("{:#?}", msg),
        ] {
            assert!(!line.contains(PRIVATE), "{value} logged as {line}");
        }
    }
}

#[test]
pub fn inner_message_types_redact_too() {
    use bingle_core::messages::types::{Message, PingMessage};
    for value in private_messages() {
        let line = match from_json_value(value).expect("a message") {
            Message::PlainText(inner) => format!("{inner:?}"),
            Message::Ping(PingMessage::Ping(inner)) => format!("{inner:?}"),
            Message::Ping(PingMessage::Response(inner)) => format!("{inner:?}"),
            _ => continue,
        };
        assert!(!line.contains(PRIVATE), "{line}");
    }
}

#[test]
pub fn kind_tag_and_size_stay_visible() {
    let plain = json!({"text": "four", "sent_time": 5});
    let line = LogMessage(&plain).to_string();
    assert!(line.starts_with("PlainText("), "{line}");
    assert!(line.contains("<4 bytes>") && line.contains("5"), "{line}");

    let ping = json!({"app": "ping", "type": "ping", "responseTag": "t1"});
    let line = LogMessage(&ping).to_string();
    assert!(line.starts_with("Ping(") && line.contains("t1"), "{line}");

    let custom = json!({"app": "custom", "type": "note", "body": "b"});
    let line = LogMessage(&custom).to_string();
    assert!(line.starts_with("Unknown(app=custom type=note <"), "{line}");
}

#[test]
pub fn protocol_messages_keep_their_fields() {
    let relay = json!({"type": "TriangleTest1Response", "no_corner_node": true});
    let typed = from_json_value(relay.clone()).expect("a message");
    let line = format!("{typed:?}");
    assert!(line.starts_with("Relay("), "{line}");
    assert!(line.contains("TriangleTest1Response"), "{line}");
}

#[test]
pub fn serialization_is_unchanged() {
    let value = json!({"text": "xyzzy plain", "sent_time": 5, "signature": "xyzzy sig"});
    let msg = from_json_value(value.clone()).expect("a message");
    assert_eq!(to_json_value(&msg), value);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn routing_a_message_logs_no_user_content() {
    for value in private_messages() {
        let msg = from_json_value(value.clone()).expect("a message");
        // No on_message callback, so the fallback lines that print the message run too.
        let router = Arc::new(Router::new(to_weak_api_both(MockApiBoth::new())));
        let output = logged(|| {
            Router::with_current_router(router.clone(), || {
                router.route(
                    &DefaultPrintingHandler,
                    &msg,
                    "from-handle",
                    &unknown_endpoint(),
                );
            });
            DefaultPrintingHandler.on_unimplemented(&msg);
        });
        assert!(output.contains("dispatch_message"), "nothing captured");
        assert!(!output.contains(PRIVATE), "{value} logged as {output}");
    }
}
