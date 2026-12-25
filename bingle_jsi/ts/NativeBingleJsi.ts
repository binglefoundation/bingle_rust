/**
 * TypeScript type definitions for the Bingle JSI API.
 *
 * These types mirror the uniffi Record/Enum types defined in
 * bingle_jsi/src/api/types.rs. When uniffi-bindgen generates the
 * native bindings (Swift / Kotlin), these types are the TypeScript
 * counterparts used on the React Native side.
 */

// ── Records ──────────────────────────────────────────────────────────

export interface InetSocketAddress {
  host: string;
  port: number;
}

export interface NetworkSourceKey {
  inet_socket_address: InetSocketAddress | null;
  relay_channel: number | null;
  relay_address: InetSocketAddress | null;
  relay_id: string | null;
}

export interface BingleMessage {
  app: string | null;
  type: string | null;
  tag: string | null;
  response_tag: string | null;
  text: string | null;
  data: string | null;
  /** The cipher suite negotiated for the DTLS session on which this message was received.
   * Derived by the receiving client from the connection; not transmitted on the wire. */
  cipher_suite: string | null;
  /** The DTLS version of that session, `DTLSv1.2` or `DTLSv1.3` (issue #773). Derived like
   * `cipher_suite`; absent or null for a message read from the Mailbox and for messages sent or
   * returned by a request. */
  protocol_version?: string | null;
  /** The key exchange group of that session (issue #773): `X25519MLKEM768` when it was
   * post-quantum, or a classical group such as `X25519`. Absent or null when `protocol_version`
   * is. The session runs end to end between the two accounts, through any relay. */
  key_exchange_group?: string | null;
  /** The id this message is stored under in local history (issue #307). Set on a message the
   * store-and-forward Mailbox poller read; absent or null for a live delivery and for messages
   * sent or returned by a request. */
  id?: string | null;
  /** How a received message arrived (issue #307): `Direct` for a live delivery, `StoreAndForward`
   * for one read from the Mailbox. Absent or null for messages sent or returned by a request. */
  delivery_route?: DeliveryRoute | null;
  /** Receiver's clock (epoch milliseconds) when the message was read from the Mailbox (issue
   * #307). Null for a live delivery. */
  delivered_time?: number | null;
}

export interface VersionInfo {
  version: string;
  git_sha: string | null;
  build_timestamp: string;
  build_number: string;
}

export interface Keypair {
  id: string;
  passphrase: string;
}

export interface Contact {
  handle: string;
  id: string;
  fields: Record<string, string>;
}

/**
 * Runtime-adjustable messaging settings — store-and-forward gates, give-up notify (issue #242) and
 * the moderator blocklist (issue #531). Read via `messagingSettings()` and changed on a running
 * session via `setStoreAndForward` / `setNotify` / `setGlobalBlock`, so a Settings screen can
 * toggle these privacy-sensitive options without a re-init.
 * The Sidewinder endpoint stays init-only (build/deploy config), so it is not represented here.
 */
export interface MessagingSettings {
  store_and_forward_send: boolean;
  store_and_forward_receive: boolean;
  notify_on_giveup: boolean;
  notify_gateway_url: string | null;
  /** Whether the moderator blocklist is switched on (issue #531); null when init built none
   * (enable_global_block not set), so setGlobalBlock() is unavailable. */
  global_block: boolean | null;
}

/**
 * What the key store reports about the recovery phrase (issue #385). Read via `keyStorageStatus()`
 * for the onboarding and settings screens.
 */
export interface KeyStorageStatus {
  /** Which store holds the phrase: the iOS Keychain, or the state file. */
  backend: "keychain" | "file";
  /** "Keep key material on this device only" is on: not synced to iCloud Keychain, not in backups.
   * A new key is device-only until the user chooses. */
  device_only: boolean;
  /** The user hasn't chosen between iCloud Keychain sync and this device only yet: show the choice
   * (preselected to sync) and call `setDeviceOnly`. */
  sync_choice_pending: boolean;
  /** The user has confirmed the phrase is backed up. */
  phrase_backed_up: boolean;
  /** The app was reinstalled and a key from before is still stored: offer "Continue as @handle"
   * and call `restoreStoredKey`. */
  reinstall_detected: boolean;
  /** The address of the stored current key, if any. */
  stored_address: string | null;
  /** How many times the app has been installed on this device (advisory only). */
  install_count: number;
  /** When the app was last installed on this device, in seconds since the Unix epoch. */
  last_install_at: number | null;
}

export interface HandleLookupPartialResult {
  /** Algorand address of the matching account. */
  id: string;
  /** The handle exactly as written in the account's blockchain local state. */
  canonical_handle: string;
}

/** One result of a handle search (#390). */
export interface HandleLookupMatch {
  /** Algorand address of the matching account. */
  id: string;
  /** The handle exactly as written in the account's blockchain local state. */
  canonical_handle: string;
  /** Whether the handle's normalised form equals the normalised search text. */
  exact: boolean;
}

/** A signed notify-gateway `POST /register` body (#392), ready to send as JSON. */
export interface NotifyRegisterRequest {
  /** The envelope version. */
  v: number;
  /** The registering account's address. */
  iss: string;
  /** Lowercase-hex APNs device token. */
  token: string;
  /** "sandbox" or "production". */
  env: string;
  /** The app's APNs topic (bundle ID); absent when none was given. */
  topic?: string;
  nonce: string;
  /** Absolute expiry, unix seconds. */
  exp: number;
  /** Base64 Ed25519 signature over the canonical register envelope. */
  sig: string;
}

/** Typed cause of a send failure (issue #99). Mirrors the Rust `FailureKind`; use this to process
 * failures reliably instead of parsing `failure_reason`. Whether a kind is retryable is derived via
 * the `failureKindIsRetryable` helper, not stored per message. */
export type FailureKind =
  | 'HandleNotFound'
  | 'HandleLookupFailed'
  | 'RecipientNotAdvertised'
  | 'InvalidRecipientId'
  | 'NoRelayAvailable'
  | 'RelayAllocationFailed'
  | 'PeerUnreachable'
  | 'SendBackoff'
  | 'NoResponse'
  | 'MalformedAdvert'
  | 'ProtocolError'
  | 'NotReady'
  | 'Unknown';

/** How a stored message travelled between the two clients (issue #291). Mirrors the Rust
 * `DeliveryRoute`: `Direct` is a live Bingle DTLS session, `StoreAndForward` a Sidewinder Mailbox. */
export type DeliveryRoute = 'Direct' | 'StoreAndForward';

export interface Message {
  /** Stable identifier (issue #209); pass it to `updateMessageStatusById`. A message read from a
   * Mailbox keeps its envelope's message id; others get a fresh one. */
  id: string;
  sender_handle: string;
  recipient_handles: string[];
  /** @deprecated (issue #209) The time this client stored the message. Identify a message by `id`
   * and order by send time as `getMessages` already does (`sent_time`, else `delivered_time`). */
  timestamp: number;
  text: string;
  /** The cipher suite that protected the message in transit (issue #292): for a message received
   * over a live session, the suite negotiated for that DTLS session; for one read from a Sidewinder
   * Mailbox, the suite of its sealed envelope. For a message this client sent (issue #295): the
   * suite of the session that delivered it, or the envelope's suite when it was handed to a
   * Mailbox; null while it is pending or failed. Derived by each client; not transmitted on the
   * wire. */
  cipher_suite: string | null;
  /** The DTLS version of the live session the message arrived on, `DTLSv1.2` or `DTLSv1.3`
   * (issue #773), or, for a message this client sent, of the session that delivered it (issue
   * #295). Null for a message read from or handed to a Mailbox, one pending or failed, and one
   * stored before this field existed. */
  protocol_version?: string | null;
  /** The key exchange group of that session (issue #773): `X25519MLKEM768` when it was
   * post-quantum, or a classical group such as `X25519`. Null when `protocol_version` is. The
   * session runs end to end between the two accounts, through any relay. */
  key_exchange_group?: string | null;
  /** Delivery progress (0.0 to 1.0) */
  progress: number;
  /** Human-readable reason for the last failure, if any. */
  failure_reason: string | null;
  /** Typed cause of the last failure (issue #99); null while pending or delivered. Derive whether
   * it is retryable with `failureKindIsRetryable`. */
  failure_kind: FailureKind | null;
  /** Sender-stamped send time (epoch millis), covered by `signature`: from a Sidewinder
   * store-and-forward envelope (issue #204) or a signed live message (issue #94). Null for a message
   * this client sent, or from a client that predates signing. */
  sent_time: number | null;
  /** Receiver's local clock (epoch millis) when the message was fetched from the Sidewinder Mailbox
   * (issue #204). Locally stamped, not on either transport; null for live messages. */
  delivered_time: number | null;
  /** Base64 Ed25519 sender signature, kept for later report attachment (issue #94): from a
   * store-and-forward envelope or a signed live message. Null for a message this client sent, or
   * from a client that predates signing. */
  signature: string | null;
  /** How the message was delivered (issue #291): set once a sent message completes or a received
   * one is stored. Null while a send is pending, after it failed, and for a message stored by a
   * release before the field existed. With several recipients it is `StoreAndForward` when any of
   * them was reached through a Mailbox. */
  delivery_route: DeliveryRoute | null;
}

export interface KeypairStatusResponse {
  status: KeypairStatus;
  id: string | null;
  handle: string | null;
  required_algo: number | null;
  /** True when `status` is a last-known value returned during a blockchain outage rather than a
   * fresh on-chain read (issue #18 A2 / #31). Surface as "account status unavailable". */
  stale: boolean;
}

/** The IPv4 NAT type in `nat_type` (values unchanged) and the IPv6 reachability in `nat_type_v6`,
 * classified independently (bingle_rust #498). Combining them into one indicator is the app's job.
 * `ip_family_in_use` and `ipv4_via_nat64` say which family carries traffic now (bingle_rust #601). */
export interface NatTypeResponse {
  nat_type: NatType;
  nat_type_v6: NatTypeV6;
  ip_family_in_use: IpFamilyInUse;
  /** True while IPv4 traffic to the home relay goes through NAT64. */
  ipv4_via_nat64: boolean;
}

export interface BingleJsiConfig {
  handle: string | null;
  passphrase: string | null;
  relay: boolean;
  static_ip: string | null;
  stun_servers: string | null;
  stun_servers_file: string | null;
  node_file: string | null;
  log_level: string | null;
  app_id: number | null;
  asset_id: number | null;
  handle_cache_expiry_secs: number | null;
  debug: boolean;
  local: string | null;
  /** Notify gateway base URL for the give-up nudge (bingle_notify #11). When set (with local mode),
   * a message give-up POSTs a content-free alert to `{url}/alert`; null leaves the nudge dormant. */
  notify_gateway_url: string | null;
  /** Override for the give-up nudge gate (bingle_notify #11). null keeps the default (enabled);
   * false disables the nudge even when a gateway URL is set. */
  notify_on_giveup: boolean | null;
  /** APNs environment this build's device tokens belong to: "sandbox" (Xcode/dev builds) or
   * "production" (TestFlight/App Store). Used as the `env` when registering the device token via
   * /register (bingle_notify #i). null defaults to "sandbox". */
  notify_env: string | null;
  /** Send-side store-and-forward gate (epic #200): when true, a give-up on direct delivery posts the
   * sealed message to the recipient's Sidewinder Mailbox (#214). null/omitted defaults to false (off).
   * Independent of `store_and_forward_receive`; also needs the Bingle `app_id`, from which the
   * Mailbox node is discovered on-chain and reached over identity-pinned mutual TLS (story #244).
   * Optional: a client that does not use store-and-forward need not set it. */
  store_and_forward_send?: boolean | null;
  /** Receive-side store-and-forward gate (epic #200): when true, the client polls its own Sidewinder
   * Mailbox on reconnect and on a cadence, reading messages forwarded to it (#215). null/omitted
   * defaults to false (off). Independent of `store_and_forward_send`. Optional: a client that does not
   * use store-and-forward need not set it. */
  store_and_forward_receive?: boolean | null;
  /** Period, in seconds, of the store-and-forward backstop Mailbox poll while foregrounded (epic
   * #200, #215): started on foregrounding, stopped on backgrounding. null/omitted defaults to 120
   * (2 minutes, a testing cadence); production builds set a longer period (e.g. 600). Optional. */
  store_and_forward_poll_interval_secs?: number | null;
  /** Which background sender delivers pending outbound messages (issue #283). true uses the shared
   * bingle_local pending-message sender, which sends and records outcomes without holding the local
   * store's lock. null/omitted defaults to false: the legacy processing loop, which also sends pending
   * messages. Needs `local`. Transitional: deprecated and then removed, with the legacy loop, once the
   * shared sender is proven. Optional. */
  send_pending_messages?: boolean | null;
  /** Where the recovery phrase is kept (issue #385): "keychain" (the iOS Keychain; the state file
   * then holds only the address) or "file" (the state file, as before). null/omitted defaults to
   * "keychain" on iOS and "file" elsewhere; "keychain" anywhere but iOS is refused at init. Needs
   * `local`. Optional. */
  key_storage?: "keychain" | "file" | null;
  /** Seal the state file at rest (issue #459): encrypt it under a key wrapped by a secret in this
   * device's Keychain (never synced, readable only while unlocked) and by the account's recovery
   * phrase. An existing plain file is sealed on first load. Needs key_storage "keychain"; true with
   * the file store is refused at init. null/omitted defaults to false (plain JSON); a sealed file
   * still loads either way. With it on, check stateFileStatus() at start-up, call forgetStateKey()
   * when the device locks, and offer openStateWithRecoveryPhrase() for a restored file. Optional. */
  encrypt_state?: boolean | null;
  /** Honour the global blocklist (issue #95, App Store guideline 1.2): drop received messages, live
   * or from the Mailbox, whose sender a moderator has blocked on-chain. A block is remembered for
   * good; "not blocked" is checked again after handle_cache_expiry_secs (600 by default).
   * true or false builds the blocklist switched on or off, and setGlobalBlock() can change it later
   * (issue #531). null/omitted builds none: nothing is blocked, no chain reads, and setGlobalBlock()
   * fails. Optional. */
  enable_global_block?: boolean | null;
  /** IP address families the node's UDP socket uses (issue #494): "auto", "v4" or "v6". A developer
   * setting, not a user one. null/omitted defaults to "auto" (dual-stack where the device has IPv6).
   * Optional. */
  ip_family?: string | null;
  /** Run the IPv6 triangle test (issue #499): when the device's IPv6 STUN mapping is consistent,
   * ask a relay that advertises IPv6 to check it can be reached unsolicited, and publish it as
   * endpoint6 if so. null/omitted defaults to true (#587); false turns the test off.
   * Optional. */
  ipv6_triangle_test?: boolean | null;
  /** Register with the relay over the IP family with the best connectivity (bingle_rust #601),
   * and move the registration when the ranking changes. ip_family "v4" or "v6" pins the family.
   * null/omitted defaults to true (bingle_rust #601); false turns the ranking off. Optional. */
  best_ip_family?: boolean | null;
  /** Answer DTLS (Datagram Transport Layer Security) 1.3 with the post-quantum X25519MLKEM768
   * group, as well as DTLS 1.2, when a peer connects (bingle_rust #770). null/omitted defaults to
   * false. Optional. */
  dtls13_accept?: boolean | null;
  /** Offer DTLS 1.3 with the X25519MLKEM768 group when connecting to a peer, falling back to
   * DTLS 1.2 in the same handshake when the peer doesn't accept it (bingle_rust #770).
   * null/omitted defaults to false. Optional. */
  dtls13_originate?: boolean | null;
}

/**
 * What the last load of the state file found (issue #459), from `stateFileStatus()`:
 * - "not_loaded": no state file yet, a new install;
 * - "plain": a plain JSON state file is in use;
 * - "sealed": a sealed state file is open;
 * - "locked": the sealed file couldn't open because the device is locked (a prewarmed launch);
 *   call load() again after the unlock. Don't treat the empty state as a new user;
 * - "recovery_phrase_required": the sealed file doesn't open on this device (a restored backup);
 *   ask for the recovery phrase and call openStateWithRecoveryPhrase(). Don't treat the empty state
 *   as a new user.
 * Until a "locked" or "recovery_phrase_required" file opens, it isn't saved over.
 */
export type StateFileStatus =
  | "not_loaded"
  | "plain"
  | "sealed"
  | "locked"
  | "recovery_phrase_required";

// ── Enums ────────────────────────────────────────────────────────────

export enum ContactSource {
  Manual = "Manual",
  Received = "Received",
}

export enum KeypairStatus {
  None = "None",
  Unfunded = "Unfunded",
  Funded = "Funded",
  Active = "Active",
  UpgradeRequired = "UpgradeRequired",
}

export enum NatType {
  Unknown = "Unknown",
  NoConnection = "NoConnection",
  Symmetric = "Symmetric",
  Restricted = "Restricted",
  FullCone = "FullCone",
}

/** IPv6 reachability (bingle_rust #498). Kept apart from the IPv4 `NatType`, whose `FullCone` some
 * apps already show as "Open". */
export enum NatTypeV6 {
  /** Not yet determined. */
  Unknown = "Unknown",
  /** No IPv6 route. */
  None = "None",
  /** An IPv6 route, but no STUN server answered over UDP. */
  NoConnection = "NoConnection",
  /** No NAT, but unsolicited inbound is dropped (a stateful firewall) or not yet shown to work. */
  OpenFirewalled = "OpenFirewalled",
  /** No NAT and reachable unsolicited at its own address. */
  Open = "Open",
}

/** The IP families the node can be reached over now (bingle_rust #601): the family of its relay
 * registration, from the last successful exchange with the relay, plus each family it publishes
 * as open (IPv4 `FullCone`, IPv6 `Open`). */
export enum IpFamilyInUse {
  /** Not reachable: not listening, or the home relay isn't answering and no family is open. */
  None = "None",
  V4 = "V4",
  V6 = "V6",
  Both = "Both",
}

// ── Callback interface ───────────────────────────────────────────────

export interface MessageCallback {
  onMessage(senderId: string, senderHandle: string, message: BingleMessage): void;
}

export interface LogCallback {
  onLog(timestamp: number, level: string, message: string): void;
}

export interface ListeningCallback {
  /** `natType` is the IPv4 NAT type ("Unknown" while not listening); `natTypeV6` the IPv6
   * reachability (a `NatTypeV6` value). An IPv6-only change is reported with `listening`
   * unchanged (bingle_rust #498). `ipFamilyInUse` is an `IpFamilyInUse` value, and
   * `ipv4ViaNat64` whether IPv4 goes through NAT64; a change of either is reported with
   * `listening` unchanged (bingle_rust #601). */
  onListening(
    listening: boolean,
    natType: string,
    natTypeV6: string,
    ipFamilyInUse: string,
    ipv4ViaNat64: boolean,
  ): void;
}

/** How far a store-and-forward Mailbox check has got (bingle_rust #447). */
export type MailboxCheckStage = 'connecting' | 'reading' | 'unreachable';

export interface MailboxCheckCallback {
  /** Called after each store-and-forward Mailbox check that reached the node, with the number of
   * new messages it read (0 when there were none) (issue #358). */
  onMailboxChecked(read: number): void;
  /** Called as a Mailbox check progresses: when it starts connecting to the node, before each
   * read, and when the node could not be reached, with the messages read so far and, for
   * "unreachable", the seconds until the retry (bingle_rust #447). Each message read is passed to
   * the message callback as soon as it is read. */
  onMailboxProgress(stage: MailboxCheckStage, read: number, retryInSecs: number | null): void;
}

export interface PushRegistrationCallback {
  /** Called when the host should ask iOS for an APNs device token (permission prompt + register).
   * The thin Swift bridge does the platform calls; the token comes back via registerApnsToken. */
  onRequestRegistration(): void;
}

// ── API interface ────────────────────────────────────────────────────

export interface BingleJsiApi {
  // Core messaging
  handleLookup(handle: string): string;
  handleLookupPartial(handle: string): HandleLookupPartialResult;
  handleLookupMatches(prefix: string, limit: number): HandleLookupMatch[];
  sendMessageToId(userId: string, message: BingleMessage): boolean;
  sendMessageToHandle(handle: string, message: BingleMessage): boolean;
  sendMessageToNetwork(
    networkSourceKey: NetworkSourceKey,
    userId: string,
    message: BingleMessage
  ): boolean;
  sendMessageToIdWithResponse(userId: string, message: BingleMessage): BingleMessage;
  sendMessageToHandleWithResponse(handle: string, message: BingleMessage): BingleMessage;
  sendMessageToNetworkWithResponse(
    networkSourceKey: NetworkSourceKey,
    userId: string,
    message: BingleMessage
  ): BingleMessage;
  queued(): BingleMessage[];
  version(): VersionInfo;
  getVersions(): Record<string, VersionInfo>;
  getNatType(): NatTypeResponse;

  // Local storage and contacts
  generateKeypair(): Keypair;
  importKeypair(passphrase: string): Keypair;
  // Synced key replacement (#452)
  generateKeypairReplacing(replaceSyncedKey: boolean): Keypair;
  importKeypairReplacing(passphrase: string, replaceSyncedKey: boolean): Keypair;
  /**
   * The address (`id`) and on-chain status of the account a recovery phrase belongs to, on the
   * configured network, without importing it: the stored keypair is unchanged (issue #388).
   * Rejects an invalid phrase as `importKeypair` does.
   */
  inspectPassphrase(passphrase: string): KeypairStatusResponse;
  registerKeypair(handle: string): boolean;
  buildNotifyRegisterRequest(
    token: string,
    env: string,
    topic: string | null,
  ): NotifyRegisterRequest;
  // App-store registration groups (#344)
  signRegistrationGroup(transactions: string[], signIndexes: number[], handle: string): string[];
  beginRecoveryKeypair(): Keypair;
  signRecoveryGroup(transactions: string[], signIndexes: number[], handle: string): string[];
  completeRecoveryKeypair(): Keypair;
  // Key storage (#385)
  keyStorageStatus(): KeyStorageStatus;
  setDeviceOnly(enabled: boolean): void;
  markPhraseBackedUp(): void;
  restoreStoredKey(): Keypair;
  removeKeyFromDevice(): void;
  // Account deletion (#100)
  deleteAccount(): void;
  // Sealed state file (#459)
  stateFileStatus(): StateFileStatus;
  forgetStateKey(): void;
  openStateWithRecoveryPhrase(phrase: string): Keypair;
  // Key export (#466)
  exportKeypair(): Keypair;
  // App records in the state file (#471)
  appRecord(name: string): string | null;
  setAppRecord(name: string, json: string): void;
  removeAppRecord(name: string): void;
  requestPushRegistration(): void;
  registerApnsToken(token: Uint8Array): boolean;
  apnsRegistrationFailed(reason: string): void;
  addContact(handle: string, id: string, source: ContactSource): void;
  blockContact(id: string): void;
  unblockContact(id: string): void;
  removeContact(id: string): void;
  isBlocked(id: string): boolean;
  getContacts(): Contact[];
  getBlockedContacts(): Contact[];
  /** Contacts a moderator has blocked on-chain (issue #533); empty when the global blocklist is
   * off. Hide their stored messages as for getBlockedContacts. */
  getModeratorBlockedContacts(): Contact[];
  addMessage(
    senderHandle: string,
    recipientHandles: string[],
    timestamp: number,
    text: string,
    cipher_suite: string | null
  ): void;
  /** Stored messages ordered by send time (issue #69): `sent_time` when known, else
   * `delivered_time`, else `timestamp`; equal times keep their stored order. */
  getMessages(): Message[];
  queueMessage(recipientHandles: string[], text: string): void;
  /** @deprecated (issue #209) Use `updateMessageStatusById`; messages are identified by `id`. */
  updateMessageStatus(
    timestamp: number,
    progress: number,
    failureReason: string | null
  ): void;
  /** Update the status of the message with this `id` (issue #209). */
  updateMessageStatusById(
    id: string,
    progress: number,
    failureReason: string | null
  ): void;
  keypairStatus(): KeypairStatusResponse;
  /**
   * Set the store-and-forward send/receive gates on the running session (Settings screen, issue
   * #242). Takes effect on the next send/poll without a re-init; keypair, contacts, history and
   * active connections are preserved.
   */
  setStoreAndForward(send: boolean, receive: boolean): void;
  /**
   * Set the give-up notify nudge on the running session (issue #242): `enabled` toggles it and
   * `gatewayUrl` sets the notify gateway base URL (null leaves the nudge dormant even when enabled).
   */
  setNotify(enabled: boolean, gatewayUrl: string | null): void;
  /**
   * Switch the moderator blocklist on or off on the running session (issue #531). While it is off,
   * messages from a sender a moderator blocked are kept, live and from the Mailbox, with no chain
   * reads; switching it on again reuses the cached answers. Fails (InvalidRequest) when init built
   * no blocklist (enable_global_block not set).
   */
  setGlobalBlock(enabled: boolean): void;
  /** Current effective messaging settings, for the Settings screen to render live state (#242). */
  messagingSettings(): MessagingSettings;
  /**
   * Whether the network is available for sending (issue #31). Reflects the P2P transport only:
   * true when listening with a usable route, false when not listening or NoConnection. Independent
   * of Algorand-node reachability (messages go over relays), so a node outage does not make sending
   * unavailable. forceRecheck is accepted for compatibility but not needed.
   */
  networkAvailable(forceRecheck: boolean): boolean;
  save(path: string): void;
  load(path: string): void;

  // Callbacks
  setMessageCallback(callback: MessageCallback): void;
  setLogCallback(callback: LogCallback): void;
  setListeningCallback(callback: ListeningCallback): void;
  setMailboxCheckCallback(callback: MailboxCheckCallback): void;
  setPushRegistrationCallback(callback: PushRegistrationCallback): void;

  // Events (emitted by the native bridge)
  // onMessage: { sender_id: string; sender_handle: string; message: BingleMessage }
  // onLog: { timestamp: number; level: string; message: string }
  // onListening: { listening: boolean; nat_type: string; nat_type_v6: string;
  //   ip_family_in_use: string; ipv4_via_nat64: boolean }
  // onMailboxChecked: { read: number }
  // onMailboxProgress: { stage: MailboxCheckStage; read: number; retry_in_secs?: number }

  // Engine lifecycle
  start(): void;
  stop(): void;
  isStarted(): boolean;

  // App lifecycle (call from the host app's AppState listener).
  // foregrounding refreshes the relay registration after background/idle so
  // inbound recovers immediately (issue #50); backgrounding lets the engine
  // pause battery-costly work while suspended and hands undelivered messages
  // to the Mailbox (issue #352).
  foregrounding(): void;
  backgrounding(): void;

  // Network changes (call from the host app's connectivity listener, e.g. NetInfo) (issue #526).
  /**
   * Tell the engine the device's network changed, so it rediscovers the NAT64 prefix and
   * re-resolves the STUN servers. Returns at once. The first call of a burst acts at once, and
   * further calls within about 2 seconds act once more at the end of that window; with no engine
   * running it does nothing.
   */
  networkChange(): void;
}
