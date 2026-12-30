//! The [`BingleLocalApi`] trait and the data types it stores: [`Contact`], [`Message`],
//! [`Keypair`], [`KeypairStatus`], and [`ContactSource`].

use base64::{Engine as _, engine::general_purpose};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use bingle_core::api::bingle_api::{BingleError, SendFailureKind, SessionSecurity};
use bingle_core::crypto::sealed_envelope::{OpenedMessage, suite_name};

/// Enum describing how a contact was added to the local store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContactSource {
    /// The contact was added explicitly by the user.
    Manual,
    /// The contact was learned from an incoming message.
    Received,
}

/// Contact information stored locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    /// The contact's registered handle.
    pub handle: String,
    /// The contact's Algorand account id.
    pub id: String,
    /// Arbitrary additional fields (e.g., platform-specific metadata).
    pub fields: HashMap<String, String>,
}

/// How a stored message travelled between the two clients (issue #291).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryRoute {
    /// Over a live Bingle DTLS session between the two clients.
    Direct,
    /// Through a Sidewinder Mailbox: posted there by the sender and read by the recipient later.
    StoreAndForward,
}

/// A fresh message id (issue #209): the hex of 16 random bytes, the same form as a Mailbox
/// envelope's `message_id`.
pub fn new_message_id() -> String {
    let mut bytes = [0u8; 16];
    // getrandom draws from the OS CSPRNG; on the astronomically unlikely failure fall back to a
    // time-derived value rather than fail to store the message.
    if getrandom::getrandom(&mut bytes).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes.copy_from_slice(&now.to_le_bytes());
    }
    hex_id(&bytes)
}

/// The id of a message stored before message ids existed (issue #209). Its `timestamp` was its
/// unique key then, so the id is derived from it and stays the same every time the state is loaded.
pub fn legacy_message_id(timestamp: i64) -> String {
    format!("legacy-{timestamp}")
}

/// Lower-case hex of a message id's bytes.
fn hex_id(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Message record stored locally.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// The message's stable identifier (issue #209), the key for
    /// [`update_message_status`](BingleLocalApi::update_message_status) and the senders' retry
    /// state. A message read from a Mailbox keeps its envelope's `message_id` (in hex); one created
    /// locally gets a fresh [`new_message_id`]. A message stored before ids existed is given
    /// [`legacy_message_id`] on load. `serde(default)` so older message files still load.
    #[serde(default)]
    pub id: String,
    /// Handle of the account that sent the message.
    pub sender_handle: String,
    /// Handles of the recipients the message was addressed to.
    pub recipient_handles: Vec<String>,
    /// The time (epoch milliseconds) this client stored the message: its queue time for a message it
    /// sent, its arrival time for one it received.
    ///
    /// Neither the ordering key (use [`order_time`](Message::order_time), issue #69) nor the
    /// identity key (use [`id`](Message::id), issue #209); kept as the time the message was stored,
    /// which `order_time` falls back to. Marked deprecated on the TypeScript `Message`.
    pub timestamp: i64,
    /// The message body.
    pub text: String,
    /// The cipher suite that protected the message in transit (issue #292): for a message received
    /// over a live session, the suite negotiated for that DTLS session; for one read from a
    /// Sidewinder Mailbox, the suite of its sealed envelope. For a message this client sent (issue
    /// #295): the suite of the session that delivered it, or the envelope's suite when it was
    /// handed to a Mailbox; `None` while it is pending or failed. Derived by each client; not
    /// transmitted on the wire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cipher_suite: Option<String>,
    /// The DTLS (Datagram Transport Layer Security) version of the live session the message
    /// arrived on, "DTLSv1.2" or "DTLSv1.3" (issue #773), or, for a message this client sent, of
    /// the session that delivered it (issue #295). Derived like
    /// [`cipher_suite`](Message::cipher_suite); `None` for a message read from or handed to a
    /// Mailbox, one pending or failed, and one stored before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    /// The key exchange group of that session (issue #773): "X25519MLKEM768" when it was
    /// post-quantum, or a classical group such as "X25519". `None` when
    /// [`protocol_version`](Message::protocol_version) is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_exchange_group: Option<String>,
    /// Delivery progress from 0.0 to 1.0, where 1.0 means completed, sent, or permanently failed.
    #[serde(default)]
    pub progress: Option<f32>,
    /// Human-readable reason the send failed, when one is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// Typed cause of the send failure (issue #99), set alongside `failure_reason` when a send
    /// fails. `None` while pending or delivered. `serde(default)` so message files written before
    /// this field existed still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<SendFailureKind>,
    /// Sender-stamped send time (epoch milliseconds), covered by the sender's
    /// [`signature`](Message::signature): carried inside the Sidewinder store-and-forward envelope
    /// (issue #204), or on a live message from a sender that signs (issue #94). `None` for a
    /// message sent by this client, or from a client that predates signing. Consumed by sent-time
    /// ordering (issue #69). `serde(default)` so older message files still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_time: Option<i64>,
    /// Receiver's local clock (epoch milliseconds) at the moment the message was fetched and opened
    /// from the Sidewinder Mailbox (issue #204). This is stamped locally — it is not carried on
    /// either transport (neither the live Bingle DTLS session nor the store-and-forward envelope).
    /// `None` for messages not delivered via store-and-forward. `serde(default)` so older message
    /// files still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_time: Option<i64>,
    /// Base64-encoded Ed25519 sender signature over
    /// `canonical_signed_message(sender, recipient, sent_time, text)`, kept for later attachment to
    /// a content report (issue #94): from the store-and-forward envelope, or from a live message.
    /// `None` for a message sent by this client, or from a client that predates signing.
    /// `serde(default)` so older message files still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// How the message was delivered (issue #291). Set once a sent message completes or a received
    /// one is stored; `None` while a send is pending or after it failed. A message has one route:
    /// with several recipients it is [`DeliveryRoute::StoreAndForward`] when any of them was reached
    /// through a Mailbox. `serde(default)` so older message files still load (as `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_route: Option<DeliveryRoute>,
    /// Why the store-and-forward post of this failing message did not complete (issue #349): set
    /// while a send is failing, the send gate is on, and the Mailbox post did not reach every
    /// recipient; `None` otherwise, and cleared once the message is delivered or handed off. Shown
    /// beside [`failure_reason`](Message::failure_reason) by
    /// [`display_failure_reason`](Message::display_failure_reason). `serde(default)` so older
    /// message files still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_and_forward_failure: Option<String>,
}

/// How a Mailbox poll ended (issue #358).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailboxPollStatus {
    /// The poll reached the node and read the Mailbox until it was empty.
    Drained,
    /// The poll could not reach a node, or the node failed partway; the reason says why. Messages
    /// read before the failure are still returned and stored.
    Unreachable(String),
    /// The poll did not run: the receive gate is off, no node is configured, there is no keypair,
    /// or the node recently refused this account (#309).
    Skipped,
}

/// The result of [`BingleLocalApi::poll_mailbox_outcome`] (issue #358): the messages read this poll,
/// sorted by sent time, and how the poll ended.
#[derive(Debug, Clone, PartialEq)]
pub struct MailboxPoll {
    /// The messages read and stored this poll (possibly empty).
    pub messages: Vec<Message>,
    /// How the poll ended.
    pub status: MailboxPollStatus,
    /// Envelopes read this poll in a format this build can't read, now kept until an update can
    /// open them (issue #750). The caller saves the state when this or `messages` isn't empty.
    pub held: usize,
}

impl MailboxPoll {
    /// A poll that did not run.
    pub fn skipped() -> Self {
        Self::empty(MailboxPollStatus::Skipped)
    }

    /// A poll that read nothing and ended with `status`.
    pub fn empty(status: MailboxPollStatus) -> Self {
        Self {
            messages: Vec::new(),
            status,
            held: 0,
        }
    }
}

/// A step of a Mailbox poll, reported to a [`MailboxPollObserver`] as it happens (bingle_rust
/// #447), so a host can show how far a check has got rather than waiting for the whole drain.
#[derive(Debug, Clone, PartialEq)]
pub enum MailboxPollProgress {
    /// Connecting to a Mailbox node: resolving it from the chain and opening mutual TLS.
    Connecting,
    /// Reading the next message from the Mailbox, after `read` messages read so far this poll.
    /// Each read is a sidechain transaction that waits to finalise, so this can take a while.
    Reading {
        /// Messages read and stored so far this poll.
        read: usize,
    },
    /// A message was read from the Mailbox and stored. It also appears in the poll's result.
    Read(Box<Message>),
}

/// Receives the steps of a Mailbox poll as they happen (bingle_rust #447). Called on the polling
/// thread while the poll runs, so an implementation must return promptly and must not call back
/// into the local API.
pub trait MailboxPollObserver {
    /// Called for each step of the poll, in order.
    fn on_poll_progress(&self, progress: MailboxPollProgress);
}

/// A [`MailboxPollObserver`] that ignores every step, for a caller that only wants the result.
pub struct IgnoreMailboxPollProgress;

impl MailboxPollObserver for IgnoreMailboxPollProgress {
    fn on_poll_progress(&self, progress: MailboxPollProgress) {
        let _ = progress;
    }
}

/// A send failure reason with the store-and-forward failure, when there is one, appended in
/// brackets (issue #349), for example
/// `Recipient unreachable — will keep retrying (store-and-forward failed: no account for 'bob')`.
pub fn with_store_and_forward_failure(reason: &str, store_and_forward: Option<&str>) -> String {
    match store_and_forward {
        Some(sf) => format!("{reason} (store-and-forward failed: {sf})"),
        None => reason.to_string(),
    }
}

impl Message {
    /// The failure reason to show the user (issue #349): [`failure_reason`](Message::failure_reason)
    /// with the [`store_and_forward_failure`](Message::store_and_forward_failure) appended, so a
    /// device without log access can see why the message was not handed off to the Mailbox.
    pub fn display_failure_reason(&self) -> Option<String> {
        self.failure_reason.as_deref().map(|reason| {
            with_store_and_forward_failure(reason, self.store_and_forward_failure.as_deref())
        })
    }

    /// The time to order this message by (issue #69): the sender's [`sent_time`](Message::sent_time)
    /// when known, else the [`delivered_time`](Message::delivered_time) a Mailbox read stamped, else
    /// [`timestamp`](Message::timestamp). For a message this client sent, `timestamp` is its queue
    /// time, which is also the time it was signed with (issue #94).
    pub fn order_time(&self) -> i64 {
        self.sent_time
            .or(self.delivered_time)
            .unwrap_or(self.timestamp)
    }

    /// Builds a received message record from an opened store-and-forward envelope (issue #204).
    ///
    /// Carries the sender-stamped [`sent_time`](Message::sent_time) and the retained
    /// [`signature`](Message::signature) (base64-encoded) from the envelope, and records
    /// [`delivered_time`](Message::delivered_time) — the receiver's clock at fetch, which is not on
    /// either transport, so the caller passes it in. The arrival `timestamp` is set to
    /// `delivered_time`, `progress` to `1.0` (a received message is complete), and
    /// [`delivery_route`](Message::delivery_route) to [`DeliveryRoute::StoreAndForward`], and
    /// [`cipher_suite`](Message::cipher_suite) to the name of the envelope's suite (issue #292).
    ///
    /// `sender_handle` and `recipient_handles` are resolved by the caller: the envelope carries the
    /// sender's Ed25519 identity, and mapping that to a registered handle is a chain lookup outside
    /// this pure conversion. Wiring this into the Mailbox read path is orchestration (issue #200).
    #[doc(hidden)]
    pub fn from_opened(
        opened: &OpenedMessage,
        sender_handle: String,
        recipient_handles: Vec<String>,
        delivered_time: i64,
    ) -> Message {
        Message {
            id: hex_id(&opened.message_id),
            sender_handle,
            recipient_handles,
            timestamp: delivered_time,
            text: opened.text.clone(),
            // The Mailbox counterpart of the DTLS suite the engine injects into a live message.
            cipher_suite: suite_name(opened.suite_id).map(str::to_string),
            protocol_version: None,
            key_exchange_group: None,
            progress: Some(1.0),
            failure_reason: None,
            failure_kind: None,
            sent_time: Some(opened.sent_time),
            delivered_time: Some(delivered_time),
            signature: Some(general_purpose::STANDARD.encode(opened.signature)),
            delivery_route: Some(DeliveryRoute::StoreAndForward),
            store_and_forward_failure: None,
        }
    }
}

/// Generated Algorand keypair details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keypair {
    /// Algorand address (public id)
    pub id: String,
    /// Algorand mnemonic passphrase
    pub passphrase: String,
}

/// Required ALGO balance (in ALGOs) for a keypair to be considered funded.
pub const REQUIRED_ALGO: f64 = 1.5;

/// Result of checking the keypair status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeypairStatus {
    /// The status string: `None`, `UNFUNDED`, `FUNDED`, `ACTIVE`, or `UPGRADE_REQUIRED`.
    pub status: String,
    /// The Algorand account id, when a keypair exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The registered handle, when the account is `ACTIVE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// For an `UNFUNDED` account, the top-up (in ALGOs) needed to reach the funding target.
    #[serde(rename = "requiredAlgo", skip_serializing_if = "Option::is_none")]
    pub required_algo: Option<f64>,
    /// True when this is a last-known status returned during a blockchain outage rather than a
    /// fresh read (issue #18 A2 / #31). Lets the UI show "account status unavailable" instead of
    /// implying the cached value was just confirmed on-chain. Defaults to false (a fresh read).
    #[serde(default)]
    pub stale: bool,
}

/// The runtime-adjustable messaging settings: the store-and-forward gates and the give-up notify
/// nudge (epic #200, story #242). Read back via [`messaging_settings`](BingleLocalApi::messaging_settings)
/// and changed on a live session via [`set_store_and_forward`](BingleLocalApi::set_store_and_forward)
/// / [`set_notify`](BingleLocalApi::set_notify), so a Settings screen can toggle these privacy-sensitive
/// options without a full re-init. The Sidewinder endpoint/token (or app-id discovery) stays init-only —
/// endpoints are build/deploy configuration, not user settings — so they are not represented here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagingSettings {
    /// Send-side store-and-forward gate: post a sealed message to the recipient's Mailbox on give-up.
    pub store_and_forward_send: bool,
    /// Receive-side store-and-forward gate: poll our own Mailbox for messages forwarded to us.
    pub store_and_forward_receive: bool,
    /// Whether the give-up nudge to the notify gateway is enabled (only fires when a gateway URL is
    /// also set — see [`notify_gateway_url`](MessagingSettings::notify_gateway_url)).
    pub notify_on_giveup: bool,
    /// The notify gateway base URL; `None` leaves the nudge dormant even when
    /// [`notify_on_giveup`](MessagingSettings::notify_on_giveup) is set.
    pub notify_gateway_url: Option<String>,
}

/// Trait describing the local API for storing messages and contacts.
/// Do not provide default method implementations per project guidelines.
pub trait BingleLocalApi: Send + Sync {
    /// Generate a new Algorand keypair (id and passphrase) and set it as current.
    ///
    /// With a key store that syncs through iCloud Keychain, a different synced key already stored
    /// isn't replaced: replacing it removes that account from every device on the user's Apple
    /// Account. The call fails with [`BingleError::SyncedKeyWouldBeReplaced`], carrying the stored
    /// address, and changes nothing (issue #452). The same as
    /// [`generate_keypair_replacing(false)`](BingleLocalApi::generate_keypair_replacing).
    fn generate_keypair(&mut self) -> Result<Keypair, BingleError>;

    /// [`generate_keypair`](BingleLocalApi::generate_keypair), replacing a different synced key
    /// when `replace_synced_key` is set, once the user agrees (issue #452). The file store ignores
    /// it.
    fn generate_keypair_replacing(
        &mut self,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleError>;

    /// Import an existing account from its 25-word Algorand mnemonic `passphrase` and set it
    /// as current. Validates the mnemonic and derives the account id, then clears any memoized
    /// ACTIVE handle/status so `keypair_status` re-resolves from chain (the imported account may
    /// already be registered). Errors if `passphrase` is not a valid mnemonic. Never logs the
    /// passphrase. A different synced key isn't replaced, as for
    /// [`generate_keypair`](BingleLocalApi::generate_keypair).
    fn import_keypair(&mut self, passphrase: String) -> Result<Keypair, BingleError>;

    /// [`import_keypair`](BingleLocalApi::import_keypair), replacing a different synced key when
    /// `replace_synced_key` is set (issue #452).
    fn import_keypair_replacing(
        &mut self,
        passphrase: String,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleError>;

    /// Inspect the account a 25-word Algorand mnemonic `passphrase` belongs to, without importing
    /// it (issue #388): derive its address and resolve its on-chain status (`ACTIVE`, `FUNDED` or
    /// `UNFUNDED`, with the same checks as [`keypair_status`](BingleLocalApi::keypair_status)) on
    /// the configured network. The stored keypair, cached `AlgoOps` and memoized status are left
    /// untouched. Errors as `import_keypair` does if `passphrase` is not a valid mnemonic, and
    /// returns a failed chain read as an error rather than any last-known status. Never logs the
    /// passphrase.
    fn inspect_passphrase(&self, passphrase: String) -> Result<KeypairStatus, BingleError>;

    /// Start a handle clash recovery (issue #344): return the pending recovery keypair, the fresh
    /// account the current one moves to, generating it if none is pending. It is kept beside the
    /// current keypair, not in place of it, and persisted with it, so a recovery interrupted after
    /// signing (when the current account may already have closed into it) resumes with both keys.
    /// Generated offline; errors if there is no current keypair to recover.
    fn begin_recovery_keypair(&mut self) -> Result<Keypair, BingleError>;

    /// The pending recovery keypair, if a recovery has begun and not completed.
    fn get_recovery_keypair(&self) -> Result<Option<Keypair>, BingleError>;

    /// Finish a handle clash recovery once the service reports the registration `registered`: make
    /// the pending recovery keypair current, as [`import_keypair`](Self::import_keypair) would, and
    /// clear it. Errors if no recovery is pending.
    fn complete_recovery_keypair(&mut self) -> Result<Keypair, BingleError>;

    /// What the key store reports about the stored recovery phrase (issue #385): which store, the
    /// sync choice, the backup confirmation, and reinstall detection.
    fn key_storage_status(&self) -> Result<crate::api::KeyStorageStatus, BingleError>;

    /// Keep the phrase on this device only (`true`) or sync it through iCloud Keychain (`false`),
    /// and record that the user has chosen. Turning a synced key device-only removes it from the
    /// user's other devices, so it is refused until [`mark_phrase_backed_up`](Self::mark_phrase_backed_up).
    /// Errors with a store that keeps the phrase in the state file.
    fn set_device_only(&self, enabled: bool) -> Result<(), BingleError>;

    /// Record that the user confirmed the recovery phrase is backed up.
    fn mark_phrase_backed_up(&self) -> Result<(), BingleError>;

    /// Make the key the store still holds after a reinstall the current keypair, without the user
    /// entering the phrase. Errors if no key is stored.
    fn restore_stored_key(&mut self) -> Result<Keypair, BingleError>;

    /// Delete the stored keys (current and recovery) from the key store and forget the keypair.
    /// A synced key is removed from the user's other devices too. The caller deletes the state file.
    fn remove_key_from_device(&mut self) -> Result<(), BingleError>;

    /// Delete the account (issue #100): opt it out of the Bingle DApp on chain, then delete its
    /// keys from the key store and clear the keypair, contacts, blocks, messages and memoized handle
    /// from memory. The handle is free for re-registration at once; the Algorand account, its ALGO
    /// and its Bingle$ holding stay. The caller deletes the state file. See
    /// [`account_deletion`](crate::api::account_deletion) for what is removed and what stays.
    ///
    /// The on-chain step goes first, as it needs the key; if it fails, nothing on this device is
    /// changed. Safe to call again after a part-way failure, and when there is no keypair (it then
    /// only clears this device).
    ///
    /// Errors: an on-chain failure is [`BingleError::Algo`] with `HostUnreachable` when the node
    /// can't be reached, and [`BingleError::Retryable`] otherwise. A key store failure, after the
    /// opt-out succeeded, is [`BingleError::Other`]. All of them are safe to retry.
    fn delete_account(&mut self) -> Result<(), BingleError>;

    /// What the last [`load`](Self::load) found (issue #459): no file yet, a plain or sealed file
    /// in use, or a sealed file that didn't open because the device is locked or this device has
    /// no key for it. The app checks this after start-up before treating an empty state as a new
    /// user.
    fn state_file_status(&self) -> crate::api::StateFileStatus;

    /// Open the sealed state file at `path` with the account's 25-word recovery `phrase`, for a
    /// file restored from a backup to a new device (issue #459). The phrase is checked first, and
    /// a wrong one changes nothing. Then the file gets a new device key, so it opens on this device
    /// from now on, is loaded, and the phrase's keypair becomes current and is saved. Returns that
    /// keypair. Errors with [`BingleError::RecoveryPhraseRequired`] if the phrase doesn't open the
    /// file.
    fn open_state_with_recovery_phrase(
        &mut self,
        path: &str,
        phrase: String,
    ) -> Result<Keypair, BingleError>;

    /// Wipe the sealed state file's data key from memory (issue #459): the app calls it when the
    /// device locks, after saving. The next save reads this device's key again, which works once the
    /// device is unlocked. Does nothing for a plain file.
    fn forget_state_key(&self);

    /// One of the app's own records in the state file (issue #471), or `None` when there is none.
    /// App records are named JSON values that the engine keeps with the rest of the state, sealed
    /// when the state file is sealed, but never reads. Errors if `name` isn't valid
    /// ([`validate_app_record`](crate::api::validate_app_record)).
    fn app_record(&self, name: &str) -> Result<Option<String>, BingleError>;

    /// Store an app record (issue #471), replacing any with the same name. The value isn't parsed.
    /// Like the other changes to the state, it is in memory until the state is next saved: save it
    /// to make it last. Errors, changing nothing, if the name or the value's size isn't valid
    /// ([`validate_app_record`](crate::api::validate_app_record)).
    fn set_app_record(&mut self, name: &str, json: String) -> Result<(), BingleError>;

    /// Remove an app record (issue #471); nothing happens if there is none. In memory until the
    /// state is next saved. Errors if `name` isn't valid.
    fn remove_app_record(&mut self, name: &str) -> Result<(), BingleError>;

    /// Register the current keypair with Bingle (requires credited funds).
    /// Returns Ok(()) on success, or Err(message) on failure.
    /// Parameter:
    /// - handle: the user's unique handle to register on-chain
    fn register_keypair(&self, handle: String) -> Result<bool, BingleError>;

    /// Register a raw APNs device token with the notify gateway so it can fan out `/alert` nudges to
    /// this device (bingle_notify #i).
    ///
    /// `token` is the raw 32-byte token exactly as iOS delivered it to the Swift bridge — hex
    /// encoding, envelope building, signing, and the POST all happen here (the bridge stays pure).
    /// Errors if the token is not 32 bytes, if there is no local handle/keypair to sign with, or if
    /// no `notify_gateway_url` is configured. Returns whether the gateway accepted the registration.
    fn register_apns_token(&self, token: Vec<u8>) -> Result<bool, BingleError>;

    /// Migrate this account's local state to the configured (new) app from a blessed ancestor
    /// app, if needed. Intended to be called once at activation, before deciding the account
    /// needs a fresh registration. Returns Ok(Some(txid)) if a migration was performed,
    /// Ok(None) if the account is already registered on the new app or there is nothing to
    /// migrate (a genuinely fresh install). The migration is user-signed.
    fn ensure_local_migrated(&self) -> Result<Option<String>, BingleError>;

    /// Get an AlgoOps instance configured with the current keypair.
    fn get_algo_ops(&self) -> Result<algo_ops::AlgoOps, BingleError>;

    /// Add a contact to the local store.
    fn add_contact(
        &mut self,
        handle: String,
        id: String,
        source: ContactSource,
    ) -> Result<(), BingleError>;

    /// Block a contact by id. Messages from a blocked contact are dropped on receipt, live or
    /// from the Mailbox, and the contact is left out of [`get_contacts`](Self::get_contacts).
    fn block_contact(&mut self, id: String) -> Result<(), BingleError>;

    /// Unblock a previously blocked contact by id, so its messages are received again.
    fn unblock_contact(&mut self, id: String) -> Result<(), BingleError>;

    /// Remove a contact by id (without blocking it).
    fn remove_contact(&mut self, id: String) -> Result<(), BingleError>;

    /// Check if a contact id is blocked.
    fn is_blocked(&self, id: &str) -> Result<bool, BingleError>;

    /// Get the list of unblocked contacts.
    fn get_contacts(&self) -> Result<Vec<Contact>, BingleError>;

    /// Get the list of blocked contacts.
    fn get_blocked_contacts(&self) -> Result<Vec<Contact>, BingleError>;

    /// Add a message received over a live session to the local store. It is recorded complete,
    /// with [`delivery_route`](Message::delivery_route) set to [`DeliveryRoute::Direct`].
    fn add_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        cipher_suite: Option<String>,
    ) -> Result<(), BingleError>;

    /// Add a message received over a live session, taken from the engine's `message` JSON (the
    /// `on_message` payload). Like [`add_message`](Self::add_message), it is recorded complete and
    /// [`DeliveryRoute::Direct`]; in addition it keeps the sender's
    /// [`sent_time`](Message::sent_time) and [`signature`](Message::signature) when the message
    /// carries them (issue #94), along with its `cipher_suite`. A message from a client that
    /// predates signing is stored without them.
    ///
    /// Returns `false`, storing nothing, when the message is a copy of one already received from
    /// the same sender with the same send time and text, such as one already read from the
    /// Mailbox (issue #355); the caller should then not tell the host about it again. A message
    /// without a send time is always stored.
    fn add_received_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        message: &serde_json::Value,
    ) -> Result<bool, BingleError>;

    /// Queue a message to be sent by the background processor.
    fn queue_message(
        &mut self,
        recipient_handles: Vec<String>,
        text: String,
    ) -> Result<(), BingleError>;

    /// Update the status of the message with this [`id`](Message::id). `failure_kind` carries the typed cause (issue #99) alongside
    /// the human-readable `failure_reason`; pass `None` for both on success or when no typed cause
    /// is available. Also keeps [`delivery_route`](Message::delivery_route) in step: set when the
    /// message completes without a failure, `None` while it is pending or failed.
    fn update_message_status(
        &mut self,
        id: &str,
        progress: f32,
        failure_reason: Option<String>,
        failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError>;

    /// Record what the DTLS session that delivered sent message `id` negotiated (issue #295),
    /// after its delivery was recorded. Kept only when the message was delivered direct: one
    /// handed to a Mailbox keeps its envelope's suite, and a pending or failed one keeps none.
    fn record_sent_session(
        &mut self,
        id: &str,
        session: SessionSecurity,
    ) -> Result<(), BingleError>;

    /// Get all messages that are pending (progress < 1.0).
    fn get_pending_messages(&self) -> Result<Vec<Message>, BingleError>;

    /// Get the stored messages, in [`order_time`](Message::order_time) order (by send time, issue
    /// #69). Messages with equal times keep the order they were stored in.
    fn get_messages(&self) -> Result<Vec<Message>, BingleError>;

    /// Drain this user's Sidewinder Mailbox, decrypting and storing each held store-and-forward
    /// message, and return the batch read this poll sorted by sent time (store-and-forward epic #200,
    /// story #215). A no-op returning an empty vector when the receive toggle is off or no Sidewinder
    /// node is configured. Each read drops what it returns from the node, so a delivered message is
    /// not re-read. It reads in batches with `take` where the node has it (Sidewinder #626), one
    /// transaction per batch, and otherwise one `pop` per message.
    ///
    /// The decrypt/store/sort logic all lives here (in Rust); the caller only decides *when* to check.
    /// The `bingle_jsi` client drives it from the app foreground lifecycle: an immediate poll on
    /// `foregrounding()` (it may have been offline) and then a backstop poll on a configurable cycle
    /// while foregrounded, stopped on `backgrounding()`. Real-time delivery normally beats the poll;
    /// it is a safety net. The read messages also appear in [`get_messages`](Self::get_messages).
    fn poll_mailbox(&self) -> Result<Vec<Message>, BingleError>;

    /// As [`poll_mailbox`](Self::poll_mailbox), and also report whether the poll reached the node
    /// (issue #358). A caller that polls on a cycle uses the [`MailboxPollStatus`] to retry soon
    /// after a node it could not reach, rather than waiting a full cycle, and to tell the host a
    /// check has finished.
    fn poll_mailbox_outcome(&self) -> Result<MailboxPoll, BingleError>;

    /// As [`poll_mailbox_outcome`](Self::poll_mailbox_outcome), and also report each step of the
    /// poll to `observer` as it happens (bingle_rust #447): connecting to the node, each read, and
    /// each message read. A host passes each message on as it arrives rather than after the drain.
    fn poll_mailbox_observed(
        &self,
        observer: &dyn MailboxPollObserver,
    ) -> Result<MailboxPoll, BingleError>;

    /// Offer every pending outbound message to its recipients' Sidewinder Mailboxes now, without
    /// waiting for a direct send to fail (issue #352). The `bingle_jsi` client calls it on
    /// `backgrounding()`: the app may be suspended or killed before a send in flight, or not yet
    /// tried, fails, and only that failure would otherwise post it. Each message gets the same
    /// outcome as the post-on-delivery-fail path: complete by store-and-forward once every recipient
    /// is posted, otherwise still pending with why the post did not complete. Returns the number of
    /// messages now complete by store-and-forward; zero when the send gate is off or no Sidewinder
    /// node is configured.
    fn forward_pending_to_mailbox(&self) -> Result<usize, BingleError>;

    /// Set the store-and-forward send / receive gates on a **running** session (epic #200, story
    /// #242). Takes effect on the next send (post-on-give-up) / poll without dropping the session:
    /// the keypair, contacts, message history, and active transport/relay connections are untouched —
    /// only the config gates change. Mirrors the initial values from
    /// [`with_store_and_forward`](crate::api::bingle_local_api_impl::LocalApiConfig::with_store_and_forward).
    fn set_store_and_forward(&mut self, send: bool, receive: bool);

    /// Set the give-up notify nudge on a **running** session (epic #200, story #242): `enabled`
    /// drives `notify_on_giveup` and `gateway_url` the notify gateway base URL. The nudge fires only
    /// when enabled *and* a gateway URL is set (a `None` URL leaves it dormant). Mirrors the initial
    /// values from [`with_notify`](crate::api::bingle_local_api_impl::LocalApiConfig::with_notify).
    fn set_notify(&mut self, enabled: bool, gateway_url: Option<String>);

    /// The current effective messaging settings (store-and-forward gates + notify), so a Settings
    /// screen can render live state (epic #200, story #242).
    fn messaging_settings(&self) -> MessagingSettings;

    /// Save all local state to a JSON file at the given path.
    fn save(&self, path: &str) -> Result<(), BingleError>;

    /// Load all local state from a JSON file at the given path, replacing current state.
    fn load(&mut self, path: &str) -> Result<(), BingleError>;

    /// Whether the configured Algorand node is currently reachable.
    ///
    /// Probes the node (an `account_balance` read, the same check `start` uses) and maps an
    /// unreachable-host error to `false`. Returns `false` when there is no keypair yet (nothing to
    /// send or register). This is a **blockchain-node** reachability probe — used to gate actions
    /// that genuinely need the chain (registration/funding). It is *not* the send-availability
    /// signal: message delivery uses the P2P transport, so that is answered at the JSI layer from
    /// the transport state (issue #31), not from this probe. Results are cached for a short
    /// interval; pass `force_recheck = true` to bypass the cache (e.g. on a network-change event).
    fn network_available(&self, force_recheck: bool) -> Result<bool, BingleError>;

    /// Check the status of the current keypair.
    /// Returns a KeypairStatus indicating None, UNFUNDED, FUNDED, or ACTIVE.
    fn keypair_status(&self) -> Result<KeypairStatus, BingleError>;

    /// Return the current keypair, if one has been generated.
    fn get_keypair(&self) -> Result<Option<Keypair>, BingleError>;

    /// Downcast seam: return this implementation as `&mut dyn Any` so host or test code holding a
    /// `Box<dyn BingleLocalApi>` can recover the concrete type — e.g. to observe or override the
    /// give-up nudge sender (bingle_notify #17). Not part of the normal API surface; production
    /// paths use the trait. Implementations return `self`.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}
