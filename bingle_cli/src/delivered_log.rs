//! The record of messages `logclient` has handed on (issue #724), kept in place of their text so a
//! second copy is still dropped.
//!
//! `bingle_local` drops a second copy of a received message by finding the first in the history
//! with the same sender, signed send time and text (issue #355). Once the sink has a message,
//! `logclient` removes it from the history and keeps here only its id, the time it was handed on
//! and a copy key: a SHA-256 digest of the sender, send time and text, which matches a second copy
//! without keeping the text or the sender. A message without a send time can't be matched as a
//! copy, so it gets no key.
//!
//! An entry expires after [`DELIVERED_EXPIRY_MILLIS`], longer than any redelivery, and a copy arriving
//! after that is treated as new. The record is kept in the state file as the app record
//! [`DELIVERED_RECORD`].

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use bingle_local::api::bingle_local_api::Message;

/// The state-file app record holding the entries:
/// `{"entries": [{"id": "<message id>", "key": "<copy key>" | null, "time": <ms>}, …]}`.
pub const DELIVERED_RECORD: &str = "logclient.delivered";

/// How long an entry is kept, in milliseconds: 30 days. A second copy comes from the sender
/// retrying a live send it didn't see acknowledged, or posting the message to the recipient's
/// Mailbox as well, and the gateway reads its Mailbox within minutes of the post while it is
/// running. 30 days covers that with a wide margin, including a gateway that is down for weeks.
pub const DELIVERED_EXPIRY_MILLIS: i64 = 30 * 24 * 60 * 60 * 1000;

/// One handed-on message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredEntry {
    /// The message's id ([`Message::id`]).
    pub id: String,
    /// Its copy key ([`copy_key`]), or `None` when it had no send time.
    pub key: Option<String>,
    /// When it was handed on (or suppressed, or found at upgrade), in epoch milliseconds.
    pub time: i64,
}

/// The copy key of a message from `sender_handle` with this send time and text: a lower-case hex
/// SHA-256 digest of the three, or `None` without a send time. Two copies of a message get the same
/// key, as they share all three (issue #355).
pub fn copy_key(sender_handle: &str, sent_time: Option<i64>, text: &str) -> Option<String> {
    let sent_time = sent_time?;
    let mut hasher = Sha256::new();
    hasher.update(sender_handle.as_bytes());
    hasher.update([0]);
    hasher.update(sent_time.to_string().as_bytes());
    hasher.update([0]);
    hasher.update(text.as_bytes());
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// The messages `logclient` has handed on, within [`DELIVERED_EXPIRY_MILLIS`].
#[derive(Debug, Default)]
pub struct DeliveredLog {
    entries: Vec<DeliveredEntry>,
}

impl DeliveredLog {
    /// An empty record.
    pub fn new() -> Self {
        Self::default()
    }

    /// Read a stored [`DELIVERED_RECORD`] value. Returns why it can't be read.
    pub fn restore(record: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(record).map_err(|e| e.to_string())?;
        let stored = value["entries"].as_array().ok_or("no entries")?;
        let mut entries = Vec::with_capacity(stored.len());
        for entry in stored {
            let id = entry["id"].as_str().ok_or("an entry without an id")?;
            let time = entry["time"].as_i64().ok_or("an entry without a time")?;
            entries.push(DeliveredEntry {
                id: id.to_string(),
                key: entry["key"].as_str().map(str::to_string),
                time,
            });
        }
        Ok(Self { entries })
    }

    /// The entries as a [`DELIVERED_RECORD`] value.
    pub fn record(&self) -> String {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|e| json!({ "id": e.id, "key": e.key, "time": e.time }))
            .collect();
        json!({ "entries": entries }).to_string()
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> &[DeliveredEntry] {
        &self.entries
    }

    /// Record `message` as handed on at `now`.
    pub fn add(&mut self, message: &Message, now: i64) {
        self.entries.push(DeliveredEntry {
            id: message.id.clone(),
            key: copy_key(&message.sender_handle, message.sent_time, &message.text),
            time: now,
        });
    }

    /// Whether `message` is a copy of one handed on less than [`DELIVERED_EXPIRY_MILLIS`] before
    /// `now`.
    pub fn holds_copy_of(&self, message: &Message, now: i64) -> bool {
        let Some(key) = copy_key(&message.sender_handle, message.sent_time, &message.text) else {
            return false;
        };
        self.entries
            .iter()
            .any(|e| e.key.as_deref() == Some(key.as_str()) && !expired(e.time, now))
    }

    /// Drop the entries older than [`DELIVERED_EXPIRY_MILLIS`] at `now`, returning how many.
    pub fn expire(&mut self, now: i64) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| !expired(e.time, now));
        before - self.entries.len()
    }

    /// Drop the oldest entries until the [`record`](DeliveredLog::record) is at most `max_bytes`
    /// long, returning how many were dropped. An app record has a size limit
    /// ([`APP_RECORD_VALUE_MAX`](bingle_local::api::bingle_local_api_impl::APP_RECORD_VALUE_MAX)),
    /// which a gateway taking well over a thousand messages within the expiry window would reach.
    pub fn trim_to(&mut self, max_bytes: usize) -> usize {
        let before = self.entries.len();
        loop {
            let len = self.record().len();
            if len <= max_bytes || self.entries.is_empty() {
                break;
            }
            // Drop the excess share of entries, at least one, so a large excess needs few passes.
            let excess = (len - max_bytes).div_ceil(len.div_ceil(self.entries.len()));
            self.entries.drain(..excess.clamp(1, self.entries.len()));
        }
        before - self.entries.len()
    }
}

fn expired(time: i64, now: i64) -> bool {
    now.saturating_sub(time) >= DELIVERED_EXPIRY_MILLIS
}
