use std::collections::HashMap;

/// Hostname/IP and port pair.
#[derive(uniffi::Record, Debug, Clone)]
pub struct InetSocketAddress {
    pub host: String,
    pub port: u16,
}

/// Identifies where to send network traffic (direct or via relay).
#[derive(uniffi::Record, Debug, Clone)]
pub struct NetworkSourceKey {
    pub inet_socket_address: Option<InetSocketAddress>,
    pub relay_channel: Option<u16>,
    pub relay_address: Option<InetSocketAddress>,
    pub relay_id: Option<String>,
}

/// A Bingle message — plain text or typed.
#[derive(uniffi::Record, Debug, Clone)]
pub struct BingleMessage {
    pub app: Option<String>,
    pub r#type: Option<String>,
    pub tag: Option<String>,
    pub response_tag: Option<String>,
    pub text: Option<String>,
    pub data: Option<String>,
    /// The cipher suite negotiated for the DTLS session on which this message was received.
    /// Derived by the receiving client from the connection; not transmitted on the wire.
    pub cipher_suite: Option<String>,
    /// The DTLS version of that session, "DTLSv1.2" or "DTLSv1.3" (issue #773). Derived like
    /// `cipher_suite`; `None` for a message read from the Mailbox and for messages sent or
    /// returned by a request.
    #[uniffi(default = None)]
    pub protocol_version: Option<String>,
    /// The key exchange group of that session (issue #773): "X25519MLKEM768" when it was
    /// post-quantum, or a classical group such as "X25519". `None` when `protocol_version` is.
    #[uniffi(default = None)]
    pub key_exchange_group: Option<String>,
    /// The id this message is stored under in local history (issue #307), as in [`Message::id`].
    /// Set on a message read from the store-and-forward Mailbox; `None` for a live delivery and
    /// for messages sent or returned by a request.
    #[uniffi(default = None)]
    pub id: Option<String>,
    /// How a received message arrived (issue #307): `Direct` for a live delivery,
    /// `StoreAndForward` for one read from the Mailbox. `None` for messages sent or returned by a
    /// request.
    #[uniffi(default = None)]
    pub delivery_route: Option<DeliveryRoute>,
    /// Receiver's local clock (epoch milliseconds) when the message was read from the Mailbox
    /// (issue #307), as in [`Message::delivered_time`]. `None` for a live delivery.
    #[uniffi(default = None)]
    pub delivered_time: Option<i64>,
}

/// Server version information.
#[derive(uniffi::Record, Debug, Clone)]
pub struct VersionInfo {
    pub version: String,
    pub git_sha: Option<String>,
    pub build_timestamp: String,
    pub build_number: String,
}

pub type VersionsMap = HashMap<String, VersionInfo>;

/// An Algorand keypair (address + passphrase).
#[derive(uniffi::Record, Debug, Clone)]
pub struct Keypair {
    pub id: String,
    pub passphrase: String,
}

/// Result of a partial (prefix) handle lookup.
///
/// `id` is the Algorand address of the matching account; `canonical_handle` is the
/// handle exactly as written in that account's blockchain local state.
#[derive(uniffi::Record, Debug, Clone)]
pub struct HandleLookupPartialResult {
    pub id: String,
    pub canonical_handle: String,
}

/// One result of a handle search (issue #390): the account's id, its handle exactly as written in
/// its blockchain local state, and whether that handle's normalised form equals the search text's.
#[derive(uniffi::Record, Debug, Clone)]
pub struct HandleLookupMatch {
    pub id: String,
    pub canonical_handle: String,
    pub exact: bool,
}

/// A signed `POST /register` body for the notify gateway, ready to send as JSON (issue #392). The
/// field names are the gateway's; `topic` is omitted from the JSON when `None`.
#[derive(uniffi::Record, Debug, Clone)]
pub struct NotifyRegisterRequest {
    /// The envelope version the gateway checks (issue #590).
    pub v: u32,
    /// The registering account's address.
    pub iss: String,
    pub token: String,
    pub env: String,
    pub topic: Option<String>,
    pub nonce: String,
    pub exp: i64,
    pub sig: String,
}

/// How a contact was added.
#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum ContactSource {
    Manual,
    Received,
}

/// A contact entry.
#[derive(uniffi::Record, Debug, Clone)]
pub struct Contact {
    pub handle: String,
    pub id: String,
    pub fields: HashMap<String, String>,
}

/// The runtime-adjustable messaging settings — store-and-forward gates, give-up notify and the
/// moderator blocklist — returned by
/// `messagingSettings()` so a Settings screen can render live state (epic #200, story #242). Mirrors
/// `bingle_local::api::MessagingSettings`. The Sidewinder endpoint is discovered on-chain from the
/// init-time app id, so it is not represented here.
#[derive(uniffi::Record, Debug, Clone)]
pub struct MessagingSettings {
    /// Send-side gate: post a sealed message to the recipient's Mailbox on give-up.
    pub store_and_forward_send: bool,
    /// Receive-side gate: poll our own Mailbox for messages forwarded to us.
    pub store_and_forward_receive: bool,
    /// Whether the give-up notify nudge is enabled (fires only when a gateway URL is also set).
    pub notify_on_giveup: bool,
    /// The notify gateway base URL; `null` leaves the nudge dormant even when enabled.
    pub notify_gateway_url: Option<String>,
    /// Whether the moderator blocklist is switched on (issue #531); `null` when `init` built none
    /// (`enable_global_block` not set), so `setGlobalBlock` is unavailable.
    pub global_block: Option<bool>,
}

impl MessagingSettings {
    /// The local store's settings, plus the moderator blocklist's state, which the JSI owns.
    pub fn from_local(s: bingle_local::api::MessagingSettings, global_block: Option<bool>) -> Self {
        Self {
            store_and_forward_send: s.store_and_forward_send,
            store_and_forward_receive: s.store_and_forward_receive,
            notify_on_giveup: s.notify_on_giveup,
            notify_gateway_url: s.notify_gateway_url,
            global_block,
        }
    }
}

/// Typed cause of a send failure, exposed to the client (issue #99).
///
/// Mirrors `bingle_core`'s `SendFailureKind` (named `FailureKind` here to match the other FFI
/// enums, which drop the crate-internal prefix — cf. `NatType`, `KeypairStatus`). A client uses
/// this to process failures reliably — distinguishing e.g. an unknown handle from a recipient who
/// is simply offline — instead of parsing the human-readable `failure_reason` string. Whether a
/// kind is transient/retryable is derived, not stored: call [`failure_kind_is_retryable`].
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The handle is not registered, so it resolves to no account (permanent).
    HandleNotFound,
    /// Resolving the handle failed because the blockchain/node call errored (transient).
    HandleLookupFailed,
    /// The recipient has no advert record: they are not currently connected (transient).
    RecipientNotAdvertised,
    /// The recipient address is not valid (permanent).
    InvalidRecipientId,
    /// No relay was available to route the message (transient).
    NoRelayAvailable,
    /// A relay channel could not be allocated for the recipient (transient).
    RelayAllocationFailed,
    /// The recipient's endpoint resolved but the peer could not be reached (transient).
    PeerUnreachable,
    /// A recent send to the peer failed, so this one was refused locally without sending; it is
    /// tried again once the engine's send backoff ends (transient).
    SendBackoff,
    /// A request was sent but the peer or relay did not answer in time (transient).
    NoResponse,
    /// The recipient's connection record was present but unusable (permanent).
    MalformedAdvert,
    /// A peer returned an unexpected/protocol-invalid response (permanent).
    ProtocolError,
    /// The local engine or account was not ready to send (transient).
    NotReady,
    /// The cause was not captured (treated as permanent).
    Unknown,
}

impl FailureKind {
    /// Map this FFI kind back to the canonical `bingle_core` kind, so the retryable classification
    /// stays single-sourced in `SendFailureKind::is_retryable` rather than duplicated here.
    fn to_core(self) -> bingle_core::api::bingle_api::SendFailureKind {
        use bingle_core::api::bingle_api::SendFailureKind as K;
        match self {
            FailureKind::HandleNotFound => K::HandleNotFound,
            FailureKind::HandleLookupFailed => K::HandleLookupFailed,
            FailureKind::RecipientNotAdvertised => K::RecipientNotAdvertised,
            FailureKind::InvalidRecipientId => K::InvalidRecipientId,
            FailureKind::NoRelayAvailable => K::NoRelayAvailable,
            FailureKind::RelayAllocationFailed => K::RelayAllocationFailed,
            FailureKind::PeerUnreachable => K::PeerUnreachable,
            FailureKind::SendBackoff => K::SendBackoff,
            FailureKind::NoResponse => K::NoResponse,
            FailureKind::MalformedAdvert => K::MalformedAdvert,
            FailureKind::ProtocolError => K::ProtocolError,
            FailureKind::NotReady => K::NotReady,
            FailureKind::Unknown => K::Unknown,
        }
    }
}

/// Whether a message that failed with `kind` will keep being retried (transient) or is permanent.
///
/// Exposed as a helper (issue #99 review) so the retryable/permanent split is *derived* from the
/// `FailureKind` rather than stored as a duplicate field on every [`Message`]. Delegates to
/// `bingle_core`'s single source of truth so the two cannot drift.
#[uniffi::export]
pub fn failure_kind_is_retryable(kind: FailureKind) -> bool {
    kind.to_core().is_retryable()
}

/// How a stored message travelled between the two clients (issue #291). Mirrors `bingle_local`'s
/// `DeliveryRoute`.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryRoute {
    /// Over a live Bingle DTLS session between the two clients.
    Direct,
    /// Through a Sidewinder Mailbox: posted there by the sender and read by the recipient later.
    StoreAndForward,
}

/// A stored message.
#[derive(uniffi::Record, Debug, Clone)]
pub struct Message {
    /// The message's stable identifier (issue #209): pass it to `update_message_status_by_id`. A
    /// message read from a Mailbox keeps its envelope's message id; others get a fresh one.
    pub id: String,
    pub sender_handle: String,
    pub recipient_handles: Vec<String>,
    /// The time this client stored the message. Deprecated as a key (issue #209): identify a
    /// message by `id`, and order by send time as `getMessages` does.
    pub timestamp: i64,
    pub text: String,
    /// The cipher suite that protected the message in transit (issue #292): for a message received
    /// over a live session, the suite negotiated for that DTLS session; for one read from a
    /// Sidewinder Mailbox, the suite of its sealed envelope. For a message this client sent (issue
    /// #295): the suite of the session that delivered it, or the envelope's suite when it was
    /// handed to a Mailbox; `None` while it is pending or failed. Derived by each client; not
    /// transmitted on the wire.
    pub cipher_suite: Option<String>,
    /// The DTLS version of the live session the message arrived on, "DTLSv1.2" or "DTLSv1.3"
    /// (issue #773), or, for a message this client sent, of the session that delivered it (issue
    /// #295). `None` for a message read from or handed to a Mailbox, one pending or failed, and
    /// one stored before this field existed.
    #[uniffi(default = None)]
    pub protocol_version: Option<String>,
    /// The key exchange group of that session (issue #773): "X25519MLKEM768" when it was
    /// post-quantum, or a classical group such as "X25519". `None` when `protocol_version` is.
    #[uniffi(default = None)]
    pub key_exchange_group: Option<String>,
    pub progress: Option<f32>,
    /// Human-readable failure reason for display. Unchanged from before issue #99; kept so existing
    /// clients keep working.
    pub failure_reason: Option<String>,
    /// Typed failure cause (issue #99) for reliable processing. `None` while pending or delivered.
    /// Derive whether it is retryable with [`failure_kind_is_retryable`].
    pub failure_kind: Option<FailureKind>,
    /// Sender-stamped send time (epoch milliseconds), covered by `signature`: from a Sidewinder
    /// store-and-forward envelope (issue #204) or a signed live message (issue #94). `None` for a
    /// message this client sent, or from a client that predates signing.
    pub sent_time: Option<i64>,
    /// Receiver's local clock (epoch milliseconds) when the message was fetched from the Sidewinder
    /// Mailbox (issue #204). Locally stamped; not on either transport. `None` for live messages.
    pub delivered_time: Option<i64>,
    /// Base64-encoded Ed25519 sender signature, kept for later attachment to a content report
    /// (issue #94): from a store-and-forward envelope or a signed live message. `None` for a
    /// message this client sent, or from a client that predates signing.
    pub signature: Option<String>,
    /// How the message was delivered (issue #291): set once a sent message completes or a received
    /// one is stored. `None` while a send is pending, after it failed, and for a message stored by
    /// a release before the field existed. With several recipients it is `StoreAndForward` when any
    /// of them was reached through a Mailbox.
    pub delivery_route: Option<DeliveryRoute>,
}

/// Keypair funding / registration status.
#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum KeypairStatus {
    None,
    Unfunded,
    Funded,
    Active,
    /// The configured app has been superseded by a newer deployment; the client must be
    /// upgraded before it can run.
    UpgradeRequired,
}

/// Full keypair status response.
#[derive(uniffi::Record, Debug, Clone)]
pub struct KeypairStatusResponse {
    pub status: KeypairStatus,
    pub id: Option<String>,
    pub handle: Option<String>,
    pub required_algo: Option<f64>,
    /// True when `status` is a last-known value returned during a blockchain outage rather than a
    /// fresh on-chain read (issue #18 A2 / #31). The UI can surface this as "account status
    /// unavailable" instead of implying the value was just confirmed.
    pub stale: bool,
}

/// Detected IPv4 NAT type. IPv6 is reported separately in [`NatTypeV6`] and never folded in here,
/// since apps already read `Open` as IPv4 full cone (issue #498).
#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum NatType {
    Unknown,
    NoConnection,
    Symmetric,
    Restricted,
    FullCone,
}

/// IPv6 reachability, classified independently of the IPv4 [`NatType`] (issue #498).
#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum NatTypeV6 {
    /// Not yet determined.
    Unknown,
    /// No IPv6 route.
    None,
    /// An IPv6 route, but no STUN server answered over UDP.
    NoConnection,
    /// No NAT, but unsolicited inbound is dropped (a stateful firewall) or not yet shown to work:
    /// can connect out to `Open` peers, cannot be reached directly.
    OpenFirewalled,
    /// No NAT and reachable unsolicited at its own address.
    Open,
}

/// The IP families the node can be reached over now (issue #601): the family of its relay
/// registration, from the last successful exchange with the relay, plus each family it publishes
/// as open (IPv4 `FullCone`, IPv6 `Open`).
#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum IpFamilyInUse {
    /// Not reachable: not listening, or the home relay isn't answering and no family is open.
    None,
    V4,
    V6,
    Both,
}

/// NAT type response: the IPv4 state in `nat_type` (values unchanged) and the IPv6 state in
/// `nat_type_v6`. Combining them into one indicator is the app's job. `ip_family_in_use` and
/// `ipv4_via_nat64` say which family carries traffic now (issue #601).
#[derive(uniffi::Record, Debug, Clone)]
pub struct NatTypeResponse {
    pub nat_type: NatType,
    pub nat_type_v6: NatTypeV6,
    pub ip_family_in_use: IpFamilyInUse,
    /// True while IPv4 traffic to the home relay goes through NAT64.
    pub ipv4_via_nat64: bool,
}

/// Configuration for initializing the Bingle JSI API.
///
/// Each field corresponds to a command-line parameter of the bingle_webserver.
/// When generated as TypeScript, this becomes a plain object with typed properties.
#[derive(uniffi::Record, Debug, Clone)]
pub struct BingleJsiConfig {
    /// The user's unique handle (required unless `local` is set).
    pub handle: Option<String>,
    /// Algorand passphrase.
    pub passphrase: Option<String>,
    /// Become a relay node.
    pub relay: bool,
    /// Static external IP as `ip:port`.
    pub static_ip: Option<String>,
    /// Comma-separated STUN server list.
    pub stun_servers: Option<String>,
    /// File containing STUN servers.
    pub stun_servers_file: Option<String>,
    /// Algorand node configuration file path.
    pub node_file: Option<String>,
    /// Log level: trace|debug|info|warn|error.
    pub log_level: Option<String>,
    /// Algorand application id.
    pub app_id: Option<u64>,
    /// Algorand asset id.
    pub asset_id: Option<u64>,
    /// Cache expiry for handle lookups in seconds.
    pub handle_cache_expiry_secs: Option<u64>,
    /// Enable debug mode.
    pub debug: bool,
    /// Enable local API with the given state file path.
    pub local: Option<String>,
    /// Notify gateway base URL for the give-up nudge (bingle_notify #11). When set (and local mode
    /// is enabled), a message give-up POSTs a content-free `/alert` to `{url}/alert`. When null the
    /// nudge is dormant — nothing is signed or sent.
    pub notify_gateway_url: Option<String>,
    /// Override for the give-up nudge feature gate (bingle_notify #11). `null` keeps the default
    /// (enabled); `false` disables the nudge even when a gateway URL is set.
    pub notify_on_giveup: Option<bool>,
    /// APNs environment this build's device tokens belong to: `"sandbox"` (Xcode/dev builds) or
    /// `"production"` (TestFlight/App Store). Used as the `env` when the app registers its device
    /// token via `/register`. `null` defaults to `"sandbox"`.
    pub notify_env: Option<String>,
    /// Send-side store-and-forward gate (epic #200): when `true`, a give-up on direct delivery posts
    /// the sealed message to the recipient's Sidewinder Mailbox (#214). `null` defaults to `false`
    /// (off). Independent of `store_and_forward_receive`; also needs the Bingle `app_id`, from which
    /// the Mailbox node is discovered on-chain and reached over identity-pinned mutual Transport Layer
    /// Security (mTLS, story #244), to have somewhere to post.
    pub store_and_forward_send: Option<bool>,
    /// Receive-side store-and-forward gate (epic #200): when `true`, the client polls its own
    /// Sidewinder Mailbox on reconnect and on a cadence, reading messages forwarded to it (#215).
    /// `null` defaults to `false` (off). Independent of `store_and_forward_send`.
    pub store_and_forward_receive: Option<bool>,
    /// Period, in seconds, of the store-and-forward backstop poll (epic #200, #215): while the app is
    /// foregrounded, the Mailbox is drained on this cycle in case a real-time delivery was missed. The
    /// poll starts on `foregrounding()` and stops on `backgrounding()`. `null` defaults to
    /// [`DEFAULT_MAILBOX_POLL_SECS`](crate::api::bingle_jsi_api_impl::DEFAULT_MAILBOX_POLL_SECS)
    /// (2 minutes, a testing cadence); production builds set a longer period (e.g. 600).
    pub store_and_forward_poll_interval_secs: Option<u64>,
    /// Which background sender delivers pending outbound messages (issue #283). `true` uses the
    /// shared `bingle_local` pending-message sender, which sends and records outcomes without holding
    /// the local store's lock. `null` defaults to `false`: the legacy JSI processing loop, which also
    /// sends pending messages. Needs `local` to be set. **Transitional:** once the shared sender is
    /// proven in the app, this flag and the legacy loop are deprecated and then removed.
    pub send_pending_messages: Option<bool>,
    /// Where the recovery phrase is kept (issue #385): `"keychain"` (the iOS Keychain; the state
    /// file then holds only the address) or `"file"` (the state file, as before). `null` defaults to
    /// `"keychain"` on iOS and `"file"` elsewhere; `"keychain"` anywhere but iOS is refused at init.
    /// Applies only with `local` set. An existing state file's phrase moves into the Keychain on
    /// first load, device-only until the user chooses sync.
    pub key_storage: Option<String>,
    /// Seal the state file at rest (issue #459): encrypt it under a key wrapped by a secret in this
    /// device's Keychain (never synced, readable only while unlocked) and by the account's recovery
    /// phrase. An existing plain file is sealed on first load. Needs `key_storage` `"keychain"`;
    /// `true` with the file store is refused at init. `null` defaults to `false` (plain JSON, as
    /// before); a sealed file still loads either way. With it on, check `state_file_status` at
    /// start-up, call `forget_state_key` when the device locks, and offer
    /// `open_state_with_recovery_phrase` for a restored file.
    pub encrypt_state: Option<bool>,
    /// Honour the global blocklist (issue #95, App Store guideline 1.2): drop received messages, live
    /// or from the Mailbox, whose sender a moderator has blocked on-chain (the `blocked_user` bit,
    /// #490). A block is remembered for good; "not blocked" is checked again after
    /// `handle_cache_expiry_secs` (600 by default). `true` or `false` builds the blocklist switched
    /// on or off, and `setGlobalBlock` can change it later (issue #531). `null` builds none: nothing
    /// is blocked, no chain reads are made, and `setGlobalBlock` fails.
    pub enable_global_block: Option<bool>,
    /// IP address families the node's UDP socket uses (issue #494): `"auto"`, `"v4"` or `"v6"`. A
    /// developer setting, not a user one: it reproduces single-stack problems and can switch IPv6
    /// off in the field. `null` defaults to `"auto"` (dual-stack where the device has IPv6).
    pub ip_family: Option<String>,
    /// Run the IPv6 triangle test (issue #499): when the device's IPv6 STUN mapping is consistent,
    /// ask a relay that advertises IPv6 to check it can be reached unsolicited, and publish it as
    /// `endpoint6` if so. `null` defaults to `true` (#587); `false` turns the test off.
    pub ipv6_triangle_test: Option<bool>,
    /// Register with the relay over the IP family with the best connectivity (issue #601), and
    /// move the registration when the ranking changes. `ip_family` `"v4"` or `"v6"` pins the
    /// family. `null` defaults to `true` (#601); `false` turns the ranking off.
    pub best_ip_family: Option<bool>,
    /// Answer DTLS (Datagram Transport Layer Security) 1.3 with the post-quantum
    /// `X25519MLKEM768` group, as well as DTLS 1.2, when a peer connects (issue #770). `null`
    /// defaults to `false`.
    pub dtls13_accept: Option<bool>,
    /// Offer DTLS 1.3 with the `X25519MLKEM768` group when connecting to a peer, falling back to
    /// DTLS 1.2 in the same handshake when the peer doesn't accept it (issue #770). `null`
    /// defaults to `false`.
    pub dtls13_originate: Option<bool>,
}

/// What the last load of the state file found (issue #459): read with
/// [`state_file_status`](crate::api::bingle_jsi_api::BingleJsiApi::state_file_status).
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateFileStatus {
    /// No state file has been loaded or saved yet: a new install.
    NotLoaded,
    /// A plain JSON state file is in use.
    Plain,
    /// A sealed state file is open.
    Sealed,
    /// The sealed state file couldn't be opened because the device is locked, as in a prewarmed
    /// launch. Call `load` again after the device unlocks; until then it isn't saved over.
    Locked,
    /// The sealed state file doesn't open on this device, as with a file restored from a backup:
    /// ask for the recovery phrase and call `open_state_with_recovery_phrase`. Until then it isn't
    /// saved over.
    RecoveryPhraseRequired,
}

/// Which store holds the recovery phrase (issue #385).
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStorageBackend {
    /// The state file.
    File,
    /// The iOS Keychain.
    Keychain,
}

/// What the key store reports about the recovery phrase (issue #385), for the app's onboarding and
/// settings screens.
#[derive(uniffi::Record, Debug, Clone)]
pub struct KeyStorageStatus {
    /// Which store holds the phrase.
    pub backend: KeyStorageBackend,
    /// "Keep key material on this device only" is on: the phrase isn't synced to iCloud Keychain
    /// and isn't in backups. A new key is device-only until the user chooses.
    pub device_only: bool,
    /// The user hasn't chosen between iCloud Keychain sync and this device only yet. The app shows
    /// the choice (preselected to sync) and calls `set_device_only`.
    pub sync_choice_pending: bool,
    /// The user has confirmed the phrase is backed up.
    pub phrase_backed_up: bool,
    /// The app was reinstalled and a key from before is still stored: offer "Continue as @handle"
    /// and call `restore_stored_key`.
    pub reinstall_detected: bool,
    /// The address of the stored current key, if any.
    pub stored_address: Option<String>,
    /// How many times the app has been installed on this device (advisory only).
    pub install_count: u32,
    /// When the app was last installed on this device, in seconds since the Unix epoch.
    pub last_install_at: Option<u64>,
}

/// How far a store-and-forward Mailbox check has got (bingle_rust #447), reported to
/// [`MailboxCheckCallback::on_mailbox_progress`](crate::api::callback::MailboxCheckCallback::on_mailbox_progress)
/// so a host can show progress instead of a bare spinner. A check ends with
/// [`on_mailbox_checked`](crate::api::callback::MailboxCheckCallback::on_mailbox_checked) once it
/// has read the Mailbox until it was empty.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxCheckStage {
    /// Connecting to a Mailbox node: resolving it from the chain and opening mutual TLS.
    Connecting,
    /// Reading the next message. Each read is a sidechain transaction that waits to finalise.
    Reading,
    /// The node could not be reached, or failed partway; the check is retried after a delay.
    Unreachable,
}
