//! The concrete [`BingleLocalApi`] implementation [`BingleApiLocalImpl`] and its
//! [`LocalApiConfig`].

use crate::api::notify::{
    AlertPoster, AlertRunner, RecipientLookup, RegisterPoster, build_fresh_register_request,
    encode_apns_token, post_giveup_alerts,
};
use crate::api::sidewinder::MailboxConfig;
use crate::api::{
    AccountOptOut, BingleLocalApi, ChainAccountOptOut, ChainRegistrationOps, Contact,
    ContactSource, DeliveryRoute, FileKeyStore, IgnoreMailboxPollProgress, KeySlot,
    KeyStorageStatus, KeyStore, KeyStoreError, Keypair, KeypairStatus, MailboxPoll,
    MailboxPollObserver, Message, MessagingSettings, REQUIRED_ALGO, StateFileStatus,
    legacy_message_id, new_message_id, run_registration,
};
use algo_ops::error::AlgoErrorKind;
use algo_ops::{AlgoChainConfig, AlgoOps};
use base64::{Engine as _, engine::general_purpose};
use bingle_core::api::bingle_api::{BingleError, SendFailureKind, SessionSecurity};
use bingle_core::blockchain::account_status::{StatusReadFailure, resolve_account_status};
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::crypto::sealed_envelope::{SEAL_SUITE_ID, suite_name};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use zeroize::Zeroizing;

// The state shared by every clone of the handle (issue #283).
mod local_state;
// Store-and-forward posting (the Mailbox accessor, gate accessors, and the post-on-delivery-fail
// hook, epic #200 / #214). A child module so it still reads this implementation's private state.
mod store_and_forward;
pub use store_and_forward::{
    ForwardOutcome, HELD_ENVELOPE_DAYS, MAX_HELD_ENVELOPE_BYTES, MAX_HELD_ENVELOPE_VERSION,
    MAX_HELD_ENVELOPES, worth_keeping,
};
// The state file on disk: sealed or plain, the refusal to save over an unopened sealed file, and
// restoring with the recovery phrase (issue #459).
mod state_file;
use state_file::write_atomically;
// The app's own records in the state file (issue #471).
mod app_records;
pub use app_records::{APP_RECORD_NAME_MAX, APP_RECORD_VALUE_MAX, validate_app_record};

#[doc(hidden)]
pub use local_state::LocalState;

/// Configuration for the local API implementation.
/// Includes the blockchain provider configuration and required ids.
#[derive(Debug, Clone)]
pub struct LocalApiConfig {
    /// Algorand node and indexer connection configuration.
    pub algo_config: AlgoChainConfig,
    /// Id of the Bingle application on-chain.
    pub app_id: u64,
    /// Id of the Bingle$ asset on-chain.
    pub asset_id: u64,
    /// Feature gate for the give-up nudge (bingle_notify #11). When `true` (the current default),
    /// a store-and-retry give-up POSTs a content-free `/alert` to the notify gateway so the
    /// recipient's device wakes and the end-to-end flow can retry while both are online. When
    /// `false`, give-up behaves exactly as before — no nudge, no gateway call.
    pub notify_on_giveup: bool,
    /// Base URL of the notify gateway (the bingle_notify stack's `ApiBaseUrl`). The nudge POSTs to
    /// `{notify_gateway_url}/alert`. When `None`, the nudge is skipped even if `notify_on_giveup`
    /// is set — each caller opts in per instance by providing the URL.
    pub notify_gateway_url: Option<String>,
    /// APNs environment a `/register` token is registered under: `"sandbox"` or `"production"`.
    /// Defaults to [`default_notify_env`] (sandbox); a production build overrides it.
    pub notify_env: String,
    /// Sidewinder Mailbox connection for store-and-forward (epic #200): the Bingle app id the node is
    /// discovered from and reached over mutual TLS (story #244), plus the operation-type bindings the
    /// offline path posts to and reads from. `None` when the deployment has no Bingle app id, in
    /// which case store-and-forward is unavailable. Whether it is *used* when available is the separate on/off
    /// toggle (#212).
    pub sidewinder: Option<MailboxConfig>,
    /// Send-side store-and-forward gate (epic #200, story #212): when `true`, a give-up on direct
    /// delivery posts the sealed message to the recipient's Sidewinder Mailbox (#214); when `false`
    /// (the default), give-up behaves exactly as today. Independent of the receive gate — a client
    /// may forward without listening, or listen without forwarding. Also requires `sidewinder` to
    /// be configured for the post to have anywhere to go.
    pub store_and_forward_send: bool,
    /// Receive-side store-and-forward gate (epic #200, story #212): when `true`, the client polls its
    /// own Sidewinder Mailbox on reconnect and on a cadence, reading messages forwarded to it (#215);
    /// when `false` (the default), no polling happens. Independent of the send gate. Also requires
    /// `sidewinder` to be configured for there to be a Mailbox to poll.
    pub store_and_forward_receive: bool,
    /// Seal the state file (issue #459): encrypt it at rest under a data key wrapped by this
    /// device's secret and by the account's recovery phrase. Needs a key store that holds the
    /// device secret (the iOS Keychain). `false` (the default) writes plain JSON, as before; a
    /// sealed file still loads either way.
    pub encrypt_state: bool,
    /// Honour the global blocklist (issue #95): drop received messages, live or from the Mailbox,
    /// whose sender a moderator has blocked on-chain. `None` (the default) honours nothing. The
    /// same [`GlobalBlocklist`](crate::api::GlobalBlocklist) is shared with the live receive path,
    /// so both use one cache.
    pub global_block: Option<std::sync::Arc<crate::api::GlobalBlocklist>>,
}

/// The APNs environment assumed when a caller does not specify one: `"sandbox"`, matching a dev /
/// Xcode build. A production (TestFlight/App Store) build overrides this via `notify_env`.
pub fn default_notify_env() -> String {
    "sandbox".to_string()
}

impl Default for LocalApiConfig {
    fn default() -> Self {
        // notify_on_giveup defaults to `true` (bingle_notify #11, revisit once proven); the gateway
        // URL defaults to `None`, so a defaulted config makes no gateway call until a URL is set.
        Self {
            algo_config: AlgoChainConfig::default(),
            app_id: 0,
            asset_id: 0,
            notify_on_giveup: true,
            notify_gateway_url: None,
            notify_env: default_notify_env(),
            sidewinder: None,
            // Store-and-forward defaults off: it is a new, unproven path (#214/#215), enabled per
            // build/environment once proven. Each side is independent.
            store_and_forward_send: false,
            store_and_forward_receive: false,
            encrypt_state: false,
            global_block: None,
        }
    }
}

impl LocalApiConfig {
    /// Build a config from a caller's configuration surface, applying the give-up-nudge defaults
    /// (bingle_notify #17). `notify_on_giveup` defaults to `true` when the caller passes `None`; the
    /// gateway URL passes through unchanged (`None` ⇒ the nudge stays dormant). Shared by the JSI and
    /// webserver call sites so the mapping lives — and is tested — in one place.
    pub fn with_notify(
        algo_config: AlgoChainConfig,
        app_id: u64,
        asset_id: u64,
        notify_on_giveup: Option<bool>,
        notify_gateway_url: Option<String>,
    ) -> Self {
        Self {
            algo_config,
            app_id,
            asset_id,
            notify_on_giveup: notify_on_giveup.unwrap_or(true),
            notify_gateway_url,
            notify_env: default_notify_env(),
            sidewinder: None,
            store_and_forward_send: false,
            store_and_forward_receive: false,
            encrypt_state: false,
            global_block: None,
        }
    }

    /// Honour the global blocklist through `blocklist` (issue #95); see
    /// [`global_block`](Self::global_block).
    pub fn with_global_block(
        mut self,
        blocklist: Option<std::sync::Arc<crate::api::GlobalBlocklist>>,
    ) -> Self {
        self.global_block = blocklist;
        self
    }

    /// Seal the state file at rest (issue #459); see [`encrypt_state`](Self::encrypt_state).
    pub fn with_encrypt_state(mut self, encrypt_state: bool) -> Self {
        self.encrypt_state = encrypt_state;
        self
    }

    /// Attach a Sidewinder Mailbox connection (store-and-forward, epic #200). Chained after
    /// [`with_notify`](Self::with_notify) by a call site whose configuration supplies a node
    /// endpoint and token; left unset (`None`) when no Sidewinder node is configured.
    pub fn with_sidewinder(mut self, sidewinder: Option<MailboxConfig>) -> Self {
        self.sidewinder = sidewinder;
        self
    }

    /// Set the store-and-forward send / receive gates (epic #200, story #212). Chained after
    /// [`with_notify`](Self::with_notify) by a call site whose configuration supplies them; each
    /// argument defaults to `false` (off) when the caller passes `None`, so an `init` or persisted
    /// config without the fields keeps store-and-forward disabled. The two sides are independent —
    /// see [`store_and_forward_send`](Self::store_and_forward_send) /
    /// [`store_and_forward_receive`](Self::store_and_forward_receive).
    pub fn with_store_and_forward(
        mut self,
        store_and_forward_send: Option<bool>,
        store_and_forward_receive: Option<bool>,
    ) -> Self {
        self.store_and_forward_send = store_and_forward_send.unwrap_or(false);
        self.store_and_forward_receive = store_and_forward_receive.unwrap_or(false);
        self
    }

    /// Validate that store-and-forward is reachable: if either gate is on, a Mailbox must be
    /// configured ([`sidewinder`](Self::sidewinder) is `Some`). Returns a human-facing error naming
    /// the inputs a caller can set so a gated-on-but-unconfigured deployment fails loudly at startup
    /// rather than silently no-opping (story #244, deliverable 5). Pure, so the check is unit-testable
    /// and shared by the CLI, webserver, and JSI call sites; each surfaces the error the way its
    /// runtime expects (exit, log, ...).
    ///
    /// "A Mailbox is configured" means the deployment has a Bingle DApp app id, which drives on-chain
    /// discovery + mutual TLS — see
    /// [`MailboxConfig::from_app_id`](crate::api::sidewinder::MailboxConfig::from_app_id).
    pub fn validate_store_and_forward(&self) -> Result<(), String> {
        if (self.store_and_forward_send || self.store_and_forward_receive)
            && self.sidewinder.is_none()
        {
            return Err(
                "store-and-forward is enabled but no Sidewinder Mailbox is configured: set the \
                 Bingle app id (the node is discovered on-chain from it and reached over mutual \
                 TLS), or disable store-and-forward"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Resolve `address`'s status from chain through bingle_core's [`resolve_account_status`], for the
/// account `ops` is built for, falling back to [`REQUIRED_ALGO`] when the live funding target can't
/// be read. Shared by `keypair_status` and `inspect_passphrase` (issue #388).
fn account_status_from_chain(
    ops: AlgoOps,
    app_id: u64,
    asset_id: u64,
    address: String,
) -> Result<KeypairStatus, StatusReadFailure> {
    let bgl = AlgoBingle::new(ops, app_id, asset_id);
    let facts = resolve_account_status(&bgl, address, app_id, asset_id, REQUIRED_ALGO)?;
    Ok(keypair_status_from_facts(
        facts.address,
        facts.has_asset,
        facts.handle,
        facts.balance_algos,
        facts.required_funding_algos,
    ))
}

/// Decide the keypair status from resolved on-chain facts.
///
/// ACTIVE requires both the Bingle$ asset and a registered handle. When the
/// account holds the asset but has no handle, we fall through to the balance
/// check (FUNDED / UNFUNDED). `balance_algos` is only consulted when the
/// account is not ACTIVE.
///
/// `required_target_algos` is the balance considered adequate to register: the
/// live cost from `required_funding_algos` when it can be read, or `REQUIRED_ALGO`
/// as a fallback. For UNFUNDED, `required_algo` is the **top-up** to reach that
/// target (`required_target_algos - balance_algos`), so a semi-funded account is
/// only asked for the shortfall (issue #15, A3/A3b).
#[doc(hidden)]
pub fn keypair_status_from_facts(
    algorand_id: String,
    has_asset: bool,
    handle: Option<String>,
    balance_algos: f64,
    required_target_algos: f64,
) -> KeypairStatus {
    if has_asset && handle.is_some() {
        KeypairStatus {
            status: "ACTIVE".to_string(),
            id: Some(algorand_id),
            handle,
            required_algo: None,
            stale: false,
        }
    } else if balance_algos >= required_target_algos {
        KeypairStatus {
            status: "FUNDED".to_string(),
            id: Some(algorand_id),
            handle: None,
            required_algo: None,
            stale: false,
        }
    } else {
        // Ask only for the shortfall to reach the target. Clamped at 0 defensively; in this
        // branch balance_algos < required_target_algos so the difference is already positive.
        let top_up = (required_target_algos - balance_algos).max(0.0);
        KeypairStatus {
            status: "UNFUNDED".to_string(),
            id: Some(algorand_id),
            handle: None,
            required_algo: Some(top_up),
            stale: false,
        }
    }
}

/// A keypair as the state file stores it. The phrase is absent once the key store holds it
/// (issue #385); a file written before then, or by [`FileKeyStore`], carries it.
/// The name of the suite every envelope this client posts to a Mailbox is sealed with (issue
/// #295).
fn envelope_suite() -> Option<String> {
    suite_name(SEAL_SUITE_ID).map(str::to_string)
}

/// What the receiving engine recorded about the live session a message arrived on (issues #292
/// and #773).
#[derive(Debug, Clone, Default)]
struct SessionFields {
    cipher_suite: Option<String>,
    protocol_version: Option<String>,
    key_exchange_group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedKeypair {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    passphrase: Option<String>,
}

/// A Mailbox envelope kept until an update can read it, as the state file holds it (issue #750).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedHeldEnvelope {
    /// The envelope, standard base64.
    envelope: String,
    /// When it was first kept (Unix seconds).
    kept_at: u64,
}

/// The local API: persisted keypair, contacts and message history, plus the send-side
/// store-and-forward and notify behaviour.
///
/// A cheap, cloneable **handle**: clones share one [`LocalState`], so a client can keep one clone
/// behind its own lock and hand another to a background worker such as the pending-message sender
/// (issue #283), which then reads and updates the same store without taking the client's lock. All
/// state is interior-mutable, so every operation is safe through any clone.
#[derive(Clone)]
pub struct BingleApiLocalImpl {
    state: Arc<LocalState>,
}

impl std::ops::Deref for BingleApiLocalImpl {
    type Target = LocalState;

    fn deref(&self) -> &LocalState {
        &self.state
    }
}

/// How long a `network_available` probe result is reused before re-probing.
const NETWORK_CHECK_TTL: std::time::Duration = std::time::Duration::from_secs(5);

impl BingleApiLocalImpl {
    /// Create a new local API implementation from `config`, keeping the recovery phrase in the
    /// state file ([`FileKeyStore`]).
    ///
    /// Starts with no keypair, an empty contact store and message queue, and the default HTTP
    /// notify posters. Generate or import a keypair before calling the on-chain operations.
    pub fn new(config: LocalApiConfig) -> Self {
        Self::with_key_store(config, Arc::new(FileKeyStore))
    }

    /// Create a new local API implementation from `config` whose recovery phrase is kept by
    /// `key_store`, such as the iOS Keychain (issue #385). With a store that doesn't keep the
    /// phrase in the state file, the file holds only the keypair's address once the store has
    /// confirmed it holds the phrase.
    pub fn with_key_store(config: LocalApiConfig, key_store: Arc<dyn KeyStore>) -> Self {
        let state = LocalState::new(config, key_store);
        Self {
            state: Arc::new(state),
        }
    }

    /// Override the `/register` sender (bingle_notify #i). Intended for tests, which inject a
    /// recording poster to observe the registration without a live gateway.
    pub fn set_register_poster(&mut self, poster: Arc<dyn RegisterPoster>) {
        if let Ok(mut guard) = self.register_poster.write() {
            *guard = poster;
        }
    }

    /// Override the give-up nudge sender (bingle_notify #11). Intended for tests, which inject a
    /// recording poster to observe the `/alert` without a live gateway.
    pub fn set_alert_poster(&mut self, poster: Arc<dyn AlertPoster>) {
        if let Ok(mut guard) = self.alert_poster.write() {
            *guard = poster;
        }
    }

    /// Override how the give-up nudge finds a recipient's address, and where it runs (issue #590).
    /// Intended for tests, which need no chain and observe the `/alert` at once.
    #[doc(hidden)]
    pub fn set_alert_seams_for_tests(
        &self,
        lookup: Arc<dyn RecipientLookup>,
        runner: Arc<dyn AlertRunner>,
    ) {
        if let Ok(mut guard) = self.recipient_lookup.write() {
            *guard = lookup;
        }
        if let Ok(mut guard) = self.alert_runner.write() {
            *guard = runner;
        }
    }

    /// The account's registered handle as recorded in local state (memoized once the account is
    /// ACTIVE, and restored by [`load`](BingleLocalApi::load)), or `None` if unknown. Reads the
    /// in-memory memo only — no blockchain access. Used by the `bingle_cli chat` state-file bridge
    /// to start the engine from a saved state file without requiring `--handle` on the command line.
    pub fn own_handle(&self) -> Option<String> {
        self.own_handle.lock().ok().and_then(|g| g.clone())
    }

    /// [`delete_account`](BingleLocalApi::delete_account), opting out through `opt_out` instead of
    /// the configured network, so the sequence can be tested without a chain.
    ///
    /// Opts out the current keypair and then any pending recovery keypair (the handle may already
    /// have moved to it), then removes the stored keys and clears this device's state in memory.
    pub fn delete_account_with(&self, opt_out: &dyn AccountOptOut) -> Result<(), BingleError> {
        let current = self.keypair.lock().ok().and_then(|g| g.clone());
        let recovery = self.recovery_keypair.lock().ok().and_then(|g| g.clone());
        for (role, keypair) in [("current", current), ("recovery", recovery)] {
            let Some(keypair) = keypair else {
                continue;
            };
            let cleared = opt_out.opt_out(&keypair).map_err(|e| {
                tracing::error!(
                    "[delete_account] opting the {} account {} out of the DApp failed: {}",
                    role,
                    keypair.id,
                    e
                );
                opt_out_failure(role, e)
            })?;
            tracing::info!(
                "[delete_account] cleared the {} account {} from apps {:?}",
                role,
                keypair.id,
                cleared
            );
        }

        self.remove_stored_keys()?;
        if let Ok(mut g) = self.contacts.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.messages.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.own_handle.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.own_handle_app_id.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.live_app_confirmed.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.last_status.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.nudged_recipients.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.forwarded_messages.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.app_records.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.format_pins.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.held_envelopes.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.refused_forwards.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.mailbox_identity_refused_at.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.mailbox_identity_refusal_reason.lock() {
            *g = None;
        }
        tracing::info!("[delete_account] deleted the account from this device");
        Ok(())
    }

    /// Delete the stored keys (current and recovery) from the key store, then forget both keypairs
    /// and the cached `AlgoOps`. A key store failure returns before anything is forgotten, so the
    /// caller can retry.
    fn remove_stored_keys(&self) -> Result<(), BingleError> {
        for slot in [KeySlot::Current, KeySlot::Recovery] {
            self.key_store
                .delete(slot)
                .map_err(|e| BingleError::Other(e.to_string()))?;
            self.forget_stored_phrase(slot);
        }
        // The state file's device secret goes with the keys: the caller deletes the file (#459).
        self.key_store
            .delete_state_secret()
            .map_err(|e| BingleError::Other(e.to_string()))?;
        if let Ok(mut sealed) = self.sealed.lock() {
            sealed.clear();
        }
        if let Ok(mut g) = self.state_file.lock() {
            *g = (None, StateFileStatus::NotLoaded);
        }
        if let Ok(mut g) = self.recovery_keypair.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.keypair.lock() {
            *g = None;
        }
        if let Ok(mut ops_guard) = self.algo_ops.lock() {
            *ops_guard = None;
        }
        Ok(())
    }

    /// Seed the memoized local handle (tests only). Lets a test exercise the give-up nudge, which
    /// signs the envelope as the local handle, without a live blockchain read to resolve it.
    #[doc(hidden)]
    pub fn seed_own_handle_for_tests(&self, handle: String) {
        if let Ok(mut g) = self.own_handle.lock() {
            *g = Some(handle);
        }
    }

    /// Fire the best-effort notify nudge for recipients a send could not reach — either still
    /// unreachable and retrying, or terminally given up (bingle_notify #11/#17). The caller
    /// ([`nudge_recipients`](Self::nudge_recipients)) decides which recipients are due one.
    ///
    /// Gated on `notify_on_giveup` and a configured `notify_gateway_url`; when either is off this is
    /// a no-op and sending behaves exactly as before. Binds the active keypair, then hands the
    /// per-recipient lookup, signing and posting to
    /// [`post_giveup_alerts`](crate::api::notify::post_giveup_alerts). Never blocks or fails
    /// delivery: a failed lookup, signing failure, or transport error is logged and swallowed.
    fn notify_giveup(&self, recipient_handles: &[String]) {
        if !self.config().notify_on_giveup {
            return;
        }
        let Some(gateway_url) = self.config().notify_gateway_url.clone() else {
            return;
        };
        if recipient_handles.is_empty() {
            return;
        }

        // Bind the signer to the active keypair (no network), whose address the alert is issued by.
        // Without it we cannot sign; skip.
        let ops = match self.get_algo_ops() {
            Ok(o) => o,
            Err(e) => {
                tracing::warn!(
                    "[notify_giveup] no keypair to sign alert ({}); skipping nudge",
                    e
                );
                return;
            }
        };

        let seams = (
            self.recipient_lookup.read().map(|g| g.clone()),
            self.alert_runner.read().map(|g| g.clone()),
        );
        let (Ok(lookup), Ok(runner)) = seams else {
            tracing::error!("[notify_giveup] failed to lock the alert seams; skipping nudge");
            return;
        };
        let bgl = AlgoBingle::new(ops, self.config().app_id, self.config().asset_id);
        post_giveup_alerts(
            runner.as_ref(),
            lookup,
            self.alert_poster(),
            gateway_url,
            bgl,
            recipient_handles.to_vec(),
        );
    }

    /// On a blockchain-unreachable error, return the last-known status so an already-known
    /// account stays usable during a transient outage (issue #18, A2); otherwise propagate the
    /// error (e.g. a genuine first run with no cache still reports NoBlockchain upstream).
    ///
    /// `context` describes the read that failed. A host-unreachable outage is expected and handled
    /// here, so it logs at debug to avoid flooding the log while the node is unreachable (a UI that
    /// polls keypair_status would otherwise emit an error per read); any other error logs at error.
    fn fallback_status(
        &self,
        context: &str,
        err: BingleError,
    ) -> Result<KeypairStatus, BingleError> {
        if algo_host_unreachable(&err) {
            tracing::debug!(
                "[BingleLocalApi][keypair_status] {} (blockchain unreachable): {}",
                context,
                err
            );
        } else {
            tracing::error!("[BingleLocalApi][keypair_status] {}: {}", context, err);
        }
        let cached = self.last_status.lock().ok().and_then(|g| g.clone());
        match status_or_last_known(err, cached) {
            // Ok is only produced by the fallback (unreachable + a cached status present), and
            // status_or_last_known has already flagged it stale.
            Ok(status) => {
                tracing::warn!(
                    "[BingleLocalApi][keypair_status] blockchain unreachable; returning last-known status '{}'",
                    status.status
                );
                Ok(status)
            }
            Err(e) => Err(e),
        }
    }

    /// Record a freshly resolved status so later calls can survive a blockchain outage: caches
    /// the whole status (A2) and, when a handle is present, the registered handle (A1).
    fn cache_status(&self, status: &KeypairStatus) {
        if let Some(handle) = status.handle.as_ref() {
            if let Ok(mut guard) = self.own_handle.lock() {
                *guard = Some(handle.clone());
            }
            // Scope the memo to the app it was resolved on so it is not trusted after an upgrade.
            if let Ok(mut g) = self.own_handle_app_id.lock() {
                *g = Some(self.config().app_id);
            }
        }
        if let Ok(mut guard) = self.last_status.lock() {
            *guard = Some(status.clone());
        }
    }

    /// The account's registered handle for outbound messages. Uses the cache populated by
    /// keypair_status so queuing a send needs no live blockchain read once the account is
    /// registered (issue #18, A1); falls back to a fresh status read only when nothing is cached.
    fn sender_handle(&self) -> Result<String, BingleError> {
        let cached = self.own_handle.lock().ok().and_then(|g| g.clone());
        resolve_sender_handle(cached, || self.keypair_status())
    }
}

/// Resolve the sender handle for an outbound message (issue #18, A1).
///
/// Returns the cached handle without invoking `fetch_status` when one is known, so queuing a
/// send never needs a live blockchain read once the account is registered. Only a genuine first
/// run (no cache) falls back to a fresh status read.
#[doc(hidden)]
pub fn resolve_sender_handle<F>(
    cached_handle: Option<String>,
    fetch_status: F,
) -> Result<String, BingleError>
where
    F: FnOnce() -> Result<KeypairStatus, BingleError>,
{
    if let Some(handle) = cached_handle {
        return Ok(handle);
    }
    let status = fetch_status()?;
    status
        .handle
        .ok_or_else(|| BingleError::Other("No handle registered for current keypair".to_string()))
}

/// Whether a `BingleError` indicates the blockchain host was unreachable (a transient network
/// outage) as opposed to a genuine failure. Used to decide when to fall back to cached state.
#[doc(hidden)]
pub fn algo_host_unreachable(err: &BingleError) -> bool {
    matches!(err, BingleError::Algo(ae) if ae.kind == AlgoErrorKind::HostUnreachable)
}

/// Decide a status result under a possible blockchain outage (issue #18, A2).
///
/// Returns the `cached` status only when the failure is a host-unreachable outage and a cached
/// status exists; any other error (or a genuine first run with no cache) propagates so callers
/// still see NoBlockchain. The returned cached status is flagged `stale` so the UI can show it as
/// unavailable rather than a freshly confirmed read (issue #31).
#[doc(hidden)]
pub fn status_or_last_known(
    err: BingleError,
    cached: Option<KeypairStatus>,
) -> Result<KeypairStatus, BingleError> {
    if algo_host_unreachable(&err)
        && let Some(mut cached) = cached
    {
        cached.stale = true;
        return Ok(cached);
    }
    Err(err)
}

/// `&self` cores for the store's mutating operations. The [`BingleLocalApi`] trait declares these
/// with a `&mut self` receiver, but the store is entirely interior-mutable (every field is a
/// `Mutex`), so the actual work needs only a shared reference. Exposing `&self` cores lets a caller
/// that holds the store behind an `Arc<BingleApiLocalImpl>` — the `chat` session shares one store
/// between the interactive loop and its background Mailbox poller — mutate it without a coarse outer
/// lock. The trait methods delegate here; behaviour is unchanged (`register_keypair` is already
/// `&self` for the same reason).
impl BingleApiLocalImpl {
    /// `&self` core of [`BingleLocalApi::add_contact`].
    pub fn add_contact_shared(
        &self,
        handle: String,
        id: String,
        source: ContactSource,
    ) -> Result<(), BingleError> {
        tracing::info!(
            "[BingleLocalApi] Adding contact: handle={}, id={}, source={:?}",
            handle,
            id,
            source
        );
        // Validate inputs
        if handle.trim().is_empty() {
            return Err(BingleError::Other("handle cannot be empty".to_string()));
        }
        if id.trim().is_empty() {
            return Err(BingleError::Other("id cannot be empty".to_string()));
        }

        let mut map = match self.contacts.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[add_contact] Failed to lock contacts: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        if map.contains_key(&id) {
            return Err(BingleError::Other("contact already exists".to_string()));
        }
        map.insert(id, (handle, source, false));
        Ok(())
    }

    /// Whether a Mailbox message from `sender_address` (its authenticated Algorand address, `None`
    /// when it could not be decoded) is from a blocked contact and so must be dropped by
    /// [`poll_mailbox`](BingleLocalApi::poll_mailbox). An undecodable or unknown sender is not
    /// blocked.
    pub fn is_mailbox_sender_blocked(&self, sender_address: Option<&str>) -> bool {
        match sender_address {
            Some(addr) => matches!(self.is_blocked(addr), Ok(true)),
            None => false,
        }
    }

    /// Set or clear the blocked flag of an existing contact; the core of
    /// [`BingleLocalApi::block_contact`] and [`BingleLocalApi::unblock_contact`].
    fn set_contact_blocked(&self, id: &str, blocked: bool) -> Result<(), BingleError> {
        if id.trim().is_empty() {
            return Err(BingleError::Other("id cannot be empty".to_string()));
        }
        let mut map = match self.contacts.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[set_contact_blocked] Failed to lock contacts: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        match map.get_mut(id) {
            Some((_handle, _source, flag)) => {
                *flag = blocked;
                Ok(())
            }
            None => Err(BingleError::Other("contact not found".to_string())),
        }
    }

    /// The contacts whose blocked flag equals `blocked`; the core of
    /// [`BingleLocalApi::get_contacts`] and [`BingleLocalApi::get_blocked_contacts`].
    fn contacts_with_blocked(&self, blocked: bool) -> Result<Vec<Contact>, BingleError> {
        let map = match self.contacts.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[contacts_with_blocked] Failed to lock contacts: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        Ok(map
            .iter()
            .filter(|(_id, (_handle, _source, flag))| *flag == blocked)
            .map(|(id, (handle, _source, _flag))| Contact {
                handle: handle.clone(),
                id: id.clone(),
                fields: HashMap::new(),
            })
            .collect())
    }

    /// `&self` core of [`BingleLocalApi::add_message`]. Returns the stored message's new
    /// [`id`](Message::id).
    pub fn add_message_shared(
        &self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        cipher_suite: Option<String>,
    ) -> Result<String, BingleError> {
        self.store_live_message(
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            SessionFields {
                cipher_suite,
                ..SessionFields::default()
            },
            None,
            None,
        )?
        // Only a message with a send time can be a duplicate, and this one has none.
        .ok_or_else(|| BingleError::Other("message treated as a duplicate".to_string()))
    }

    /// `&self` core of [`BingleLocalApi::add_received_message`]. Returns the stored message's new
    /// [`id`](Message::id), or `None` when the message is a copy of one already received by the
    /// other route and was not stored (issue #355).
    pub fn add_received_message_shared(
        &self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        message: &serde_json::Value,
    ) -> Result<Option<String>, BingleError> {
        let field = |key: &str| {
            message
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let text = field("text").unwrap_or_else(|| message.to_string());
        self.store_live_message(
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            SessionFields {
                cipher_suite: field("cipher_suite"),
                protocol_version: field("protocol_version"),
                key_exchange_group: field("key_exchange_group"),
            },
            message.get("sent_time").and_then(|v| v.as_i64()),
            field("signature"),
        )
    }

    /// Validate and store a message that travelled over a live session, as complete and `Direct`,
    /// and return its new id, or `None` when it is a copy of a message already received (issue
    /// #355) and was not stored.
    #[allow(clippy::too_many_arguments)]
    fn store_live_message(
        &self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        session: SessionFields,
        sent_time: Option<i64>,
        signature: Option<String>,
    ) -> Result<Option<String>, BingleError> {
        tracing::debug!(
            "[BingleLocalApi] Adding message from: {} to: {:?}",
            sender_handle,
            recipient_handles
        );
        // Basic input validation
        if sender_handle.trim().is_empty() {
            return Err(BingleError::Other(
                "sender_handle cannot be empty".to_string(),
            ));
        }
        if recipient_handles.is_empty() {
            return Err(BingleError::Other(
                "recipient_handles cannot be empty".to_string(),
            ));
        }
        if recipient_handles.iter().any(|h| h.trim().is_empty()) {
            return Err(BingleError::Other(
                "recipient_handles cannot contain empty handles".to_string(),
            ));
        }
        if text.trim().is_empty() {
            return Err(BingleError::Other("text cannot be empty".to_string()));
        }

        let id = new_message_id();
        let msg = Message {
            id: id.clone(),
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            cipher_suite: session.cipher_suite,
            protocol_version: session.protocol_version,
            key_exchange_group: session.key_exchange_group,
            progress: Some(1.0),
            failure_reason: None,
            failure_kind: None,
            sent_time,
            delivered_time: None,
            signature,
            delivery_route: Some(DeliveryRoute::Direct),
            store_and_forward_failure: None,
        };
        let mut guard = match self.messages.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[add_message] Failed to lock messages: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        // Checked under the same lock as the push, so a Mailbox read storing the other copy at the
        // same moment cannot slip past (issue #355).
        if holds_received_copy(&guard, &msg.sender_handle, msg.sent_time, &msg.text) {
            tracing::debug!(
                "[add_received_message] dropping a copy from {} sent at {:?}, already received",
                msg.sender_handle,
                msg.sent_time
            );
            return Ok(None);
        }
        guard.push(msg);
        Ok(Some(id))
    }

    /// Remove the messages with these ids from the history, and return how many were removed. An id
    /// not in the history is skipped. The change is written to disk on the caller's next `save`.
    ///
    /// Used by `bingle_cli logclient` to drop a message's text once the sink has it (issue #724).
    pub fn remove_messages_shared(&self, ids: &[String]) -> Result<usize, BingleError> {
        let mut guard = self
            .messages
            .lock()
            .map_err(|e| BingleError::Other(format!("mutex poisoned: {e}")))?;
        let before = guard.len();
        guard.retain(|m| !ids.contains(&m.id));
        Ok(before - guard.len())
    }

    /// `&self` core of [`BingleLocalApi::update_message_status`].
    pub fn update_message_status_shared(
        &self,
        id: &str,
        progress: f32,
        failure_reason: Option<String>,
        failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError> {
        // The route to record (issue #291): only a message completing without a failure has one;
        // pending and failed sends carry none. Worked out before taking the messages lock, so that
        // lock and the forwarded-set lock are never held together.
        let delivery_route = (progress >= 1.0 && failure_reason.is_none()).then(|| {
            if self.any_recipient_forwarded(id) {
                DeliveryRoute::StoreAndForward
            } else {
                DeliveryRoute::Direct
            }
        });
        let mut guard = match self.messages.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[update_message_status] Failed to lock messages: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };

        // Fire the notify nudge whenever a send reports a failure — the recipient is unreachable and
        // still retrying (progress < 1.0), or the send has terminally given up (progress >= 1.0).
        // Waking an offline recipient with a content-free push lets the pending retries land, so the
        // nudge must fire while the message is still unreachable, not only on give-up (which, for a
        // transient "keep retrying" failure, never happens) — bingle_notify #11/#17. A successful
        // send (progress 1.0, no failure_reason) never nudges. Dedup happens below.
        let failed_recipients = {
            if let Some(msg) = guard.iter_mut().find(|m| m.id == id) {
                msg.progress = Some(progress);
                if failure_reason.is_some() || progress >= 1.0 {
                    msg.failure_reason = failure_reason;
                    // Keep the typed cause in lockstep with the reason: set on failure, cleared on
                    // a successful/terminal send with no reason (issue #99).
                    msg.failure_kind = failure_kind;
                }
                msg.delivery_route = delivery_route;
                // What protected the sender's copy (issue #295): the envelope's suite for a
                // Mailbox hand-off, chosen here; for a direct delivery the session's, which the
                // sender records afterwards (`record_sent_session_shared`); nothing while pending
                // or failed, so a value from an earlier attempt is cleared.
                if msg.delivery_route != Some(DeliveryRoute::Direct) {
                    msg.cipher_suite = (msg.delivery_route == Some(DeliveryRoute::StoreAndForward))
                        .then(envelope_suite)
                        .flatten();
                    msg.protocol_version = None;
                    msg.key_exchange_group = None;
                }
                if delivery_route.is_some() {
                    // Delivered: any earlier store-and-forward failure no longer applies (#349).
                    msg.store_and_forward_failure = None;
                }
                if msg.failure_reason.is_some() {
                    Some((
                        msg.id.clone(),
                        msg.timestamp,
                        msg.recipient_handles.clone(),
                        msg.text.clone(),
                    ))
                } else {
                    None
                }
            } else {
                return Err(BingleError::Other(format!(
                    "Message with id {} not found",
                    id
                )));
            }
        };
        // Release the messages lock before nudging: notify_giveup takes other locks (keypair /
        // algo_ops) and hands off to the poster, which must not run under the messages lock.
        drop(guard);
        if let Some((id, sent_time, recipients, text)) = failed_recipients {
            // Store-and-forward post-on-delivery-fail (#214): post the sealed message to each
            // recipient's Sidewinder Mailbox so it survives until they reconnect. Runs on each failed
            // retry but is idempotent per recipient, so it posts once per recipient and retries only
            // recipients whose post has not yet succeeded. Gated + best-effort; never affects delivery.
            let outcome = self.forward_message_to_mailbox(&id, sent_time, &recipients, &text);
            self.apply_forward_outcome(&id, outcome);
            // Nudge after the post (#447): a recipient woken by the alert then finds the message in
            // its Mailbox, rather than polling before it lands.
            self.nudge_recipients(&id, &recipients);
        }
        Ok(())
    }

    /// Record what the session that delivered sent message `id` negotiated (issue #295). Applies
    /// only to a message completed as [`DeliveryRoute::Direct`]: one handed to a Mailbox keeps its
    /// envelope's suite, and a pending or failed one keeps none.
    pub fn record_sent_session_shared(
        &self,
        id: &str,
        session: SessionSecurity,
    ) -> Result<(), BingleError> {
        let mut guard = self
            .messages
            .lock()
            .map_err(|e| BingleError::Other(format!("mutex poisoned: {e}")))?;
        let msg = guard
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or_else(|| BingleError::Other(format!("Message with id {} not found", id)))?;
        if msg.delivery_route == Some(DeliveryRoute::Direct) && msg.failure_reason.is_none() {
            msg.cipher_suite = session.cipher_suite;
            msg.protocol_version = session.protocol_version;
            msg.key_exchange_group = session.key_exchange_group;
        }
        Ok(())
    }

    /// Fire the notify nudge for the recipients of message `id` that are due one (bingle_notify
    /// #11/#17, bingle_rust #447). Call it after the message's Mailbox post was attempted. Each
    /// recipient is nudged at most once while its post is outstanding, which wakes it so the direct
    /// retries can land, and once more when its post has landed, so it then reads the message from
    /// its Mailbox. A recipient first nudged after its post landed is nudged only that once.
    fn nudge_recipients(&self, id: &str, recipients: &[String]) {
        // Read the post state first, so the forwarded set is not locked under nudged_recipients.
        let states: Vec<(&String, bool)> = recipients
            .iter()
            .map(|handle| (handle, self.is_forwarded(id, handle)))
            .collect();
        let due: Vec<String> = match self.nudged_recipients.lock() {
            Ok(mut nudged) => states
                .into_iter()
                .filter(|(handle, posted)| {
                    let key = (id.to_string(), handle.to_string());
                    match nudged.get(&key) {
                        Some(true) => false,
                        Some(false) if !posted => false,
                        _ => {
                            nudged.insert(key, *posted);
                            true
                        }
                    }
                })
                .map(|(handle, _)| handle.clone())
                .collect(),
            Err(e) => {
                tracing::error!("[nudge_recipients] Failed to lock nudged_recipients: {}", e);
                return;
            }
        };
        if !due.is_empty() {
            self.notify_giveup(&due);
        }
    }

    /// Record a store-and-forward attempt's outcome on the message, and return whether it is now
    /// complete by store-and-forward.
    fn apply_forward_outcome(&self, id: &str, outcome: ForwardOutcome) -> bool {
        let Ok(mut guard) = self.messages.lock() else {
            tracing::error!("[forward_to_mailbox] Failed to lock messages; outcome not recorded");
            return false;
        };
        let Some(m) = guard.iter_mut().find(|m| m.id == id) else {
            return false;
        };
        match outcome {
            ForwardOutcome::Forwarded => {
                // The message is now safely in every recipient's Mailbox, so stop retrying direct
                // Bingle delivery: mark it complete and clear the transient failure. The recipient
                // reads it from the Mailbox on reconnect (#215).
                m.progress = Some(1.0);
                m.failure_reason = None;
                m.failure_kind = None;
                m.delivery_route = Some(DeliveryRoute::StoreAndForward);
                m.store_and_forward_failure = None;
                // The envelope's suite protected it (issue #295), not a DTLS session.
                m.cipher_suite = envelope_suite();
                m.protocol_version = None;
                m.key_exchange_group = None;
                true
            }
            ForwardOutcome::Disabled => {
                m.store_and_forward_failure = None;
                false
            }
            // Keep why the post did not complete on the message, so a device without log access
            // can see it beside the send failure (#349).
            ForwardOutcome::NotForwarded(reason) => {
                m.store_and_forward_failure = Some(reason);
                false
            }
        }
    }

    /// `&self` core of [`BingleLocalApi::forward_pending_to_mailbox`].
    pub fn forward_pending_to_mailbox_shared(&self) -> Result<usize, BingleError> {
        if !self.store_and_forward_send() {
            return Ok(0);
        }
        let pending = self.get_pending_messages()?;
        let mut forwarded = 0;
        for m in pending {
            let outcome =
                self.forward_message_to_mailbox(&m.id, m.timestamp, &m.recipient_handles, &m.text);
            if self.apply_forward_outcome(&m.id, outcome) {
                forwarded += 1;
            }
            // Wake the recipients whose post landed, so they read it from their Mailbox (#447).
            let posted: Vec<String> = m
                .recipient_handles
                .iter()
                .filter(|handle| self.is_forwarded(&m.id, handle))
                .cloned()
                .collect();
            self.nudge_recipients(&m.id, &posted);
        }
        Ok(forwarded)
    }

    /// Writes `keypair`'s phrase to the key store for `slot`, reads it back, and records that the
    /// store holds it, so `save` can leave it out of the state file (issue #385). Does nothing for
    /// a store that keeps the phrase in the state file. A different synced key is replaced only
    /// with `replace_synced` (issue #452).
    fn store_phrase(
        &self,
        slot: KeySlot,
        keypair: &Keypair,
        replace_synced: bool,
    ) -> Result<(), KeyStoreError> {
        if self.key_store.keeps_phrase_in_state_file() {
            return Ok(());
        }
        self.key_store.store(slot, keypair, replace_synced)?;
        match self.key_store.fetch(slot)? {
            Some(stored) if stored == *keypair => {
                if let Ok(mut held) = self.phrase_in_store.lock() {
                    held.insert(slot);
                }
                Ok(())
            }
            _ => Err(KeyStoreError::Storage(
                "the stored key did not read back the same".to_string(),
            )),
        }
    }

    /// Forgets that the key store holds `slot`'s phrase, so `save` writes it to the file again.
    fn forget_stored_phrase(&self, slot: KeySlot) {
        if let Ok(mut held) = self.phrase_in_store.lock() {
            held.remove(&slot);
        }
    }

    /// The keypair for `slot` from a loaded state file, and whether its phrase was just moved from
    /// the file into the key store (issue #385).
    ///
    /// - A phrase in the file stays in use. With a store that keeps phrases out of the file it is
    ///   copied into the store; if that fails, it stays in the file and the failure is logged, so
    ///   the key is never lost.
    /// - A keypair saved without its phrase takes the phrase from the store. If the store doesn't
    ///   have it (for example, a state file restored from a backup to another device), there is no
    ///   keypair, and the user restores with their recovery phrase.
    fn resolve_loaded_key(
        &self,
        slot: KeySlot,
        persisted: Option<PersistedKeypair>,
    ) -> (Option<Keypair>, bool) {
        let Some(persisted) = persisted else {
            return (None, false);
        };
        match persisted.passphrase {
            Some(passphrase) => {
                let kp = Keypair {
                    id: persisted.id,
                    passphrase,
                };
                if self.key_store.keeps_phrase_in_state_file() {
                    return (Some(kp), false);
                }
                // Never replaces a synced key: if that's refused, the phrase stays in the file.
                match self.store_phrase(slot, &kp, false) {
                    Ok(()) => {
                        tracing::info!(
                            "[load] moved the {:?} key for {} out of the state file",
                            slot,
                            kp.id
                        );
                        (Some(kp), true)
                    }
                    Err(e) => {
                        tracing::error!(
                            "[load] couldn't move the {:?} key for {} into the key store; keeping it in the state file: {}",
                            slot,
                            kp.id,
                            e
                        );
                        (Some(kp), false)
                    }
                }
            }
            None => match self.key_store.fetch(slot) {
                Ok(Some(kp)) if kp.id == persisted.id => {
                    if let Ok(mut held) = self.phrase_in_store.lock() {
                        held.insert(slot);
                    }
                    (Some(kp), false)
                }
                Ok(_) => {
                    tracing::warn!(
                        "[load] the {:?} key for {} is not in the key store",
                        slot,
                        persisted.id
                    );
                    (None, false)
                }
                Err(e) => {
                    tracing::error!(
                        "[load] couldn't read the {:?} key for {} from the key store: {}",
                        slot,
                        persisted.id,
                        e
                    );
                    (None, false)
                }
            },
        }
    }

    /// Whether the state file should carry `slot`'s phrase.
    fn phrase_goes_in_file(&self, slot: KeySlot) -> bool {
        self.key_store.keeps_phrase_in_state_file()
            || !self
                .phrase_in_store
                .lock()
                .map(|held| held.contains(&slot))
                .unwrap_or(false)
    }

    /// Makes `kp` the current keypair and clears everything cached for the previous one.
    fn set_current_keypair(&self, kp: &Keypair) {
        if let Ok(mut guard) = self.keypair.lock() {
            *guard = Some(kp.clone());
        }
        // The account's on-chain state is unknown (it may already be registered), so clear the
        // memoized ACTIVE handle/status and let keypair_status re-resolve from chain.
        if let Ok(mut g) = self.own_handle.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.own_handle_app_id.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.live_app_confirmed.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.last_status.lock() {
            *g = None;
        }
        // Invalidate cached AlgoOps since keypair changed
        if let Ok(mut ops_guard) = self.algo_ops.lock() {
            *ops_guard = None;
        }
    }

    /// `&self` core of [`BingleLocalApi::import_keypair`].
    pub fn import_keypair_shared(
        &self,
        passphrase: String,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleError> {
        tracing::info!("[BingleLocalApi] Importing keypair from passphrase");
        // Validate the mnemonic and derive the account id. The passphrase itself is never logged.
        let id = AlgoOps::address_from_passphrase(&passphrase)
            .map_err(|e| BingleError::Other(e.to_string()))?;
        let kp = Keypair { id, passphrase };
        tracing::info!("[BingleLocalApi] Imported keypair with id: {}", kp.id);
        // Keep the phrase before making it current, so a key that can't be stored is never used.
        self.store_phrase(KeySlot::Current, &kp, replace_synced_key)
            .map_err(|e| store_failure("couldn't store the imported key", e))?;
        self.set_current_keypair(&kp);
        Ok(kp)
    }
}

/// How [`delete_account`](BingleLocalApi::delete_account) reports a failed on-chain opt-out. Nothing
/// on the device has changed yet and a retry resumes, so the app only needs to know it can retry:
/// an unreachable node stays [`BingleError::Algo`] with
/// [`HostUnreachable`](AlgoErrorKind::HostUnreachable) (bingle_jsi's `NoBlockchain`), and every
/// other failure becomes [`BingleError::Retryable`].
/// How storing a new current key fails: a refused replacement of a synced key keeps its stored
/// address for the app's warning (issue #452); anything else is reported with `context`.
fn store_failure(context: &str, e: KeyStoreError) -> BingleError {
    match e {
        KeyStoreError::WouldReplaceSyncedKey { stored_address } => {
            BingleError::SyncedKeyWouldBeReplaced(stored_address)
        }
        other => BingleError::Other(format!("{context}: {other}")),
    }
}

fn opt_out_failure(role: &str, e: BingleError) -> BingleError {
    match e {
        BingleError::Algo(ae) if ae.kind == AlgoErrorKind::HostUnreachable => BingleError::Algo(ae),
        other => BingleError::Retryable(format!(
            "opting the {role} account out of the Bingle DApp failed: {other}"
        )),
    }
}

impl BingleLocalApi for BingleApiLocalImpl {
    fn generate_keypair(&mut self) -> Result<Keypair, BingleError> {
        self.generate_keypair_replacing(false)
    }

    fn generate_keypair_replacing(
        &mut self,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleError> {
        tracing::info!("[BingleLocalApi] Generating new keypair");
        let (id, passphrase) = AlgoOps::generate_keypair();
        let kp = Keypair { id, passphrase };
        tracing::info!("[BingleLocalApi] Generated keypair with id: {}", kp.id);
        // Keep the phrase before making it current, so a key that can't be stored is never used.
        self.store_phrase(KeySlot::Current, &kp, replace_synced_key)
            .map_err(|e| store_failure("couldn't store the new key", e))?;
        // A brand-new keypair is not yet ACTIVE: set_current_keypair clears the memoized ACTIVE
        // handle/status so keypair_status re-resolves from chain until this account registers.
        self.set_current_keypair(&kp);
        Ok(kp)
    }

    fn import_keypair(&mut self, passphrase: String) -> Result<Keypair, BingleError> {
        self.import_keypair_shared(passphrase, false)
    }

    fn import_keypair_replacing(
        &mut self,
        passphrase: String,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleError> {
        self.import_keypair_shared(passphrase, replace_synced_key)
    }

    fn begin_recovery_keypair(&mut self) -> Result<Keypair, BingleError> {
        let current = self.get_keypair()?.ok_or_else(|| {
            BingleError::Other("no keypair to recover: generate or import one first".to_string())
        })?;
        let mut pending = self
            .recovery_keypair
            .lock()
            .map_err(|e| BingleError::Other(format!("mutex poisoned: {}", e)))?;
        if let Some(kp) = pending.as_ref() {
            tracing::info!("[BingleLocalApi] Resuming recovery to {}", kp.id);
            return Ok(kp.clone());
        }
        let (id, passphrase) = AlgoOps::generate_keypair();
        let kp = Keypair { id, passphrase };
        tracing::info!(
            "[BingleLocalApi] Beginning recovery from {} to {}",
            current.id,
            kp.id
        );
        // The recovery key follows the current one; a recovery the user started may replace a
        // leftover synced recovery key (issue #452 covers the current key only).
        self.store_phrase(KeySlot::Recovery, &kp, true)
            .map_err(|e| BingleError::Other(format!("couldn't store the recovery key: {e}")))?;
        *pending = Some(kp.clone());
        Ok(kp)
    }

    fn get_recovery_keypair(&self) -> Result<Option<Keypair>, BingleError> {
        self.recovery_keypair
            .lock()
            .map(|g| g.clone())
            .map_err(|e| BingleError::Other(format!("mutex poisoned: {}", e)))
    }

    fn complete_recovery_keypair(&mut self) -> Result<Keypair, BingleError> {
        let pending = self
            .get_recovery_keypair()?
            .ok_or_else(|| BingleError::Other("no recovery is pending".to_string()))?;
        // The user confirmed moving the account, so a synced key is replaced (issue #452).
        let kp = self.import_keypair_shared(pending.passphrase, true)?;
        if let Ok(mut g) = self.recovery_keypair.lock() {
            *g = None;
        }
        // The recovery key is now the current one, so its separate copy is no longer needed.
        if let Err(e) = self.key_store.delete(KeySlot::Recovery) {
            tracing::warn!(
                "[BingleLocalApi] couldn't remove the stored recovery key: {}",
                e
            );
        }
        self.forget_stored_phrase(KeySlot::Recovery);
        tracing::info!("[BingleLocalApi] Completed recovery to {}", kp.id);
        Ok(kp)
    }

    fn key_storage_status(&self) -> Result<KeyStorageStatus, BingleError> {
        self.key_store
            .status()
            .map_err(|e| BingleError::Other(e.to_string()))
    }

    fn set_device_only(&self, enabled: bool) -> Result<(), BingleError> {
        self.key_store
            .set_device_only(enabled)
            .map_err(|e| BingleError::Other(e.to_string()))
    }

    fn mark_phrase_backed_up(&self) -> Result<(), BingleError> {
        self.key_store
            .mark_phrase_backed_up()
            .map_err(|e| BingleError::Other(e.to_string()))
    }

    fn restore_stored_key(&mut self) -> Result<Keypair, BingleError> {
        let kp = self
            .key_store
            .fetch(KeySlot::Current)
            .map_err(|e| BingleError::Other(e.to_string()))?
            .ok_or_else(|| BingleError::Other(KeyStoreError::NoKey.to_string()))?;
        if let Ok(mut held) = self.phrase_in_store.lock() {
            held.insert(KeySlot::Current);
        }
        self.set_current_keypair(&kp);
        tracing::info!("[BingleLocalApi] Restored the stored key for {}", kp.id);
        Ok(kp)
    }

    fn remove_key_from_device(&mut self) -> Result<(), BingleError> {
        self.remove_stored_keys()?;
        tracing::info!("[BingleLocalApi] Removed the key from this device");
        Ok(())
    }

    fn delete_account(&mut self) -> Result<(), BingleError> {
        let opt_out = {
            let config = self.config();
            ChainAccountOptOut::new(config.algo_config.clone(), config.app_id)
        };
        self.delete_account_with(&opt_out)
    }

    fn state_file_status(&self) -> StateFileStatus {
        self.state_file
            .lock()
            .map(|g| g.1)
            .unwrap_or(StateFileStatus::NotLoaded)
    }

    fn open_state_with_recovery_phrase(
        &mut self,
        path: &str,
        phrase: String,
    ) -> Result<Keypair, BingleError> {
        self.restore_with_phrase(path, phrase)
    }

    fn forget_state_key(&self) {
        if let Ok(mut sealed) = self.sealed.lock() {
            sealed.forget_data_key();
        }
    }

    fn app_record(&self, name: &str) -> Result<Option<String>, BingleError> {
        self.app_record_inner(name)
    }

    fn set_app_record(&mut self, name: &str, json: String) -> Result<(), BingleError> {
        self.set_app_record_inner(name, json)
    }

    fn remove_app_record(&mut self, name: &str) -> Result<(), BingleError> {
        self.remove_app_record_inner(name)
    }

    fn register_keypair(&self, handle: String) -> Result<bool, BingleError> {
        tracing::info!(
            "[BingleLocalApi] Registering keypair with handle: {}",
            handle
        );
        // Validate config
        let app_id = self.config().app_id;
        let asset_id = self.config().asset_id;
        if app_id == 0 {
            return Err(BingleError::Other("app_id not set in config".to_string()));
        }
        if asset_id == 0 {
            return Err(BingleError::Other("asset_id not set in config".to_string()));
        }

        // Ensure we have blockchain ops bound to current keypair
        let ops = match self.get_algo_ops() {
            Ok(o) => o,
            Err(e) => {
                tracing::error!("[register_keypair] Failed to get AlgoOps: {}", e);
                return Err(e);
            }
        };

        // Drive the on-chain steps through the registration seam so the sequence is
        // unit-testable (issue #15, A4). Behaviour is unchanged from the previous inline
        // opt-in/buy/register flow.
        let chain_ops = ChainRegistrationOps::new(ops, app_id, asset_id);
        run_registration(&chain_ops, &handle)?;
        tracing::info!(
            "[BingleLocalApi] Keypair registered successfully with handle: {}",
            handle
        );
        // The account is now ACTIVE with this handle, permanently registered to the id. Memoize
        // it (scoped to this app) so keypair_status serves ACTIVE with no further blockchain read.
        if let Ok(mut g) = self.own_handle.lock() {
            *g = Some(handle.clone());
        }
        if let Ok(mut g) = self.own_handle_app_id.lock() {
            *g = Some(app_id);
        }
        Ok(true)
    }

    fn register_apns_token(&self, token: Vec<u8>) -> Result<bool, BingleError> {
        // Hex-encode the raw 32-byte token here (never in the Swift bridge). A mis-sized token is
        // rejected before we sign or send, so the 80-byte-token failure cannot recur.
        let token_hex = encode_apns_token(&token)?;

        // A registration needs somewhere to send it.
        let Some(gateway_url) = self.config().notify_gateway_url.clone() else {
            return Err(BingleError::Other(
                "notify_gateway_url is not configured; cannot register APNs token".to_string(),
            ));
        };
        let env = self.config().notify_env.clone();

        // The envelope issuer is the active keypair's account (no network).
        // The gateway refuses an account without a handle, so wait for one.
        let handle = self.sender_handle()?;
        let ops = self.get_algo_ops()?;

        // No topic yet: the config has no field for it, so the gateway pushes to its default topic.
        // The RN app registers through bingle_jsi instead, which takes the topic (#372, #392).
        let req = build_fresh_register_request(&ops, &token_hex, &env, None)?;

        tracing::info!(
            "[notify][register] registering APNs token for '{}' (env {}) -> {}",
            handle,
            env,
            gateway_url
        );
        self.register_poster().post_register(&gateway_url, req)
    }

    fn ensure_local_migrated(&self) -> Result<Option<String>, BingleError> {
        let app_id = self.config().app_id;
        if app_id == 0 {
            return Err(BingleError::Other("app_id not set in config".to_string()));
        }
        let ops = self.get_algo_ops()?;
        let asset_id = self.config().asset_id;
        let bgl = AlgoBingle::new(ops, app_id, asset_id);
        match bgl.ensure_local_migrated(app_id) {
            Ok(Some(txid)) => {
                tracing::info!(
                    "[BingleLocalApi] migrated local state to app {} (tx {})",
                    app_id,
                    txid
                );
                Ok(Some(txid))
            }
            Ok(None) => {
                tracing::info!(
                    "[BingleLocalApi] no local-state migration needed for app {}",
                    app_id
                );
                Ok(None)
            }
            Err(e) => {
                tracing::error!(
                    "[BingleLocalApi] local-state migration failed for app {}: {}",
                    app_id,
                    e
                );
                Err(BingleError::from_anyhow(e))
            }
        }
    }

    fn get_algo_ops(&self) -> Result<AlgoOps, BingleError> {
        // 1) Return cached instance if available
        {
            let guard = match self.algo_ops.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!("[get_algo_ops] Failed to lock algo_ops: {}", msg);
                    return Err(BingleError::Other(msg));
                }
            };
            if let Some(ops) = guard.as_ref() {
                tracing::debug!("[BingleLocalApi] get_algo_ops: returning cached instance");
                return Ok(ops.clone());
            }
        }

        // 2) No cached instance; require an existing keypair (do NOT generate here)
        let pass = {
            let guard = match self.keypair.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!("[get_algo_ops] Failed to lock keypair: {}", msg);
                    return Err(BingleError::Other(msg));
                }
            };
            match guard.as_ref().map(|k| k.passphrase.clone()) {
                Some(p) => p,
                None => {
                    // Expected, not configured yet
                    tracing::info!("[get_algo_ops] No keypair available");
                    return Err(BingleError::Other("no keypair".to_string()));
                }
            }
        };

        // 3) Construct and cache AlgoOps bound to this passphrase
        tracing::debug!(
            "[BingleLocalApi] get_algo_ops: constructing new AlgoOps with config: \
            client_api_url={}, client_api_port={}, indexer_api_url={}, indexer_api_port={}, \
            token={}, token_key={}, app_id={:?}, asset_id={:?}",
            self.config().algo_config.client_api_url,
            self.config().algo_config.client_api_port,
            self.config().algo_config.indexer_api_url,
            self.config().algo_config.indexer_api_port,
            self.config()
                .algo_config
                .token
                .as_deref()
                .unwrap_or("<none>"),
            self.config()
                .algo_config
                .token_key
                .as_deref()
                .unwrap_or("<none>"),
            self.config().algo_config.app_id,
            self.config().algo_config.asset_id,
        );
        let ops =
            AlgoOps::new_for_algorand(Some(pass), None, Some(self.config().algo_config.clone()));
        let mut cache_guard = match self.algo_ops.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!(
                    "[get_algo_ops] Failed to lock algo_ops for caching: {}",
                    msg
                );
                return Err(BingleError::Other(msg));
            }
        };
        *cache_guard = Some(ops.clone());
        Ok(ops)
    }

    fn add_contact(
        &mut self,
        handle: String,
        id: String,
        source: ContactSource,
    ) -> Result<(), BingleError> {
        self.add_contact_shared(handle, id, source)
    }

    fn block_contact(&mut self, id: String) -> Result<(), BingleError> {
        tracing::info!("[BingleLocalApi] Blocking contact: id={}", id);
        self.set_contact_blocked(&id, true)
    }

    fn unblock_contact(&mut self, id: String) -> Result<(), BingleError> {
        tracing::info!("[BingleLocalApi] Unblocking contact: id={}", id);
        self.set_contact_blocked(&id, false)
    }

    fn remove_contact(&mut self, id: String) -> Result<(), BingleError> {
        tracing::info!("[BingleLocalApi] Removing contact: id={}", id);
        if id.trim().is_empty() {
            return Err(BingleError::Other("id cannot be empty".to_string()));
        }
        let mut map = match self.contacts.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[remove_contact] Failed to lock contacts: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        if map.remove(&id).is_some() {
            Ok(())
        } else {
            Err(BingleError::Other("contact not found".to_string()))
        }
    }

    fn is_blocked(&self, id: &str) -> Result<bool, BingleError> {
        if id.trim().is_empty() {
            return Err(BingleError::Other("id cannot be empty".to_string()));
        }
        let map = match self.contacts.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[is_blocked] Failed to lock contacts: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        Ok(map.get(id).map(|(_, _, b)| *b).unwrap_or(false))
    }

    fn get_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        self.contacts_with_blocked(false)
    }

    fn get_blocked_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        self.contacts_with_blocked(true)
    }

    fn add_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        cipher_suite: Option<String>,
    ) -> Result<(), BingleError> {
        self.add_message_shared(
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            cipher_suite,
        )
        .map(|_| ())
    }

    fn add_received_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        message: &serde_json::Value,
    ) -> Result<bool, BingleError> {
        self.add_received_message_shared(sender_handle, recipient_handles, timestamp, message)
            .map(|id| id.is_some())
    }

    fn queue_message(
        &mut self,
        recipient_handles: Vec<String>,
        text: String,
    ) -> Result<(), BingleError> {
        tracing::debug!(
            "[BingleLocalApi] Queuing message to: {:?}",
            recipient_handles
        );
        // Use the cached registered handle so queuing works offline once the account is
        // registered; only a genuine first run (empty cache) needs a live status read.
        let sender_handle = self.sender_handle()?;

        if recipient_handles.is_empty() {
            return Err(BingleError::Other(
                "recipient_handles cannot be empty".to_string(),
            ));
        }
        if recipient_handles.iter().any(|h| h.trim().is_empty()) {
            return Err(BingleError::Other(
                "recipient_handles cannot contain empty handles".to_string(),
            ));
        }
        if text.trim().is_empty() {
            return Err(BingleError::Other("text cannot be empty".to_string()));
        }

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| BingleError::Other(e.to_string()))?
            .as_millis() as i64;

        let msg = Message {
            id: new_message_id(),
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            cipher_suite: None,
            protocol_version: None,
            key_exchange_group: None,
            progress: Some(0.0),
            failure_reason: None,
            failure_kind: None,
            sent_time: None,
            delivered_time: None,
            signature: None,
            delivery_route: None,
            store_and_forward_failure: None,
        };

        let mut guard = match self.messages.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[queue_message] Failed to lock messages: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        guard.push(msg);
        Ok(())
    }

    fn update_message_status(
        &mut self,
        id: &str,
        progress: f32,
        failure_reason: Option<String>,
        failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError> {
        self.update_message_status_shared(id, progress, failure_reason, failure_kind)
    }

    fn record_sent_session(
        &mut self,
        id: &str,
        session: SessionSecurity,
    ) -> Result<(), BingleError> {
        self.record_sent_session_shared(id, session)
    }

    fn get_pending_messages(&self) -> Result<Vec<Message>, BingleError> {
        let guard = match self.messages.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[get_pending_messages] Failed to lock messages: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        Ok(guard
            .iter()
            .filter(|m| m.progress.is_some_and(|p| p < 1.0))
            .cloned()
            .collect())
    }

    fn get_messages(&self) -> Result<Vec<Message>, BingleError> {
        let guard = match self.messages.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[get_messages] Failed to lock messages: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        // By send time (issue #69); a stable sort keeps the stored order for equal times.
        let mut messages = guard.clone();
        messages.sort_by_key(Message::order_time);
        Ok(messages)
    }

    fn poll_mailbox(&self) -> Result<Vec<Message>, BingleError> {
        // The read-on-reconnect logic lives in the `store_and_forward` child module (#215).
        self.poll_mailbox_inner(&IgnoreMailboxPollProgress)
            .map(|poll| poll.messages)
    }

    fn poll_mailbox_outcome(&self) -> Result<MailboxPoll, BingleError> {
        self.poll_mailbox_inner(&IgnoreMailboxPollProgress)
    }

    fn poll_mailbox_observed(
        &self,
        observer: &dyn MailboxPollObserver,
    ) -> Result<MailboxPoll, BingleError> {
        self.poll_mailbox_inner(observer)
    }

    fn forward_pending_to_mailbox(&self) -> Result<usize, BingleError> {
        self.forward_pending_to_mailbox_shared()
    }

    fn set_store_and_forward(&mut self, send: bool, receive: bool) {
        // The gates are read per-operation from `config` (see the store_and_forward child module), so
        // swapping them here takes effect on the next send/poll — the keypair, contacts, history and
        // live connections are separate fields and are untouched (story #242).
        if let Ok(mut config) = self.config.write() {
            config.store_and_forward_send = send;
            config.store_and_forward_receive = receive;
        }
        tracing::info!(
            "[BingleLocalApi] store-and-forward gates set: send={send} receive={receive}"
        );
    }

    fn set_notify(&mut self, enabled: bool, gateway_url: Option<String>) {
        // notify_on_giveup + notify_gateway_url are read per-give-up, so this applies live (story #242).
        tracing::info!(
            "[BingleLocalApi] notify set: enabled={enabled} gateway={}",
            gateway_url.as_deref().unwrap_or("<none>")
        );
        if let Ok(mut config) = self.config.write() {
            config.notify_on_giveup = enabled;
            config.notify_gateway_url = gateway_url;
        }
    }

    fn messaging_settings(&self) -> MessagingSettings {
        MessagingSettings {
            store_and_forward_send: self.config().store_and_forward_send,
            store_and_forward_receive: self.config().store_and_forward_receive,
            notify_on_giveup: self.config().notify_on_giveup,
            notify_gateway_url: self.config().notify_gateway_url.clone(),
        }
    }

    fn save(&self, path: &str) -> Result<(), BingleError> {
        tracing::info!("[BingleLocalApi] Saving state to: {}", path);
        // Build serializable snapshot
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct ContactEntry {
            id: String,
            handle: String,
            source: ContactSource,
            is_blocked: bool,
        }
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct ForwardedEntry {
            message_id: String,
            handle: String,
        }
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct LocalState {
            keypair: Option<PersistedKeypair>,
            // A handle clash recovery's pending keypair (issue #344); omitted when none is pending.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            recovery_keypair: Option<PersistedKeypair>,
            contacts: Vec<ContactEntry>,
            messages: Vec<Message>,
            // The registered handle, memoized once ACTIVE so status survives restart with no
            // blockchain read (issue #18/#31). Only set when the account is ACTIVE.
            #[serde(default)]
            own_handle: Option<String>,
            // The app id `own_handle` was established on. Absent in state written before app-scoped
            // memoization; a missing value means the memo is not trusted (forces a re-resolve, so
            // an upgrading user migrates instead of falsely reading as ACTIVE on the new app).
            #[serde(default)]
            own_handle_app_id: Option<u64>,
            // (message id, recipient handle) pairs already posted to a Sidewinder Mailbox, so
            // store-and-forward does not re-post after a restart (store-and-forward epic #200, #214).
            #[serde(default)]
            forwarded_messages: Vec<ForwardedEntry>,
            // The app's own records (issue #471); omitted when there are none.
            #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
            app_records: BTreeMap<String, String>,
            // The highest envelope format rank used with each recipient address (issue #750);
            // omitted when there are none.
            #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
            format_pins: BTreeMap<String, u32>,
            // Mailbox envelopes this build can't read yet, oldest first (issue #750); omitted when
            // there are none.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            held_envelopes: Vec<PersistedHeldEnvelope>,
        }

        // Snapshot under locks (avoid holding multiple locks longer than needed)
        let keypair = {
            let g = match self.keypair.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!("[save] Failed to lock keypair: {}", msg);
                    return Err(BingleError::Other(msg));
                }
            };
            g.clone()
        };
        let recovery_keypair = match self.recovery_keypair.lock() {
            Ok(g) => g.clone(),
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[save] Failed to lock recovery keypair: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        let contacts_vec: Vec<ContactEntry> = {
            let map = match self.contacts.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!("[save] Failed to lock contacts: {}", msg);
                    return Err(BingleError::Other(msg));
                }
            };
            map.iter()
                .map(|(id, (handle, source, blocked))| ContactEntry {
                    id: id.clone(),
                    handle: handle.clone(),
                    source: source.clone(),
                    is_blocked: *blocked,
                })
                .collect()
        };
        let messages = {
            let g = match self.messages.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!("[save] Failed to lock messages: {}", msg);
                    return Err(BingleError::Other(msg));
                }
            };
            g.clone()
        };

        let own_handle = self.own_handle.lock().ok().and_then(|g| g.clone());
        let own_handle_app_id = self.own_handle_app_id.lock().ok().and_then(|g| *g);
        let forwarded_messages: Vec<ForwardedEntry> = self
            .forwarded_messages
            .lock()
            .map(|g| {
                g.iter()
                    .map(|(message_id, handle)| ForwardedEntry {
                        message_id: message_id.clone(),
                        handle: handle.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let app_records = match self.app_records.lock() {
            Ok(g) => g.clone(),
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[save] Failed to lock app records: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        let format_pins = match self.format_pins.lock() {
            Ok(g) => g.clone(),
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[save] Failed to lock format pins: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        let held_envelopes: Vec<PersistedHeldEnvelope> = match self.held_envelopes.lock() {
            Ok(g) => g
                .iter()
                .map(|held| PersistedHeldEnvelope {
                    envelope: general_purpose::STANDARD.encode(&held.bytes),
                    kept_at: held.kept_at,
                })
                .collect(),
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[save] Failed to lock held envelopes: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };

        // The phrase goes in the file only while the key store doesn't hold it (issue #385).
        let persist = |slot: KeySlot, kp: Keypair| PersistedKeypair {
            passphrase: self.phrase_goes_in_file(slot).then_some(kp.passphrase),
            id: kp.id,
        };
        let state = LocalState {
            keypair: keypair.clone().map(|kp| persist(KeySlot::Current, kp)),
            recovery_keypair: recovery_keypair.map(|kp| persist(KeySlot::Recovery, kp)),
            contacts: contacts_vec,
            messages,
            own_handle,
            own_handle_app_id,
            forwarded_messages,
            app_records,
            format_pins,
            held_envelopes,
        };

        let json = match serde_json::to_vec_pretty(&state) {
            Ok(json) => Zeroizing::new(json),
            Err(e) => {
                let msg = e.to_string();
                tracing::error!("[save] Failed to serialize state for '{}': {}", path, msg);
                return Err(BingleError::Other(msg));
            }
        };
        let bytes = self.state_bytes_for_save(path, json, keypair.as_ref())?;
        write_atomically(path, &bytes)?;
        tracing::info!("[BingleLocalApi] State saved successfully to: {}", path);
        Ok(())
    }

    fn load(&mut self, path: &str) -> Result<(), BingleError> {
        tracing::info!("[BingleLocalApi] Loading state from: {}", path);
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct ContactEntry {
            id: String,
            handle: String,
            source: ContactSource,
            is_blocked: bool,
        }
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct ForwardedEntry {
            // Absent in state written before message ids (issue #209), which keyed by timestamp.
            #[serde(default)]
            message_id: Option<String>,
            #[serde(default)]
            timestamp: Option<i64>,
            handle: String,
        }
        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct LocalState {
            #[serde(default)]
            keypair: Option<PersistedKeypair>,
            #[serde(default)]
            recovery_keypair: Option<PersistedKeypair>,
            #[serde(default)]
            contacts: Vec<ContactEntry>,
            #[serde(default)]
            messages: Vec<Message>,
            #[serde(default)]
            own_handle: Option<String>,
            #[serde(default)]
            own_handle_app_id: Option<u64>,
            #[serde(default)]
            forwarded_messages: Vec<ForwardedEntry>,
            #[serde(default)]
            app_records: BTreeMap<String, String>,
            #[serde(default)]
            format_pins: BTreeMap<String, u32>,
            #[serde(default)]
            held_envelopes: Vec<PersistedHeldEnvelope>,
        }

        // A sealed file is opened with this device's key (issue #459); one that doesn't open is
        // recorded, so it isn't saved over, and its error returned.
        let (json, was_sealed) = self.read_state_json(path)?;
        let state: LocalState = match serde_json::from_slice(&json) {
            Ok(s) => s,
            Err(e) => {
                let msg = e.to_string();
                tracing::error!("[load] Failed to parse JSON from '{}': {}", path, msg);
                return Err(BingleError::Other(msg));
            }
        };

        // Resolve each keypair's phrase: from the file (moving it into the key store when the
        // store keeps it out of the file), or from the key store (issue #385).
        if let Ok(mut held) = self.phrase_in_store.lock() {
            held.clear();
        }
        let (keypair, moved_current) = self.resolve_loaded_key(KeySlot::Current, state.keypair);
        let (recovery_keypair, moved_recovery) =
            self.resolve_loaded_key(KeySlot::Recovery, state.recovery_keypair);

        // Replace current state under locks
        if let Ok(mut k) = self.keypair.lock() {
            *k = keypair;
        } else {
            tracing::error!("[load] Failed to lock keypair: mutex poisoned");
            return Err(BingleError::Other("mutex poisoned".to_string()));
        }
        if let Ok(mut k) = self.recovery_keypair.lock() {
            *k = recovery_keypair;
        } else {
            tracing::error!("[load] Failed to lock recovery keypair: mutex poisoned");
            return Err(BingleError::Other("mutex poisoned".to_string()));
        }
        // Invalidate cached AlgoOps since keypair may have changed
        if let Ok(mut ops_guard) = self.algo_ops.lock() {
            *ops_guard = None;
        } else {
            tracing::error!("[load] Failed to lock algo_ops: mutex poisoned");
            return Err(BingleError::Other("mutex poisoned".to_string()));
        }
        if let Ok(mut map) = self.contacts.lock() {
            map.clear();
            for ce in state.contacts.into_iter() {
                map.insert(ce.id, (ce.handle, ce.source, ce.is_blocked));
            }
        } else {
            tracing::error!("[load] Failed to lock contacts: mutex poisoned");
            return Err(BingleError::Other("mutex poisoned".to_string()));
        }
        // A message stored before ids existed gets its legacy id (issue #209), stable across loads.
        let mut messages = state.messages;
        for m in messages.iter_mut().filter(|m| m.id.is_empty()) {
            m.id = legacy_message_id(m.timestamp);
        }
        if let Ok(mut msgs) = self.messages.lock() {
            *msgs = messages;
        } else {
            tracing::error!("[load] Failed to lock messages: mutex poisoned");
            return Err(BingleError::Other("mutex poisoned".to_string()));
        }
        // Restore the memoized ACTIVE handle so keypair_status serves ACTIVE with no blockchain
        // read after a restart. The in-memory last_status cache does not persist; drop it so the
        // reloaded account re-resolves cleanly.
        if let Ok(mut oh) = self.own_handle.lock() {
            *oh = state.own_handle;
        }
        if let Ok(mut oha) = self.own_handle_app_id.lock() {
            *oha = state.own_handle_app_id;
        }
        // Restore the store-and-forward posted-set so a restart does not re-post an already-forwarded
        // message to the recipient's Mailbox (store-and-forward epic #200, story #214).
        if let Ok(mut fwd) = self.forwarded_messages.lock() {
            *fwd = state
                .forwarded_messages
                .into_iter()
                .filter_map(|e| {
                    // An entry from before message ids names its message by timestamp, which maps
                    // to that message's legacy id.
                    let id = e.message_id.or(e.timestamp.map(legacy_message_id))?;
                    Some((id, e.handle))
                })
                .collect();
        }
        if let Ok(mut records) = self.app_records.lock() {
            *records = state.app_records;
        }
        if let Ok(mut pins) = self.format_pins.lock() {
            *pins = state.format_pins;
        }
        if let Ok(mut held) = self.held_envelopes.lock() {
            // An entry that doesn't decode is dropped with a warning; nothing else could read it.
            *held = state
                .held_envelopes
                .iter()
                .filter_map(|h| match general_purpose::STANDARD.decode(&h.envelope) {
                    Ok(bytes) => Some(local_state::HeldEnvelope {
                        bytes,
                        kept_at: h.kept_at,
                    }),
                    Err(e) => {
                        tracing::warn!("[load] dropping a held envelope that doesn't decode: {e}");
                        None
                    }
                })
                .collect();
        }
        if let Ok(mut ls) = self.last_status.lock() {
            *ls = None;
        }

        self.set_state_file(
            path,
            if was_sealed {
                StateFileStatus::Sealed
            } else {
                StateFileStatus::Plain
            },
        );

        // A phrase just moved into the key store comes out of the file now (issue #385), and a
        // plain file is sealed now when sealing is on (issue #459): the rename replaces it whole,
        // so an interrupted rewrite leaves the plain file. If this save fails, the next one does it;
        // the phrase is safe in the store either way.
        let migrate = !was_sealed && self.config().encrypt_state;
        if (moved_current || moved_recovery || migrate)
            && let Err(e) = self.save(path)
        {
            tracing::warn!("[load] couldn't rewrite '{}' yet: {}", path, e);
        }

        tracing::info!("[BingleLocalApi] State loaded successfully from: {}", path);
        Ok(())
    }

    fn network_available(&self, force_recheck: bool) -> Result<bool, BingleError> {
        // Serve a recent cached result unless a fresh probe is explicitly requested.
        if !force_recheck
            && let Ok(guard) = self.last_network_check.lock()
            && let Some((available, at)) = *guard
            && at.elapsed() < NETWORK_CHECK_TTL
        {
            return Ok(available);
        }

        // Probe the node with an account_balance read (the same check start uses). Without a
        // keypair (or if ops can't be built) there is nothing to send/register, so report the
        // network as unavailable rather than erroring — the caller should not attempt to send.
        let ops = match self.get_algo_ops() {
            Ok(ops) => ops,
            Err(e) => {
                tracing::debug!(
                    "[BingleLocalApi][network_available] no algo ops ({}); reporting unavailable",
                    e
                );
                if let Ok(mut guard) = self.last_network_check.lock() {
                    *guard = Some((false, std::time::Instant::now()));
                }
                return Ok(false);
            }
        };
        let available = match ops.account_balance() {
            // The node responded (even a non-network error means it was reachable).
            Ok(_) => true,
            Err(e) => !algo_host_unreachable(&BingleError::from_anyhow(e)),
        };

        if let Ok(mut guard) = self.last_network_check.lock() {
            *guard = Some((available, std::time::Instant::now()));
        }
        tracing::debug!(
            "[BingleLocalApi][network_available] available={} (force_recheck={})",
            available,
            force_recheck
        );
        Ok(available)
    }

    fn keypair_status(&self) -> Result<KeypairStatus, BingleError> {
        tracing::info!("[BingleLocalApi][keypair_status] Checking keypair status");
        // 1) Check if keypair exists
        let kp = {
            let guard = match self.keypair.lock() {
                Ok(g) => g,
                Err(e) => {
                    let msg = format!("mutex poisoned: {}", e);
                    tracing::error!(
                        "[BingleLocalApi][keypair_status] Failed to lock keypair: {}",
                        msg
                    );
                    return Err(BingleError::Other(msg));
                }
            };
            match guard.as_ref() {
                Some(k) => k.clone(),
                None => {
                    tracing::info!(
                        "[BingleLocalApi][keypair_status] Keypair status: None (no keypair)"
                    );
                    return Ok(KeypairStatus {
                        status: "None".to_string(),
                        id: None,
                        handle: None,
                        required_algo: None,
                        stale: false,
                    });
                }
            }
        };

        let algorand_id = kp.id.clone();

        let configured_app_id = self.config().app_id;

        // Serve the memoized ACTIVE handle without a blockchain read — but only when the memo was
        // established for the *currently configured* app. This keeps steady-state polling read-free
        // (issue #18/#31) while staying correct across an app upgrade:
        //   - memo app == configured app: the account is registered here. Confirm once per session
        //     that the app has not been superseded (else UPGRADE_REQUIRED), then serve ACTIVE.
        //   - memo app != configured app, or no recorded app (state written before app-scoped
        //     memoization): the memo is stale for this app, so fall through to the full on-chain
        //     check. That reports non-ACTIVE and lets the caller drive the one-time local migration.
        // When no app is configured (app_id 0, e.g. tests) there is nothing to scope against, so the
        // memo is served as before.
        let memoized_handle = self.own_handle.lock().ok().and_then(|g| g.clone());
        let memo_app_id = self.own_handle_app_id.lock().ok().and_then(|g| *g);
        if let Some(handle) = memoized_handle
            && (configured_app_id == 0 || memo_app_id == Some(configured_app_id))
        {
            // A registered user still configured for a *superseded* app must be told to upgrade.
            // Check the successor pointer once per session and cache the "live" result so later
            // polls stay read-free. A read error is best-effort: serve ACTIVE rather than block.
            let already_live =
                self.live_app_confirmed.lock().ok().and_then(|g| *g) == Some(configured_app_id);
            if configured_app_id > 0
                && !already_live
                && let Ok(ops) = self.get_algo_ops()
            {
                let bgl = AlgoBingle::new(ops, configured_app_id, self.config().asset_id);
                match bgl.successor_app(configured_app_id) {
                    Ok(Some(successor)) => {
                        tracing::info!(
                            "[BingleLocalApi][keypair_status] memoized app {} superseded by {}; UPGRADE_REQUIRED",
                            configured_app_id,
                            successor
                        );
                        return Ok(KeypairStatus {
                            status: "UPGRADE_REQUIRED".to_string(),
                            id: Some(algorand_id),
                            handle: None,
                            required_algo: None,
                            stale: false,
                        });
                    }
                    Ok(None) => {
                        if let Ok(mut g) = self.live_app_confirmed.lock() {
                            *g = Some(configured_app_id);
                        }
                    }
                    Err(e) => tracing::debug!(
                        "[BingleLocalApi][keypair_status] memoized-app successor check failed (serving ACTIVE): {}",
                        BingleError::from_anyhow(e)
                    ),
                }
            }
            tracing::debug!(
                "[BingleLocalApi][keypair_status] ACTIVE (memoized handle '{}' for app {}); skipping blockchain",
                handle,
                configured_app_id
            );
            return Ok(KeypairStatus {
                status: "ACTIVE".to_string(),
                id: Some(algorand_id),
                handle: Some(handle),
                required_algo: None,
                stale: false,
            });
        }

        // Superseded-app gate for the non-memoized path: if the configured app has been marked
        // superseded (a newer app replaced it), the client must upgrade. Report UPGRADE_REQUIRED and
        // short-circuit ahead of the funding/registration checks — the whole app is retired
        // regardless of this account's funding or handle. Best-effort: a read error falls through to
        // the normal status rather than blocking the user.
        if configured_app_id > 0 {
            match self.get_algo_ops() {
                Ok(ops) => {
                    let bgl = AlgoBingle::new(ops, configured_app_id, self.config().asset_id);
                    match bgl.successor_app(configured_app_id) {
                        Ok(Some(successor)) => {
                            tracing::info!(
                                "[BingleLocalApi][keypair_status] app {} superseded by {}; UPGRADE_REQUIRED",
                                configured_app_id,
                                successor
                            );
                            return Ok(KeypairStatus {
                                status: "UPGRADE_REQUIRED".to_string(),
                                id: Some(algorand_id),
                                handle: None,
                                required_algo: None,
                                stale: false,
                            });
                        }
                        Ok(None) => {}
                        Err(e) => {
                            // Best-effort: a read failure never blocks status. A host-unreachable
                            // outage is expected and logs at debug so a polling UI does not flood
                            // the log; any other failure logs at warn.
                            let e = BingleError::from_anyhow(e);
                            if algo_host_unreachable(&e) {
                                tracing::debug!(
                                    "[BingleLocalApi][keypair_status] successor check unreachable (continuing): {}",
                                    e
                                );
                            } else {
                                tracing::warn!(
                                    "[BingleLocalApi][keypair_status] successor check failed (continuing): {}",
                                    e
                                );
                            }
                        }
                    }
                }
                Err(e) => tracing::warn!(
                    "[BingleLocalApi][keypair_status] get_algo_ops for successor check failed (continuing): {}",
                    e
                ),
            }
        }

        // 2) Get AlgoOps for blockchain queries
        let ops = match self.get_algo_ops() {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(
                    "[BingleLocalApi][keypair_status] Failed to get AlgoOps: {}",
                    e
                );
                return Err(e);
            }
        };

        // 3) Resolve registration and funding from chain; a failed read falls back to the
        // last-known status during an outage.
        let status = match account_status_from_chain(
            ops,
            configured_app_id,
            self.config().asset_id,
            algorand_id,
        ) {
            Ok(s) => s,
            Err(failure) => {
                return self
                    .fallback_status(&failure.context, BingleError::from_anyhow(failure.error));
            }
        };
        self.cache_status(&status);
        Ok(status)
    }

    fn inspect_passphrase(&self, passphrase: String) -> Result<KeypairStatus, BingleError> {
        // Validate the mnemonic and derive the account id exactly as import_keypair does. The
        // passphrase itself is never logged.
        let address = AlgoOps::address_from_passphrase(&passphrase)
            .map_err(|e| BingleError::Other(e.to_string()))?;
        tracing::info!(
            "[BingleLocalApi][inspect_passphrase] Inspecting account {}",
            address
        );
        // A throwaway AlgoOps for this phrase: the cached one belongs to the stored keypair.
        let ops = AlgoOps::new_for_algorand(
            Some(passphrase),
            None,
            Some(self.config().algo_config.clone()),
        );
        let app_id = self.config().app_id;
        let asset_id = self.config().asset_id;
        account_status_from_chain(ops, app_id, asset_id, address).map_err(|failure| {
            tracing::warn!(
                "[BingleLocalApi][inspect_passphrase] {}: {}",
                failure.context,
                failure.error
            );
            BingleError::from_anyhow(failure.error)
        })
    }

    fn get_keypair(&self) -> Result<Option<Keypair>, BingleError> {
        let guard = match self.keypair.lock() {
            Ok(g) => g,
            Err(e) => {
                let msg = format!("mutex poisoned: {}", e);
                tracing::error!("[get_keypair] Failed to lock keypair: {}", msg);
                return Err(BingleError::Other(msg));
            }
        };
        Ok(guard.clone())
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Whether `messages` already holds a received copy of the message from `sender_handle` sent at
/// `sent_time` with `text` (issue #355). A message can reach the recipient both directly and from
/// their Mailbox (a send still in flight when the sender backgrounds is posted too, #352). The two
/// copies differ in id and signature, but both carry the sender's signed send time, the time it was
/// queued. A message without a send time is never a copy, and that also leaves out this user's own
/// outbound records, which have none. The store is in arrival order and a copy normally arrives
/// soon after the first, so the scan runs newest first.
pub(crate) fn holds_received_copy(
    messages: &[Message],
    sender_handle: &str,
    sent_time: Option<i64>,
    text: &str,
) -> bool {
    let Some(sent_time) = sent_time else {
        return false;
    };
    messages.iter().rev().any(|m| {
        m.sent_time == Some(sent_time) && m.sender_handle == sender_handle && m.text == text
    })
}
