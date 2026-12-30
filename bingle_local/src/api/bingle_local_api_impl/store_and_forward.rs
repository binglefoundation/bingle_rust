//! Store-and-forward posting on the [`BingleApiLocalImpl`]: the Sidewinder Mailbox client accessor,
//! the send/receive gate accessors, and the post-on-delivery-fail hook (epic #200, stories #212 /
//! #214). Split out of `bingle_local_api_impl` so the orchestration lives beside the sidechain seam
//! rather than in the core API file; as a child module it still reads the implementation's private
//! state (the keypair, config, and the persisted posted-set).

use super::{BingleApiLocalImpl, holds_received_copy};
use crate::api::GlobalBlocklist;
use crate::api::bingle_local_api::{
    BingleLocalApi, MailboxPoll, MailboxPollObserver, MailboxPollProgress, MailboxPollStatus,
    Message,
};
use crate::api::sidewinder;
use algo_ops::AlgoOps;
use bingle_core::api::bingle_api::BingleError;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::crypto::alg::{BingleAuthority, MemoryAuthStates, Schemes};
use bingle_core::crypto::envelope_suite::Suites;
use bingle_core::crypto::format_choice::{
    Choice, EnvelopeFormat, NO_PUBLISHED_SUITES, SendFormat, choose_envelope,
};
use bingle_core::crypto::sealed_envelope::{
    ENVELOPE_V1, ENVELOPE_VERSION, EnvelopeOpenError, EnvelopeReader,
};
use bingle_core::util::deprecation::{self, FormatId, format_standing};
use bingle_core::util::time::now_millis;

use super::local_state::HeldEnvelope;

// Limits on the envelopes kept until an update can read them (#750). The version byte isn't
// authenticated and the sender is inside the part this build can't open, so anyone can post an
// envelope that no update will read: these bound what such junk costs.

/// The most Mailbox messages kept until an update can read them; past that the oldest is dropped.
pub const MAX_HELD_ENVELOPES: usize = 200;
/// Days a kept envelope waits for an update before it is dropped: the deprecation policy's
/// stop-accepting period, by which a sender's newer format has had time to reach every store.
pub const HELD_ENVELOPE_DAYS: u64 = deprecation::STOP_ACCEPTING_DAYS;
/// The largest envelope kept, in bytes. A post-quantum envelope (#751) is a few kilobytes.
pub const MAX_HELD_ENVELOPE_BYTES: usize = 16 * 1024;
/// The newest envelope version kept: a few versions past this build's. A version further ahead is
/// not one a near update would read.
pub const MAX_HELD_ENVELOPE_VERSION: u8 = ENVELOPE_VERSION + 4;

/// Whether an envelope this build couldn't open with `error` is worth keeping for an update: a
/// newer version within reach, not too large. An unknown suite in version 1 is never kept, since
/// version 1 can carry only suite `0x0001`.
pub fn worth_keeping(error: &EnvelopeOpenError, bytes: &[u8]) -> bool {
    matches!(error, EnvelopeOpenError::UnknownVersion(v)
        if *v > ENVELOPE_VERSION && *v <= MAX_HELD_ENVELOPE_VERSION)
        && bytes.len() <= MAX_HELD_ENVELOPE_BYTES
}

/// How long a sender's rekey snapshot stays current. The reader holds none yet, so this only
/// bounds snapshots added later.
const SENDER_AUTH_STATE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(3_600);

/// The reader for Mailbox envelopes of every version this build reads (#751).
///
/// A version 2 envelope's signer is checked against the sender's address. The reader doesn't keep
/// senders' rekey state yet, so it accepts an address's own key, as version 1 does, and refuses a
/// key a rekeyed sender now signs with, until it keeps senders' rekey state (#794).
fn envelope_reader() -> EnvelopeReader {
    let states = std::sync::Arc::new(MemoryAuthStates::new(SENDER_AUTH_STATE_MAX_AGE));
    EnvelopeReader::new(
        Suites::new(),
        Schemes::new(),
        Box::new(BingleAuthority::reading_envelopes(states)),
    )
}
use std::collections::{BTreeMap, HashSet};

/// What a store-and-forward post-on-delivery-fail attempt achieved (#214, #349).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardOutcome {
    /// The send gate is off or no Sidewinder node is configured: nothing was tried.
    Disabled,
    /// The message is posted to every recipient's Mailbox (now or on an earlier attempt).
    Forwarded,
    /// At least one recipient is not yet posted. Carries a human-readable reason, one clause per
    /// outstanding recipient (or one for the whole attempt), for display beside the send failure.
    NotForwarded(String),
}

impl BingleApiLocalImpl {
    /// Build a Sidewinder [`Mailbox`](crate::api::sidewinder::Mailbox) client for the current
    /// keypair (store-and-forward, epic #200). The Mailbox signs its transactions with the same
    /// enrolled account as [`get_algo_ops`](BingleLocalApi::get_algo_ops).
    ///
    /// Returns `Err` when no Sidewinder node is configured (`config.sidewinder` is `None`), when no
    /// keypair is available, or when the connection cannot be established (no reachable node could
    /// be resolved and connected over mutual TLS) — a surfaced error, never a panic. The post-on-fail (#214) and
    /// read-on-reconnect (#215) stories call this to reach the Mailbox.
    pub fn get_mailbox(&self) -> Result<sidewinder::Mailbox, BingleError> {
        let Some(config) = self.config().sidewinder.clone() else {
            return Err(BingleError::Other(
                "no sidewinder node configured for store-and-forward".to_string(),
            ));
        };
        let algo = self.get_algo_ops()?;
        sidewinder::Mailbox::new(algo, config)
    }

    /// Whether the send-side store-and-forward gate is on (epic #200, story #212): the post-on-fail
    /// path (#214) reads this and, when `false`, behaves exactly as today. Exposed so the gate is
    /// observable by that path and by tests.
    pub fn store_and_forward_send(&self) -> bool {
        self.config().store_and_forward_send
    }

    /// Record that envelope format `rank` was used with `address`, so the format choice never goes
    /// below it with that recipient (#750). A lower rank leaves the pin as it is.
    pub fn pin_format(&self, address: &str, rank: u32) {
        if let Ok(mut pins) = self.format_pins.lock() {
            let pin = pins.entry(address.to_string()).or_insert(rank);
            *pin = (*pin).max(rank);
        }
    }

    /// The envelope format rank pinned for `address`, if a format was used with it (#750).
    pub fn pinned_format(&self, address: &str) -> Option<u32> {
        self.format_pins
            .lock()
            .ok()
            .and_then(|pins| pins.get(address).copied())
    }

    /// Whether the receive-side store-and-forward gate is on (epic #200, story #212): the
    /// read-on-reconnect path (#215) reads this and, when `false`, does no polling. Exposed so the
    /// gate is observable by that path and by tests.
    pub fn store_and_forward_receive(&self) -> bool {
        self.config().store_and_forward_receive
    }

    /// Test seam: record a `(message id, handle)` as already posted to a Mailbox, so the
    /// store-and-forward idempotency and persistence (#214) can be exercised without a live node.
    #[doc(hidden)]
    pub fn mark_forwarded_for_tests(&self, message_id: &str, handle: &str) {
        if let Ok(mut g) = self.forwarded_messages.lock() {
            g.insert((message_id.to_string(), handle.to_string()));
        }
    }

    /// Test seam: record a `(message id, handle)` as refused by the Mailbox node (#305), so the
    /// skip-refused behaviour of [`forward_message_to_mailbox`](Self::forward_message_to_mailbox)
    /// can be exercised without a live node.
    #[doc(hidden)]
    pub fn mark_forward_refused_for_tests(&self, message_id: &str, handle: &str) {
        if let Ok(mut g) = self.refused_forwards.lock() {
            g.insert(
                (message_id.to_string(), handle.to_string()),
                "refused for tests".to_string(),
            );
        }
    }

    /// Test seam: record that the Sidewinder node refused this client's identity at `at` (#309), so
    /// the hold-off can be exercised without a live node.
    #[doc(hidden)]
    pub fn mark_mailbox_identity_refused_for_tests(&self, at: std::time::Instant) {
        if let Ok(mut g) = self.mailbox_identity_refused_at.lock() {
            *g = Some(at);
        }
    }

    /// The reason to report while posts are held off by an identity refusal (#309, #349).
    fn identity_refusal_note(&self) -> String {
        match self
            .mailbox_identity_refusal_reason
            .lock()
            .ok()
            .and_then(|g| g.clone())
        {
            Some(reason) => format!("the Mailbox node refused this account ({reason})"),
            None => "the Mailbox node refused this account".to_string(),
        }
    }

    /// Whether Mailbox posts and reads are currently held off because the Sidewinder node refused
    /// this client's identity within the last
    /// [`IDENTITY_REFUSED_BACKOFF`](sidewinder::IDENTITY_REFUSED_BACKOFF) (#309).
    pub fn mailbox_identity_refusal_holds(&self) -> bool {
        match self.mailbox_identity_refused_at.lock() {
            Ok(g) => sidewinder::identity_refusal_holds(*g, std::time::Instant::now()),
            Err(_) => false,
        }
    }

    /// Record an identity refusal by the Sidewinder node and log it once (#309). `reason` is the
    /// node client's message, which names the node and this account's address.
    fn note_mailbox_identity_refused(&self, context: &str, reason: &str) {
        if let Ok(mut g) = self.mailbox_identity_refused_at.lock() {
            *g = Some(std::time::Instant::now());
        }
        if let Ok(mut g) = self.mailbox_identity_refusal_reason.lock() {
            *g = Some(reason.to_string());
        }
        tracing::warn!(
            "[{context}] the Sidewinder node refused this client's identity; store-and-forward is \
             paused for {:?}, not retrying: {reason}",
            sidewinder::IDENTITY_REFUSED_BACKOFF
        );
    }

    /// Test seam: the id of the message stored at `timestamp`, for tests that address messages by
    /// the timestamp they stored them with (issue #209). Panics if there is none.
    #[doc(hidden)]
    pub fn id_of_timestamp_for_tests(&self, timestamp: i64) -> String {
        self.messages
            .lock()
            .ok()
            .and_then(|g| {
                g.iter()
                    .find(|m| m.timestamp == timestamp)
                    .map(|m| m.id.clone())
            })
            .unwrap_or_else(|| panic!("no message stored at timestamp {timestamp}"))
    }

    /// Test seam: the set of `(message id, handle)` pairs already posted to a Mailbox.
    #[doc(hidden)]
    pub fn forwarded_for_tests(&self) -> HashSet<(String, String)> {
        self.forwarded_messages
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Whether the message with this id has been posted to `handle`'s Mailbox (#447).
    pub(crate) fn is_forwarded(&self, message_id: &str, handle: &str) -> bool {
        match self.forwarded_messages.lock() {
            Ok(guard) => guard.contains(&(message_id.to_string(), handle.to_string())),
            Err(e) => {
                tracing::error!("[is_forwarded] Failed to lock forwarded_messages: {}", e);
                false
            }
        }
    }

    /// Whether the message with this id has been posted to at least one recipient's Mailbox, which
    /// makes its delivery route store-and-forward (issue #291).
    pub(crate) fn any_recipient_forwarded(&self, message_id: &str) -> bool {
        match self.forwarded_messages.lock() {
            Ok(guard) => guard.iter().any(|(id, _)| id == message_id),
            Err(e) => {
                tracing::error!(
                    "[any_recipient_forwarded] Failed to lock forwarded_messages: {}",
                    e
                );
                false
            }
        }
    }

    /// Test seam: the resolved Sidewinder Mailbox connection config, so a caller (e.g. the JSI `init`
    /// wiring, story #252) can assert whether the Mailbox was configured, and from which app id,
    /// without a live node.
    #[doc(hidden)]
    pub fn sidewinder_config_for_tests(&self) -> Option<sidewinder::MailboxConfig> {
        self.config().sidewinder.clone()
    }

    /// Post a message whose direct delivery failed to each recipient's Sidewinder Mailbox
    /// (store-and-forward post-on-delivery-fail, epic #200 story #214).
    ///
    /// Best-effort and never affects delivery: gated on the send toggle and a configured Sidewinder
    /// node, it seals the message to each recipient's identity key and `FIFO_APPEND`s it to their
    /// Mailbox. Idempotent per recipient — a `(message id, handle)` already recorded in
    /// `forwarded_messages` (persisted) is skipped, so a retry or restart does not double-post, and a
    /// recipient whose post failed is retried on the next call without re-posting the others. A
    /// missing keypair, an unresolvable handle, a seal failure, or a transport error is logged and
    /// skipped. A recipient whose post the node refused terminally (`rejected` / `expired` /
    /// `failed`, #305) is logged once with the node's reason and not re-posted this session.
    /// `sent_time` is the message's send time (its queue timestamp), sealed in as the
    /// sender-stamped `sent_time`.
    ///
    /// Returns [`ForwardOutcome::Forwarded`] when the message is now posted for **every** recipient
    /// (fully handed off to the sidechain), so the caller can stop retrying direct Bingle delivery;
    /// [`ForwardOutcome::Disabled`] when the gate is off or the node is unconfigured; otherwise
    /// [`ForwardOutcome::NotForwarded`] with why the post did not complete, which the caller keeps
    /// on the message so it can be shown without log access (#349).
    pub(crate) fn forward_message_to_mailbox(
        &self,
        message_id: &str,
        sent_time: i64,
        recipient_handles: &[String],
        text: &str,
    ) -> ForwardOutcome {
        if !sidewinder::should_forward_send(
            self.config().store_and_forward_send,
            self.config().sidewinder.is_some(),
        ) {
            return ForwardOutcome::Disabled;
        }
        let not_forwarded = |reason: String| ForwardOutcome::NotForwarded(reason);
        let lock_failed = |what: &str| {
            tracing::error!("[forward_to_mailbox] Failed to lock {what}");
            not_forwarded(format!("internal error (could not lock {what})"))
        };

        // Recipients of this message not yet posted to a Mailbox.
        let pending: Vec<String> = match self.forwarded_messages.lock() {
            Ok(guard) => {
                sidewinder::pending_forward_recipients(message_id, recipient_handles, &guard)
            }
            Err(_) => return lock_failed("forwarded_messages"),
        };
        // Every recipient already posted: the message is fully handed off to the sidechain.
        if pending.is_empty() {
            return ForwardOutcome::Forwarded;
        }
        // The node refused this client's identity recently: posting cannot succeed yet (#309).
        if self.mailbox_identity_refusal_holds() {
            return not_forwarded(self.identity_refusal_note());
        }
        // Recipients the node refused this session are skipped: re-posting cannot succeed (#305).
        // Their refusal is still reported.
        let mut notes: Vec<String> = Vec::new();
        let pending: Vec<String> = match self.refused_forwards.lock() {
            Ok(refused) => pending
                .into_iter()
                .filter(
                    |h| match refused.get(&(message_id.to_string(), h.clone())) {
                        Some(reason) => {
                            notes.push(refused_note(h, reason));
                            false
                        }
                        None => true,
                    },
                )
                .collect(),
            Err(_) => return lock_failed("refused_forwards"),
        };
        if pending.is_empty() {
            return not_forwarded(notes.join("; "));
        }

        // The sender's Ed25519 private key signs the sealed envelope; without a keypair we cannot seal.
        let passphrase = match self.keypair.lock() {
            Ok(g) => g.as_ref().map(|k| k.passphrase.clone()),
            Err(_) => return lock_failed("keypair"),
        };
        let Some(passphrase) = passphrase else {
            tracing::warn!("[forward_to_mailbox] no keypair; skipping store-and-forward post");
            return not_forwarded("no keypair to sign the post".to_string());
        };
        let private_key = match AlgoOps::seed_from_passphrase(&passphrase) {
            Ok(k) => k,
            Err(e) => {
                tracing::warn!("[forward_to_mailbox] cannot derive signing key ({e}); skipping");
                return not_forwarded(format!("cannot derive the signing key ({e})"));
            }
        };

        // Resolve handles on-chain and post through the sender's Mailbox client.
        let ops = match self.get_algo_ops() {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!("[forward_to_mailbox] no keypair to post ({e}); skipping");
                return not_forwarded(format!("no Algorand client ({e})"));
            }
        };
        let bgl = AlgoBingle::new(ops, self.config().app_id, self.config().asset_id);
        // `mut`: post/pop take `&mut self` — on the discovered transport they fail over to another
        // node and re-resolve, which mutates the retained node set / active client.
        let mut mailbox = match self.get_mailbox() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("[forward_to_mailbox] no mailbox configured ({e}); skipping");
                return not_forwarded(format!("Mailbox unavailable ({e})"));
            }
        };

        for handle in pending {
            // Resolve the recipient handle to their Algorand address (their identity key).
            let address = match bgl.handle_lookup(&handle) {
                Ok(Some(a)) => a,
                Ok(None) => {
                    tracing::warn!(
                        "[forward_to_mailbox] no account for handle '{handle}'; skipping"
                    );
                    notes.push(format!("no account for '{handle}'"));
                    continue;
                }
                Err(e) => {
                    tracing::warn!(
                        "[forward_to_mailbox] handle lookup failed for '{handle}' ({e}); will retry"
                    );
                    notes.push(format!("could not look up '{handle}' ({e})"));
                    continue;
                }
            };
            let recipient_pub = match algo_ops::address_to_byte_key(&address) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(
                        "[forward_to_mailbox] bad recipient address '{address}' ({e}); skipping"
                    );
                    notes.push(format!("invalid address for '{handle}' ({e})"));
                    continue;
                }
            };
            // Choose the format from the keys the recipient has published, never below the format
            // already used with it (#750). No key can be published yet: the post-quantum suite's
            // key is the first, read from the Sidewinder key directory (#793). Version 2 waits
            // for its start date (#751).
            let pinned = self.pinned_format(&address);
            let format = match choose_envelope(
                Some(NO_PUBLISHED_SUITES),
                pinned,
                deprecation::now_secs(),
            ) {
                Choice::Use(format) => format,
                Choice::Wait => {
                    tracing::warn!(
                        "[forward_to_mailbox] the keys '{handle}' published can't be read; will retry"
                    );
                    notes.push(format!(
                        "could not read the keys '{handle}' published; will retry"
                    ));
                    continue;
                }
                Choice::NeedsUpdate => {
                    tracing::warn!(
                        "[forward_to_mailbox] '{handle}' reads no format this app may send"
                    );
                    notes.push(format!(
                        "'{handle}' needs to update Bingler to receive messages while offline"
                    ));
                    continue;
                }
            };
            let sealed = match format {
                EnvelopeFormat::V1X25519 => {
                    bingle_core::crypto::sealed_envelope::seal_from_private_key(
                        private_key,
                        recipient_pub,
                        sent_time,
                        text,
                    )
                }
                EnvelopeFormat::V2X25519 => {
                    bingle_core::crypto::sealed_envelope::seal_v2_from_private_key(
                        private_key,
                        recipient_pub,
                        sent_time,
                        text,
                    )
                }
            };
            let sealed = match sealed {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!(
                        "[forward_to_mailbox] seal failed for '{handle}' ({e}); skipping"
                    );
                    notes.push(format!("could not seal the message for '{handle}' ({e})"));
                    continue;
                }
            };
            match mailbox.try_post(&address, &sealed) {
                Ok(sidewinder::PostOutcome::Posted) => {
                    if let Ok(mut guard) = self.forwarded_messages.lock() {
                        guard.insert((message_id.to_string(), handle.clone()));
                    }
                    self.pin_format(&address, format.rank());
                    tracing::info!(
                        "[forward_to_mailbox] posted message {message_id} to '{handle}' Mailbox"
                    );
                }
                Ok(sidewinder::PostOutcome::Refused { stage, reason }) => {
                    let reason = format!("{stage:?}: {reason}");
                    tracing::warn!(
                        "[forward_to_mailbox] Mailbox post to '{handle}' refused by the node \
                         ({reason}); not retrying this session"
                    );
                    notes.push(refused_note(&handle, &reason));
                    if let Ok(mut guard) = self.refused_forwards.lock() {
                        guard.insert((message_id.to_string(), handle.clone()), reason);
                    }
                }
                Err(e) => {
                    if let Some(reason) = mailbox.identity_refusal() {
                        // The refusal is for this account, not this recipient: stop here.
                        self.note_mailbox_identity_refused("forward_to_mailbox", reason);
                        notes.push(self.identity_refusal_note());
                        break;
                    }
                    tracing::warn!(
                        "[forward_to_mailbox] Mailbox post to '{handle}' failed ({e}); will retry"
                    );
                    notes.push(format!("Mailbox post to '{handle}' failed ({e})"));
                }
            }
        }

        // Fully handed off only when every recipient is now posted.
        let all_posted = match self.forwarded_messages.lock() {
            Ok(guard) => recipient_handles
                .iter()
                .all(|h| guard.contains(&(message_id.to_string(), h.clone()))),
            Err(_) => return lock_failed("forwarded_messages"),
        };
        if all_posted {
            ForwardOutcome::Forwarded
        } else if notes.is_empty() {
            not_forwarded("not every recipient was posted".to_string())
        } else {
            not_forwarded(notes.join("; "))
        }
    }

    /// Drain this user's Sidewinder Mailbox, decrypting and storing each held message
    /// (store-and-forward read-on-reconnect, epic #200 story #215). The
    /// [`poll_mailbox`](BingleLocalApi::poll_mailbox) trait method delegates here.
    ///
    /// Gated on the receive toggle and a configured Sidewinder node. `FIFO_REMOVE_HEAD` (`pop`)
    /// reads-and-drops the head in one operation, so a delivered message is not re-read on the next
    /// poll (at-most-once). Each message is opened with this account's private key
    /// (`sealed_envelope::unseal_with_private_key`), recorded on the local message store via
    /// [`Message::from_opened`] with `delivered_time` stamped now, and the returned batch is sorted by
    /// sender-stamped sent time (#69). Persist-before-drop is at-most-once: `pop` drops on the node
    /// first, so a crash before the next `save` loses that one message (acceptable for v0.0.3).
    ///
    /// Best-effort: the node being unreachable, a keypair being absent, or a message that fails to
    /// decrypt stops / skips without error. Returns the messages read this poll (possibly empty)
    /// and whether the poll reached the node and drained it, could not reach it, or did not run
    /// (issue #358).
    pub(crate) fn poll_mailbox_inner(
        &self,
        observer: &dyn MailboxPollObserver,
    ) -> Result<MailboxPoll, BingleError> {
        if !self.config().store_and_forward_receive || self.config().sidewinder.is_none() {
            return Ok(MailboxPoll::skipped());
        }
        // The node refused this client's identity recently: reading cannot succeed yet (#309).
        if self.mailbox_identity_refusal_holds() {
            return Ok(MailboxPoll::skipped());
        }

        // This account's Ed25519 private key opens envelopes sealed to it; without a keypair we
        // cannot read.
        let passphrase = match self.keypair.lock() {
            Ok(g) => g.as_ref().map(|k| k.passphrase.clone()),
            Err(e) => {
                tracing::error!("[poll_mailbox] Failed to lock keypair: {}", e);
                return Ok(MailboxPoll::skipped());
            }
        };
        let Some(passphrase) = passphrase else {
            tracing::warn!("[poll_mailbox] no keypair; skipping store-and-forward read");
            return Ok(MailboxPoll::skipped());
        };
        let private_key = match AlgoOps::seed_from_passphrase(&passphrase) {
            Ok(k) => k,
            Err(e) => {
                tracing::warn!("[poll_mailbox] cannot derive opening key ({e}); skipping");
                return Ok(MailboxPoll::skipped());
            }
        };

        let ops = match self.get_algo_ops() {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!("[poll_mailbox] no keypair to read ({e}); skipping");
                return Ok(MailboxPoll::skipped());
            }
        };
        let bgl = AlgoBingle::new(ops, self.config().app_id, self.config().asset_id);
        // Our own handle is the recipient of everything in our Mailbox.
        let own_handle = self.sender_handle().ok();

        // Accumulate into a structure kept ordered by `Message::order_time` (#69). The key pairs that
        // time with a read-sequence number, so messages with equal times keep their read order and
        // none are dropped.
        let mut read: BTreeMap<(i64, u64), Message> = BTreeMap::new();
        let mut sequence: u64 = 0;
        // First the envelopes kept because an earlier version couldn't read them (#750), which need
        // no node: any this build reads are opened and stored like new ones; the rest are kept.
        for held in self.take_held_envelopes(deprecation::now_secs()) {
            if let Some(message) = self.open_mailbox_entry(
                private_key,
                &held.bytes,
                held.kept_at,
                &bgl,
                own_handle.as_deref(),
            ) {
                observer.on_poll_progress(MailboxPollProgress::Read(Box::new(message.clone())));
                read.insert((message.order_time(), sequence), message);
                sequence += 1;
            }
        }
        let held_before = self.held_envelope_count();

        // `mut`: post/pop take `&mut self` — on the discovered transport they fail over to another
        // node and re-resolve, which mutates the retained node set / active client.
        // A node is configured, so failing to build the client means none could be resolved or
        // connected: unreachable rather than skipped, so the caller retries soon.
        observer.on_poll_progress(MailboxPollProgress::Connecting);
        let mut mailbox = match self.get_mailbox() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("[poll_mailbox] could not connect to a Mailbox node ({e})");
                return Ok(MailboxPoll {
                    messages: read.into_values().collect(),
                    status: MailboxPollStatus::Unreachable(e.to_string()),
                    held: 0,
                });
            }
        };
        // Read in batches with `take` while the node has it (Sidewinder #626): one transaction, and so
        // one finality wait, per batch rather than per message. Otherwise one `pop` per message, and
        // a last empty one.
        let mut use_take = true;
        let status = loop {
            observer.on_poll_progress(MailboxPollProgress::Reading { read: read.len() });
            let taken = if use_take {
                mailbox.take(sidewinder::MAILBOX_TAKE_BATCH)
            } else {
                Ok(None)
            };
            let step = match taken {
                Ok(Some(batch)) => Ok((batch.messages, batch.more)),
                Ok(None) => {
                    use_take = false;
                    mailbox
                        .pop()
                        .map(|popped| popped.map_or((Vec::new(), false), |b| (vec![b], true)))
                }
                Err(e) => Err(e),
            };
            let (entries, more) = match step {
                Ok(step) => step,
                Err(BingleError::Retryable(reason)) => {
                    tracing::warn!("[poll_mailbox] node not reachable/ready: {reason}; stopping");
                    break MailboxPollStatus::Unreachable(reason);
                }
                Err(e) => match mailbox.identity_refusal() {
                    // The refusal has its own hold-off (#309), so the caller need not retry soon.
                    Some(reason) => {
                        self.note_mailbox_identity_refused("poll_mailbox", reason);
                        break MailboxPollStatus::Skipped;
                    }
                    None => {
                        tracing::warn!("[poll_mailbox] read failed ({e}); stopping");
                        break MailboxPollStatus::Unreachable(e.to_string());
                    }
                },
            };
            for bytes in entries {
                let Some(message) = self.open_mailbox_entry(
                    private_key,
                    &bytes,
                    deprecation::now_secs(),
                    &bgl,
                    own_handle.as_deref(),
                ) else {
                    continue;
                };
                observer.on_poll_progress(MailboxPollProgress::Read(Box::new(message.clone())));
                read.insert((message.order_time(), sequence), message);
                sequence += 1;
            }
            if !more {
                break MailboxPollStatus::Drained;
            }
        };

        // The batch is already ordered by sent time by the map's key.
        Ok(MailboxPoll {
            messages: read.into_values().collect(),
            status,
            held: self.held_envelope_count().saturating_sub(held_before),
        })
    }

    /// Keep an envelope this build can't read, first kept at `kept_at`, to open after an update
    /// (#750). At most [`MAX_HELD_ENVELOPES`] are kept; past that the oldest is dropped.
    fn hold_envelope(&self, bytes: &[u8], kept_at: u64) {
        if let Ok(mut held) = self.held_envelopes.lock() {
            if held.len() >= MAX_HELD_ENVELOPES {
                tracing::warn!(
                    "[poll_mailbox] {MAX_HELD_ENVELOPES} messages are waiting for an update; dropping the oldest"
                );
                held.remove(0);
            }
            held.push(HeldEnvelope {
                bytes: bytes.to_vec(),
                kept_at,
            });
        }
    }

    /// Remove and return every kept envelope, oldest first, dropping those kept for more than
    /// [`HELD_ENVELOPE_DAYS`] by `now` (Unix seconds).
    fn take_held_envelopes(&self, now: u64) -> Vec<HeldEnvelope> {
        let held = self
            .held_envelopes
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        let count = held.len();
        let live: Vec<HeldEnvelope> = held
            .into_iter()
            .filter(|h| now < h.kept_at.saturating_add(HELD_ENVELOPE_DAYS * 86_400))
            .collect();
        if live.len() < count {
            tracing::warn!(
                "[poll_mailbox] dropping {} message(s) no update read within {HELD_ENVELOPE_DAYS} days",
                count - live.len()
            );
        }
        live
    }

    /// How many Mailbox messages are kept until an update can read them (#750). The app can tell
    /// the user to update to read them.
    pub fn held_envelope_count(&self) -> usize {
        self.held_envelopes.lock().map_or(0, |held| held.len())
    }

    /// Keep `bytes` as an envelope waiting for an update since `kept_at` (Unix seconds), as a
    /// Mailbox read does. For tests that load the state with envelopes a newer sender wrote.
    #[doc(hidden)]
    pub fn hold_envelope_for_tests(&self, bytes: &[u8], kept_at: u64) {
        self.hold_envelope(bytes, kept_at);
    }

    /// Open one message read from the Mailbox, attribute it to its sender, and store it, returning it;
    /// `None` when it is dropped. The read already removed it from the node, so a message that cannot
    /// be opened, comes from a blocked sender (bingle_ux_rn #34) or one a moderator blocked (#95), or
    /// copies one already received directly (issue #355) is gone. An envelope in a newer version is
    /// kept instead, with `kept_at` as when it was first kept (#750).
    fn open_mailbox_entry(
        &self,
        private_key: [u8; 32],
        bytes: &[u8],
        kept_at: u64,
        bgl: &AlgoBingle,
        own_handle: Option<&str>,
    ) -> Option<Message> {
        // An envelope version 1 past its stop-accepting cut-off is refused (#750, #753).
        if bytes.first() == Some(&ENVELOPE_V1)
            && !format_standing(FormatId::EnvelopeV1, deprecation::now_secs()).may_accept()
        {
            tracing::warn!(
                "[poll_mailbox] dropping a message in envelope version 1, which is retired"
            );
            return None;
        }
        let opened = match envelope_reader().open_with_private_key(private_key, bytes) {
            Ok(o) => o,
            // A newer sender used a version this build can't read. The read removed it from the
            // node, so keep it to open after an update rather than lose it (#750).
            Err(e) if worth_keeping(&e, bytes) => {
                tracing::warn!(
                    "[poll_mailbox] keeping a message this version can't read ({e}) until an update"
                );
                self.hold_envelope(bytes, kept_at);
                return None;
            }
            Err(e) => {
                tracing::warn!("[poll_mailbox] failed to open a mailbox message ({e}); dropping");
                return None;
            }
        };

        // Attribute the message to the sender's handle, resolved from the authenticated sender
        // address; fall back to the address string when the handle cannot be resolved.
        let sender_address = algo_ops::byte_key_to_address(&opened.sender_id).ok();
        if self.is_mailbox_sender_blocked(sender_address.as_deref()) {
            tracing::info!(
                "[poll_mailbox] dropping a message from blocked sender {:?}",
                sender_address
            );
            return None;
        }
        // One read of the sender's local state gives both its handle and whether a moderator has
        // blocked it (#95).
        let lookup = sender_address
            .as_deref()
            .map(|addr| bgl.account_standing(self.config().app_id, addr));
        // A blocklist switched off (#531) passes every message.
        let global_block = self.config().global_block.clone();
        let blocklist = global_block
            .as_deref()
            .and_then(GlobalBlocklist::when_enabled);
        if let (Some(blocklist), Some(addr), Some(lookup)) = (blocklist, &sender_address, &lookup) {
            let blocked = blocklist.is_blocked(addr, |_| match lookup {
                Ok(standing) => Ok(standing.as_ref().map(|standing| standing.blocked)),
                Err(e) => Err(e.to_string()),
            });
            if blocked {
                tracing::info!(
                    "[poll_mailbox] dropping a message from {addr}, which a moderator has blocked"
                );
                return None;
            }
        }
        let sender_handle = lookup
            .and_then(|lookup| lookup.ok().flatten())
            .and_then(|standing| standing.handle)
            .or_else(|| sender_address.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let recipient_handles = own_handle.map(|h| vec![h.to_string()]).unwrap_or_default();
        let message = Message::from_opened(&opened, sender_handle, recipient_handles, now_millis());

        // Persist-before-drop (at-most-once): record it locally now, as the read removed it from the
        // node.
        if !self.record_mailbox_message(message.clone()) {
            return None;
        }
        Some(message)
    }

    /// Store a message read from the Mailbox, and return whether it was stored. A copy of a
    /// message already received directly is dropped and returns `false` (issue #355); the pop has
    /// already removed it from the node. The message store is written to disk on the caller's next
    /// `save`. Public for tests, which cannot run a Mailbox read without a node.
    #[doc(hidden)]
    pub fn record_mailbox_message(&self, message: Message) -> bool {
        let Ok(mut guard) = self.messages.lock() else {
            tracing::error!("[poll_mailbox] Failed to lock messages; the message is not stored");
            return true;
        };
        if holds_received_copy(
            &guard,
            &message.sender_handle,
            message.sent_time,
            &message.text,
        ) {
            tracing::debug!(
                "[poll_mailbox] dropping a copy from {} sent at {:?}, already received",
                message.sender_handle,
                message.sent_time
            );
            return false;
        }
        guard.push(message);
        true
    }
}

/// The reason reported for a recipient whose Mailbox post the node refused (#305, #349).
fn refused_note(handle: &str, reason: &str) -> String {
    format!("the Mailbox node refused the post to '{handle}' ({reason})")
}
