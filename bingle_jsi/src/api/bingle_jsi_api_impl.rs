use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::Value as JsonValue;

use crate::api::bingle_jsi_api::BingleJsiApi;
use crate::api::callback::{
    ListeningCallback, LogCallback, MailboxCheckCallback, MessageCallback, PushRegistrationCallback,
};
use crate::api::debounce::{Debounce, DebounceCall, NETWORK_CHANGE_DEBOUNCE};
use crate::api::error::BingleJsiError;
use crate::api::transport_gate::TransportGate;
use crate::api::types::{
    BingleJsiConfig, BingleMessage, Contact, ContactSource, DeliveryRoute, FailureKind,
    HandleLookupMatch, HandleLookupPartialResult, InetSocketAddress, IpFamilyInUse,
    KeyStorageBackend, KeyStorageStatus, Keypair, KeypairStatus, KeypairStatusResponse,
    MailboxCheckStage, Message, MessagingSettings, NatType, NatTypeResponse, NatTypeV6,
    NetworkSourceKey, NotifyRegisterRequest, StateFileStatus, VersionInfo,
};
use algo_ops::error::AlgoErrorKind;
use bingle_core::api::bingle_api::{
    BingleApi, BingleApiBoth, BingleError, SendFailureKind, SessionSecurity, StartOptions,
};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::api::network_endpoint::NetworkEndpoint;
use bingle_core::blockchain::registration_group::{self, RegistrationGroupIds, SigningKey};
use bingle_core::engine::BingleAccess;
use bingle_core::util::config_utils::{
    check_node_and_cli_ids, parse_node_file_with_ids, parse_stun_entries, parse_stun_entries_file,
    resolve_app_asset_ids,
};
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::bingle_local_api_impl::{
    BingleApiLocalImpl, LocalApiConfig, validate_app_record,
};
use bingle_local::api::notify::build_fresh_register_request;
use bingle_local::api::pending_sender::{
    LocalOutboundStore, MessageDelivery, PendingSender, PendingSenderOptions, common_session,
};
use bingle_local::api::{
    DEFAULT_GLOBAL_BLOCK_REFRESH, FileKeyStore, GlobalBlocklist, KeyStore, MailboxConfig,
    MailboxPoll, MailboxPollObserver, MailboxPollProgress, MailboxPollStatus,
};
// Shared outbound-send retry policy (issue #82). Re-exported so existing
// `bingle_jsi::api::bingle_jsi_api_impl::{is_transient_send_failure, pending_failure_reason}`
// paths (and tests) keep resolving after the move to bingle_local.
use bingle_local::api::send_retry::{
    RETRY_BACKOFF, SendFailure, classify_send_error, select_sendable_message,
};
pub use bingle_local::api::send_retry::{is_transient_send_failure, pending_failure_reason};

/// Concrete implementation of BingleJsiApi backed by BingleApiImpl and BingleApiLocalImpl.
pub struct BingleJsiApiImpl {
    api: Arc<dyn BingleApiBoth>,
    messages: Arc<Mutex<Vec<JsonValue>>>,
    local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
    local_file: Option<PathBuf>,
    nat_type: Arc<Mutex<String>>,
    /// The IPv6 reachability last reported by the engine (issue #498), as its JSI name.
    nat_type_v6: Arc<Mutex<String>>,
    message_callback: Arc<Mutex<Option<Box<dyn MessageCallback>>>>,
    listening_callback: Arc<Mutex<Option<Box<dyn ListeningCallback>>>>,
    push_registration_callback: Arc<Mutex<Option<Box<dyn PushRegistrationCallback>>>>,
    listening: Arc<AtomicBool>,
    /// The families the node can be reached over, as last reported (issue #601), as its JSI name.
    ip_family_in_use: Arc<Mutex<String>>,
    /// Whether this device's IPv4 traffic goes through NAT64, as last reported (issues #601, #723).
    ipv4_via_nat64: Arc<AtomicBool>,
    processing_thread: Arc<Mutex<Option<JoinHandle<()>>>>,
    started: Arc<Mutex<bool>>,
    opts: Arc<Mutex<StartOptions>>,
    /// Period of the store-and-forward backstop Mailbox poll while foregrounded (epic #200, #215).
    mailbox_poll_interval: std::time::Duration,
    /// First retry delay after a backstop poll that could not reach a node (issue #358); later
    /// retries double it, up to `mailbox_poll_interval`. [`MAILBOX_RETRY_INITIAL`] outside tests.
    mailbox_retry_initial: std::time::Duration,
    /// Stop and wake flags of the running backstop poller — `Some` while it is active.
    /// `foregrounding` starts the poller, or wakes it for an immediate poll when it is already
    /// running (issue #358); `backgrounding` sets the stop flag so it exits. The inner `Arc` shares
    /// the flags with the spawned poller thread; the field itself needs no `Arc` (the whole impl is
    /// already `Arc`-shared).
    mailbox_poller: Mutex<Option<Arc<MailboxPollerControl>>>,
    /// The host's callback for finished Mailbox checks (issue #358).
    mailbox_check_callback: Arc<Mutex<Option<Box<dyn MailboxCheckCallback>>>>,
    /// A lock-free handle on the local store for the shared pending-message sender (issue #283);
    /// `Some` when `local` is configured.
    outbound: Option<LocalOutboundStore>,
    /// A handle on the local store that the backstop Mailbox poller reads through without taking
    /// `local_api`'s lock (bingle_rust #447). A drain waits on sidechain finality for each read, so
    /// holding the lock would block the host's `get_messages` until the whole drain ends, and a
    /// message passed on as it is read could not be shown. `None` falls back to the locked handle.
    mailbox_reader: Option<Arc<dyn BingleLocalApi>>,
    /// `BingleJsiConfig::send_pending_messages`: use the shared sender instead of the legacy loop.
    send_pending_messages: bool,
    /// The running shared sender, while started with `send_pending_messages` on. Shared with the
    /// message callback and the Mailbox poller, which report peers heard from (issue #278).
    pending_sender: Arc<Mutex<Option<PendingSender>>>,
    /// The global blocklist (issue #95), shared with the local store's Mailbox path; `Some` when
    /// `enable_global_block` is on.
    global_blocklist: Option<Arc<GlobalBlocklist>>,
    /// Collapses a burst of `network_change` calls into one rediscovery (issue #526).
    network_change_debounce: Arc<Debounce>,
}

/// Default period of the store-and-forward backstop Mailbox poll when the JSI config does not set
/// one: 2 minutes, a testing cadence. Production builds set a longer period (e.g. 600) via
/// `BingleJsiConfig::store_and_forward_poll_interval_secs`. The poll is only a backstop — a
/// foregrounded app normally receives messages in real time.
pub const DEFAULT_MAILBOX_POLL_SECS: u64 = 120;

/// First retry delay after a backstop Mailbox poll that could not reach a node (issue #358). The
/// poll on resume often runs before the network is back, so it retries after this delay rather than
/// a full poll interval, doubling on each further failure up to the interval.
pub const MAILBOX_RETRY_INITIAL: std::time::Duration = std::time::Duration::from_secs(5);

/// The delay before the next backstop poll after `failures` consecutive polls that could not reach a
/// node (issue #358): `initial` doubled per earlier failure, capped at `interval`. With no failures
/// the poller waits the full `interval`.
#[doc(hidden)]
pub fn mailbox_retry_delay(
    failures: u32,
    initial: std::time::Duration,
    interval: std::time::Duration,
) -> std::time::Duration {
    if failures == 0 {
        return interval;
    }
    let factor = 2u32.saturating_pow(failures - 1);
    initial.saturating_mul(factor).min(interval)
}

/// How long `backgrounding` waits for pending messages to be handed to the Mailbox (issue #352).
/// iOS gives a backgrounded app with a background task about 30 seconds (since iOS 13; not
/// guaranteed, and it can be less), so this leaves the bridge time to end its task; a flush still
/// running after it carries on while the app has time. See `BackgroundTask` in
/// `ios/BingleJsiBridge.swift`.
pub const BACKGROUND_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Convert a JSI NetworkSourceKey to the internal NetworkEndpoint type.
fn nsk_to_endpoint(nsk: &NetworkSourceKey) -> NetworkEndpoint {
    if let Some(relay_id) = &nsk.relay_id {
        let relay_addr = nsk.relay_address.as_ref().and_then(isa_to_socket_addr);
        NetworkEndpoint::new_relay(relay_id.clone(), relay_addr, nsk.relay_channel)
    } else if let Some(addr) = nsk
        .inet_socket_address
        .as_ref()
        .and_then(isa_to_socket_addr)
    {
        NetworkEndpoint::new_direct(addr)
    } else {
        NetworkEndpoint::new_unset()
    }
}

/// Convert an InetSocketAddress to a SocketAddr.
fn isa_to_socket_addr(isa: &InetSocketAddress) -> Option<SocketAddr> {
    format!("{}:{}", isa.host, isa.port)
        .to_socket_addrs()
        .ok()?
        .next()
}

/// Convert a BingleMessage (uniffi record) to a serde_json Value.
fn message_to_json(msg: &BingleMessage) -> JsonValue {
    let mut map = serde_json::Map::new();
    if let Some(app) = &msg.app {
        map.insert("app".to_string(), JsonValue::String(app.clone()));
    }
    if let Some(t) = &msg.r#type {
        map.insert("type".to_string(), JsonValue::String(t.clone()));
    }
    if let Some(tag) = &msg.tag {
        map.insert("tag".to_string(), JsonValue::String(tag.clone()));
    }
    if let Some(rt) = &msg.response_tag {
        map.insert("responseTag".to_string(), JsonValue::String(rt.clone()));
    }
    if let Some(text) = &msg.text {
        map.insert("text".to_string(), JsonValue::String(text.clone()));
    }
    if let Some(data) = &msg.data {
        if let Ok(parsed) = serde_json::from_str::<JsonValue>(data) {
            map.insert("data".to_string(), parsed);
        } else {
            map.insert("data".to_string(), JsonValue::String(data.clone()));
        }
    }
    if let Some(cipher_suite) = &msg.cipher_suite {
        map.insert(
            "cipherSuite".to_string(),
            JsonValue::String(cipher_suite.clone()),
        );
    }
    JsonValue::Object(map)
}

/// The first of `keys` that `val` has as a string.
fn first_str(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| val.get(*key).and_then(|v| v.as_str()))
        .map(str::to_string)
}

/// Convert a serde_json Value back to a BingleMessage (uniffi record).
fn json_to_message(val: &JsonValue) -> BingleMessage {
    BingleMessage {
        app: val
            .get("app")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        r#type: val
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        tag: val
            .get("tag")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        response_tag: val
            .get("responseTag")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        text: val
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        data: val.get("data").map(|v| v.to_string()),
        // The engine sets the session fields in snake case on a received message (issues #292
        // and #773); a response from `message_to_json` carries `cipherSuite`.
        cipher_suite: first_str(val, &["cipherSuite", "cipher_suite"]),
        protocol_version: first_str(val, &["protocol_version"]),
        key_exchange_group: first_str(val, &["key_exchange_group"]),
        id: None,
        delivery_route: None,
        delivered_time: None,
    }
}

/// Map a message read from the store-and-forward Mailbox to the [`BingleMessage`] the message
/// callback receives (issue #307): the text and cipher suite as a live delivery carries them, plus
/// the id it is stored under in local history, `StoreAndForward` as the route and the time it was
/// read.
#[doc(hidden)]
pub fn mailbox_message_to_bingle(m: &bingle_local::api::Message) -> BingleMessage {
    BingleMessage {
        app: None,
        r#type: None,
        tag: None,
        response_tag: None,
        text: Some(m.text.clone()),
        data: None,
        cipher_suite: m.cipher_suite.clone(),
        protocol_version: m.protocol_version.clone(),
        key_exchange_group: m.key_exchange_group.clone(),
        id: Some(m.id.clone()),
        delivery_route: Some(DeliveryRoute::StoreAndForward),
        delivered_time: m.delivered_time,
    }
}

/// Passes the steps of a backstop Mailbox poll on to the host as they happen (bingle_rust #447):
/// each message read goes to the message callback at once (issue #307), and each stage to the
/// Mailbox check callback, so a host can show progress rather than wait for the whole drain.
struct PollProgressForwarder {
    message_callback: Arc<Mutex<Option<Box<dyn MessageCallback>>>>,
    check_callback: Arc<Mutex<Option<Box<dyn MailboxCheckCallback>>>>,
    sender_slot: Arc<Mutex<Option<PendingSender>>>,
}

impl MailboxPollObserver for PollProgressForwarder {
    fn on_poll_progress(&self, progress: MailboxPollProgress) {
        match progress {
            MailboxPollProgress::Connecting => notify_mailbox_progress(
                &self.check_callback,
                MailboxCheckStage::Connecting,
                0,
                None,
            ),
            MailboxPollProgress::Reading { read } => notify_mailbox_progress(
                &self.check_callback,
                MailboxCheckStage::Reading,
                read,
                None,
            ),
            MailboxPollProgress::Read(message) => {
                // A Mailbox message shows its sender is back online (issue #278).
                note_peer_seen(&self.sender_slot, "", &message.sender_handle);
                notify_mailbox_message(&self.message_callback, &message);
            }
        }
    }
}

/// Invoke the registered message callback, if any, for a message a Mailbox poll read (issue #307).
/// The sender's account id is not known from a Mailbox read, so it is passed empty.
fn notify_mailbox_message(
    callback: &Mutex<Option<Box<dyn MessageCallback>>>,
    message: &bingle_local::api::Message,
) {
    match callback.lock() {
        Ok(guard) => {
            if let Some(callback) = guard.as_ref() {
                callback.on_message(
                    String::new(),
                    message.sender_handle.clone(),
                    mailbox_message_to_bingle(message),
                );
            }
        }
        Err(e) => tracing::warn!("[mailbox poller] could not lock message callback: {e}"),
    }
}

/// Whether a moderator has blocked `sender` (an Algorand address) on-chain, so its live message is
/// dropped (issue #95). `lookup` reads the sender's `blocked_user` bit when `blocklist` has no
/// current answer. Without a blocklist, or with it switched off (issue #531), nothing is blocked and
/// the chain is not read.
pub fn is_sender_globally_blocked<F>(
    blocklist: Option<&GlobalBlocklist>,
    sender: &str,
    lookup: F,
) -> bool
where
    F: FnOnce(&str) -> Result<Option<bool>, String>,
{
    blocklist
        .and_then(GlobalBlocklist::when_enabled)
        .is_some_and(|blocklist| blocklist.is_blocked(sender, lookup))
}

/// How many addresses [`partition_moderator_blocked`] reads from the chain at once (issue #533).
const MODERATOR_BLOCK_READS_AT_ONCE: usize = 4;

/// Split `items` into those a moderator has blocked on-chain and the rest, keeping their order
/// (issues #533, #539). `address_of` gives an item's Algorand address. `blocklist` answers from its
/// cache, and `lookup` reads the `blocked_user` bit of each address it has no current answer for, up
/// to [`MODERATOR_BLOCK_READS_AT_ONCE`] at a time, recording the result. An item whose read fails is
/// not treated as blocked. Without a blocklist, or with it switched off (issue #531), nothing is
/// blocked and the chain is not read.
pub fn partition_moderator_blocked<T, A, F>(
    blocklist: Option<&GlobalBlocklist>,
    items: Vec<T>,
    address_of: A,
    lookup: F,
) -> (Vec<T>, Vec<T>)
where
    A: Fn(&T) -> &str,
    F: Fn(&str) -> Result<Option<bool>, String> + Sync,
{
    let Some(blocklist) = blocklist.and_then(GlobalBlocklist::when_enabled) else {
        return (Vec::new(), items);
    };
    let mut unknown: Vec<&str> = items
        .iter()
        .map(&address_of)
        .filter(|address| blocklist.cached(address).is_none())
        .collect();
    unknown.sort_unstable();
    unknown.dedup();
    for batch in unknown.chunks(MODERATOR_BLOCK_READS_AT_ONCE) {
        std::thread::scope(|scope| {
            for address in batch {
                let lookup = &lookup;
                scope.spawn(move || blocklist.is_blocked(address, |a| lookup(a)));
            }
        });
    }
    items
        .into_iter()
        .partition(|item| blocklist.cached(address_of(item)) == Some(true))
}

/// The `contacts` a moderator has blocked on-chain (issue #533), read as
/// [`partition_moderator_blocked`] does. Without a blocklist, or with it switched off (issue #531),
/// nobody is blocked.
pub fn moderator_blocked_contacts<F>(
    blocklist: Option<&GlobalBlocklist>,
    contacts: Vec<Contact>,
    lookup: F,
) -> Vec<Contact>
where
    F: Fn(&str) -> Result<Option<bool>, String> + Sync,
{
    partition_moderator_blocked(blocklist, contacts, |c| c.id.as_str(), lookup).0
}

/// Handle search results without the accounts a moderator has blocked on-chain (issue #539), read
/// as [`partition_moderator_blocked`] does, so a banned user can't be found and messaged.
pub fn without_moderator_blocked_matches<F>(
    blocklist: Option<&GlobalBlocklist>,
    matches: Vec<HandleLookupMatch>,
    lookup: F,
) -> Vec<HandleLookupMatch>
where
    F: Fn(&str) -> Result<Option<bool>, String> + Sync,
{
    partition_moderator_blocked(blocklist, matches, |m| m.id.as_str(), lookup).1
}

/// Tell the shared pending-message sender, if running, that a peer (by id and/or handle; empty ones
/// are skipped) was heard from, ending its offline window (issue #278).
/// Whether `sender` (an Algorand address) is a contact this user has blocked, so its live message is
/// dropped (bingle_ux_rn #34). Without a local store, or if the store can't be read, nothing is
/// blocked.
pub fn is_sender_blocked(
    local_api: &Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
    sender: &str,
) -> bool {
    let Some(local_arc) = local_api else {
        return false;
    };
    match local_arc.lock() {
        Ok(guard) => matches!(guard.is_blocked(sender), Ok(true)),
        Err(e) => {
            tracing::warn!("[is_sender_blocked] could not lock the local store: {}", e);
            false
        }
    }
}

fn note_peer_seen(sender: &Mutex<Option<PendingSender>>, id: &str, handle: &str) {
    if let Ok(guard) = sender.lock()
        && let Some(sender) = guard.as_ref()
    {
        for peer in [id, handle] {
            if !peer.is_empty() {
                sender.peer_seen(peer);
            }
        }
    }
}

/// What [`store_received_message`] did with a live message.
#[derive(Debug, PartialEq, Eq)]
enum Stored {
    /// Stored, or not stored for another reason (no local store, an error), so the host is told.
    Kept,
    /// A copy of a message already received by the other route (issue #355): not stored, and the
    /// host is not told again.
    Duplicate,
}

/// Store a message received over a live session in the local store, if one is configured, and save
/// the state. `recipient` is this user's handle; without it the message is not stored.
fn store_received_message(
    local_api: &Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
    local_file: &Option<PathBuf>,
    recipient: Option<String>,
    sender_handle: &str,
    message: &JsonValue,
) -> Stored {
    let Some(local_arc) = local_api else {
        return Stored::Kept;
    };
    let Ok(mut guard) = local_arc.lock() else {
        tracing::warn!("[on_message] local api lock poisoned; message not stored");
        return Stored::Kept;
    };
    let Some(recipient) = recipient else {
        tracing::error!("[on_message] get_handle returned None; message not stored");
        return Stored::Kept;
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    // Keeps the sender's signature and sent time (issue #94).
    match guard.add_received_message(
        sender_handle.to_string(),
        vec![recipient],
        timestamp,
        message,
    ) {
        Ok(true) => {}
        Ok(false) => return Stored::Duplicate,
        Err(e) => tracing::warn!("[on_message] failed to add message: {}", e),
    }
    if let Some(path) = local_file {
        let _ = guard.save(path.to_string_lossy().as_ref());
    }
    Stored::Kept
}

/// Save local state if local_api and local_file are both configured.
/// Saves the local state, failing if there is no state file or the write fails: for state that
/// must not be lost, such as a recovery keypair (issue #344). `what` names it in the error.
fn save_strictly(
    local_api: &dyn BingleLocalApi,
    local_file: &Option<PathBuf>,
    what: &str,
) -> Result<(), BingleJsiError> {
    let path = local_file
        .as_ref()
        .ok_or_else(|| BingleJsiError::InvalidRequest {
            reason: format!(
                "{what} must be saved, but no state file is set ('local' in BingleJsiConfig)"
            ),
        })?;
    local_api
        .save(path.to_string_lossy().as_ref())
        .map_err(|e| BingleJsiError::InternalError {
            reason: format!("couldn't save {what}: {e}"),
        })
}

/// The key store for the state file at `path`, from the `key_storage` setting (issue #385):
/// `"keychain"` (the default on iOS, refused elsewhere) or `"file"` (the default elsewhere).
fn choose_key_store(
    key_storage: Option<&str>,
    path: &std::path::Path,
) -> Result<Arc<dyn KeyStore>, BingleJsiError> {
    let wanted = key_storage.unwrap_or(if cfg!(target_os = "ios") {
        "keychain"
    } else {
        "file"
    });
    match wanted {
        "file" => Ok(Arc::new(FileKeyStore)),
        "keychain" => keychain_store(path),
        other => Err(BingleJsiError::InvalidRequest {
            reason: format!("key_storage must be \"keychain\" or \"file\", not \"{other}\""),
        }),
    }
}

#[cfg(target_os = "ios")]
fn keychain_store(path: &std::path::Path) -> Result<Arc<dyn KeyStore>, BingleJsiError> {
    Ok(Arc::new(
        bingle_local::api::keychain::KeychainKeyStore::for_state_file(path),
    ))
}

#[cfg(not(target_os = "ios"))]
fn keychain_store(_path: &std::path::Path) -> Result<Arc<dyn KeyStore>, BingleJsiError> {
    Err(BingleJsiError::InvalidRequest {
        reason: "key_storage \"keychain\" is only available on iOS".to_string(),
    })
}

/// A key store error from bingle_local as a JSI error: a missing backup confirmation or a missing
/// key is the caller's to fix; anything else is a storage failure.
fn key_store_error_to_jsi(e: BingleError) -> BingleJsiError {
    let reason = e.to_string();
    if reason.starts_with("key storage failed") {
        BingleJsiError::InternalError { reason }
    } else {
        BingleJsiError::InvalidRequest { reason }
    }
}

/// `KeyStorageUnavailable` unless this instance keeps the phrase in the Keychain.
fn require_keychain(local: &dyn BingleLocalApi, operation: &str) -> Result<(), BingleJsiError> {
    let status = local.key_storage_status().map_err(key_store_error_to_jsi)?;
    if status.backend == bingle_local::api::KeyStorageBackend::Keychain {
        Ok(())
    } else {
        Err(BingleJsiError::KeyStorageUnavailable {
            reason: format!("{operation} needs the Keychain key store (key_storage \"keychain\")"),
        })
    }
}

/// The error for an operation that needs the current keypair when there is none.
fn no_keypair(operation: &str) -> BingleJsiError {
    BingleJsiError::InvalidRequest {
        reason: format!("no keypair to {operation}: generate or import one first"),
    }
}

/// The signing key for a stored keypair's passphrase.
fn signing_key(passphrase: &str) -> Result<SigningKey, BingleJsiError> {
    registration_group::signing_key(passphrase).map_err(|e| BingleJsiError::InternalError {
        reason: format!("the stored keypair can't sign: {e}"),
    })
}

fn save_if_configured(
    local_api: &Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
    local_file: &Option<PathBuf>,
) {
    if let (Some(local_arc), Some(path)) = (local_api, local_file)
        && let Ok(guard) = local_arc.lock()
    {
        let _ = guard.save(path.to_string_lossy().as_ref());
    }
}

/// Flags shared between the backstop Mailbox poller thread and the instance that controls it.
#[derive(Default)]
struct MailboxPollerControl {
    /// Set by `backgrounding`: the poller exits at its next check.
    stop: AtomicBool,
    /// Set by `foregrounding` while the poller runs: it polls again at once (issue #358).
    wake: AtomicBool,
}

impl MailboxPollerControl {
    /// Sleep for `total`, returning early (within the step granularity) once `stop` or `wake` is
    /// set, so backgrounding stops the poller promptly and foregrounding polls at once rather than
    /// after a full cycle. Consumes the wake.
    fn sleep(&self, total: std::time::Duration) {
        let step = std::time::Duration::from_millis(100);
        let mut slept = std::time::Duration::ZERO;
        while slept < total {
            if self.stop.load(Ordering::Relaxed) || self.wake.swap(false, Ordering::Relaxed) {
                return;
            }
            let nap = step.min(total - slept);
            std::thread::sleep(nap);
            slept += nap;
        }
    }
}

/// Tell the host a Mailbox check reached the node and read `read` new messages (issue #358).
fn notify_mailbox_checked(callback: &Mutex<Option<Box<dyn MailboxCheckCallback>>>, read: usize) {
    match callback.lock() {
        Ok(guard) => {
            if let Some(callback) = guard.as_ref() {
                callback.on_mailbox_checked(u32::try_from(read).unwrap_or(u32::MAX));
            }
        }
        Err(e) => tracing::warn!("[mailbox poller] could not lock mailbox check callback: {e}"),
    }
}

/// Tell the host how far a Mailbox check has got (bingle_rust #447).
fn notify_mailbox_progress(
    callback: &Mutex<Option<Box<dyn MailboxCheckCallback>>>,
    stage: MailboxCheckStage,
    read: usize,
    retry_in: Option<std::time::Duration>,
) {
    match callback.lock() {
        Ok(guard) => {
            if let Some(callback) = guard.as_ref() {
                callback.on_mailbox_progress(
                    stage,
                    u32::try_from(read).unwrap_or(u32::MAX),
                    retry_in.map(|d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX)),
                );
            }
        }
        Err(e) => tracing::warn!("[mailbox poller] could not lock mailbox check callback: {e}"),
    }
}

impl BingleJsiApiImpl {
    /// The Bingle DApp and Bingle$ asset a registration group must use: this instance's configured
    /// (or node-file) IDs (issue #344).
    fn registration_group_ids(&self) -> Result<RegistrationGroupIds, BingleJsiError> {
        let opts = self
            .opts
            .lock()
            .map_err(|_| BingleJsiError::InternalError {
                reason: "options lock poisoned".to_string(),
            })?;
        match (opts.app_id, opts.asset_id) {
            (Some(bingle_app_id), Some(bingle_asset_id))
                if bingle_app_id != 0 && bingle_asset_id != 0 =>
            {
                Ok(RegistrationGroupIds {
                    bingle_app_id,
                    bingle_asset_id,
                })
            }
            _ => Err(BingleJsiError::InvalidRequest {
                reason:
                    "no Bingle app and asset IDs are configured (node_file, or app_id and asset_id)"
                        .to_string(),
            }),
        }
    }

    /// Start the store-and-forward backstop Mailbox poll (epic #200, #215): a foreground-only thread
    /// that drains the Mailbox immediately and then every [`mailbox_poll_interval`](Self) until
    /// [`stop_mailbox_poller`](Self::stop_mailbox_poller) is called. A second call while a poller is
    /// already running wakes it for an immediate poll instead of starting another (issue #358). A
    /// no-op with no local API. Best-effort: `poll_mailbox` itself is gated on the receive toggle and
    /// a configured node, so a poller with those off just reads nothing each cycle.
    ///
    /// A poll that cannot reach a node is retried after [`MAILBOX_RETRY_INITIAL`], doubling up to
    /// the interval, since the poll on resume often runs before the network is back. Each poll that
    /// reaches the node is reported to the host's [`MailboxCheckCallback`] (issue #358).
    fn start_mailbox_poller(&self) {
        let Some(local) = self.local_api.clone() else {
            return;
        };
        let mut guard = match self.mailbox_poller.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!("[mailbox poller] poller lock poisoned: {e}");
                return;
            }
        };
        if let Some(control) = guard.as_ref() {
            // Already running: poll now rather than at the next cycle (issue #358).
            tracing::info!("[mailbox poller] woken for an immediate poll");
            control.wake.store(true, Ordering::Relaxed);
            return;
        }
        let control = Arc::new(MailboxPollerControl::default());
        *guard = Some(control.clone());
        drop(guard);

        let reader = self.mailbox_reader.clone();
        let interval = self.mailbox_poll_interval;
        let retry_initial = self.mailbox_retry_initial;
        let local_file = self.local_file.clone();
        let sender_slot = self.pending_sender.clone();
        let message_callback = self.message_callback.clone();
        let check_callback = self.mailbox_check_callback.clone();
        std::thread::spawn(move || {
            tracing::info!("[mailbox poller] started (every {:?})", interval);
            // Consecutive polls that could not reach a node, which set the retry delay.
            let mut failures: u32 = 0;
            // Passes each message and stage on to the host as the poll runs (#307, #447).
            let forwarder = PollProgressForwarder {
                message_callback,
                check_callback: check_callback.clone(),
                sender_slot,
            };
            while !control.stop.load(Ordering::Relaxed) {
                // Read through the lock-free handle when there is one, so the host can read the
                // store while the drain waits on the sidechain (#447).
                let polled = match &reader {
                    Some(reader) => Some(reader.poll_mailbox_observed(&forwarder)),
                    None => match local.lock() {
                        Ok(g) => Some(g.poll_mailbox_observed(&forwarder)),
                        Err(e) => {
                            tracing::error!("[mailbox poller] local api lock poisoned: {e}");
                            None
                        }
                    },
                };
                let poll = match polled {
                    Some(Ok(poll)) => poll,
                    Some(Err(e)) => {
                        MailboxPoll::empty(MailboxPollStatus::Unreachable(e.to_string()))
                    }
                    None => MailboxPoll::skipped(),
                };
                let read = poll.messages;
                if !read.is_empty() {
                    tracing::info!(
                        "[mailbox poller] read {} store-and-forward message(s)",
                        read.len()
                    );
                }
                if poll.held > 0 {
                    tracing::warn!(
                        "[mailbox poller] {} message(s) need an app update to read; kept",
                        poll.held
                    );
                }
                if !read.is_empty() || poll.held > 0 {
                    // Persist the just-read (and node-dropped) messages, and any kept for an
                    // update (#750), so they survive a restart.
                    save_if_configured(&Some(local.clone()), &local_file);
                }
                match poll.status {
                    MailboxPollStatus::Drained => {
                        failures = 0;
                        notify_mailbox_checked(&check_callback, read.len());
                    }
                    MailboxPollStatus::Unreachable(reason) => {
                        failures = failures.saturating_add(1);
                        let retry_in = mailbox_retry_delay(failures, retry_initial, interval);
                        tracing::info!(
                            "[mailbox poller] node not reached ({reason}); retrying in {:?}",
                            retry_in
                        );
                        notify_mailbox_progress(
                            &check_callback,
                            MailboxCheckStage::Unreachable,
                            read.len(),
                            Some(retry_in),
                        );
                    }
                    MailboxPollStatus::Skipped => failures = 0,
                }
                control.sleep(mailbox_retry_delay(failures, retry_initial, interval));
            }
            tracing::debug!("[mailbox poller] stopped");
        });
    }

    /// With `send_pending_messages` on and a local store configured, start the shared pending-message
    /// sender in place of the legacy processing loop (issue #283) and return `true`. Returns `false`
    /// (start the legacy loop) otherwise. Idempotent while running.
    fn start_pending_sender(&self) -> bool {
        if !self.send_pending_messages {
            return false;
        }
        let Some(outbound) = self.outbound.clone() else {
            tracing::warn!(
                "[BingleJsiApiImpl] send_pending_messages needs a local store; using the legacy loop"
            );
            return false;
        };
        let mut guard = match self.pending_sender.lock() {
            Ok(g) => g,
            Err(e) => {
                tracing::error!("[BingleJsiApiImpl] pending sender lock poisoned: {e}");
                return false;
            }
        };
        if guard.is_some() {
            return true;
        }
        // The transport can deliver only when listening with a family in use (#601): the same gate
        // as the legacy loop and network_available() (issue #656).
        let gate = self.transport_gate();
        let ready = Arc::new(move || gate.is_open());
        let delivery: Arc<dyn MessageDelivery> = Arc::new(self.api.clone());
        *guard = Some(PendingSender::start(
            Arc::new(outbound),
            delivery,
            PendingSenderOptions::new(),
            ready,
            Arc::new(|report| {
                tracing::debug!("[BingleJsiApiImpl] pending message outcome: {report:?}");
            }),
        ));
        tracing::info!("[BingleJsiApiImpl] shared pending-message sender started");
        true
    }

    /// Read `address`'s `blocked_user` bit from the chain (issue #95): `Ok(None)` when it isn't
    /// opted in, or when no Bingle app is configured.
    fn read_blocked_user(&self, address: &str) -> Result<Option<bool>, String> {
        let (algo_config, app_id) = {
            let opts = self.opts.lock().map_err(|e| e.to_string())?;
            (opts.algo_provider_config.clone(), opts.app_id.unwrap_or(0))
        };
        if app_id == 0 {
            return Ok(None);
        }
        let ops = algo_ops::AlgoOps::new_for_algorand(None, None, algo_config);
        bingle_core::AlgoBingle::new(ops, app_id, 0)
            .check_blocked_user(app_id, address)
            .map_err(|e| e.to_string())
    }

    /// The global blocklist while it is switched on (issues #95, #531), `None` while it is off or
    /// absent.
    fn active_global_blocklist(&self) -> Option<&GlobalBlocklist> {
        self.global_blocklist
            .as_deref()
            .and_then(GlobalBlocklist::when_enabled)
    }

    /// Refuse a send to `handle` when a moderator has blocked its account (issue #539), so a client
    /// that skips the lookup still can't reach a banned user. The handle is resolved through the
    /// engine's handle lookup, as the send itself does. With the blocklist off or absent nothing is
    /// looked up. A handle that can't be resolved here is let through: the send reports that itself.
    fn refuse_moderator_blocked_recipient(&self, handle: &str) -> Result<(), BingleJsiError> {
        let Some(blocklist) = self.active_global_blocklist() else {
            return Ok(());
        };
        let address = match self.api.handle_lookup(&handle.to_string()) {
            Ok(Some(address)) => address,
            Ok(None) => return Ok(()),
            Err(e) => {
                tracing::warn!(
                    "[BingleJsiApiImpl] could not resolve {handle} to check the global blocklist ({e})"
                );
                return Ok(());
            }
        };
        if blocklist.is_blocked(&address, |a| self.read_blocked_user(a)) {
            return Err(BingleJsiError::InvalidRequest {
                reason: format!("{handle} has been blocked by a moderator"),
            });
        }
        Ok(())
    }

    /// Handle a message received over a live session (the engine's `on_message`): drop it if the
    /// sender is blocked, store it, then tell the host. A copy of a message already read from the
    /// Mailbox is neither stored nor shown again (issue #355), so the store comes first.
    fn on_live_message(&self, sender: String, sender_handle: String, message: JsonValue) {
        // Drop a blocked sender's message before the app hears of it or it is stored
        // (bingle_ux_rn #34).
        if is_sender_blocked(&self.local_api, &sender) {
            tracing::info!(
                "[BingleJsiApiImpl][init handler] Dropping a message from blocked sender {}",
                sender_handle
            );
            return;
        }
        // And one a moderator has blocked (issue #95).
        if is_sender_globally_blocked(self.global_blocklist.as_deref(), &sender, |addr| {
            self.read_blocked_user(addr)
        }) {
            tracing::info!(
                "[BingleJsiApiImpl][init handler] Dropping a message from {}, which a moderator has blocked",
                sender_handle
            );
            return;
        }
        tracing::info!(
            "[BingleJsiApiImpl][init handler] Received message from {}: {}",
            sender_handle,
            bingle_core::util::logging::LogMessage(&message)
        );
        // Hearing from a peer means it is online: end any offline window so the next send to it
        // is attempted direct (issue #278).
        note_peer_seen(&self.pending_sender, &sender, &sender_handle);
        if store_received_message(
            &self.local_api,
            &self.local_file,
            self.api.get_handle(),
            &sender_handle,
            &message,
        ) == Stored::Duplicate
        {
            tracing::info!(
                "[BingleJsiApiImpl][init handler] Dropping a copy of a message from {} already received",
                sender_handle
            );
            return;
        }
        // Invoke user callback if registered
        match self.message_callback.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(callback) => {
                    tracing::info!(
                        "[BingleJsiApiImpl][init handler] Invoking user callback for message from {}",
                        sender_handle
                    );
                    let bingle_msg = BingleMessage {
                        delivery_route: Some(DeliveryRoute::Direct),
                        ..json_to_message(&message)
                    };
                    callback.on_message(sender, sender_handle, bingle_msg);
                }
                None => {
                    tracing::info!("[BingleJsiApiImpl][init handler] No user callback registered")
                }
            },
            Err(_) => tracing::warn!("[BingleJsiApiImpl][init handler] Could not lock callback"),
        }
        if let Ok(mut m) = self.messages.lock() {
            m.push(message);
        }
    }

    /// Stop the backstop Mailbox poller if one is running (called on `backgrounding`). Signals the
    /// poller thread to exit at its next wake; a no-op when none is running.
    fn stop_mailbox_poller(&self) {
        if let Ok(mut guard) = self.mailbox_poller.lock()
            && let Some(control) = guard.take()
        {
            control.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Offer every pending message to the Mailbox and save the state, waiting up to `timeout`
    /// (called on `backgrounding`, issue #352). The app may be suspended or killed before a send in
    /// flight, or not yet tried, fails, and that failure is what otherwise posts it. The work runs
    /// on its own thread, so a slow node cannot hold the caller past `timeout`.
    fn flush_pending_to_mailbox(&self, timeout: std::time::Duration) {
        let Some(local) = self.local_api.clone() else {
            return;
        };
        let local_file = self.local_file.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let forwarded = match local.lock() {
                Ok(g) => g.forward_pending_to_mailbox(),
                Err(e) => Err(BingleError::Other(format!("local api lock poisoned: {e}"))),
            };
            save_if_configured(&Some(local), &local_file);
            let _ = done_tx.send(forwarded);
        });
        match done_rx.recv_timeout(timeout) {
            Ok(Ok(n)) => tracing::info!(
                "[BingleJsiApiImpl] backgrounding: {n} pending message(s) handed to the Mailbox"
            ),
            Ok(Err(e)) => {
                tracing::warn!("[BingleJsiApiImpl] backgrounding: Mailbox hand-off failed: {e}")
            }
            Err(_) => tracing::warn!(
                "[BingleJsiApiImpl] backgrounding: Mailbox hand-off still running after {timeout:?}"
            ),
        }
    }
}

/// Map a [`bingle_local::api::KeypairStatus`] to the FFI [`KeypairStatusResponse`].
fn keypair_status_response(status: bingle_local::api::KeypairStatus) -> KeypairStatusResponse {
    KeypairStatusResponse {
        status: parse_keypair_status(&status.status),
        id: status.id,
        handle: status.handle,
        required_algo: status.required_algo,
        stale: status.stale,
    }
}

/// Parse a keypair status string (from BingleLocalApi) into a KeypairStatus enum.
fn parse_keypair_status(status: &str) -> KeypairStatus {
    match status {
        "UNFUNDED" => KeypairStatus::Unfunded,
        "FUNDED" => KeypairStatus::Funded,
        "ACTIVE" => KeypairStatus::Active,
        "UPGRADE_REQUIRED" => KeypairStatus::UpgradeRequired,
        _ => KeypairStatus::None,
    }
}

/// Map a stored [`bingle_local::api::Message`] to the FFI [`Message`] surfaced to JS.
///
/// Every field of the local record is carried across, including the store-and-forward fields
/// (`sent_time`, `delivered_time`, `signature`) added in issue #204 and the `delivery_route` added
/// in issue #291 — a dedicated test asserts none are dropped, so a future field addition that
/// forgets the bridge fails CI. The `store_and_forward_failure` (issue #349) is folded into
/// `failure_reason` rather than carried as its own field.
#[doc(hidden)]
pub fn local_message_to_jsi(m: bingle_local::api::Message) -> Message {
    // The display reason carries any store-and-forward failure (issue #349), so the app shows why
    // the message was not handed off to the Mailbox without a new field.
    let failure_reason = m.display_failure_reason();
    Message {
        id: m.id,
        sender_handle: m.sender_handle,
        recipient_handles: m.recipient_handles,
        timestamp: m.timestamp,
        text: m.text,
        cipher_suite: m.cipher_suite,
        protocol_version: m.protocol_version,
        key_exchange_group: m.key_exchange_group,
        progress: m.progress,
        failure_reason,
        failure_kind: m.failure_kind.map(send_failure_kind_to_ffi),
        sent_time: m.sent_time,
        delivered_time: m.delivered_time,
        signature: m.signature,
        delivery_route: m.delivery_route.map(delivery_route_to_ffi),
    }
}

/// Map the local `DeliveryRoute` to the FFI-exposed one (issue #291).
fn delivery_route_to_ffi(route: bingle_local::api::DeliveryRoute) -> DeliveryRoute {
    match route {
        bingle_local::api::DeliveryRoute::Direct => DeliveryRoute::Direct,
        bingle_local::api::DeliveryRoute::StoreAndForward => DeliveryRoute::StoreAndForward,
    }
}

/// Map the core `SendFailureKind` to the FFI-exposed `FailureKind` (issue #99). Same pattern as the
/// `KeypairStatus` mapping: the enum is defined at the FFI boundary and translated here.
fn send_failure_kind_to_ffi(kind: SendFailureKind) -> FailureKind {
    match kind {
        SendFailureKind::HandleNotFound => FailureKind::HandleNotFound,
        SendFailureKind::HandleLookupFailed => FailureKind::HandleLookupFailed,
        SendFailureKind::RecipientNotAdvertised => FailureKind::RecipientNotAdvertised,
        SendFailureKind::InvalidRecipientId => FailureKind::InvalidRecipientId,
        SendFailureKind::NoRelayAvailable => FailureKind::NoRelayAvailable,
        SendFailureKind::RelayAllocationFailed => FailureKind::RelayAllocationFailed,
        SendFailureKind::PeerUnreachable => FailureKind::PeerUnreachable,
        SendFailureKind::SendBackoff => FailureKind::SendBackoff,
        SendFailureKind::NoResponse => FailureKind::NoResponse,
        SendFailureKind::MalformedAdvert => FailureKind::MalformedAdvert,
        SendFailureKind::ProtocolError => FailureKind::ProtocolError,
        SendFailureKind::NotReady => FailureKind::NotReady,
        SendFailureKind::Unknown => FailureKind::Unknown,
    }
}

/// Parse a NAT type string into a NatType enum.
fn parse_nat_type(nat: &str) -> NatType {
    match nat {
        "NoConnection" => NatType::NoConnection,
        "Symmetric" => NatType::Symmetric,
        "Restricted" => NatType::Restricted,
        "FullCone" => NatType::FullCone,
        _ => NatType::Unknown,
    }
}

/// Parse an IPv6 reachability name (`NatTypeV6::as_str`) into a NatTypeV6 enum.
fn parse_nat_type_v6(nat: &str) -> NatTypeV6 {
    match nat {
        "None" => NatTypeV6::None,
        "NoConnection" => NatTypeV6::NoConnection,
        "OpenFirewalled" => NatTypeV6::OpenFirewalled,
        "Open" => NatTypeV6::Open,
        _ => NatTypeV6::Unknown,
    }
}

/// Parse a family-in-use name (`IpFamilyInUse::as_str`) into an IpFamilyInUse enum.
fn parse_ip_family_in_use(family: &str) -> IpFamilyInUse {
    match family {
        "V4" => IpFamilyInUse::V4,
        "V6" => IpFamilyInUse::V6,
        "Both" => IpFamilyInUse::Both,
        _ => IpFamilyInUse::None,
    }
}

/// The JSI's copies of what the engine last reported with the listening state, read by
/// `get_nat_type`, `network_available` and the senders.
#[derive(Clone)]
struct ListeningMirrors {
    listening: Arc<AtomicBool>,
    nat_type: Arc<Mutex<String>>,
    nat_type_v6: Arc<Mutex<String>>,
    ip_family_in_use: Arc<Mutex<String>>,
    ipv4_via_nat64: Arc<AtomicBool>,
}

impl ListeningMirrors {
    fn new() -> ListeningMirrors {
        ListeningMirrors {
            listening: Arc::new(AtomicBool::new(false)),
            nat_type: Arc::new(Mutex::new("Unknown".to_string())),
            nat_type_v6: Arc::new(Mutex::new("Unknown".to_string())),
            ip_family_in_use: Arc::new(Mutex::new("None".to_string())),
            ipv4_via_nat64: Arc::new(AtomicBool::new(false)),
        }
    }

    fn record(&self, told: &HostListeningReport) {
        self.listening.store(told.listening, Ordering::SeqCst);
        if let Ok(mut g) = self.nat_type.lock() {
            *g = told.nat_type.clone();
        }
        if let Ok(mut g) = self.nat_type_v6.lock() {
            *g = told.nat_type_v6.clone();
        }
        if let Ok(mut g) = self.ip_family_in_use.lock() {
            *g = told.ip_family_in_use.clone();
        }
        self.ipv4_via_nat64
            .store(told.ipv4_via_nat64, Ordering::SeqCst);
    }
}

/// A listening report as the host sees it: names rather than engine types, and the NAT states
/// "Unknown" while not listening.
#[derive(Clone, PartialEq)]
struct HostListeningReport {
    listening: bool,
    nat_type: String,
    nat_type_v6: String,
    ip_family_in_use: String,
    ipv4_via_nat64: bool,
}

impl HostListeningReport {
    fn of(report: &bingle_core::api::bingle_api::ListeningReport) -> HostListeningReport {
        let (nat_type, nat_type_v6) = if report.listening {
            (
                format!("{:?}", report.nat_type),
                report.nat_type_v6.as_str().to_string(),
            )
        } else {
            ("Unknown".to_string(), "Unknown".to_string())
        };
        HostListeningReport {
            listening: report.listening,
            nat_type,
            nat_type_v6,
            ip_family_in_use: report.ip_family_in_use.as_str().to_string(),
            ipv4_via_nat64: report.ipv4_via_nat64,
        }
    }
}

fn bingle_error_to_jsi(e: BingleError) -> BingleJsiError {
    match e {
        BingleError::Algo(ae) if ae.kind == AlgoErrorKind::HostUnreachable => {
            BingleJsiError::NoBlockchain {
                reason: ae.to_string(),
            }
        }
        BingleError::Retryable(reason) => BingleJsiError::Retryable { reason },
        BingleError::StateLocked(reason) => BingleJsiError::StateLocked { reason },
        BingleError::RecoveryPhraseRequired(reason) => {
            BingleJsiError::RecoveryPhraseRequired { reason }
        }
        BingleError::SyncedKeyWouldBeReplaced(stored_address) => {
            BingleJsiError::SyncedKeyWouldBeReplaced { stored_address }
        }
        BingleError::HandleTaken(owner) => BingleJsiError::HandleTaken {
            reason: format!("handle already in use by {}", owner),
        },
        BingleError::Send { kind, detail } => BingleJsiError::SendFailed {
            failure_kind: send_failure_kind_to_ffi(kind),
            reason: detail,
        },
        _ => BingleJsiError::InternalError {
            reason: e.to_string(),
        },
    }
}

impl BingleJsiApiImpl {
    /// The send gate over this JSI's listening mirrors (issue #656): open while listening with a
    /// family in use (issue #601).
    fn transport_gate(&self) -> TransportGate {
        TransportGate::new(self.listening.clone(), self.ip_family_in_use.clone())
    }

    /// Save the state now and report a failure, unlike [`save_if_configured`]: for a change the
    /// caller must know has reached the disk (app records, issue #471). Nothing to do without a
    /// state file.
    fn save_reporting(&self, local: &dyn BingleLocalApi) -> Result<(), BingleJsiError> {
        match &self.local_file {
            Some(path) => local
                .save(path.to_string_lossy().as_ref())
                .map_err(bingle_error_to_jsi),
            None => Ok(()),
        }
    }

    /// Initialize the Bingle JSI API from a typed configuration object.
    ///
    /// Each field on `BingleJsiConfig` corresponds to a command-line parameter
    /// of the bingle_webserver. When generated as TypeScript via uniffi, the
    /// config becomes a plain object:
    ///
    /// ```typescript
    /// {
    ///   handle: string | null,
    ///   passphrase: string | null,
    ///   relay: boolean,
    ///   static_ip: string | null,
    ///   stun_servers: string | null,
    ///   stun_servers_file: string | null,
    ///   node_file: string | null,
    ///   log_level: string | null,
    ///   app_id: number | null,
    ///   asset_id: number | null,
    ///   handle_cache_expiry_secs: number | null,
    ///   debug: boolean,
    ///   local: string | null,
    ///   notify_gateway_url: string | null,
    ///   notify_on_giveup: boolean | null,
    /// }
    /// ```
    pub fn init(config: BingleJsiConfig) -> Result<Arc<Self>, BingleJsiError> {
        let local_file: Option<PathBuf> = config.local.map(PathBuf::from);

        // Map BingleJsiConfig directly to StartOptions.
        let handle = match (&config.handle, &local_file) {
            (Some(h), _) => h.clone(),
            (None, Some(_)) => String::new(), // local mode: handle set later via registerKeypair
            (None, None) => {
                return Err(BingleJsiError::InvalidRequest {
                    reason: "Missing handle: provide handle or enable local mode".to_string(),
                });
            }
        };

        let ip_family: bingle_core::api::bingle_api::IpFamily = config
            .ip_family
            .as_deref()
            .map(|v| {
                v.parse()
                    .map_err(|reason: String| BingleJsiError::InvalidRequest { reason })
            })
            .transpose()?
            .unwrap_or_default();

        let static_ip: Option<SocketAddr> = config
            .static_ip
            .map(|v| {
                let addr = v
                    .parse::<SocketAddr>()
                    .map_err(|e| BingleJsiError::InvalidRequest {
                        reason: format!("Invalid static_ip '{}': {}", v, e),
                    })?;
                // The engine's public address is IPv4; an IPv6 static endpoint is not supported here.
                bingle_core::util::ip_addr::ipv4_socket_addr(addr)
                    .map(SocketAddr::V4)
                    .ok_or_else(|| BingleJsiError::InvalidRequest {
                        reason: format!("Invalid static_ip '{}': it must be IPv4", v),
                    })
            })
            .transpose()?;

        // STUN servers stay unresolved so the engine can resolve them again after a network change
        // (issue #496). A file that is missing, empty or unparseable falls back to the built-in list
        // with a warning; an explicit list must parse.
        let stun_hosts: Option<Vec<String>> = if let Some(ref file) = config.stun_servers_file {
            match parse_stun_entries_file(file) {
                Ok(entries) => Some(entries),
                Err(e) => {
                    tracing::warn!("[BingleJsi] {e}; using the built-in STUN servers");
                    None
                }
            }
        } else if let Some(ref list) = config.stun_servers {
            Some(
                parse_stun_entries(list)
                    .map_err(|e| BingleJsiError::InvalidRequest { reason: e })?,
            )
        } else {
            None
        };

        let mut algo_provider_config = None;
        let mut algo_network = None;
        let mut node_app_id = None;
        let mut node_asset_id = None;
        if let Some(ref node_file) = config.node_file {
            let (net, cfg, nid_app, nid_asset) = parse_node_file_with_ids(node_file)
                .map_err(|e| BingleJsiError::InvalidRequest { reason: e })?;
            algo_network = net;
            algo_provider_config = Some(cfg);
            node_app_id = nid_app;
            node_asset_id = nid_asset;
        }

        // a node file and a config id that disagree is a caller error, not a missing id (#315)
        check_node_and_cli_ids(node_app_id, node_asset_id, config.app_id, config.asset_id)
            .map_err(|e| BingleJsiError::InvalidRequest { reason: e })?;

        let (app_id, asset_id) =
            match resolve_app_asset_ids(node_app_id, node_asset_id, config.app_id, config.asset_id)
            {
                Ok((a, b)) => (Some(a), Some(b)),
                Err(_) => (None, None),
            };

        let handle_cache_expiry = config
            .handle_cache_expiry_secs
            .map(std::time::Duration::from_secs);
        // Honour the global blocklist (issue #95), checking "not blocked" again on the handle
        // cache's cadence. Any setting builds it, switched on or off, so `set_global_block` can
        // change it later (issue #531); none builds no blocklist and makes no chain reads.
        let global_blocklist = config.enable_global_block.map(|enabled| {
            Arc::new(GlobalBlocklist::with_enabled(
                handle_cache_expiry.unwrap_or(DEFAULT_GLOBAL_BLOCK_REFRESH),
                enabled,
            ))
        });

        let opts = StartOptions {
            handle,
            algo_passphrase: config.passphrase,
            static_ip,
            am_relay: config.relay,
            stun_servers: None,
            stun_hosts,
            algo_provider_config,
            algo_network,
            app_id,
            asset_id,
            log_level: config.log_level,
            handle_cache_expiry,
            dangerous_debug: false, // We don't want to enable dangerous debug DTLS features
            log_mode: bingle_core::util::logging::LogMode::JS,
            wait_response_timeout: None, // default to DEFAULT_WAIT_RESPONSE_TIMEOUT
            advert_ttl: None,
            ip_family,
            nat64_prefix: None,
            reject_legacy_advert_dates: false,
            ipv6_triangle_test: config.ipv6_triangle_test.unwrap_or(true),
            best_ip_family: config.best_ip_family.unwrap_or(true),
            dtls13_accept: config.dtls13_accept.unwrap_or(false),
            dtls13_originate: config.dtls13_originate.unwrap_or(false),
        };

        // Install the callback log bridge (no-op if already installed by a prior init call)
        let log_level = opts.log_level.as_deref().unwrap_or("info");
        let level_filter = match log_level.to_ascii_lowercase().as_str() {
            "trace" => tracing_subscriber::filter::LevelFilter::TRACE,
            "debug" => tracing_subscriber::filter::LevelFilter::DEBUG,
            "info" => tracing_subscriber::filter::LevelFilter::INFO,
            "warn" | "warning" => tracing_subscriber::filter::LevelFilter::WARN,
            "error" => tracing_subscriber::filter::LevelFilter::ERROR,
            _ => tracing_subscriber::filter::LevelFilter::INFO,
        };
        crate::api::log_bridge::install_log_bridge(level_filter);

        let api = BingleApiImpl::new(&opts);
        let messages: Arc<Mutex<Vec<JsonValue>>> = Arc::new(Mutex::new(Vec::new()));
        let mirrors = ListeningMirrors::new();
        let nat_type = mirrors.nat_type.clone();
        let nat_type_v6 = mirrors.nat_type_v6.clone();

        // Initialize local API if --local was provided
        let mut local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>> = None;
        let mut outbound: Option<LocalOutboundStore> = None;
        let mut mailbox_reader: Option<Arc<dyn BingleLocalApi>> = None;
        if let Some(path) = &local_file {
            // Give-up nudge (bingle_notify #11/#17): the feature stays on by default; supplying a
            // gateway URL is what activates it. An explicit `notify_on_giveup: false` disables it
            // even when a URL is set.
            let mut cfg = LocalApiConfig::with_notify(
                opts.algo_provider_config.clone().unwrap_or_default(),
                opts.app_id.unwrap_or(0),
                opts.asset_id.unwrap_or(0),
                config.notify_on_giveup,
                config.notify_gateway_url.clone(),
            );
            // Thread the build's APNs environment through for `/register` (defaults to sandbox when
            // the caller leaves it null).
            if let Some(env) = config.notify_env.clone() {
                cfg.notify_env = env;
            }
            // Store-and-forward (epic #200): configure the Sidewinder Mailbox. The Bingle DApp app
            // id drives on-chain discovery + identity-pinned mutual TLS (story #244); no app id
            // leaves store-and-forward unconfigured.
            cfg = cfg.with_sidewinder(MailboxConfig::from_app_id(opts.app_id));
            // Store-and-forward gates (#212): each side is independent and defaults off when unset.
            cfg = cfg.with_store_and_forward(
                config.store_and_forward_send,
                config.store_and_forward_receive,
            );
            // Fail loudly if store-and-forward is gated on with no reachable Mailbox (story #244).
            cfg.validate_store_and_forward()
                .map_err(|reason| BingleJsiError::InvalidRequest { reason })?;
            // Where the recovery phrase is kept (issue #385): the iOS Keychain by default on iOS.
            let key_store = choose_key_store(config.key_storage.as_deref(), path)?;
            // Sealing the state file (issue #459) needs a store that holds the device secret.
            let encrypt_state = config.encrypt_state.unwrap_or(false);
            if encrypt_state && !key_store.holds_state_secret() {
                return Err(BingleJsiError::InvalidRequest {
                    reason: "encrypt_state needs key_storage \"keychain\"".to_string(),
                });
            }
            cfg = cfg.with_encrypt_state(encrypt_state);
            // The Mailbox path shares the live path's blocklist (issue #95).
            cfg = cfg.with_global_block(global_blocklist.clone());
            let mut impl_api = BingleApiLocalImpl::with_key_store(cfg, key_store);
            if path.exists()
                && let Err(e) = impl_api.load(path.to_string_lossy().as_ref())
            {
                tracing::warn!("Failed to load local state from {}: {}", path.display(), e);
            }
            // A second handle on the same store for the shared pending-message sender (issue #283):
            // clones share state, so the sender works on it without taking `local_api`'s lock.
            outbound = Some(LocalOutboundStore::new(
                impl_api.clone(),
                Some(path.clone()),
            ));
            // And one for the Mailbox poller, which then reads without the lock (#447).
            mailbox_reader = Some(Arc::new(impl_api.clone()));
            local_api = Some(Arc::new(Mutex::new(Box::new(impl_api))));
        }

        let listening_callback: Arc<Mutex<Option<Box<dyn ListeningCallback>>>> =
            Arc::new(Mutex::new(None));

        let message_callback: Arc<Mutex<Option<Box<dyn MessageCallback>>>> =
            Arc::new(Mutex::new(None));

        let listening = mirrors.listening.clone();
        let processing_thread = Arc::new(Mutex::new(None));
        let started = Arc::new(Mutex::new(false));
        let opts_mutex = Arc::new(Mutex::new(opts.clone()));

        let mailbox_poll_interval = std::time::Duration::from_secs(
            config
                .store_and_forward_poll_interval_secs
                .unwrap_or(DEFAULT_MAILBOX_POLL_SECS),
        );
        // The shared sender slot, filled by `start` when `send_pending_messages` is on.
        let pending_sender: Arc<Mutex<Option<PendingSender>>> = Arc::new(Mutex::new(None));

        let api_instance = Arc::new(Self {
            api: api.clone(),
            messages: messages.clone(),
            local_api: local_api.clone(),
            local_file: local_file.clone(),
            nat_type: nat_type.clone(),
            nat_type_v6: nat_type_v6.clone(),
            message_callback: message_callback.clone(),
            listening_callback: listening_callback.clone(),
            push_registration_callback: Arc::new(Mutex::new(None)),
            listening: listening.clone(),
            ip_family_in_use: mirrors.ip_family_in_use.clone(),
            ipv4_via_nat64: mirrors.ipv4_via_nat64.clone(),
            processing_thread: processing_thread.clone(),
            started: started.clone(),
            opts: opts_mutex,
            mailbox_poll_interval,
            mailbox_retry_initial: MAILBOX_RETRY_INITIAL,
            mailbox_poller: Mutex::new(None),
            mailbox_check_callback: Arc::new(Mutex::new(None)),
            outbound,
            mailbox_reader,
            send_pending_messages: config.send_pending_messages.unwrap_or(false),
            pending_sender: pending_sender.clone(),
            global_blocklist,
            network_change_debounce: Arc::new(Debounce::new(NETWORK_CHANGE_DEBOUNCE)),
        });

        // Output INFO with version information as early as possible
        if let Ok(versions) = api_instance.get_versions() {
            tracing::info!("Bingle JSI initializing. Versions: {:?}", versions);
        }

        // Setup on-listening handler to update nat_type and invoke user callback
        {
            let on_listening = Self::listening_handler(mirrors.clone(), listening_callback.clone());
            api.access(|api_mut| api_mut.set_on_listening(Some(on_listening)));
        }

        // Setup on-message handler to queue received messages. The handler holds a weak reference,
        // since the instance owns the engine that owns the handler.
        {
            let instance = Arc::downgrade(&api_instance);
            api.access(|api_mut| {
                let on_message: Arc<bingle_core::api::bingle_api::OnMessageHandler> =
                    Arc::new(move |sender, sender_handle, message| {
                        if let Some(instance) = instance.upgrade() {
                            instance.on_live_message(sender, sender_handle, message);
                        }
                    });
                api_mut.set_on_message(Some(on_message));
            });
        }

        // Determine whether to start the API immediately or defer
        let mut api_started = false;
        if local_file.is_some() {
            if let Some(local_arc) = &local_api
                && let Ok(guard) = local_arc.lock()
                && let Ok(mut status) = guard.keypair_status()
            {
                // If the configured app has been superseded, do not migrate or start:
                // the client must be upgraded. The UPGRADE_REQUIRED status is surfaced to
                // the UI to prompt the user to update the app.
                if status.status == "UPGRADE_REQUIRED" {
                    tracing::warn!(
                        "Bingle API start blocked: configured app is superseded, upgrade required"
                    );
                } else {
                    // If not yet active on the configured app, attempt a one-time migration
                    // of local state from a blessed predecessor app, then re-check. This
                    // transparently upgrades a user whose registration lives on an older app
                    // instead of prompting them to register again. Best-effort: failures do
                    // not block start.
                    if status.status != "ACTIVE" {
                        match guard.ensure_local_migrated() {
                            Ok(Some(tx)) => {
                                tracing::info!(
                                    "Migrated local state from predecessor app (tx {})",
                                    tx
                                );
                                if let Ok(s2) = guard.keypair_status() {
                                    status = s2;
                                }
                            }
                            Ok(None) => {}
                            // Expect this on a first run with no keypair
                            Err(e) => tracing::info!(
                                "Local-state migration check failed (continuing): {}",
                                e
                            ),
                        }
                    }
                    if status.status == "ACTIVE" {
                        let api_clone = api.clone();
                        let mut opts_clone = opts.clone();
                        if let Some(handle) = &status.handle {
                            opts_clone.handle = handle.clone();
                        }
                        if let Ok(Some(kp)) = guard.get_keypair() {
                            opts_clone.algo_passphrase = Some(kp.passphrase);
                        }
                        api_clone.access(|api_mut| {
                            if let Err(e) = api_mut.start(&opts_clone) {
                                tracing::error!("Failed to start Bingle API: {}", e);
                            }
                        });
                        api_started = true;
                        tracing::info!("Bingle API started (keypair is ACTIVE)");
                    } else {
                        tracing::info!(
                            "Bingle API start deferred (keypair status: {})",
                            status.status
                        );
                    }
                }
            }
        } else {
            let api_clone = api.clone();
            let opts_clone = opts.clone();
            api_clone.access(|api_mut| {
                if let Err(e) = api_mut.start(&opts_clone) {
                    tracing::error!("Failed to start Bingle API: {}", e);
                }
            });
            api_started = true;
        }

        if api_started {
            if let Ok(mut started_guard) = started.lock() {
                *started_guard = true;
            }
        } else {
            tracing::info!("Bingle API not yet started; waiting for keypair to become ACTIVE");
        }

        Ok(api_instance)
    }

    /// The engine's on-listening handler: records the listening flag, both NAT states, the family
    /// in use and whether IPv4 goes through NAT64 (issue #601), then tells the host. Both NAT
    /// states read "Unknown" while not listening: the IPv4 state as before, and the IPv6 state
    /// because it can't be final until the IPv6 triangle test, which needs a relay (issue #498).
    /// The host is told only when what it would see changes, so a repeated notification, or an
    /// IPv6 change while not listening, raises no event.
    fn listening_handler(
        mirrors: ListeningMirrors,
        listening_callback: Arc<Mutex<Option<Box<dyn ListeningCallback>>>>,
    ) -> Arc<bingle_core::api::bingle_api::OnListeningHandler> {
        // What was last passed to the host; None before the first.
        let last_told: Mutex<Option<HostListeningReport>> = Mutex::new(None);
        Arc::new(
            move |report: &bingle_core::api::bingle_api::ListeningReport| {
                let told = HostListeningReport::of(report);
                mirrors.record(&told);
                match last_told.lock() {
                    Ok(mut last) => {
                        if last.as_ref() == Some(&told) {
                            return;
                        }
                        *last = Some(told.clone());
                    }
                    Err(_) => {
                        tracing::error!("on_listening: last-told lock poisoned; reporting anyway");
                    }
                }
                tracing::info!(
                    "on_listening: listening={} nat_type={} nat_type_v6={} ip_family_in_use={} ipv4_via_nat64={}",
                    told.listening,
                    told.nat_type,
                    told.nat_type_v6,
                    told.ip_family_in_use,
                    told.ipv4_via_nat64
                );
                if let Ok(guard) = listening_callback.lock()
                    && let Some(ref callback) = *guard
                {
                    callback.on_listening(
                        told.listening,
                        told.nat_type,
                        told.nat_type_v6,
                        told.ip_family_in_use,
                        told.ipv4_via_nat64,
                    );
                }
            },
        )
    }

    fn run_processing_loop(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
        local_file: Option<PathBuf>,
        gate: TransportGate,
        started: Arc<Mutex<bool>>,
    ) {
        tracing::info!("[BingleJsiApiImpl] Starting background processing loop");

        // Delivery (relay discovery, DTLS, blockchain lookups) can block or take a long time when
        // connectivity is flaky. To guarantee this loop can never hang, all sending happens on a
        // dedicated worker thread, one message at a time; this scheduler thread only hands work
        // off and reaps results, so it never blocks on a send.
        const SEND_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(45);
        type PendingMsg = bingle_local::api::bingle_local_api::Message;

        let Some(local_api) = local_api else {
            tracing::info!("[BingleJsiApiImpl] no local API; processing loop idle");
            while *started.lock().unwrap_or_else(|e| e.into_inner()) {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            tracing::info!("[BingleJsiApiImpl] Background processing loop stopped");
            return;
        };

        // The transport can deliver only when we are listening with a family in use (issues #656,
        // #601).
        let transport_up = || gate.is_open();

        // Scheduler -> worker: the pending message to send. Worker -> scheduler: the outcome
        // (id, progress, failure_reason) to persist.
        let (req_tx, req_rx) = std::sync::mpsc::channel::<PendingMsg>();
        // Worker -> scheduler result: (message id, progress, failure_reason, failure_kind, the
        // session that delivered it). The typed kind (issue #99) is carried alongside the human
        // reason so it is persisted on the message; the session (issue #295) only on a delivery.
        type SendResult = (
            String,
            f32,
            Option<String>,
            Option<SendFailureKind>,
            Option<SessionSecurity>,
        );
        let (res_tx, res_rx) = std::sync::mpsc::channel::<SendResult>();

        // Dedicated sender worker: owns every send_message_to_handle call. It blocks here (never on
        // the scheduler) if a send is slow; a panic is contained by catch_unwind so it can't die.
        let worker = {
            let api = api.clone();
            let local_api = local_api.clone();
            std::thread::Builder::new()
                .name("bingle-sender".to_string())
                .spawn(move || {
                    while let Ok(msg) = req_rx.recv() {
                        let id = msg.id.clone();
                        let progress_id = msg.id.clone();
                        let progress_local = local_api.clone();
                        let progress_callback =
                            Arc::new(move |percent: u8, _status_msg: String| {
                                if let Ok(mut guard) = progress_local.lock() {
                                    let _ = guard.update_message_status(
                                        &progress_id,
                                        percent as f32 / 100.0,
                                        None,
                                        None,
                                    );
                                }
                            });

                        let mut all_success = true;
                        let mut last_failure: Option<SendFailure> = None;
                        let mut sessions: Vec<Option<SessionSecurity>> = Vec::new();
                        for handle in &msg.recipient_handles {
                            // The queued timestamp is the signed send time (issue #94), so a
                            // Mailbox fallback seals the same time.
                            let payload =
                                serde_json::json!({ "text": msg.text, "sent_time": msg.timestamp });
                            tracing::info!(
                                "BingleJsiApiImpl][send_message_to_handles] Sending message to handle: {:?}",
                                handle
                            );
                            // A panic anywhere in the delivery path must not kill the worker.
                            let res = match std::panic::catch_unwind(
                                std::panic::AssertUnwindSafe(|| {
                                    api.send_message_to_handle(
                                        handle,
                                        payload,
                                        Some(progress_callback.clone()),
                                    )
                                }),
                            ) {
                                Ok(r) => r,
                                Err(_) => {
                                    tracing::error!(
                                        "[BingleJsiApiImpl] send_message_to_handle panicked for {:?}",
                                        handle
                                    );
                                    Err(BingleError::Send {
                                        kind: SendFailureKind::NotReady,
                                        detail: "send panicked".to_string(),
                                    })
                                }
                            };
                            // Classify the typed cause directly from the result (issue #99); no
                            // string parsing. `None` means delivered.
                            if let Some(failure) = classify_send_error(&res) {
                                all_success = false;
                                let retryable = failure.kind.is_retryable();
                                last_failure = Some(failure);
                                // Stop trying further recipients on a transient failure (the
                                // transport is likely down); a permanent one falls through to the
                                // next recipient. Mirrors the pre-#99 behaviour.
                                if retryable {
                                    break;
                                }
                            } else {
                                sessions.push(api.sent_session(handle));
                            }
                        }

                        // A transient failure keeps the message pending (progress 0.0) for retry;
                        // only a permanent failure is marked terminal (progress 1.0).
                        let result = if all_success {
                            (id, 1.0_f32, None, None, Some(common_session(&sessions)))
                        } else {
                            let failure = last_failure.unwrap_or_else(|| SendFailure {
                                kind: SendFailureKind::Unknown,
                                reason: "unknown send failure".to_string(),
                            });
                            let transient = failure.kind.is_retryable();
                            let (progress, level) = if transient {
                                (0.0_f32, "transient")
                            } else {
                                (1.0_f32, "permanent")
                            };
                            // Surface a concise, human-readable failure_reason plus the typed kind on
                            // the queued message so the app can process the error reliably (issues
                            // #43, #99). Transient failures stay pending (progress 0.0) and keep
                            // retrying; both clear automatically on the next successful send.
                            tracing::debug!(
                                "[BingleJsiApiImpl] pending message {} send failed ({}, {:?}): {}",
                                id,
                                level,
                                failure.kind,
                                failure.reason
                            );
                            (
                                id,
                                progress,
                                Some(failure.reason),
                                Some(failure.kind),
                                None,
                            )
                        };
                        if res_tx.send(result).is_err() {
                            break; // scheduler gone
                        }
                    }
                    tracing::info!("[BingleJsiApiImpl] sender worker stopped");
                })
                .ok()
        };

        // Scheduler: never blocks on a send. Hands the worker the oldest *eligible* pending message,
        // one at a time, and reaps results. If a send is slow/stuck we simply don't hand off
        // another — so the loop stays responsive and cannot hang; the message retries once the
        // worker frees. `retry_after` holds per-message backoff deadlines so a repeatedly-failing
        // recipient can't block delivery to others (head-of-line blocking).
        let mut in_flight: Option<(String, std::time::Instant)> = None;
        let mut warned_stuck = false;
        let mut retry_after: std::collections::HashMap<String, std::time::Instant> =
            std::collections::HashMap::new();
        while *started.lock().unwrap_or_else(|e| e.into_inner()) {
            // Reap a completed result (blocks up to 200ms — responsive, no busy-spin).
            match res_rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok((id, progress, reason, kind, session)) => {
                    if let Ok(mut guard) = local_api.lock() {
                        let _ = guard.update_message_status(&id, progress, reason, kind);
                        if let Some(session) = session {
                            let _ = guard.record_sent_session(&id, session);
                        }
                    }
                    // Save each outcome, so a kill after it (iOS ends a suspended app without
                    // notice) does not lose it (issue #352).
                    save_if_configured(&Some(local_api.clone()), &local_file);
                    // progress >= 1.0 is terminal (delivered or permanently failed): no more
                    // retries. Otherwise the message stays pending — back it off so it yields the
                    // head of the queue to other messages before its next attempt.
                    if progress >= 1.0 {
                        retry_after.remove(&id);
                    } else {
                        retry_after.insert(id.clone(), std::time::Instant::now() + RETRY_BACKOFF);
                    }
                    if in_flight.as_ref().is_some_and(|(t, _)| *t == id) {
                        in_flight = None;
                        warned_stuck = false;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    tracing::error!("[BingleJsiApiImpl] sender worker gone; stopping loop");
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }

            // Watchdog: note (but tolerate) a send taking a long time. We never start a concurrent
            // send, so a stuck send just defers delivery until it returns (bounded by the send
            // path's own timeouts). The scheduler itself keeps running.
            if let Some((id, since)) = &in_flight
                && !warned_stuck
                && since.elapsed() > SEND_WATCHDOG
            {
                tracing::warn!(
                    "[BingleJsiApiImpl] pending message {} send exceeded {:?}; deferring further drains until it completes",
                    id,
                    SEND_WATCHDOG
                );
                warned_stuck = true;
            }

            // Hand off the oldest eligible pending message when the worker is free and the
            // transport is up.
            if in_flight.is_none() && transport_up() {
                let pending = match local_api.lock() {
                    Ok(guard) => guard.get_pending_messages().ok().unwrap_or_default(),
                    Err(_) => {
                        tracing::error!("[BingleJsiApiImpl] local_api lock poisoned");
                        Vec::new()
                    }
                };
                // Forget backoff deadlines for messages that are no longer pending (delivered or
                // removed) so the map stays bounded.
                retry_after.retain(|id, _| pending.iter().any(|m| m.id == *id));
                let next =
                    select_sendable_message(pending, &retry_after, std::time::Instant::now());
                if let Some(msg) = next {
                    tracing::info!("[BingleJsiApiImpl] Processing pending message: {}", msg.id);
                    in_flight = Some((msg.id.clone(), std::time::Instant::now()));
                    if req_tx.send(msg).is_err() {
                        tracing::error!("[BingleJsiApiImpl] sender worker gone; stopping loop");
                        break;
                    }
                }
            }
        }

        // Shutdown: close the request channel so the worker exits. We don't join — if a send is in
        // progress the worker finishes it and exits on its own; not joining keeps shutdown from
        // blocking on a slow send.
        drop(req_tx);
        drop(worker);
        tracing::info!("[BingleJsiApiImpl] Background processing loop stopped");
    }

    pub fn api_for_tests(&self) -> Arc<dyn BingleApiBoth> {
        self.api.clone()
    }

    /// The local API this instance was initialized with, if any. Lets tests reach the concrete
    /// implementation (via `BingleLocalApi::as_any_mut`) to observe or override behaviour wired up
    /// by `init` — e.g. the give-up nudge sender (bingle_notify #17).
    pub fn local_api_for_tests(&self) -> Option<Arc<Mutex<Box<dyn BingleLocalApi>>>> {
        self.local_api.clone()
    }

    /// Test seam: the `StartOptions` that `init` built from the configuration.
    #[doc(hidden)]
    pub fn start_options_for_tests(&self) -> StartOptions {
        self.opts.lock().expect("options lock").clone()
    }

    /// Test seam: the resolved backstop-poll period in seconds (#215).
    #[doc(hidden)]
    pub fn mailbox_poll_interval_secs_for_tests(&self) -> u64 {
        self.mailbox_poll_interval.as_secs()
    }

    /// Test seam: whether the backstop Mailbox poller is currently running (#215).
    #[doc(hidden)]
    pub fn mailbox_poller_running_for_tests(&self) -> bool {
        self.mailbox_poller
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    /// Test seam: deliver a message as the engine's `on_message` would, since a test-built
    /// instance installs no engine handler.
    pub fn receive_live_message_for_tests(
        &self,
        sender: String,
        sender_handle: String,
        message: JsonValue,
    ) {
        self.on_live_message(sender, sender_handle, message);
    }

    pub fn init_for_tests(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
    ) -> Arc<Self> {
        Self::build_for_tests(
            api,
            local_api,
            None,
            None,
            false,
            MailboxTiming::default(),
            None,
        )
    }

    /// Test seam: as [`init_for_tests`](Self::init_for_tests), honouring the global blocklist
    /// through `blocklist` (issue #95), which a test seeds with
    /// [`GlobalBlocklist::record`] so no chain read is needed.
    #[doc(hidden)]
    pub fn init_for_tests_with_global_blocklist(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
        blocklist: Arc<GlobalBlocklist>,
    ) -> Arc<Self> {
        Self::build_for_tests(
            api,
            local_api,
            None,
            None,
            false,
            MailboxTiming::default(),
            Some(blocklist),
        )
    }

    /// Test seam: as [`init_for_tests`](Self::init_for_tests), with `network_change` ignoring
    /// calls within `window` of the last one it acted on instead of
    /// [`NETWORK_CHANGE_DEBOUNCE`] (issue #526), so a test can check both sides of the window
    /// without waiting for it.
    #[doc(hidden)]
    pub fn init_for_tests_with_network_change_window(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
        window: std::time::Duration,
    ) -> Arc<Self> {
        let mut built = Self::init_for_tests(api, local_api);
        let Some(this) = Arc::get_mut(&mut built) else {
            panic!("a freshly built instance is not shared");
        };
        this.network_change_debounce = Arc::new(Debounce::new(window));
        built
    }

    /// Test seam: as [`init_for_tests`](Self::init_for_tests), with the backstop poll `interval`
    /// and first `retry_initial` delay after an unreachable poll set (issue #358), so the poller's
    /// timing can be exercised quickly. The poller reads the Mailbox through `mailbox_reader`, a
    /// handle sharing `local_api`'s state, without taking its lock (bingle_rust #447).
    #[doc(hidden)]
    pub fn init_for_tests_with_mailbox_timing(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
        mailbox_reader: Option<Arc<dyn BingleLocalApi>>,
        interval: std::time::Duration,
        retry_initial: std::time::Duration,
    ) -> Arc<Self> {
        let timing = MailboxTiming {
            interval,
            retry_initial,
        };
        Self::build_for_tests(api, local_api, None, mailbox_reader, false, timing, None)
    }

    /// Test seam: as [`init_for_tests`](Self::init_for_tests) over `local`, with
    /// `send_pending_messages` on, so `start` runs the shared pending-message sender (issue #283).
    /// The boxed local API and the sender's handle are clones of `local`, sharing its state.
    pub fn init_for_tests_with_pending_sender(
        api: Arc<dyn BingleApiBoth>,
        local: BingleApiLocalImpl,
    ) -> Arc<Self> {
        let outbound = LocalOutboundStore::new(local.clone(), None);
        let mailbox_reader: Arc<dyn BingleLocalApi> = Arc::new(local.clone());
        let local_api: Arc<Mutex<Box<dyn BingleLocalApi>>> = Arc::new(Mutex::new(Box::new(local)));
        Self::build_for_tests(
            api,
            Some(local_api),
            Some(outbound),
            Some(mailbox_reader),
            true,
            MailboxTiming::default(),
            None,
        )
    }

    fn build_for_tests(
        api: Arc<dyn BingleApiBoth>,
        local_api: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
        outbound: Option<LocalOutboundStore>,
        mailbox_reader: Option<Arc<dyn BingleLocalApi>>,
        send_pending_messages: bool,
        timing: MailboxTiming,
        global_blocklist: Option<Arc<GlobalBlocklist>>,
    ) -> Arc<Self> {
        let messages: Arc<Mutex<Vec<JsonValue>>> = Arc::new(Mutex::new(Vec::new()));
        let mirrors = ListeningMirrors::new();
        let nat_type = mirrors.nat_type.clone();
        let nat_type_v6 = mirrors.nat_type_v6.clone();
        let listening = mirrors.listening.clone();
        let listening_callback: Arc<Mutex<Option<Box<dyn ListeningCallback>>>> =
            Arc::new(Mutex::new(None));
        let started = Arc::new(Mutex::new(false));
        let mut opts_obj = StartOptions::new("test".to_string());
        opts_obj.dangerous_debug = true;
        let opts = Arc::new(Mutex::new(opts_obj));

        let on_listening = Self::listening_handler(mirrors.clone(), listening_callback.clone());
        api.access(|api_mut| api_mut.set_on_listening(Some(on_listening)));

        Arc::new(Self {
            api,
            messages,
            local_api,
            local_file: None,
            nat_type,
            nat_type_v6,
            message_callback: Arc::new(Mutex::new(None)),
            listening_callback,
            push_registration_callback: Arc::new(Mutex::new(None)),
            listening,
            ip_family_in_use: mirrors.ip_family_in_use.clone(),
            ipv4_via_nat64: mirrors.ipv4_via_nat64.clone(),
            processing_thread: Arc::new(Mutex::new(None)),
            started,
            opts,
            mailbox_poll_interval: timing.interval,
            mailbox_retry_initial: timing.retry_initial,
            mailbox_poller: Mutex::new(None),
            mailbox_check_callback: Arc::new(Mutex::new(None)),
            outbound,
            mailbox_reader,
            send_pending_messages,
            pending_sender: Arc::new(Mutex::new(None)),
            global_blocklist,
            network_change_debounce: Arc::new(Debounce::new(NETWORK_CHANGE_DEBOUNCE)),
        })
    }

    pub fn set_local_api_for_tests(&self, _local_api: Arc<Mutex<Box<dyn BingleLocalApi>>>) {
        // This is safe because we are just replacing the Arc in the Option.
        // Wait, self.local_api is Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>.
        // It is NOT behind a Mutex itself. So I can't change it if I only have &self.
    }
}

/// The backstop Mailbox poll timing a test-built instance uses (issue #358).
struct MailboxTiming {
    interval: std::time::Duration,
    retry_initial: std::time::Duration,
}

impl Default for MailboxTiming {
    fn default() -> Self {
        Self {
            interval: std::time::Duration::from_secs(DEFAULT_MAILBOX_POLL_SECS),
            retry_initial: MAILBOX_RETRY_INITIAL,
        }
    }
}

/// Guard helper: obtain the local API mutex guard or return an error.
fn local_api_guard(
    local_api: &Option<Arc<Mutex<Box<dyn BingleLocalApi>>>>,
) -> Result<std::sync::MutexGuard<'_, Box<dyn BingleLocalApi>>, BingleJsiError> {
    let local_arc = local_api
        .as_ref()
        .ok_or_else(|| BingleJsiError::InvalidRequest {
            reason: "Local API not enabled (set 'local' in BingleJsiConfig)".to_string(),
        })?;
    local_arc.lock().map_err(|_| BingleJsiError::InternalError {
        reason: "Local API lock poisoned".to_string(),
    })
}

impl BingleJsiApi for BingleJsiApiImpl {
    fn handle_lookup(&self, handle: String) -> Result<String, BingleJsiError> {
        match self.api.handle_lookup(&handle) {
            // A moderator-blocked account isn't found (issue #539).
            Ok(Some(id))
                if !is_sender_globally_blocked(self.global_blocklist.as_deref(), &id, |a| {
                    self.read_blocked_user(a)
                }) =>
            {
                Ok(id)
            }
            Ok(_) => Err(BingleJsiError::NotFound {
                reason: format!("Handle '{}' not found", handle),
            }),
            Err(e) => Err(bingle_error_to_jsi(e)),
        }
    }

    fn handle_lookup_partial(
        &self,
        handle: String,
    ) -> Result<HandleLookupPartialResult, BingleJsiError> {
        match self.api.handle_lookup_partial(&handle) {
            // A moderator-blocked account isn't found (issue #539).
            Ok(Some((id, canonical_handle)))
                if !is_sender_globally_blocked(self.global_blocklist.as_deref(), &id, |a| {
                    self.read_blocked_user(a)
                }) =>
            {
                Ok(HandleLookupPartialResult {
                    id,
                    canonical_handle,
                })
            }
            Ok(_) => Err(BingleJsiError::NotFound {
                reason: format!("No handle matching '{}' found", handle),
            }),
            Err(e) => Err(bingle_error_to_jsi(e)),
        }
    }

    fn handle_lookup_matches(
        &self,
        prefix: String,
        limit: u32,
    ) -> Result<Vec<HandleLookupMatch>, BingleJsiError> {
        let matches = self
            .api
            .handle_lookup_matches(&prefix, limit as usize)
            .map_err(bingle_error_to_jsi)?
            .into_iter()
            .map(|m| HandleLookupMatch {
                id: m.id,
                canonical_handle: m.canonical_handle,
                exact: m.exact,
            })
            .collect();
        // Leave out the accounts a moderator has blocked (issue #539).
        Ok(without_moderator_blocked_matches(
            self.global_blocklist.as_deref(),
            matches,
            |address| self.read_blocked_user(address),
        ))
    }

    fn send_message_to_id(
        &self,
        user_id: String,
        message: BingleMessage,
    ) -> Result<bool, BingleJsiError> {
        let json = message_to_json(&message);
        self.api
            .send_message_to_id(&user_id, json, None)
            .map_err(bingle_error_to_jsi)
    }

    fn send_message_to_handle(
        &self,
        handle: String,
        message: BingleMessage,
    ) -> Result<bool, BingleJsiError> {
        self.refuse_moderator_blocked_recipient(&handle)?;
        let json = message_to_json(&message);
        self.api
            .send_message_to_handle(&handle, json, None)
            .map_err(bingle_error_to_jsi)
    }

    fn send_message_to_network(
        &self,
        network_source_key: NetworkSourceKey,
        user_id: String,
        message: BingleMessage,
    ) -> Result<bool, BingleJsiError> {
        let endpoint = nsk_to_endpoint(&network_source_key);
        let json = message_to_json(&message);
        self.api
            .send_message_to_network(&endpoint, &user_id, json, None)
            .map_err(bingle_error_to_jsi)
    }

    fn send_message_to_id_with_response(
        &self,
        user_id: String,
        message: BingleMessage,
    ) -> Result<BingleMessage, BingleJsiError> {
        let json = message_to_json(&message);
        match self
            .api
            .send_message_to_id_with_response(&user_id, json, None)
        {
            Ok(resp) => Ok(json_to_message(&resp)),
            Err(e) => Err(bingle_error_to_jsi(e)),
        }
    }

    fn send_message_to_handle_with_response(
        &self,
        handle: String,
        message: BingleMessage,
    ) -> Result<BingleMessage, BingleJsiError> {
        self.refuse_moderator_blocked_recipient(&handle)?;
        let json = message_to_json(&message);
        match self
            .api
            .send_message_to_handle_with_response(&handle, json, None)
        {
            Ok(resp) => Ok(json_to_message(&resp)),
            Err(e) => Err(bingle_error_to_jsi(e)),
        }
    }

    fn send_message_to_network_with_response(
        &self,
        network_source_key: NetworkSourceKey,
        user_id: String,
        message: BingleMessage,
    ) -> Result<BingleMessage, BingleJsiError> {
        let endpoint = nsk_to_endpoint(&network_source_key);
        let json = message_to_json(&message);
        match self
            .api
            .send_message_to_network_with_response(&endpoint, &user_id, json, None)
        {
            Ok(resp) => Ok(json_to_message(&resp)),
            Err(e) => Err(bingle_error_to_jsi(e)),
        }
    }

    fn queued(&self) -> Result<Vec<BingleMessage>, BingleJsiError> {
        let guard = self
            .messages
            .lock()
            .map_err(|_| BingleJsiError::InternalError {
                reason: "Messages lock poisoned".to_string(),
            })?;
        Ok(guard.iter().map(json_to_message).collect())
    }

    fn version(&self) -> Result<VersionInfo, BingleJsiError> {
        let info = bingle_core::util::version::get_version_info();
        Ok(VersionInfo {
            version: info.version,
            git_sha: info.git_sha,
            build_timestamp: info.build_timestamp,
            build_number: info.build_number,
        })
    }

    fn get_versions(
        &self,
    ) -> Result<std::collections::HashMap<String, VersionInfo>, BingleJsiError> {
        let mut map = std::collections::HashMap::new();

        let base_info = bingle_core::module_version::get_version();
        map.insert(
            "Base".to_string(),
            VersionInfo {
                version: base_info.version,
                git_sha: base_info.git_sha,
                build_timestamp: base_info.build_timestamp,
                build_number: base_info.build_number,
            },
        );

        let jsi_info = crate::module_version::get_version();
        map.insert(
            "JSI".to_string(),
            VersionInfo {
                version: jsi_info.version,
                git_sha: jsi_info.git_sha,
                build_timestamp: jsi_info.build_timestamp,
                build_number: jsi_info.build_number,
            },
        );

        Ok(map)
    }

    fn get_nat_type(&self) -> Result<NatTypeResponse, BingleJsiError> {
        let guard = self
            .nat_type
            .lock()
            .map_err(|_| BingleJsiError::InternalError {
                reason: "NAT type lock poisoned".to_string(),
            })?;
        let nat_type = parse_nat_type(&guard);
        drop(guard);
        let guard_v6 = self
            .nat_type_v6
            .lock()
            .map_err(|_| BingleJsiError::InternalError {
                reason: "IPv6 NAT type lock poisoned".to_string(),
            })?;
        let nat_type_v6 = parse_nat_type_v6(&guard_v6);
        drop(guard_v6);
        let ip_family_in_use = self
            .ip_family_in_use
            .lock()
            .map(|g| parse_ip_family_in_use(&g))
            .map_err(|_| BingleJsiError::InternalError {
                reason: "family-in-use lock poisoned".to_string(),
            })?;
        Ok(NatTypeResponse {
            nat_type,
            nat_type_v6,
            ip_family_in_use,
            ipv4_via_nat64: self.ipv4_via_nat64.load(Ordering::SeqCst),
        })
    }

    fn generate_keypair(&self) -> Result<Keypair, BingleJsiError> {
        self.generate_keypair_replacing(false)
    }

    fn generate_keypair_replacing(
        &self,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .generate_keypair_replacing(replace_synced_key)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn import_keypair(&self, passphrase: String) -> Result<Keypair, BingleJsiError> {
        self.import_keypair_replacing(passphrase, false)
    }

    fn import_keypair_replacing(
        &self,
        passphrase: String,
        replace_synced_key: bool,
    ) -> Result<Keypair, BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .import_keypair_replacing(passphrase, replace_synced_key)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn register_keypair(&self, handle: String) -> Result<(), BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        // Route through bingle_error_to_jsi so a duplicate handle surfaces as the typed
        // HandleTaken (issue #15 A1) rather than a generic InternalError, letting the app
        // prompt for a different handle instead of showing a funding/other failure.
        guard
            .register_keypair(handle)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn build_notify_register_request(
        &self,
        token: String,
        env: String,
        topic: Option<String>,
    ) -> Result<NotifyRegisterRequest, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let ops = guard.get_algo_ops().map_err(bingle_error_to_jsi)?;
        drop(guard);
        // The nonce and exp are set only now, with the signing ops in hand, so time spent waiting
        // for the lock can't eat the envelope's freshness window (#392).
        let req = build_fresh_register_request(&ops, &token, &env, topic.as_deref())
            .map_err(bingle_error_to_jsi)?;
        Ok(NotifyRegisterRequest {
            v: req.v,
            iss: req.iss,
            token: req.token,
            env: req.env,
            topic: req.topic,
            nonce: req.nonce,
            exp: req.exp,
            sig: req.sig,
        })
    }

    fn sign_registration_group(
        &self,
        transactions: Vec<String>,
        sign_indexes: Vec<u32>,
        handle: String,
    ) -> Result<Vec<String>, BingleJsiError> {
        let ids = self.registration_group_ids()?;
        let guard = local_api_guard(&self.local_api)?;
        let current = guard
            .get_keypair()
            .map_err(bingle_error_to_jsi)?
            .ok_or_else(|| no_keypair("sign a registration group"))?;
        drop(guard);
        let key = signing_key(&current.passphrase)?;
        registration_group::sign_registration_group(
            &transactions,
            &sign_indexes,
            ids,
            &handle,
            &key,
        )
        .map_err(|e| BingleJsiError::InvalidRequest {
            reason: e.to_string(),
        })
    }

    fn begin_recovery_keypair(&self) -> Result<Keypair, BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .begin_recovery_keypair()
            .map_err(bingle_error_to_jsi)?;
        // The recovery moves the current account's funds to this key, so it must be on disk before
        // the app can sign anything with it.
        save_strictly(guard.as_ref(), &self.local_file, "a recovery keypair")?;
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn sign_recovery_group(
        &self,
        transactions: Vec<String>,
        sign_indexes: Vec<u32>,
        handle: String,
    ) -> Result<Vec<String>, BingleJsiError> {
        let ids = self.registration_group_ids()?;
        let guard = local_api_guard(&self.local_api)?;
        let current = guard
            .get_keypair()
            .map_err(bingle_error_to_jsi)?
            .ok_or_else(|| no_keypair("sign a recovery group"))?;
        let pending = guard
            .get_recovery_keypair()
            .map_err(bingle_error_to_jsi)?
            .ok_or_else(|| BingleJsiError::InvalidRequest {
                reason: "no recovery has begun: call beginRecoveryKeypair first".to_string(),
            })?;
        drop(guard);
        let old_key = signing_key(&current.passphrase)?;
        let new_key = signing_key(&pending.passphrase)?;
        registration_group::sign_recovery_group(
            &transactions,
            &sign_indexes,
            ids,
            &handle,
            &old_key,
            &new_key,
        )
        .map_err(|e| BingleJsiError::InvalidRequest {
            reason: e.to_string(),
        })
    }

    fn complete_recovery_keypair(&self) -> Result<Keypair, BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .complete_recovery_keypair()
            .map_err(bingle_error_to_jsi)?;
        save_strictly(guard.as_ref(), &self.local_file, "the recovered keypair")?;
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn key_storage_status(&self) -> Result<KeyStorageStatus, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let status = guard.key_storage_status().map_err(key_store_error_to_jsi)?;
        Ok(KeyStorageStatus {
            backend: match status.backend {
                bingle_local::api::KeyStorageBackend::File => KeyStorageBackend::File,
                bingle_local::api::KeyStorageBackend::Keychain => KeyStorageBackend::Keychain,
            },
            device_only: status.device_only,
            sync_choice_pending: status.sync_choice_pending,
            phrase_backed_up: status.phrase_backed_up,
            reinstall_detected: status.reinstall_detected,
            stored_address: status.stored_address,
            install_count: status.install_count,
            last_install_at: status.last_install_at,
        })
    }

    fn set_device_only(&self, enabled: bool) -> Result<(), BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        require_keychain(guard.as_ref(), "set_device_only")?;
        guard
            .set_device_only(enabled)
            .map_err(key_store_error_to_jsi)
    }

    fn mark_phrase_backed_up(&self) -> Result<(), BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        require_keychain(guard.as_ref(), "mark_phrase_backed_up")?;
        guard
            .mark_phrase_backed_up()
            .map_err(key_store_error_to_jsi)
    }

    fn restore_stored_key(&self) -> Result<Keypair, BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        require_keychain(guard.as_ref(), "restore_stored_key")?;
        let kp = guard.restore_stored_key().map_err(key_store_error_to_jsi)?;
        save_strictly(guard.as_ref(), &self.local_file, "the restored keypair")?;
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn remove_key_from_device(&self) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        require_keychain(guard.as_ref(), "remove_key_from_device")?;
        guard
            .remove_key_from_device()
            .map_err(key_store_error_to_jsi)?;
        if let Some(path) = &self.local_file
            && path.exists()
        {
            std::fs::remove_file(path).map_err(|e| BingleJsiError::InternalError {
                reason: format!(
                    "the keys were removed, but the state file {} wasn't: {e}",
                    path.display()
                ),
            })?;
        }
        Ok(())
    }

    fn delete_account(&self) -> Result<(), BingleJsiError> {
        {
            let mut guard = local_api_guard(&self.local_api)?;
            guard.delete_account().map_err(bingle_error_to_jsi)?;
        }
        // The account is gone: stop the engine, the pending sender and the Mailbox poller, so
        // nothing keeps advertising, sending or polling as it, and nothing re-saves the state file
        // after it is deleted below.
        if let Err(e) = self.stop() {
            tracing::warn!(
                "[delete_account] the account is deleted, but stopping the engine failed: {e}"
            );
        }
        if let Some(path) = &self.local_file
            && path.exists()
        {
            std::fs::remove_file(path).map_err(|e| BingleJsiError::InternalError {
                reason: format!(
                    "the account was deleted, but the state file {} wasn't: {e}",
                    path.display()
                ),
            })?;
        }
        Ok(())
    }

    fn state_file_status(&self) -> Result<StateFileStatus, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        Ok(match guard.state_file_status() {
            bingle_local::api::StateFileStatus::NotLoaded => StateFileStatus::NotLoaded,
            bingle_local::api::StateFileStatus::Plain => StateFileStatus::Plain,
            bingle_local::api::StateFileStatus::Sealed => StateFileStatus::Sealed,
            bingle_local::api::StateFileStatus::Locked => StateFileStatus::Locked,
            bingle_local::api::StateFileStatus::RecoveryPhraseRequired => {
                StateFileStatus::RecoveryPhraseRequired
            }
        })
    }

    fn forget_state_key(&self) -> Result<(), BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        // Flush first, so nothing waits on the key once it is gone. A failed save loses nothing:
        // the state stays in memory, and the next save after the unlock writes it.
        if let Some(path) = &self.local_file
            && let Err(e) = guard.save(path.to_string_lossy().as_ref())
        {
            tracing::warn!("[forget_state_key] saving before the lock failed: {e}");
        }
        guard.forget_state_key();
        Ok(())
    }

    fn open_state_with_recovery_phrase(&self, phrase: String) -> Result<Keypair, BingleJsiError> {
        let path = self
            .local_file
            .as_ref()
            .ok_or_else(|| BingleJsiError::InvalidRequest {
                reason: "no state file is set ('local' in BingleJsiConfig)".to_string(),
            })?;
        let mut guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .open_state_with_recovery_phrase(path.to_string_lossy().as_ref(), phrase)
            .map_err(bingle_error_to_jsi)?;
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn export_keypair(&self) -> Result<Keypair, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let kp = guard
            .get_keypair()
            .map_err(bingle_error_to_jsi)?
            .ok_or_else(|| BingleJsiError::InvalidRequest {
                reason: "no keypair to export: generate or import one first".to_string(),
            })?;
        Ok(Keypair {
            id: kp.id,
            passphrase: kp.passphrase,
        })
    }

    fn app_record(&self, name: String) -> Result<Option<String>, BingleJsiError> {
        validate_app_record(&name, None)
            .map_err(|reason| BingleJsiError::InvalidRequest { reason })?;
        let guard = local_api_guard(&self.local_api)?;
        guard.app_record(&name).map_err(bingle_error_to_jsi)
    }

    fn set_app_record(&self, name: String, json: String) -> Result<(), BingleJsiError> {
        validate_app_record(&name, Some(&json))
            .map_err(|reason| BingleJsiError::InvalidRequest { reason })?;
        let mut guard = local_api_guard(&self.local_api)?;
        guard
            .set_app_record(&name, json)
            .map_err(bingle_error_to_jsi)?;
        self.save_reporting(guard.as_ref())
    }

    fn remove_app_record(&self, name: String) -> Result<(), BingleJsiError> {
        validate_app_record(&name, None)
            .map_err(|reason| BingleJsiError::InvalidRequest { reason })?;
        let mut guard = local_api_guard(&self.local_api)?;
        guard
            .remove_app_record(&name)
            .map_err(bingle_error_to_jsi)?;
        self.save_reporting(guard.as_ref())
    }

    fn request_push_registration(&self) -> Result<(), BingleJsiError> {
        // Rust cannot call the UIKit registration APIs; it asks the host, whose thin Swift bridge
        // does the platform calls and later returns the token via register_apns_token.
        let guard =
            self.push_registration_callback
                .lock()
                .map_err(|_| BingleJsiError::InternalError {
                    reason: "push_registration_callback lock poisoned".to_string(),
                })?;
        match guard.as_ref() {
            Some(cb) => {
                cb.on_request_registration();
                Ok(())
            }
            None => Err(BingleJsiError::InternalError {
                reason: "no push registration callback set".to_string(),
            }),
        }
    }

    fn register_apns_token(&self, token: Vec<u8>) -> Result<bool, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        guard
            .register_apns_token(token)
            .map_err(bingle_error_to_jsi)
    }

    fn apns_registration_failed(&self, reason: String) {
        tracing::warn!("[notify][register] iOS push registration failed: {reason}");
    }

    fn add_contact(
        &self,
        handle: String,
        id: String,
        source: ContactSource,
    ) -> Result<(), BingleJsiError> {
        let local_source = match source {
            ContactSource::Manual => bingle_local::api::bingle_local_api::ContactSource::Manual,
            ContactSource::Received => bingle_local::api::bingle_local_api::ContactSource::Received,
        };
        let mut guard = local_api_guard(&self.local_api)?;
        guard
            .add_contact(handle, id, local_source)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn block_contact(&self, id: String) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard.block_contact(id).map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn unblock_contact(&self, id: String) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard.unblock_contact(id).map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn remove_contact(&self, id: String) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard.remove_contact(id).map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn is_blocked(&self, id: String) -> Result<bool, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        guard.is_blocked(&id).map_err(bingle_error_to_jsi)
    }

    fn set_store_and_forward(&self, send: bool, receive: bool) -> Result<(), BingleJsiError> {
        // Applies to the live local store under its lock — no re-init, so the session (keypair,
        // contacts, history, transport/relay connections) is preserved (story #242).
        let mut guard = local_api_guard(&self.local_api)?;
        guard.set_store_and_forward(send, receive);
        Ok(())
    }

    fn set_notify(&self, enabled: bool, gateway_url: Option<String>) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard.set_notify(enabled, gateway_url);
        Ok(())
    }

    fn set_global_block(&self, enabled: bool) -> Result<(), BingleJsiError> {
        // The blocklist is shared with the local store's Mailbox path, so one switch covers live and
        // Mailbox messages; its cache is kept (issue #531).
        let Some(blocklist) = self.global_blocklist.as_deref() else {
            return Err(BingleJsiError::InvalidRequest {
                reason: "the global blocklist is not available: init was called without enable_global_block".to_string(),
            });
        };
        blocklist.set_enabled(enabled);
        Ok(())
    }

    fn messaging_settings(&self) -> Result<MessagingSettings, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        Ok(MessagingSettings::from_local(
            guard.messaging_settings(),
            self.global_blocklist
                .as_deref()
                .map(GlobalBlocklist::is_enabled),
        ))
    }

    fn get_contacts(&self) -> Result<Vec<Contact>, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let contacts = guard.get_contacts().map_err(bingle_error_to_jsi)?;
        Ok(contacts
            .into_iter()
            .map(|c| Contact {
                handle: c.handle,
                id: c.id,
                fields: c.fields,
            })
            .collect())
    }

    fn get_blocked_contacts(&self) -> Result<Vec<Contact>, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let contacts = guard.get_blocked_contacts().map_err(bingle_error_to_jsi)?;
        Ok(contacts
            .into_iter()
            .map(|c| Contact {
                handle: c.handle,
                id: c.id,
                fields: c.fields,
            })
            .collect())
    }

    fn get_moderator_blocked_contacts(&self) -> Result<Vec<Contact>, BingleJsiError> {
        // The contact list is read first, so the store's lock isn't held during chain reads.
        let contacts = self.get_contacts()?;
        Ok(moderator_blocked_contacts(
            self.global_blocklist.as_deref(),
            contacts,
            |address| self.read_blocked_user(address),
        ))
    }

    fn add_message(
        &self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        cipher_suite: Option<String>,
    ) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard
            .add_message(
                sender_handle,
                recipient_handles,
                timestamp,
                text,
                cipher_suite,
            )
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn get_messages(&self) -> Result<Vec<Message>, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let messages = guard.get_messages().map_err(bingle_error_to_jsi)?;
        Ok(messages.into_iter().map(local_message_to_jsi).collect())
    }

    fn queue_message(
        &self,
        recipient_handles: Vec<String>,
        text: String,
    ) -> Result<(), BingleJsiError> {
        // Checked before the store's lock is taken, as it may read the chain (issue #539).
        for handle in &recipient_handles {
            self.refuse_moderator_blocked_recipient(handle)?;
        }
        let mut guard = local_api_guard(&self.local_api)?;
        guard
            .queue_message(recipient_handles, text)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        // Attempt the new message now rather than at the shared sender's next tick (issue #283).
        if let Ok(guard) = self.pending_sender.lock()
            && let Some(sender) = guard.as_ref()
        {
            sender.wake();
        }
        Ok(())
    }

    fn update_message_status(
        &self,
        timestamp: i64,
        progress: f32,
        failure_reason: Option<String>,
    ) -> Result<(), BingleJsiError> {
        // Kept for apps that still key messages by timestamp (deprecated, issue #209): resolve the
        // message's id, then update by id.
        let id = local_api_guard(&self.local_api)?
            .get_messages()
            .map_err(bingle_error_to_jsi)?
            .into_iter()
            .find(|m| m.timestamp == timestamp)
            .map(|m| m.id)
            .ok_or_else(|| {
                bingle_error_to_jsi(BingleError::Other(format!(
                    "Message with timestamp {timestamp} not found"
                )))
            })?;
        self.update_message_status_by_id(id, progress, failure_reason)
    }

    fn update_message_status_by_id(
        &self,
        id: String,
        progress: f32,
        failure_reason: Option<String>,
    ) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        // The app supplies only a reason string (issue #99), so no typed cause is available on
        // this direct path; the worker path carries the real kind.
        guard
            .update_message_status(&id, progress, failure_reason, None)
            .map_err(bingle_error_to_jsi)?;
        drop(guard);
        save_if_configured(&self.local_api, &self.local_file);
        Ok(())
    }

    fn network_available(&self, _force_recheck: bool) -> Result<bool, BingleJsiError> {
        // Availability *for sending* depends only on the P2P transport, not the Algorand node
        // (issue #31). Message delivery uses the STUN-discovered endpoint and DTLS relays; handle
        // lookups are served from cache. So a node outage must not mark the network unavailable for
        // messaging — that would wrongly stop queue draining while messages can still be delivered.
        // We are available when listening with a family in use (#601), the same gate the senders
        // use (issue #656).
        Ok(self.transport_gate().is_open())
    }

    fn keypair_status(&self) -> Result<KeypairStatusResponse, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let status = guard.keypair_status().map_err(bingle_error_to_jsi)?;
        Ok(keypair_status_response(status))
    }

    fn inspect_passphrase(
        &self,
        passphrase: String,
    ) -> Result<KeypairStatusResponse, BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        let status = guard
            .inspect_passphrase(passphrase)
            .map_err(bingle_error_to_jsi)?;
        Ok(keypair_status_response(status))
    }

    fn save(&self, path: String) -> Result<(), BingleJsiError> {
        let guard = local_api_guard(&self.local_api)?;
        guard.save(&path).map_err(bingle_error_to_jsi)
    }

    fn load(&self, path: String) -> Result<(), BingleJsiError> {
        let mut guard = local_api_guard(&self.local_api)?;
        guard.load(&path).map_err(bingle_error_to_jsi)
    }

    fn set_message_callback(&self, callback: Box<dyn MessageCallback>) {
        if let Ok(mut guard) = self.message_callback.lock() {
            *guard = Some(callback);
            tracing::info!("[BingleJsiApiImpl][set_message_callback] Registered message callback");
        } else {
            tracing::error!("Failed to lock message_callback");
        }
    }

    fn set_push_registration_callback(&self, callback: Box<dyn PushRegistrationCallback>) {
        if let Ok(mut guard) = self.push_registration_callback.lock() {
            *guard = Some(callback);
            tracing::info!(
                "[BingleJsiApiImpl][set_push_registration_callback] Registered push registration callback"
            );
        } else {
            tracing::error!("Failed to lock push_registration_callback");
        }
    }

    fn set_mailbox_check_callback(&self, callback: Box<dyn MailboxCheckCallback>) {
        if let Ok(mut guard) = self.mailbox_check_callback.lock() {
            *guard = Some(callback);
            tracing::info!(
                "[BingleJsiApiImpl][set_mailbox_check_callback] Registered mailbox check callback"
            );
        } else {
            tracing::error!("Failed to lock mailbox_check_callback");
        }
    }

    fn set_log_callback(&self, callback: Box<dyn LogCallback>) {
        crate::api::log_bridge::set_global_log_callback(callback);
    }

    fn set_listening_callback(&self, callback: Box<dyn ListeningCallback>) {
        if let Ok(mut guard) = self.listening_callback.lock() {
            *guard = Some(callback);
            tracing::info!(
                "[BingleJsiApiImpl][set_listening_callback] Registered listening callback"
            );
        } else {
            tracing::error!("Failed to lock listening_callback");
        }
    }

    fn start(&self) -> Result<(), BingleJsiError> {
        // Check if already started
        let already_started = {
            let guard = self
                .started
                .lock()
                .map_err(|_| BingleJsiError::InternalError {
                    reason: "Started flag lock poisoned".to_string(),
                })?;
            *guard
        };

        if already_started {
            tracing::info!(
                "[BingleJsiApiImpl][start] Engine already started, skipping engine start"
            );
            // This is expectable, do not return here
        } else {
            tracing::info!("[BingleJsiApiImpl][start] Starting engine");

            // Check keypair status is FUNDED or ACTIVE (bypass in debug mode)
            let mut bypass_status = false;
            if let Ok(opts) = self.opts.lock()
                && opts.dangerous_debug
            {
                tracing::info!("[BingleJsiApiImpl][start] Bypassing keypair status check");
                bypass_status = true;
            }

            let guard = local_api_guard(&self.local_api)?;
            let status = guard.keypair_status().map_err(bingle_error_to_jsi)?;
            tracing::info!(
                "[BingleJsiApiImpl][start] Keypair status: {:?}",
                status.status
            );
            let kp_status = parse_keypair_status(&status.status);
            if !bypass_status
                && kp_status != KeypairStatus::Funded
                && kp_status != KeypairStatus::Active
            {
                return Err(BingleJsiError::InvalidRequest {
                    reason: format!(
                        "Cannot start engine: keypair must be FUNDED or ACTIVE, but is {:?}",
                        kp_status
                    ),
                });
            }
            tracing::info!("[BingleJsiApiImpl][start] Keypair status check passed");

            // Build opts with handle and passphrase from local API
            let mut opts_clone = self
                .opts
                .lock()
                .map_err(|_| BingleJsiError::InternalError {
                    reason: "Opts lock poisoned".to_string(),
                })?
                .clone();
            if let Some(handle) = &status.handle {
                opts_clone.handle = handle.clone();
            }
            if let Ok(Some(kp)) = guard.get_keypair() {
                opts_clone.algo_passphrase = Some(kp.passphrase);
            }
            drop(guard);

            tracing::info!(
                "[BingleJsiApiImpl][start] Built opts with handle {} and passphrase from local API",
                opts_clone.handle
            );
            // Start the engine
            let api_clone = self.api.clone();
            let mut start_err = None;
            api_clone.access(|api_mut| {
                if let Err(e) = api_mut.start(&opts_clone) {
                    tracing::error!("Failed to start Bingle API: {}", e);
                    start_err = Some(bingle_error_to_jsi(e));
                }
            });

            if let Some(err) = start_err {
                tracing::info!(
                    "[BingleJsiApiImpl][start] Failed to start Bingle API: {:?}",
                    err
                );
                return Err(err);
            }

            // Mark as started
            if let Ok(mut started_guard) = self.started.lock() {
                *started_guard = true;
            }
        }
        if self.start_pending_sender() {
            tracing::info!("[BingleJsiApiImpl][start] Bingle engine started (shared sender)");
            return Ok(());
        }
        tracing::info!("[BingleJsiApiImpl][start] Bingle API started, will run processing loop");

        // Start processing thread
        let api_inner = self.api.clone();
        let local_inner = self.local_api.clone();
        let local_file_inner = self.local_file.clone();
        let gate_inner = self.transport_gate();
        let started_inner = self.started.clone();

        let processing_thread = std::thread::spawn(move || {
            Self::run_processing_loop(
                api_inner,
                local_inner,
                local_file_inner,
                gate_inner,
                started_inner,
            );
        });

        if let Ok(mut guard) = self.processing_thread.lock() {
            *guard = Some(processing_thread);
        }

        tracing::info!("[BingleJsiApiImpl][start] Bingle API has started processing loop");

        // Output INFO with version information
        if let Ok(versions) = self.get_versions() {
            tracing::info!(
                "BingleJsiApiImpl][start] Bingle JSI started. Versions: {:?}",
                versions
            );
        }

        tracing::info!("BingleJsiApiImpl][start] Bingle engine started");
        Ok(())
    }

    fn stop(&self) -> Result<(), BingleJsiError> {
        // Stop the backstop Mailbox poller first, started or not: foregrounding starts it apart from
        // the engine, and a poller left running would take messages from the Mailbox into a stopped
        // instance's state, where the app never sees them (issue #455).
        self.stop_mailbox_poller();

        // Mark as stopped
        {
            let mut guard = self
                .started
                .lock()
                .map_err(|_| BingleJsiError::InternalError {
                    reason: "Started flag lock poisoned".to_string(),
                })?;
            if !*guard {
                return Ok(()); // Already stopped
            }
            *guard = false;
        }

        // The DDB sign-off is sent by the core API's stop() below, bounded so it can't hang
        // shutdown (#279).

        // Stop the shared pending-message sender, if running (issue #283).
        let pending_sender = self.pending_sender.lock().ok().and_then(|mut g| g.take());
        if let Some(sender) = pending_sender {
            sender.stop();
        }

        // Stop the engine
        self.api.access(|api_mut| {
            api_mut.stop();
        });

        // Join the processing thread
        let mut thread_guard =
            self.processing_thread
                .lock()
                .map_err(|_| BingleJsiError::InternalError {
                    reason: "Processing thread lock poisoned".to_string(),
                })?;
        if let Some(handle) = thread_guard.take() {
            let _ = handle.join();
        }

        tracing::info!("Bingle engine stopped");
        Ok(())
    }

    fn is_started(&self) -> bool {
        self.started.lock().map(|g| *g).unwrap_or(false)
    }

    fn foregrounding(&self) {
        // Refresh the relay registration off the bridge thread: on_foreground may perform a
        // blocking Listen round-trip, so we must not block the app's AppState callback (issue #50).
        tracing::info!("[BingleJsiApiImpl] foregrounding()");
        let api = self.api.clone();
        std::thread::spawn(move || {
            api.with_engine(&mut |e| e.on_foreground());
        });
        // Start the store-and-forward backstop Mailbox poll (#215): it polls immediately (we may have
        // been offline) and then on the configured cycle until `backgrounding` stops it.
        self.start_mailbox_poller();
    }

    fn backgrounding(&self) {
        // Pause the keep-alive off the bridge thread (stopping it joins a worker) (issue #50).
        tracing::info!("[BingleJsiApiImpl] backgrounding()");
        self.stop_mailbox_poller();
        let api = self.api.clone();
        std::thread::spawn(move || {
            api.with_engine(&mut |e| e.on_background());
        });
        // Hand undelivered messages to the Mailbox before the app is suspended (issue #352).
        self.flush_pending_to_mailbox(BACKGROUND_FLUSH_TIMEOUT);
    }

    fn network_change(&self) -> Result<(), BingleJsiError> {
        // Nothing to rediscover until the engine runs: `start` discovers the NAT64 prefix and
        // resolves the STUN servers itself (issue #526).
        if !self.is_started() {
            tracing::debug!("[BingleJsiApiImpl] network_change(): engine not started, ignored");
            return Ok(());
        }
        match self.network_change_debounce.call(std::time::Instant::now()) {
            DebounceCall::Fire => {
                tracing::info!("[BingleJsiApiImpl] network_change(): rediscovering NAT64 and STUN");
                // Returns at once: the engine rediscovers and re-resolves on its own threads
                // (issue #496).
                self.api.network_change();
            }
            DebounceCall::ScheduleTrailing(delay) => {
                // A later event of the same burst, often the network the device settled on (NetInfo
                // can report "none" before "cellular"): rediscover again at the window's end, so
                // that state is picked up too.
                tracing::debug!(
                    "[BingleJsiApiImpl] network_change(): within the debounce window; again in {:?}",
                    delay
                );
                let debounce = self.network_change_debounce.clone();
                let api = self.api.clone();
                let started = self.started.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    let running = started.lock().map(|g| *g).unwrap_or(false);
                    if running && debounce.fire_trailing(std::time::Instant::now()) {
                        tracing::info!(
                            "[BingleJsiApiImpl] network_change(): rediscovering NAT64 and STUN (end of burst)"
                        );
                        api.network_change();
                    }
                });
            }
            DebounceCall::Pending => {
                tracing::debug!(
                    "[BingleJsiApiImpl] network_change(): within the debounce window; already due again"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::select_sendable_message;
    use bingle_local::api::bingle_local_api::Message;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn msg(timestamp: i64) -> Message {
        Message {
            id: format!("m{timestamp}"),
            sender_handle: "me".to_string(),
            recipient_handles: vec!["them".to_string()],
            timestamp,
            text: "hi".to_string(),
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
        }
    }

    #[test]
    fn picks_oldest_when_no_backoff() {
        let now = Instant::now();
        let retry_after = HashMap::new();
        let chosen = select_sendable_message(vec![msg(30), msg(10), msg(20)], &retry_after, now);
        assert_eq!(chosen.map(|m| m.timestamp), Some(10));
    }

    #[test]
    fn skips_backed_off_head_and_picks_next_eligible() {
        // Regression: the oldest message (ts=10) is backing off, so it must NOT starve
        // the newer, eligible message (ts=20) — that was the head-of-line block.
        let now = Instant::now();
        let mut retry_after = HashMap::new();
        retry_after.insert("m10".to_string(), now + Duration::from_secs(5)); // not yet eligible
        let chosen = select_sendable_message(vec![msg(10), msg(20)], &retry_after, now);
        assert_eq!(chosen.map(|m| m.timestamp), Some(20));
    }

    #[test]
    fn retries_backed_off_message_once_deadline_passes() {
        let now = Instant::now();
        let mut retry_after = HashMap::new();
        retry_after.insert("m10".to_string(), now - Duration::from_secs(1)); // deadline already passed
        let chosen = select_sendable_message(vec![msg(10), msg(20)], &retry_after, now);
        assert_eq!(chosen.map(|m| m.timestamp), Some(10));
    }

    #[test]
    fn returns_none_when_all_backed_off() {
        let now = Instant::now();
        let mut retry_after = HashMap::new();
        retry_after.insert("m10".to_string(), now + Duration::from_secs(5));
        retry_after.insert("m20".to_string(), now + Duration::from_secs(5));
        let chosen = select_sendable_message(vec![msg(10), msg(20)], &retry_after, now);
        assert!(chosen.is_none());
    }
}
