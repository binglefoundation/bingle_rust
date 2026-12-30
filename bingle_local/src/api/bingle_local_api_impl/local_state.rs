//! The state behind a [`BingleApiLocalImpl`](super::BingleApiLocalImpl) handle (issue #283).
//!
//! Every clone of the handle shares one `LocalState`, and all of it is interior-mutable, so any
//! clone can read and update the store. As a child module of `bingle_local_api_impl`, its fields are
//! visible to that module and its other children (`store_and_forward`).

use super::LocalApiConfig;
use crate::api::notify::{
    AlertPoster, AlertRunner, ChainLookup, HttpAlertPoster, HttpRegisterPoster, RecipientLookup,
    RegisterPoster, ThreadRunner,
};
use crate::api::sealed_state::SealedState;
use crate::api::{
    ContactSource, KeySlot, KeyStore, Keypair, KeypairStatus, Message, StateFileStatus,
};
use algo_ops::AlgoOps;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};

/// The state shared by every clone of a [`BingleApiLocalImpl`](super::BingleApiLocalImpl).
/// Internal; reached only through the handle.
pub struct LocalState {
    pub(super) keypair: Mutex<Option<Keypair>>, // interior mutability to allow &self methods to ensure keypair exists
    // The fresh account a handle clash recovery moves to, kept until the recovery completes
    // (issue #344). Persisted, since once the recovery group is signed the current account may
    // already have closed into it.
    pub(super) recovery_keypair: Mutex<Option<Keypair>>,
    // Where the recovery phrase is kept (issue #385): the state file, or a platform store such as
    // the iOS Keychain.
    pub(super) key_store: Arc<dyn KeyStore>,
    // The slots whose phrase the key store is known to hold, because it was written and read back
    // this session. `save` leaves the phrase out of the state file only for these, so a failed
    // Keychain write never loses a key.
    pub(super) phrase_in_store: Mutex<HashSet<KeySlot>>,
    pub(super) algo_ops: Mutex<Option<AlgoOps>>, // cache constructed AlgoOps for current keypair
    // Read per operation; the store-and-forward and notify setters swap fields live (story #242).
    pub(super) config: RwLock<LocalApiConfig>,
    // Contacts storage: id => (handle, source, is_blocked)
    pub(super) contacts: Mutex<HashMap<String, (String, ContactSource, bool)>>,
    // Messages storage: append-only log of messages
    pub(super) messages: Mutex<Vec<Message>>,
    // Cache of the account's registered handle, set whenever a status resolves one. Lets
    // offline operations (queue_message) obtain the sender handle without a live blockchain
    // read once the account is registered (issue #18, A1).
    pub(super) own_handle: Mutex<Option<String>>,
    // The app id the memoized `own_handle` was established on. The ACTIVE short-circuit only trusts
    // the memo when this matches the configured app: after an app upgrade (same keypair, new
    // app_id) the memo is stale for the new app, so status re-resolves from chain and drives the
    // one-time local migration. `None` (e.g. state written before this field existed) is likewise
    // not trusted, so existing users migrate on upgrade.
    pub(super) own_handle_app_id: Mutex<Option<u64>>,
    // Session cache: an app id we have confirmed (this process) is not superseded, so the ACTIVE
    // memo path does not re-read the successor pointer on every poll (issue #18/#31).
    pub(super) live_app_confirmed: Mutex<Option<u64>>,
    // Last successfully computed status, returned when a later read finds the blockchain
    // unreachable so an already-known account stays usable during an outage (issue #18, A2).
    pub(super) last_status: Mutex<Option<KeypairStatus>>,
    // Cached result of the last network_available() probe with the time it was taken, so the
    // send hot-path does not hit the Algorand node on every message (issue #31).
    pub(super) last_network_check: Mutex<Option<(bool, std::time::Instant)>>,
    // Best-effort sender for the give-up nudge to the notify gateway (bingle_notify #11). Defaults
    // to the real HTTP poster; a seam so tests can observe the nudge without a live gateway.
    pub(super) alert_poster: RwLock<Arc<dyn AlertPoster>>,
    // How the nudge finds a recipient's address, and where it runs (issue #590). Seams for tests.
    pub(super) recipient_lookup: RwLock<Arc<dyn RecipientLookup>>,
    pub(super) alert_runner: RwLock<Arc<dyn AlertRunner>>,
    // Synchronous sender for the `/register` envelope (bingle_notify #i). Defaults to the real HTTP
    // poster; a seam so tests can observe the registration without a live gateway.
    pub(super) register_poster: RwLock<Arc<dyn RegisterPoster>>,
    // (message id, recipient handle) pairs we have already nudged, with whether that nudge followed
    // the recipient's Mailbox post. A recipient is nudged at most once while unreachable and once
    // more when its post lands, even though update_message_status is called on every retry
    // (bingle_notify #11/#17, bingle_rust #447). In-memory only: a restart may re-nudge a
    // still-pending message, which is acceptable (it only re-wakes an offline recipient).
    pub(super) nudged_recipients: Mutex<HashMap<(String, String), bool>>,
    // (message id, recipient handle) pairs already posted to the recipient's Sidewinder
    // Mailbox, so store-and-forward posts each message to each recipient at most once even though
    // update_message_status fires on every retry (store-and-forward epic #200, story #214). Keyed
    // per recipient so a multi-recipient message whose post to one recipient failed retries only the
    // failed recipient without double-posting the others. Persisted (see save/load) so a restart does
    // not re-post an already-forwarded message.
    pub(super) forwarded_messages: Mutex<HashSet<(String, String)>>,
    // (message id, recipient handle) pairs whose Mailbox post the node refused terminally
    // (rejected / expired / failed, #305), so forward_to_mailbox does not re-post them on every
    // retry, each with the node's reason so a later retry can still report it (#349). In-memory
    // only: a restart retries them once, which picks up an enrolment that happened in between.
    pub(super) refused_forwards: Mutex<HashMap<(String, String), String>>,
    // When the Sidewinder node last refused this client's identity (#309). Mailbox posts and reads
    // are held off for a back-off window after it, since retrying cannot succeed until the account's
    // on-chain membership changes and the node polls it. In-memory only.
    pub(super) mailbox_identity_refused_at: Mutex<Option<std::time::Instant>>,
    // The node's reason for that refusal, reported on messages whose post it holds off (#349).
    pub(super) mailbox_identity_refusal_reason: Mutex<Option<String>>,
    // The sealed state file's header and data key, once one is opened or sealed (issue #459).
    pub(super) sealed: Mutex<SealedState>,
    // The state file last loaded and what the load found. A sealed file that didn't open (device
    // locked, or recovery phrase needed) isn't saved over until it does (issue #459).
    pub(super) state_file: Mutex<(Option<PathBuf>, StateFileStatus)>,
    // The app's own records, by name (issue #471). Persisted with the state, which seals them when
    // the state file is sealed; the engine never reads them.
    pub(super) app_records: Mutex<BTreeMap<String, String>>,
    // The highest envelope format rank this sender has used with each recipient, by the
    // recipient's address (issue #750). The format choice never goes below it, so losing sight of
    // a recipient's published key can't downgrade what it is sent. Persisted (see save/load).
    pub(super) format_pins: Mutex<BTreeMap<String, u32>>,
    // Mailbox envelopes in a newer version this build can't read, oldest first (issue #750). The
    // read removed them from the node, so they are kept here and opened after an upgrade, rather
    // than lost, within the limits in `store_and_forward`. Persisted (see save/load).
    pub(super) held_envelopes: Mutex<Vec<HeldEnvelope>>,
}

/// A Mailbox envelope kept until an update can read it (issue #750).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HeldEnvelope {
    /// The envelope as read from the Mailbox.
    pub(super) bytes: Vec<u8>,
    /// When it was first kept (Unix seconds). A retry keeps this, so it expires on time.
    pub(super) kept_at: u64,
}

impl LocalState {
    /// Fresh state: no keypair, an empty contact store and message queue, the default HTTP notify
    /// posters, and `key_store` for the recovery phrase.
    pub(super) fn new(config: LocalApiConfig, key_store: Arc<dyn KeyStore>) -> Self {
        Self {
            keypair: Mutex::new(None),
            recovery_keypair: Mutex::new(None),
            key_store,
            phrase_in_store: Mutex::new(HashSet::new()),
            algo_ops: Mutex::new(None),
            config: RwLock::new(config),
            contacts: Mutex::new(HashMap::new()),
            messages: Mutex::new(Vec::new()),
            own_handle: Mutex::new(None),
            own_handle_app_id: Mutex::new(None),
            live_app_confirmed: Mutex::new(None),
            last_status: Mutex::new(None),
            last_network_check: Mutex::new(None),
            alert_poster: RwLock::new(Arc::new(HttpAlertPoster::new())),
            recipient_lookup: RwLock::new(Arc::new(ChainLookup)),
            alert_runner: RwLock::new(Arc::new(ThreadRunner)),
            register_poster: RwLock::new(Arc::new(HttpRegisterPoster::new())),
            nudged_recipients: Mutex::new(HashMap::new()),
            forwarded_messages: Mutex::new(HashSet::new()),
            refused_forwards: Mutex::new(HashMap::new()),
            mailbox_identity_refused_at: Mutex::new(None),
            mailbox_identity_refusal_reason: Mutex::new(None),
            sealed: Mutex::new(SealedState::default()),
            state_file: Mutex::new((None, StateFileStatus::NotLoaded)),
            app_records: Mutex::new(BTreeMap::new()),
            format_pins: Mutex::new(BTreeMap::new()),
            held_envelopes: Mutex::new(Vec::new()),
        }
    }

    /// The current configuration. Hold the guard only briefly: the store-and-forward and notify
    /// setters take the write lock.
    pub(super) fn config(&self) -> RwLockReadGuard<'_, LocalApiConfig> {
        self.config.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn alert_poster(&self) -> Arc<dyn AlertPoster> {
        self.alert_poster
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }

    pub(super) fn register_poster(&self) -> Arc<dyn RegisterPoster> {
        self.register_poster
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }
}
