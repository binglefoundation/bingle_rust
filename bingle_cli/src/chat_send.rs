//! Outbound sending for the `chat` REPL, built on BingleLocal's pending-message model.
//!
//! The REPL persists each typed message as **pending** in the `--state_file` and wakes the shared
//! background sender, [`PendingSender`](bingle_local::api::pending_sender::PendingSender) — the same
//! one the React Native client uses (issue #283). The sender attempts it straight away, keeps a
//! transient failure pending and retries it with per-message backoff, marks a permanent failure
//! terminal, and with the store-and-forward send gate on hands a failed message to the recipient's
//! Mailbox. It runs off the REPL thread and off the session lock, so the prompt returns immediately.
//!
//! This module holds the CLI's side of that: where to send ([`SendTarget`]), how a stored recipient
//! label is delivered ([`ChatDelivery`]), and how outcomes read in the transcript
//! ([`report_line`]).

use std::sync::Arc;
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleApi, BingleError, ProgressCallback, SessionSecurity};
use bingle_local::api::pending_sender::{
    MessageDelivery, NOT_CONNECTED, NotSentReason, SendOutcome, SendReport, ShutdownReport,
};
use serde_json::Value as JsonValue;

/// Where to send: a handle (resolved by the engine) or a raw id/address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendTarget {
    Handle(String),
    Id(String),
}

impl SendTarget {
    /// The recipient label stored in the message log and shown in the transcript.
    pub fn label(&self) -> &str {
        match self {
            SendTarget::Handle(h) => h,
            SendTarget::Id(id) => id,
        }
    }
}

/// Whether a stored recipient label is an account id (an Algorand address: 58 characters of
/// base32) rather than a handle. `--to-id` stores the id itself as the label.
pub fn is_account_id(label: &str) -> bool {
    label.len() == 58
        && label
            .bytes()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
}

/// [`MessageDelivery`] over the live engine: a label that is an account id is sent by id, anything
/// else by handle.
pub struct ChatDelivery<A: BingleApi> {
    api: Arc<A>,
}

impl<A: BingleApi> ChatDelivery<A> {
    /// Deliver through `api`.
    pub fn new(api: Arc<A>) -> Self {
        Self { api }
    }
}

impl<A: BingleApi> MessageDelivery for ChatDelivery<A> {
    fn deliver(
        &self,
        recipient: &str,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        let recipient = recipient.to_string();
        if is_account_id(&recipient) {
            self.api.send_message_to_id(&recipient, message, progress)
        } else {
            self.api
                .send_message_to_handle(&recipient, message, progress)
        }
    }

    fn sent_session(&self, recipient: &str) -> Option<SessionSecurity> {
        let recipient = recipient.to_string();
        let user_id = if is_account_id(&recipient) {
            recipient
        } else {
            // The send just resolved this handle, so the lookup is answered from the handle cache.
            self.api.handle_lookup(&recipient).ok().flatten()?
        };
        self.api.sent_session_security(&user_id)
    }
}

/// How long `chat` waits on exit for an in-flight send and the Mailbox hand-off of whatever is still
/// queued (issue #282): enough for a direct attempt to time out (about 10s) and a post to complete.
pub const EXIT_FLUSH_DEADLINE: Duration = Duration::from_secs(15);

/// The line printed at exit when nothing was queued (issue #401).
pub const NOTHING_QUEUED_LINE: &str = "no queued messages to send";

/// The transcript lines for the exit flush (issue #282): one per message still queued at exit,
/// saying whether it went to the recipient's Mailbox or stays queued for the next session. When
/// nothing was queued it says so, so a quiet exit is never mistaken for a lost message (issue #401).
pub fn shutdown_lines(report: &ShutdownReport) -> Vec<String> {
    if report.forwarded.is_empty() && report.not_sent.is_empty() {
        return vec![NOTHING_QUEUED_LINE.to_string()];
    }
    let retry = "it will be retried next time you start chat";
    let forwarded = report.forwarded.iter().map(|entry| {
        format!(
            "↪ {} is offline; queued to their mailbox — they'll get it when they reconnect",
            entry.recipients.join(", ")
        )
    });
    let not_sent = report.not_sent.iter().map(|(entry, reason)| {
        let to = entry.recipients.join(", ");
        match reason {
            NotSentReason::StoreForwardOff => {
                format!("! message to {to} not delivered (store-and-forward is off); {retry}")
            }
            NotSentReason::PostFailed => {
                format!("! message to {to} could not be posted to the mailbox; {retry}")
            }
            NotSentReason::InFlight => {
                format!("! message to {to} was still sending at exit; {retry}")
            }
            NotSentReason::DeadlineReached => {
                format!("! message to {to} not delivered before exit; {retry}")
            }
        }
    });
    forwarded.chain(not_sent).collect()
}

/// The transcript line when the node stops or starts listening, or `None` when nothing changed
/// (issue #400). `was` is the previous state; `connected_before` is whether the session had
/// connected at least once, so the first connection at startup (already announced by the
/// "Connected — ready to chat." line) is not reported again.
pub fn listening_line(was: bool, now: bool, connected_before: bool) -> Option<&'static str> {
    match (was, now) {
        (true, false) => Some("! connection lost — messages you send will be queued"),
        (false, true) if connected_before => Some("✓ reconnected"),
        _ => None,
    }
}

/// The transcript line for a send outcome, or `None` to stay quiet.
///
/// Every delivery is confirmed, so a delivered message never looks the same as a stuck one (issue
/// #400). A message queued while not connected is reported when it is queued and again when it is
/// handed to the Mailbox. A transient failure is reported once, on the message's first failure,
/// not on every retry.
pub fn report_line(report: &SendReport) -> Option<String> {
    let to = report.recipients.join(", ");
    match (&report.outcome, report.previously_failed) {
        (SendOutcome::Delivered, _) => Some(format!("✓ delivered to {to}")),
        (SendOutcome::Queued(reason), _) => Some(format!(
            "… {reason}; message to {to} queued — it will be sent when the connection is back"
        )),
        (SendOutcome::Forwarded(reason), _) if reason == NOT_CONNECTED => Some(format!(
            "↪ {reason}; message to {to} sent to their mailbox — they'll get it when they next check"
        )),
        (SendOutcome::Forwarded(_), _) => Some(format!(
            "↪ {to} is offline; queued to their mailbox — they'll get it when they reconnect"
        )),
        (SendOutcome::Retrying(reason), false) => Some(format!(
            "! send to {to} not delivered ({reason}); will keep retrying…"
        )),
        (SendOutcome::Retrying(_), true) => None,
        (SendOutcome::Failed(reason), _) => Some(format!("! send to {to} failed: {reason}")),
    }
}
