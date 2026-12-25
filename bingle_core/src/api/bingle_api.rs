//! Bingle API trait definitions.
//!
//! This file defines the BingleApi trait and associated types only.
//! It does not provide a concrete implementation.

use std::net::SocketAddr;
use std::sync::Arc;

use crate::blockchain::algo_bingle::AccountsCache;
use crate::util::logging::LogMode;
use algo_ops::error::AlgoError;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::sync::Mutex;
use std::time::Duration;

/// What a DTLS (Datagram Transport Layer Security) session negotiated: its cipher suite (issue
/// #292), version and key exchange group (issue #773). Each is `None` when the session didn't
/// report it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSecurity {
    /// The OpenSSL name of the cipher suite.
    pub cipher_suite: Option<String>,
    /// "DTLSv1.2" or "DTLSv1.3".
    pub protocol_version: Option<String>,
    /// Such as "X25519MLKEM768" (post-quantum) or "X25519".
    pub key_exchange_group: Option<String>,
}

/// Typed cause of an outbound-message send failure (issue #99).
///
/// Emitted at the point in the send pipeline where the cause is actually known, so the reason is
/// reliable rather than reverse-engineered from a display string by the client. A send flows
/// `handle -> id -> endpoint -> DTLS`; each variant records where and why it stopped. Clients use
/// [`SendFailureKind::is_retryable`] to decide whether to keep a message pending for retry versus
/// mark it permanently failed, and can show cause-specific messaging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SendFailureKind {
    // --- resolution: handle -> id ---
    /// The handle is not registered on chain, so it resolves to no account (permanent).
    HandleNotFound,
    /// Resolving the handle failed because the blockchain/node call errored (transient while the
    /// node is unreachable; the handle may resolve once the node recovers).
    HandleLookupFailed,
    // --- resolution: id -> endpoint ---
    /// The recipient id has no AdvertRecord in the distributed database (DDB): the user is not
    /// currently connected/advertising (transient; they may reconnect).
    RecipientNotAdvertised,
    /// The recipient id is not a valid account address (base32 decode / length check failed)
    /// (permanent).
    InvalidRecipientId,
    // --- transport / relay ---
    /// No relay was available to route the message or to query the DDB through (transient).
    NoRelayAvailable,
    /// A relay channel could not be allocated for the recipient (relay Call failed) (transient).
    RelayAllocationFailed,
    /// The recipient's endpoint is resolved but the peer could not be reached over DTLS
    /// (connect timeout / no route — peer offline) (transient).
    PeerUnreachable,
    /// A send to the peer's endpoint failed within the engine's send backoff, so this send was
    /// refused locally and nothing was sent (transient; it is tried again once the backoff ends).
    SendBackoff,
    /// A request was sent but the peer or relay did not answer within the timeout (transient).
    NoResponse,
    // --- protocol / data ---
    /// The recipient's AdvertRecord was present but unusable (bad signature, missing host/port,
    /// or neither relayId nor endpoint) (permanent).
    MalformedAdvert,
    /// A network peer returned an unexpected/protocol-invalid response (permanent).
    ProtocolError,
    // --- engine / catch-all ---
    /// The local engine or account was not ready to send (transient).
    NotReady,
    /// The cause was not captured or does not fit another variant (treated as permanent).
    Unknown,
}

impl SendFailureKind {
    /// Whether a message that failed with this cause should stay pending and be retried, rather
    /// than being marked permanently failed. Retryable causes are transient (connectivity, the
    /// recipient not being connected yet, a slow/absent response); permanent causes reflect a
    /// stable condition (unknown handle, invalid id, malformed data) that a retry cannot fix.
    pub fn is_retryable(&self) -> bool {
        match self {
            SendFailureKind::HandleLookupFailed
            | SendFailureKind::RecipientNotAdvertised
            | SendFailureKind::NoRelayAvailable
            | SendFailureKind::RelayAllocationFailed
            | SendFailureKind::PeerUnreachable
            | SendFailureKind::SendBackoff
            | SendFailureKind::NoResponse
            | SendFailureKind::NotReady => true,
            SendFailureKind::HandleNotFound
            | SendFailureKind::InvalidRecipientId
            | SendFailureKind::MalformedAdvert
            | SendFailureKind::ProtocolError
            | SendFailureKind::Unknown => false,
        }
    }
}

/// Errors returned by the Bingle messaging and Algorand operations.
#[derive(Debug, thiserror::Error)]
pub enum BingleError {
    /// An error from the underlying Algorand blockchain layer.
    #[error("Blockchain error: {0}")]
    Algo(#[from] AlgoError),
    /// A transient error the caller may retry.
    #[error("Retryable error: {0}")]
    Retryable(String),
    /// The requested handle is already registered to another account. Typed so callers
    /// (and the app UI) can prompt for a different handle rather than treating it as a
    /// funding/other failure. The payload is the owning account address.
    #[error("Handle already in use by {0}")]
    HandleTaken(String),
    /// A send failed with a typed, reliably-classified cause (issue #99). `detail` carries the
    /// underlying human-readable message for logging/display; `kind` drives retry and UX decisions.
    #[error("Send failed ({kind:?}): {detail}")]
    Send {
        /// The classified cause, driving retry and user-experience decisions.
        kind: SendFailureKind,
        /// The underlying human-readable message, for logging and display.
        detail: String,
    },
    /// The state file is sealed and its device key can't be read now, because the device is
    /// locked (bingle_rust #459). Load again after the next unlock; until then the file is left as
    /// it is and isn't saved over.
    #[error("State file locked: {0}")]
    StateLocked(String),
    /// The state file is sealed and this device has no key that opens it, for example a file
    /// restored from a backup to a new device (bingle_rust #459). It opens with the account's
    /// recovery phrase; until then the file is left as it is and isn't saved over.
    #[error("Recovery phrase required: {0}")]
    RecoveryPhraseRequired(String),
    /// Generating or importing a key would replace a different key the user syncs through iCloud
    /// Keychain, which removes that account from every device on their Apple Account (bingle_rust
    /// #452). Carries the stored key's address. Retry with `replace_synced_key` once the user
    /// agrees.
    #[error("A different synced key is stored for {0}")]
    SyncedKeyWouldBeReplaced(String),
    /// Any other error, carrying a human-readable message.
    #[error("{0}")]
    Other(String),
}

impl From<String> for BingleError {
    fn from(s: String) -> Self {
        BingleError::Other(s)
    }
}

impl BingleError {
    /// Convert an [`anyhow::Error`] into a [`BingleError`], preserving an underlying
    /// Algorand error as [`BingleError::Algo`] and mapping anything else to [`BingleError::Other`].
    pub fn from_anyhow(e: anyhow::Error) -> Self {
        match e.downcast::<AlgoError>() {
            Ok(ae) => BingleError::Algo(ae),
            Err(e) => BingleError::Other(e.to_string()),
        }
    }
}

/// Internal-only API for engine control from message handlers and router context.
/// Not part of the public BingleApi surface. Intended for in-process coordination only.
#[doc(hidden)]
pub trait BingleApiInternal: Send + Sync {
    // Mutex message forwarding to Engine (default no-ops so existing tests/mocks need not implement)
    fn mutex_handle_request(&self, _from_id: String, _req: crate::messages::types::MutexRequest) {}
    fn mutex_handle_response(
        &self,
        _from_id: String,
        _resp: crate::messages::types::MutexResponse,
    ) {
    }
    fn mutex_handle_release(&self, _from_id: String, _rel: crate::messages::types::MutexRelease) {}
    /// Request the engine state to be set to the provided value. Implementations should
    /// delegate to the underlying Engine instance. Implementations may be best-effort
    /// and can ignore unsupported transitions.
    fn set_state(&self, _state: crate::engine::EngineState) {}
    /// Get the current engine state.
    fn get_state(&self) -> crate::engine::EngineState {
        crate::engine::EngineState::StunIdentify
    }
    /// Set the detected NAT type on the engine.
    fn set_nat_type(&self, _nat: crate::engine::NatType) {}
    /// Get the currently detected NAT type from the engine. Defaults to `Unknown` so existing
    /// mocks need not implement it.
    fn get_nat_type(&self) -> crate::engine::NatType {
        crate::engine::NatType::Unknown
    }
    /// The IPv4 public address (IP:port) from STUN or `static_ip`, if known.
    fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
        None
    }
    /// Register an endpoint IP:port via the engine's DDB client.
    fn ddb_register_ip(&self, _endpoint: SocketAddr, _am_relay: bool) -> Result<(), BingleError> {
        Ok(())
    }
    /// Register a relay association via the engine's DDB client.
    fn ddb_register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
    ) -> Result<(), BingleError> {
        Ok(())
    }
    /// Notify a relay we are shutting down so it removes our DDB entry.
    fn ddb_signoff(&self) -> Result<(), BingleError> {
        Ok(())
    }

    // Update the TURN client listener relay - called after a Listen message has been sent.
    fn update_turn_listener_relay(
        &self,
        _relay_id: String,
        _relay_addr: SocketAddr,
    ) -> Result<(), BingleError> {
        Ok(())
    }
    /// Start (or restart) the periodic keep-alive towards the relay we registered with,
    /// refreshing the NAT mapping so inbound relayed data stays deliverable.
    fn start_relay_keep_alive(&self, _relay_id: String, _relay_addr: SocketAddr) {}
    /// Stop the periodic relay keep-alive, if running.
    fn stop_relay_keep_alive(&self) {}
    /// Client-side handler invoked on ListenResponse to register allowed relay id <-> addr mapping.
    fn turn_client_handle_listen_response(&self, _relay_addr: SocketAddr, _relay_id: String) {}
    /// Lookup a previously registered address for the given id (TURN mapping).
    fn turn_lookup_addr_by_id(&self, _id: String) -> Option<SocketAddr> {
        None
    }
    /// Handle a Relay::Call by allocating or retrieving a TURN channel for the (source, dest) pair.
    /// Returns the channel number as i32 (negative on failure) to mirror TurnHandler::handle_call.
    fn turn_handle_call(
        &self,
        _source_id: String,
        _dest_id: String,
        _source: SocketAddr,
        _dest: SocketAddr,
    ) -> i32 {
        -1
    }
    /// Handle a Relay::Listen on the relay side to register id -> source address.
    fn turn_handle_listen(&self, _id: String, _source: SocketAddr) -> bool {
        false
    }
    /// Handle a RelayCalled notification at the client side to register the channel mapping.
    fn turn_handle_called(&self, _source: SocketAddr, _dest: SocketAddr, _channel: u16) {}
    /// Handle a Relay::CallResponse at the client/relay side to register the channel mapping.
    fn turn_handle_call_response(
        &self,
        _source: SocketAddr,
        _dest: SocketAddr,
        _channel: u16,
        _relay_id: String,
    ) {
    }

    /// Notify that the node's listening state changed.
    fn notify_listening(&self, _listening: bool, _nat_type: crate::engine::NatType) {}

    /// Get current relay state string for CheckResponse ("off"|"starting"|"loading"|"loaded"|"available"|"own").
    fn get_relay_state(&self) -> String;

    /// Set the relay_state on the engine. Handlers use this to transition to Loaded after sync.
    fn set_relay_state(&self, _state: crate::engine::RelayState) { /* default no-op */
    }

    /// If loading from a peer, return the target number of records expected from InitResponse.
    fn get_peer_ddb_target(&self) -> Option<usize> {
        None
    }

    /// Insert a DDB AdvertRecord into the local backend.
    fn ddb_upsert_record(&self, _record: crate::ddb::AdvertRecord) { /* default no-op */
    }

    /// Delete a DDB AdvertRecord from the local backend by id.
    fn ddb_delete_record(&self, _id: &str) { /* default no-op */
    }

    /// Remove a relay from the relay finder cache.
    fn relay_finder_remove_relay(&self, _relay_id: &str) { /* default no-op */
    }

    /// Handle a peer relay reported failed (issue #516): keep it in the relay set as suspect, or
    /// remove it when its on-chain `allow_relay` is withdrawn. Returns `false` when it was already
    /// suspect. Only a relay engine implements this.
    fn relay_mark_suspect(&self, relay_id: &str) -> bool {
        panic!("relay_mark_suspect({relay_id}) is not implemented for this BingleApiInternal");
    }

    /// Clear cached relay states in the relay finder so the pool is re-queried.
    fn relay_finder_clear_state_cache(&self) { /* default no-op */
    }

    /// Get current number of records in the DDB backend.
    fn ddb_backend_size(&self) -> usize {
        0
    }

    /// Initialize relay state: discover peers, coordinate, and sync DDB.
    fn initialize_relay(&self) {}

    /// Run a closure against the Engine bound to this API, if any (default no-op for mocks).
    ///
    /// The Engine is owned 1:1 by its `BingleApiImpl`; its own background threads re-enter the
    /// Engine through this method via the shared `Weak<dyn BingleApiBoth>` handle, so no
    /// self-referential `Weak<Engine>` is required.
    fn with_engine(&self, _f: &mut dyn FnMut(&crate::engine::Engine)) {}

    /// Test hook: if this relay has been armed to drop a Listen (see Engine::arm_listen_drops),
    /// consume one and return true so the handler ignores it. Always false in production.
    fn test_take_listen_drop(&self) -> bool {
        false
    }

    /// Returns true if this node is configured as a relay.
    fn is_relay(&self) -> bool {
        false
    }

    /// Signal that relay signon is complete.
    fn signal_signon_complete(&self) {}

    /// Reset relay signon completion signal.
    fn reset_signon_complete(&self) {}

    /// Send a message to all known relays (except ourselves and the message originator).
    fn ripple_message(
        &self,
        _message: JsonValue,
        _originator_id: String,
        _ddb_backend: &dyn crate::ddb::DdbBackend,
    ) {
    }

    fn get_signing_key(&self) -> Option<SigningKey> {
        None
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! impl_bingle_api_internal_noop {
    ($struct_name:ident) => {
        impl $crate::api::bingle_api::BingleApiInternal for $struct_name {
            fn mutex_handle_request(
                &self,
                _from_id: String,
                _req: $crate::messages::types::MutexRequest,
            ) {
            }
            fn mutex_handle_response(
                &self,
                _from_id: String,
                _resp: $crate::messages::types::MutexResponse,
            ) {
            }
            fn mutex_handle_release(
                &self,
                _from_id: String,
                _rel: $crate::messages::types::MutexRelease,
            ) {
            }
            fn set_state(&self, _state: $crate::engine::EngineState) {}
            fn get_state(&self) -> $crate::engine::EngineState {
                $crate::engine::EngineState::StunIdentify
            }
            fn set_nat_type(&self, _nat: $crate::engine::NatType) {}
            fn get_last_public_addr4(&self) -> Option<std::net::SocketAddrV4> {
                None
            }
            fn ddb_register_ip(
                &self,
                _endpoint: std::net::SocketAddr,
                _am_relay: bool,
            ) -> Result<(), $crate::api::bingle_api::BingleError> {
                Ok(())
            }
            fn ddb_register_relay(
                &self,
                _relay_id: String,
                _relay_sig: Option<String>,
            ) -> Result<(), $crate::api::bingle_api::BingleError> {
                Ok(())
            }
            fn ddb_signoff(&self) -> Result<(), $crate::api::bingle_api::BingleError> {
                Ok(())
            }
            fn update_turn_listener_relay(
                &self,
                _relay_id: String,
                _relay_addr: std::net::SocketAddr,
            ) -> Result<(), $crate::api::bingle_api::BingleError> {
                Ok(())
            }
            fn turn_client_handle_listen_response(
                &self,
                _relay_addr: std::net::SocketAddr,
                _relay_id: String,
            ) {
            }
            fn turn_lookup_addr_by_id(&self, _id: String) -> Option<std::net::SocketAddr> {
                None
            }
            fn turn_handle_call(
                &self,
                _source_id: String,
                _dest_id: String,
                _source: std::net::SocketAddr,
                _dest: std::net::SocketAddr,
            ) -> i32 {
                -1
            }
            fn turn_handle_listen(&self, _id: String, _source: std::net::SocketAddr) -> bool {
                false
            }
            fn turn_handle_called(
                &self,
                _source: std::net::SocketAddr,
                _dest: std::net::SocketAddr,
                _channel: u16,
            ) {
            }
            fn turn_handle_call_response(
                &self,
                _source: std::net::SocketAddr,
                _dest: std::net::SocketAddr,
                _channel: u16,
                _relay_id: String,
            ) {
            }
            fn notify_listening(&self, _listening: bool, _nat_type: $crate::engine::NatType) {}
            fn get_relay_state(&self) -> String {
                "off".to_string()
            }
            fn set_relay_state(&self, _state: $crate::engine::RelayState) {}
            fn get_peer_ddb_target(&self) -> Option<usize> {
                None
            }
            fn ddb_upsert_record(&self, _record: $crate::ddb::AdvertRecord) {}
            fn ddb_delete_record(&self, _id: &str) {}
            fn relay_finder_remove_relay(&self, _relay_id: &str) {}
            fn relay_mark_suspect(&self, _relay_id: &str) -> bool {
                false
            }
            fn relay_finder_clear_state_cache(&self) {}
            fn ddb_backend_size(&self) -> usize {
                0
            }
            fn initialize_relay(&self) {}
            fn is_relay(&self) -> bool {
                false
            }
            fn signal_signon_complete(&self) {}
            fn reset_signon_complete(&self) {}
            fn ripple_message(
                &self,
                _message: serde_json::Value,
                _originator_id: String,
                _ddb_backend: &dyn $crate::ddb::DdbBackend,
            ) {
            }
            fn get_signing_key(&self) -> Option<ed25519_dalek::SigningKey> {
                None
            }
        }
    };
}

/// Convenience type aliases used by the Bingle API.
/// UserId: Algorand address in base32 (RFC 4648, no padding), representing a 32‑byte public key
/// followed by a 4‑byte checksum (total 36 bytes). Examples: "P577…", "4TKG…".
pub type UserId = String; // Algorand address (base32, 36-byte decoded)
/// A user handle: the human-readable name a user registers on-chain and is addressed by.
pub type Handle = String; // User handle string

/// One result of a handle search ([`BingleApi::handle_lookup_matches`], issue #390).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleMatch {
    /// The matching account's id (Algorand address).
    pub id: UserId,
    /// The handle exactly as written in the account's blockchain local state.
    pub canonical_handle: Handle,
    /// Whether the handle's normalised form equals the normalised search text.
    pub exact: bool,
}
pub use super::network_endpoint::{NetworkEndpoint, NetworkEndpointKey};

/// Composite trait required by message handlers: implements both the public API and internal controls.
#[doc(hidden)]
pub trait BingleApiBoth: BingleApi + BingleApiInternal {}
impl<T: BingleApi + BingleApiInternal> BingleApiBoth for T {}

#[doc(hidden)]
pub type BingleApiBothType = std::sync::Weak<dyn BingleApiBoth>;

/// Reason a node gives when it refuses a request because it cannot authenticate the sender: it
/// found no handle for the sender's id on its app (the account is not opted in or has no handle
/// there, or the node could not read the chain). Carried in the generic `fail` message sent back
/// in place of a reply (issue #313).
#[doc(hidden)]
pub const REFUSAL_UNAUTHENTICATED: &str = "unauthenticated";

/// A refusal received from a peer: the peer answered one of our requests with a `fail` message
/// instead of a reply (issue #313). Recorded by the engine so diagnostics such as
/// `bingle_cli checkrelays` can report why a peer did not serve us.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRefusal {
    /// Id (Algorand address) of the peer that refused.
    pub peer_id: UserId,
    /// The reason the peer gave, e.g. [`REFUSAL_UNAUTHENTICATED`].
    pub reason: String,
}

/// Progress callback reported during send operations.
/// Parameters:
/// - percent_done: 0..=100 indicating the percentage complete
/// - message: human-readable progress message
pub type ProgressCallback = dyn Fn(u8, String) + Send + Sync + 'static;

/// Handler invoked when a plaintext message is received.
/// Parameters:
/// - sender: id of the sender
/// - sender_handle: handle of the sender
/// - message: the inbound message deserialized from JSON
pub type OnMessageHandler = dyn Fn(UserId, Handle, JsonValue) + Send + Sync + 'static;

/// Handler invoked when a peer connects.
/// Parameters:
/// - sender: id of the sender
/// - sender_handle: handle of the sender
pub type OnConnectHandler = dyn Fn(UserId, Handle) + Send + Sync + 'static;

/// What [`OnListeningHandler`] is told when the node starts or stops listening, or its
/// reachability changes while it listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningReport {
    /// True when the node is listening; false when it has stopped.
    pub listening: bool,
    /// The detected IPv4 NAT type at the time of the report.
    pub nat_type: crate::engine::NatType,
    /// The IPv6 reachability at that time, classified on its own (issue #498).
    pub nat_type_v6: crate::engine::NatTypeV6,
    /// The IP families the node can be reached over now (issue #601).
    pub ip_family_in_use: crate::engine::IpFamilyInUse,
    /// Whether this device's IPv4 traffic goes through NAT64 (issue #601), whichever family the
    /// home relay is reached over (issue #723).
    pub ipv4_via_nat64: bool,
}

/// Handler invoked when the node starts/stops listening for network messages. A change of IPv6
/// reachability or of the family in use is reported too, with the listening flag unchanged.
pub type OnListeningHandler = dyn Fn(&ListeningReport) + Send + Sync + 'static;

/// Sends a protocol message through the Bingle API, returning whether it was sent.
/// Parameters:
/// - endpoint: where to send it
/// - recipient: id of the recipient
/// - message: the message as JSON
pub type SendViaBingle =
    std::sync::Arc<dyn Fn(&NetworkEndpoint, &UserId, JsonValue) -> bool + Send + Sync + 'static>;

/// Which IP address families the node's UDP socket uses; see [`StartOptions::ip_family`].
pub use crate::dtls::network_mux_udp::IpFamily;

/// Options used to start the Bingle node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartOptions {
    /// The local user's handle (unique globally).
    pub handle: Handle,
    /// The Algorand passphrase to the user account.
    /// JSON field name: "algoPassphrase" to match Kotlin/JS naming.
    #[serde(rename = "algoPassphrase", default)]
    pub algo_passphrase: Option<String>,
    /// Optional static IP address (and port) as seen externally, e.g. "203.0.113.5:4433".
    pub static_ip: Option<SocketAddr>,
    /// True if we are to become a relay.
    pub am_relay: bool,
    /// Optional array of STUN servers (IP:port) to determine our IP address. When set, these exact
    /// addresses are used and never re-resolved (tests, localnet). Otherwise see `stun_hosts`.
    pub stun_servers: Option<Vec<SocketAddr>>,
    /// Unresolved STUN servers (`host:port`, `ipv4:port` or `[ipv6]:port`) that the engine resolves
    /// at start and again after a network change, in both address families (issue #496). Ignored
    /// when `stun_servers` is set; `None` or empty uses the built-in list
    /// ([`DEFAULT_STUN_SERVERS`](crate::util::stun_servers::DEFAULT_STUN_SERVERS)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun_hosts: Option<Vec<String>>,
    /// Optional Algorand provider configuration loaded from --node-file.
    #[serde(default)]
    pub algo_provider_config: Option<algo_ops::AlgoChainConfig>,
    /// Optional human-readable network name from the node file (e.g., mainnet, testnet).
    #[serde(default)]
    pub algo_network: Option<String>,
    /// Optional Algorand application id for the Bingle dApp (used for indexer discovery).
    #[serde(default)]
    pub app_id: Option<u64>,
    /// Optional Algorand asset id associated with the dApp (carried for completeness).
    #[serde(default)]
    pub asset_id: Option<u64>,
    /// Optional log level override (trace|debug|info|warn|error). If None, defaults to debug on debug builds and warn on release.
    #[serde(default)]
    pub log_level: Option<String>,
    /// Optional cache expiry for handle => id lookups.
    #[serde(default)]
    pub handle_cache_expiry: Option<Duration>,
    /// Optional flag to enable dangerous debug features (NULL encryption, keylogging, etc).
    #[serde(default)]
    pub dangerous_debug: bool,
    /// Optional log mode (Plain|ANSI|AWS|JS).
    #[serde(default)]
    pub log_mode: LogMode,
    /// Override the timeout used when waiting for a response from a remote node.
    /// If None, the production default (90 s) is used. Tests can set a short value (e.g. 100 ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_response_timeout: Option<Duration>,
    /// Time to live of client adverts in the distributed database (DDB) (issue #280). On a relay,
    /// a client advert not refreshed within it is dropped; on a client, the advert is refreshed every
    /// third of it. If None, `ddb::DEFAULT_ADVERT_TTL` (10 min) is used; zero disables both. A relay
    /// must not use a shorter value than its clients, or live clients lapse between refreshes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advert_ttl: Option<Duration>,
    /// IP address families the node's UDP socket uses (issue #494): `auto` (default) is dual-stack
    /// where the host has IPv6, `v4` or `v6` restricts the node to one family.
    #[serde(default)]
    pub ip_family: IpFamily,
    /// NAT64 prefix (`addr/len`, e.g. `64:ff9b::/96`) to use instead of discovering one (issue
    /// #496), for lab networks without DNS64. `None` discovers the prefix (RFC 7050).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat64_prefix: Option<String>,
    /// On a relay, refuse distributed database (DDB) adverts carrying the legacy date
    /// `1970-01-01T00:00:00Z` that clients sent before issue #434. Off by default: they are
    /// accepted, logged, and expire by receipt time only. Turn it on once the minimum supported
    /// client version dates its adverts.
    #[serde(default)]
    pub reject_legacy_advert_dates: bool,
    /// Run the IPv6 triangle test (issue #499): when the IPv6 STUN mapping is consistent, ask the
    /// registration relay, if it advertises an IPv6 endpoint, to have a corner relay reach this
    /// node unsolicited at its IPv6 address. Only a passed test makes IPv6 `Open`, and only then
    /// does a client publish that address as `endpoint6` in its advert (withdrawn when a later
    /// test fails or the mapping changes). On by default (#587); relays never run it.
    #[serde(default = "default_ipv6_triangle_test")]
    pub ipv6_triangle_test: bool,
    /// Register with the relay over the IP family with the best connectivity (issue #601): IPv4
    /// full cone or IPv6 open first, then native IPv6 behind a firewall, then IPv4 behind a cone
    /// NAT, then IPv4 behind a symmetric NAT or through NAT64, IPv6 on a tie. The registration
    /// moves when the ranking changes. `ip_family` `v4` or `v6` pins the family. On by default
    /// (#601); off, a client registers over IPv4 unless IPv4 never answers (#551). Relays and
    /// nodes with a static address never rank.
    #[serde(default = "default_best_ip_family")]
    pub best_ip_family: bool,
    /// Answer DTLS (Datagram Transport Layer Security) 1.3 with the `X25519MLKEM768` hybrid
    /// post-quantum group, as well as DTLS 1.2, when a peer connects to this node (issue #770).
    /// It changes nothing until a peer offers DTLS 1.3. Off by default; #762 turns it on.
    #[serde(default)]
    pub dtls13_accept: bool,
    /// Offer DTLS 1.3 with the `X25519MLKEM768` group, with DTLS 1.2 as the minimum, when this
    /// node connects to a peer (issue #770). A peer that doesn't accept DTLS 1.3 answers DTLS 1.2
    /// in the same handshake. Off by default; #762 turns it on once peers accept it.
    #[serde(default)]
    pub dtls13_originate: bool,
}

/// `StartOptions::ipv6_triangle_test` is on unless turned off (#587).
fn default_ipv6_triangle_test() -> bool {
    true
}

/// `StartOptions::best_ip_family` is on unless turned off (#601).
fn default_best_ip_family() -> bool {
    true
}

impl StartOptions {
    /// Create a new `StartOptions` with the given handle and all other fields set to safe defaults.
    pub fn new(handle: Handle) -> Self {
        Self {
            handle,
            algo_passphrase: None,
            static_ip: None,
            am_relay: false,
            stun_servers: None,
            stun_hosts: None,
            algo_provider_config: None,
            algo_network: None,
            app_id: None,
            asset_id: None,
            log_level: None,
            handle_cache_expiry: None,
            dangerous_debug: false,
            log_mode: LogMode::Plain,
            wait_response_timeout: None,
            advert_ttl: None,
            ip_family: IpFamily::Auto,
            nat64_prefix: None,
            reject_legacy_advert_dates: false,
            ipv6_triangle_test: default_ipv6_triangle_test(),
            best_ip_family: default_best_ip_family(),
            dtls13_accept: false,
            dtls13_originate: false,
        }
    }
}

impl std::fmt::Display for StartOptions {
    /// Human-readable form for logging. Deliberately does not leak `algo_passphrase`;
    /// only whether one is present is shown. Use this instead of the `Debug` impl when logging.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "StartOptions {{ handle: {:?}, algo_passphrase: {}, static_ip: {:?}, am_relay: {}, stun_servers: {:?}, algo_provider_config: {:?}, algo_network: {:?}, app_id: {:?}, asset_id: {:?}, log_level: {:?}, handle_cache_expiry: {:?}, dangerous_debug: {}, log_mode: {:?}, wait_response_timeout: {:?}, advert_ttl: {:?}, ip_family: {}, stun_hosts: {:?}, nat64_prefix: {:?}, reject_legacy_advert_dates: {}, ipv6_triangle_test: {}, best_ip_family: {}, dtls13_accept: {}, dtls13_originate: {} }}",
            self.handle,
            if self.algo_passphrase.is_some() {
                "<set>"
            } else {
                "None"
            },
            self.static_ip,
            self.am_relay,
            self.stun_servers,
            self.algo_provider_config,
            self.algo_network,
            self.app_id,
            self.asset_id,
            self.log_level,
            self.handle_cache_expiry,
            self.dangerous_debug,
            self.log_mode,
            self.wait_response_timeout,
            self.advert_ttl,
            self.ip_family,
            self.stun_hosts,
            self.nat64_prefix,
            self.reject_legacy_advert_dates,
            self.ipv6_triangle_test,
            self.best_ip_family,
            self.dtls13_accept,
            self.dtls13_originate,
        )
    }
}

/// The Bingle API trait surface.
/// This describes the minimal shape expected by the Bingle client per spec.
pub trait BingleApi: Send + Sync {
    /// Debug helper: print internal start options if available.
    fn debug_print_options(&self);
    /// Returns this node's id (Algorand address), if known.
    /// Implementations should derive this from the engine issuer (issuer without suffix).
    fn get_my_id(&self) -> Option<String>;
    /// Alias for get_my_id to match external nomenclature.
    fn get_user_id(&self) -> Option<String>;
    /// Returns the configured handle, if known.
    fn get_handle(&self) -> Option<String>;
    /// Returns the configured application id, if any, from StartOptions. Preferred over env vars.
    fn get_app_id(&self) -> Option<u64>;
    /// Returns the configured Algorand provider config from StartOptions, if any.
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig>;
    /// Returns the persistent accounts cache for the Algorand Indexer, if available.
    fn get_accounts_cache(&self) -> Option<Arc<Mutex<AccountsCache>>> {
        None
    }
    /// Clears the persistent accounts cache.
    fn clear_accounts_cache(&self) {}
    /// Start the node using the provided options. Implementations may spawn background tasks.
    /// Takes &self: implementations are shared via Arc/Weak and use interior mutability.
    fn start(&self, options: &StartOptions) -> Result<(), BingleError>;

    /// Stop all threads/tasks and release resources.
    fn stop(&self);

    /// indicates the network connection has changed and we need to rescan for IP address/port.
    fn network_change(&self);

    /// List all known relays (root and non-root). When include_self is false, filters out this node.
    /// Implementations should internally use RelayFinder and the configured blockchain discovery.
    fn list_all_relays(&self, include_self: bool) -> Vec<crate::relay::relay_finder::RelayInfo>;

    /// Lookup the handle in the Algorand blockchain and return the associated id.
    /// If multiple entries exist, the oldest one is returned.
    /// Returns Ok(Some(id)) if found, Ok(None) if not found, or Err on failure.
    fn handle_lookup(&self, handle: &Handle) -> Result<Option<UserId>, BingleError>;

    /// Partial (prefix) handle lookup on the Algorand blockchain.
    /// The handle is normalised by the handle matching rules and matched against the start
    /// of registered handles, so "abc" matches a registered "ab_cd". Returns the oldest
    /// matching account as Ok(Some((id, canonical_handle))), where canonical_handle is the
    /// handle exactly as written in the account's blockchain local state. Returns Ok(None)
    /// if no handle starts with the given prefix, or Err on failure.
    fn handle_lookup_partial(
        &self,
        handle: &Handle,
    ) -> Result<Option<(UserId, Handle)>, BingleError>;

    /// Handle search (issue #390): up to `limit` registered handles whose normalised form starts
    /// with the normalised `prefix`, exact normalised matches first, then the rest, each group
    /// oldest first. Returns an empty list when nothing matches, or Err on failure.
    ///
    /// The default exists only so the many test doubles of this trait needn't implement it; it
    /// panics, and every production implementation overrides it.
    fn handle_lookup_matches(
        &self,
        prefix: &Handle,
        limit: usize,
    ) -> Result<Vec<HandleMatch>, BingleError> {
        let _ = (prefix, limit);
        unimplemented!("handle_lookup_matches is not implemented by this BingleApi")
    }

    /// Reverse lookup: given a user id (Algorand address), obtain the corresponding handle if known.
    /// Implementations may consult an in-memory cache and/or blockchain local state.
    fn handle_lookup_by_id(&self, user_id: &UserId) -> Option<Handle>;

    // Outgoing message transfer methods (see BINGLE_SPEC.md - Outgoing message transfer):

    /// Send a message when we have the id and don't need a response.
    fn send_message_to_id(
        &self,
        user_id: &UserId,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError>;

    /// Send a message when we have the handle and don't need a response.
    fn send_message_to_handle(
        &self,
        handle: &Handle,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError>;

    /// What the DTLS session that carried the last message this client delivered to `user_id`
    /// negotiated (issue #295): read from the session the send went out on, as the send
    /// completed, so a later reconnect or re-route doesn't change it. `None` when nothing has been
    /// delivered to `user_id` over DTLS since this client started.
    fn sent_session_security(&self, user_id: &UserId) -> Option<SessionSecurity>;

    /// Send a message when we have the endpoint NetworkSourceKey and the id.
    fn send_message_to_network(
        &self,
        network_source_key: &NetworkEndpoint,
        user_id: &UserId,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError>;

    /// Send a message when we have the id and need a response.
    fn send_message_to_id_with_response(
        &self,
        user_id: &UserId,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<JsonValue, BingleError>;

    /// Send a message when we have the handle and need a response.
    fn send_message_to_handle_with_response(
        &self,
        handle: &Handle,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<JsonValue, BingleError>;

    /// Send a message when we have the endpoint NetworkSourceKey and the id and need a response.
    fn send_message_to_network_with_response(
        &self,
        network_source_key: &NetworkEndpoint,
        user_id: &UserId,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<JsonValue, BingleError>;

    /// Like `send_message_to_network_with_response`, but with an explicit response
    /// timeout rather than the configured/default one. Used for short-lived internal
    /// probes (e.g. relay-status health checks) that must fail fast when the peer is
    /// unreachable, so a caller on a single-threaded loop (the pending-message drain)
    /// is not wedged for the full default timeout while offline.
    ///
    /// The default implementation ignores the override and defers to the standard
    /// method; the real implementation and any forwarding wrappers honour it.
    fn send_message_to_network_with_response_timeout(
        &self,
        network_source_key: &NetworkEndpoint,
        user_id: &UserId,
        message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
        _timeout: Duration,
    ) -> Result<JsonValue, BingleError> {
        self.send_message_to_network_with_response(network_source_key, user_id, message, progress)
    }

    // Handler properties:

    /// Set or clear the onMessage callback. Pass None to clear.
    fn set_on_message(&self, handler: Option<Arc<OnMessageHandler>>);

    /// Set or clear the onConnect callback. Pass None to clear.
    fn set_on_connect(&self, handler: Option<Arc<OnConnectHandler>>);

    /// Set or clear the onListening callback. Pass None to clear.
    fn set_on_listening(&self, handler: Option<Arc<OnListeningHandler>>);
}
