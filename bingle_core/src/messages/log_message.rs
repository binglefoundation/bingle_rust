//! Message formatting for logs, without what the user wrote (issue #558).
//!
//! Log lines format messages only through these, so message text never reaches a log, whatever
//! its level. The `Debug` of [`Message`] and of the message types that carry user text redacts too.

use std::fmt;

use serde_json::{Map, Value as JsonValue};

use crate::messages::marshal::{from_json_value, to_json_value};
use crate::messages::types::{Message, PingPing, PingResponse, PlainTextMessage};

/// Fields that hold what the user wrote. The signature covers the text, so it would let a reader
/// confirm a guess at a short message.
const PRIVATE_FIELDS: [&str; 3] = ["text", "data", "signature"];

/// Displays message JSON for a log line, showing its kind and size but no user content.
pub struct LogMessage<'a>(pub &'a JsonValue);

impl fmt::Display for LogMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match from_json_value(self.0.clone()) {
            Ok(msg) => fmt::Debug::fmt(&msg, f),
            Err(_) => write_unknown(f, self.0),
        }
    }
}

/// Like the `Display` form, so `{:?}` is as safe as `{}`.
impl fmt::Debug for LogMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Displays a raw payload, as sent or received, for a log line: message JSON goes through
/// [`LogMessage`], and anything else shows only its size.
pub struct LogPayload<'a>(pub &'a [u8]);

impl fmt::Display for LogPayload<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_json::from_slice::<JsonValue>(self.0) {
            Ok(value) => fmt::Display::fmt(&LogMessage(&value), f),
            Err(_) => write!(f, "<{} bytes>", self.0.len()),
        }
    }
}

/// Like the `Display` form, so `{:?}` is as safe as `{}`.
impl fmt::Debug for LogPayload<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

fn size_of(value: &JsonValue) -> usize {
    match value {
        JsonValue::String(s) => s.len(),
        other => other.to_string().len(),
    }
}

fn redact(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(map) => JsonValue::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let value = if PRIVATE_FIELDS.contains(&key.as_str()) && !value.is_null() {
                        JsonValue::String(format!("<{} bytes>", size_of(&value)))
                    } else {
                        redact(value)
                    };
                    (key, value)
                })
                .collect::<Map<_, _>>(),
        ),
        JsonValue::Array(items) => JsonValue::Array(items.into_iter().map(redact).collect()),
        other => other,
    }
}

/// An unknown message's fields belong to the application, so only its kind and size are shown.
fn write_unknown(f: &mut fmt::Formatter<'_>, value: &JsonValue) -> fmt::Result {
    let name = |key: &str| value.get(key).and_then(JsonValue::as_str).unwrap_or("none");
    write!(
        f,
        "Unknown(app={} type={} <{} bytes>)",
        name("app"),
        name("type"),
        size_of(value)
    )
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Message::PlainText(_) => "PlainText",
            Message::Relay(_) => "Relay",
            Message::Ddb(_) => "Ddb",
            Message::Ping(_) => "Ping",
            Message::Mutex(_) => "Mutex",
            Message::ReportFail(_) => "ReportFail",
            Message::Unknown(value) => return write_unknown(f, value),
        };
        write!(f, "{}({})", kind, redact(to_json_value(self)))
    }
}

impl fmt::Debug for PlainTextMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_redacted(f, "PlainTextMessage", serde_json::to_value(self))
    }
}

impl fmt::Debug for PingPing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_redacted(f, "PingPing", serde_json::to_value(self))
    }
}

impl fmt::Debug for PingResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_redacted(f, "PingResponse", serde_json::to_value(self))
    }
}

fn write_redacted(
    f: &mut fmt::Formatter<'_>,
    name: &str,
    value: serde_json::Result<JsonValue>,
) -> fmt::Result {
    match value {
        Ok(value) => write!(f, "{}({})", name, redact(value)),
        Err(_) => write!(f, "{}(<unprintable>)", name),
    }
}
