use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::api::bingle_api::{
    BingleApiBoth, BingleError, NetworkEndpoint, SendViaBingle, StartOptions,
};
use crate::themes;

use crate::blockchain::algo_bingle::RelayGate;
use crate::ddb::{AdvertRecord, DdbBackend, InetSocketAddress};
use crate::distributed_mutex::DistributedMutex;
use crate::dtls::{Dtls, DtlsOpenSsl, NetworkMux, UdpNetworkMux};
use crate::messages::handlers::MessageHandler;
use crate::messages::types::{Fail, Message, RelayMessage, RelayTriangleTest1};
use crate::messages::{DefaultPrintingHandler, from_json_str};
use algo_ops::{AlgoChainConfig, AlgoOps};

mod advert_lifecycle;
/// Registering with the relay over the family with the best connectivity (issue #601).
pub mod best_family;
/// IPv6 reachability classification, beside the IPv4 `NatType` (issue #498).
pub mod direct_ipv6;
/// Publishing and withdrawing `endpoint6` in the client's advert (issue #499).
pub mod endpoint6_advert;
/// The IP families the node can be reached over, reported with the listening state (issue #601).
pub mod family_in_use;
pub mod nat_v6;
/// Registering over IPv6 when IPv4 never settles (issue #551).
pub mod register_v6;
mod relay_init_mutex;
pub mod seen_endpoints;
/// The client side of the IPv4 triangle test's tagged runs (issue #705).
pub mod triangle_v4;
/// The client side of the IPv6 triangle test (issue #499).
pub mod triangle_v6;
use crate::packet_transport::{DtlsReliablePacketTransport, PacketTransport};
use crate::relay::relay_finder::{RelayFinder, RelayFinderTrait, RelayInfo};
use crate::stun::stun_endpoint_finder::StunEndpointFinder;
use crate::stun::stun_endpoint_finder_impl::StunEndpointFinderImpl;
use crate::turn::turn_handler::TurnHandler;
use ed25519_dalek::SigningKey;
pub use family_in_use::IpFamilyInUse;
pub use nat_v6::{Ipv6Triangle, NatTypeV6};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How long to suppress sends to a peer that recently failed.
pub const SEND_FAIL_BACKOFF: Duration = Duration::from_secs(30);

/// Why `Engine::send_to_peer` didn't send (#554).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendToPeerError {
    /// The endpoint can't be sent to: an incomplete relay endpoint, or this node's own address.
    #[error("{0}")]
    Rejected(String),
    /// A send to this endpoint failed within `SEND_FAIL_BACKOFF`, so this one was refused here
    /// and nothing was sent.
    #[error("Sending is failing")]
    Backoff,
    /// The transport tried to send, and failed. The peer may still have the data: the failure may
    /// have come after it went out, as with a lost acknowledgement.
    #[error("{0}")]
    Failed(String),
    /// The transport couldn't connect, so nothing reached the peer (issue #501): the DTLS
    /// connect, handshake or certificate check failed before the first write.
    #[error("{0}")]
    NotConnected(String),
    /// This device had no route to the endpoint's address family or host (for example no IPv4
    /// route, or no network at all), so nothing went out. The device, not the peer, is the
    /// problem: the send doesn't count against the endpoint (issue #659).
    #[error("{0}")]
    NoRoute(String),
}
/// If relay registration is still pending (TrianglePing or NATRestricted) this long after the
/// last attempt, a subsequent STUN-consistent event re-drives it (re-sends TriangleTest1, which
/// leads to a fresh Listen). This lets a lost triangle/Listen packet self-heal instead of
/// stranding the node — the registration path is otherwise one-shot with no retry.
pub const REGISTER_WATCHDOG: Duration = Duration::from_secs(30);

/// Minimum spacing between relay-registration refreshes triggered by the reconnect signals
/// (app foreground, DTLS rebuild, keep-alive failure — issue #50). Overlapping signals arriving
/// close together (e.g. a foreground event that is immediately followed by a send-driven DTLS
/// rebuild) collapse to a single re-registration rather than issuing redundant Listens.
pub const REREGISTER_DEBOUNCE: Duration = Duration::from_secs(5);

/// How often the STUN finder polls while it searches (state None or Single), in milliseconds.
pub const STUN_SEARCH_MS: u64 = 2_000;

/// How often the STUN finder re-polls once settled, in milliseconds. A STUN server list missing a
/// family is looked up again at the same interval (issue #625).
pub const STUN_REPOLL_MS: u64 = 60_000;

/// How long after a network change NAT64 is discovered again, to correct a discovery made before
/// the new network settled (issue #626).
pub const NAT64_RECHECK_DELAY: Duration = Duration::from_secs(10);

/// Number of consecutive STUN-consistent polls a *new public IP* must persist for before the
/// engine treats it as a genuine network change and tears down (forgets peers, drops listening,
/// stops the relay keep-alive). Debounces a single-poll IP flap. Port-only changes on a stable IP
/// are never a reset regardless of this count — they are benign symmetric-NAT port remaps. See
/// issue #40.
pub const PENDING_IP_CHANGE_POLLS: u32 = 3;

/// How long a new public IPv4 address must go unchanged, with no other IPv4 STUN report, before
/// the engine confirms it without waiting for more polls (issue #721). The STUN finder reports
/// only a change of state or endpoint, so a stable new address is reported once: counting
/// reports alone never reached [`PENDING_IP_CHANGE_POLLS`] behind a NAT that keeps its port, and
/// a device that moved networks kept its old classification until a restart. No report in this
/// time means the finder's repolls still map to that address.
pub const PENDING_IP_CONFIRM_DELAY: Duration = Duration::from_secs(20);

/// How a newly observed STUN public address relates to the one the engine is committed to.
/// Drives whether we tear down and whether we commit the new address. See issue #40.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublicAddrChange {
    /// No meaningful change (first address, or identical to the committed one).
    Unchanged,
    /// Same IP, different port — a benign symmetric-NAT port remap. Commit the new port, no reset.
    PortOnly,
    /// A new IP that has not yet persisted for `PENDING_IP_CHANGE_POLLS` polls. Do NOT commit it
    /// (keep the old address so the debounce can accumulate) and do NOT reset.
    PendingIpDebounce,
    /// A confirmed change (address lost, or a new IP seen for enough polls). Commit and reset.
    Reset,
}

// Helper: count peer states (excluding self) from finder caches
fn count_peer_states(finder: &dyn RelayFinderTrait, my_id: &str) -> (usize, usize) {
    let peers = finder.list_root_relays(my_id, false);
    let mut available = 0usize;
    let mut starting = 0usize;
    for r in peers {
        if let Some(st) = r.state {
            match st {
                RelayState::Unknown => {}
                RelayState::Available => available += 1,
                RelayState::Starting => starting += 1,
                RelayState::Loading => {}
                RelayState::Loaded => {}
                RelayState::Off => {}
                RelayState::Own => {}
            }
        }
    }
    (available, starting)
}

#[derive(Debug, Default)]
pub struct ResponseWait {
    pub responded: bool,
    pub response: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EngineState {
    StunIdentify = 0,
    TrianglePing = 1,
    EndpointAvailable = 2,
    Registered = 3,
    NATRestricted = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NatType {
    Unknown = 0,
    NoConnection = 1,
    Symmetric = 2,
    Restricted = 3,
    FullCone = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum RelayState {
    Unknown = 0,
    Off = 1,
    Starting = 2,
    Loading = 3,
    Loaded = 4,
    Available = 5,
    Own = 6,
}

pub trait BingleAccess<T: ?Sized> {
    fn access<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R;
}

impl<T: ?Sized> BingleAccess<T> for Arc<T> {
    fn access<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        f(self.as_ref())
    }
}

impl<T: ?Sized> BingleAccess<T> for std::sync::Weak<T> {
    fn access<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&T) -> R,
    {
        let arc = self.upgrade().unwrap_or_else(|| {
            tracing::error!("Bingle item dropped (Weak upgrade failed)");
            panic!("Bingle item dropped (Weak upgrade failed)");
        });
        f(arc.as_ref())
    }
}

/// Test-only escape hatch. Gated behind the `test-hooks` feature so it is physically absent from
/// production builds (any stray call is then a compile error). The feature is enabled for
/// bingle_core's own test/example/bench targets via a self dev-dependency in Cargo.toml; a normal
/// `cargo build [--release]` leaves it off.
#[cfg(feature = "test-hooks")]
pub trait BingleAccessUnsafeForTests<T: ?Sized> {
    /// Test-only escape hatch: get a mutable reference out of an `Arc`/`Weak` without locking.
    ///
    /// # Safety
    /// This is intentionally unsafe-ish: it can create mutable aliasing if other strong/weak
    /// references are used concurrently. Use only in single-threaded tests where you control
    /// all references.
    fn access_unsafe_for_tests<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R;
}

#[cfg(feature = "test-hooks")]
impl<T: ?Sized> BingleAccessUnsafeForTests<T> for Arc<T> {
    fn access_unsafe_for_tests<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        // We can't use Arc::get_mut as it requires &self.
        // But this is access_unsafe_for_tests, so we just use the pointer.
        unsafe {
            let ptr = Arc::as_ptr(self) as *mut T;
            f(&mut *ptr)
        }
    }
}

#[cfg(feature = "test-hooks")]
impl<T: ?Sized> BingleAccessUnsafeForTests<T> for std::sync::Weak<T> {
    fn access_unsafe_for_tests<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        let arc = self.upgrade().unwrap_or_else(|| {
            tracing::error!("Bingle item dropped (Weak upgrade failed)");
            panic!("Bingle item dropped (Weak upgrade failed)");
        });

        unsafe {
            let ptr = Arc::as_ptr(&arc) as *mut T;
            f(&mut *ptr)
        }
    }
}

/// Responses awaited by request tag, each paired with the condvar its waiter blocks on.
pub type PendingResponses = Arc<Mutex<HashMap<Uuid, Arc<(Mutex<ResponseWait>, Condvar)>>>>;

/// The background STUN endpoint finder, shared with the threads that drive it.
type SharedStunFinder = Arc<Mutex<Box<dyn StunEndpointFinder + Send + Sync>>>;

/// A wait for TriangleTest3: the flag and condvar its waiter blocks on, and when it started.
type TriangleWait = (Arc<(Mutex<bool>, Condvar)>, Instant);

/// Minimal Engine implementation that wires UDP mux + DTLS and routes inbound JSON messages.
pub struct Engine {
    // Distributed mutex used to coordinate relay initialization across peer relays
    relay_init_mutex: Mutex<Option<Arc<crate::distributed_mutex::ModifiedLamportDistributedMutex>>>,
    // Interior-mutable (RwLock): read-heavy, reassigned once at start(); the owning API shares
    // this Engine via Arc, so every method is &self. Never locked across I/O.
    options: RwLock<StartOptions>,
    mux: Mutex<Option<Arc<UdpNetworkMux>>>, // concrete to access start/stop helpers
    // Packet transport layer (step 1: pass-through) that owns DTLS.
    packet_transport: DtlsReliablePacketTransport,
    // Early-lifecycle engine state (StunIdentify/TrianglePing). Held as an atomic so it can be
    // read on the packet path while background threads (relay init, STUN follow-ups) update it
    // without tearing. See state()/state_field(). Later states are derived from the
    // endpoint_ready/registered/nat_restricted atomics.
    state: std::sync::atomic::AtomicU8,
    // Relay role state. Atomic for the same cross-thread reason as `state`.
    relay_state: std::sync::atomic::AtomicU8,
    // The IPv4 public address, from IPv4 STUN or a relay's --static-ip. IPv4 by type: the IPv6
    // address is last_public_addr6 (#498), and a relay's IPv6 static endpoint is --static-ip6.
    last_public_addr4_shared: Arc<Mutex<Option<SocketAddrV4>>>,
    // Debounce state for a candidate public-IP change: (new IP, consecutive polls seen).
    // A new IP must persist for PENDING_IP_CHANGE_POLLS polls before we tear down. Cleared
    // whenever a poll matches the committed IP (flap resolved) or a port-only change arrives.
    // See stun_consistent_process / issue #40.
    pending_ip_change: Mutex<Option<(Ipv4Addr, u32)>>,
    // Counts IPv4 STUN reports, so a scheduled confirmation of a pending IP change can tell
    // whether another report came first (issue #721).
    ipv4_report_generation: std::sync::atomic::AtomicU64,
    // How long a pending IP change waits for confirmation (PENDING_IP_CONFIRM_DELAY; tests).
    pending_ip_confirm_delay: Mutex<Duration>,
    stun: Mutex<Option<SharedStunFinder>>, // background STUN
    relay_finder: Mutex<Option<Arc<RelayFinder>>>, // used to locate peer relay
    // Relays that recently could not be reached, skipped by relay selection for a cooldown.
    // Shared by every relay finder this engine creates, which are often short-lived (#122).
    relay_probe_failures: Arc<crate::relay::relay_probe_failures::RelayProbeFailures>,
    // On a relay: peer relays reported failed and not heard from since, re-checked with backoff
    // (#516). Shared with the DTLS handler closure, which clears a relay when it hears from it.
    relay_suspects: Arc<crate::relay::relay_suspects::RelaySuspects>,
    // On a relay: the loop that re-checks suspect relays (#516).
    relay_suspect_checker: Mutex<Option<crate::util::periodic_task::PeriodicTask>>,
    relay_suspect_check_interval: Mutex<std::time::Duration>,
    // The STUN finder's search and re-poll intervals in milliseconds; tests shorten them.
    stun_intervals: Mutex<(u64, u64)>,
    // While the STUN server list has no servers in one address family, looks the names up again
    // once per re-poll interval and adds that family's servers when they resolve (issue #625).
    stun_reresolver: Mutex<Option<crate::util::periodic_task::PeriodicTask>>,
    // Counts network changes, so a delayed NAT64 re-check runs only if no newer change came.
    network_generation: std::sync::atomic::AtomicU64,
    // How long after a network change NAT64 is discovered again (issue #626); tests shorten it.
    nat64_recheck_delay: Mutex<Duration>,
    // Test routes applied to the UDP mux as soon as `start` binds it (see `test_set_no_route`).
    test_no_route: Mutex<Option<crate::dtls::network_mux_udp::NoRouteForTests>>,
    // The relay we most recently registered with. Retained so that, if our public endpoint
    // changes (e.g. a NAT port remap), we can re-register with the same relay on the new
    // mapping without a full re-discovery.
    last_registered_relay: Mutex<Option<RelayInfo>>,
    // Timestamp of the most recent relay-registration refresh (issue #50). Consulted to debounce
    // the reconnect triggers (foreground / DTLS rebuild / keep-alive failure) so overlapping
    // signals don't stack redundant re-registrations.
    last_reregister_at: Mutex<Option<Instant>>,
    triangle_wait: Mutex<Option<TriangleWait>>, // wait for TriangleTest3
    // Timestamp of the most recent relay-registration attempt (entering TrianglePing). Consulted
    // by the registration watchdog to re-drive a stuck attempt. See REGISTER_WATCHDOG.
    register_attempt_at: Mutex<Option<Instant>>,
    // Callback to send messages via the Bingle protocol (API surface) instead of direct DTLS
    send_via_bingle: Mutex<Option<SendViaBingle>>,
    // Unified BingleApi handle bound to this engine instance (non-optional). Set once in new();
    // immutable thereafter.
    bingle_api: crate::api::bingle_api::BingleApiBothType,
    // Async readiness flag: once set, engine_state_for_tests should report EndpointAvailable
    endpoint_ready: std::sync::atomic::AtomicBool,
    // Flag indicating NAT restricted state when endpoint is not yet available
    nat_restricted: std::sync::atomic::AtomicBool,
    // Flag indicating we have registered our endpoint in the DDB
    registered: std::sync::atomic::AtomicBool,
    // Current NAT type classification (IPv4)
    nat_type: std::sync::atomic::AtomicU8,
    // IPv6 reachability, classified on its own (issue #498); a NatTypeV6 as u8.
    nat_type_v6: std::sync::atomic::AtomicU8,
    // The address family this node reaches relays over (issue #551).
    relay_family: Mutex<crate::stun::AddrFamily>,
    // The IPv6 public address, kept apart from last_public_addr4_shared so a change of family is
    // never read as a NAT rebind (issue #498).
    last_public_addr6: Mutex<Option<SocketAddr>>,
    // The latest IPv6 STUN state and endpoint, kept to reclassify when the triangle result or the
    // host's addresses change.
    stun_v6: Mutex<(crate::stun::StunState, Option<SocketAddr>)>,
    // Set when the finder reports IPv6 None, which it does only when a search round closes with
    // no IPv6 answer: IPv6 is then settled as NoConnection, not still Unknown (issue #676).
    // Cleared by any other IPv6 state, and on stop.
    ipv6_round_unanswered: std::sync::atomic::AtomicBool,
    // Set when an exchange with the home relay over IPv6 failed because the device has no route
    // to it (issue #720): IPv6 is then NoConnection at once, not when its STUN check gives up.
    // Cleared when the home relay answers over IPv6, when an IPv6 STUN server answers, and on stop.
    ipv6_no_route: std::sync::atomic::AtomicBool,
    // The latest IPv4 STUN state; None until an IPv4 server answers (issue #551).
    stun_v4_state: Mutex<crate::stun::StunState>,
    // Set while a check for registering over IPv6 is scheduled, so only one runs (issue #551).
    ipv6_register_pending: std::sync::atomic::AtomicBool,
    // How long IPv4 has to answer after IPv6 before registering over IPv6 (shortened in tests).
    ipv4_settle_grace: Mutex<Duration>,
    // IPv6 triangle test outcome (#499) for last_public_addr6; reset when that address changes.
    ipv6_triangle: Mutex<Ipv6Triangle>,
    // The IPv6 triangle test run for last_public_addr6 (#499), if one was sent; forgotten when
    // that address changes.
    ipv6_triangle_run: Mutex<Option<triangle_v6::Ipv6TriangleRun>>,
    // The IPv6 mapped address and reason last logged for not sending its triangle test, so each
    // is logged once (issue #721).
    ipv6_triangle_skip_logged: Mutex<Option<(SocketAddr, String)>>,
    // The IPv4 triangle test run in flight (#705), whose tag a test 3 must carry; forgotten when
    // the public IPv4 address changes.
    ipv4_triangle_run: Mutex<Option<triangle_v4::Ipv4TriangleRun>>,
    // The relay the IPv4 triangle test was last sent to. A full-cone client never registers with a
    // relay, so the IPv6 triangle test falls back to this one (#499).
    triangle_relay: Mutex<Option<RelayInfo>>,
    // The host's own IPv6 addresses (injectable for tests).
    local_addrs: Mutex<Arc<dyn crate::util::local_addrs::LocalAddrSource>>,
    // The listening flag last reported to the app, so an IPv6-only change can be re-reported.
    listening: std::sync::atomic::AtomicBool,
    // The family of the last successful relay exchange, and what was last reported (issue #601).
    family_in_use_state: family_in_use::FamilyInUseState,
    // Re-ranking the families for the relay registration (issue #601).
    best_family_state: best_family::BestFamilyState,
    // Per-connection state tracked at the Engine level (keyed by NetworkEndpointKey)
    connections: Arc<Mutex<HashMap<crate::api::bingle_api::NetworkEndpointKey, ConnectionEntry>>>,
    // Pending responses map and issuer state moved from BingleApiImpl
    pending_responses: PendingResponses,
    // Set once at start(); OnceLock keeps issuer() able to return a borrowed &str.
    issuer: std::sync::OnceLock<Arc<String>>,
    // In-memory DDB backend used by relay nodes (and for tests)
    ddb_backend: Arc<Mutex<crate::ddb::InMemoryDdbBackend>>,
    // Per-API router instance bound to this engine
    router: Mutex<Arc<crate::messages::router::Router>>,
    // DDB client bound to the API instance (always present; may be a NullDdbClient)
    ddb_client: Mutex<Arc<dyn crate::ddb::DdbClient>>,
    // TURN handlers (split): client and relay variants
    turn_handler_client:
        Mutex<Option<Arc<crate::turn::turn_client_handler_impl::TurnClientHandlerImpl>>>,
    turn_handler_relay:
        Mutex<Option<Arc<crate::turn::turn_relay_handler_impl::TurnRelayHandlerImpl>>>,
    // Application-level callback for listening state changes (set by API)
    on_listening_cb: Arc<Mutex<Option<Arc<crate::api::bingle_api::OnListeningHandler>>>>,
    // When loading DDB from a peer, store the reported record count
    peer_ddb_records: Mutex<Option<usize>>,
    // Signon completion signal
    signon_complete: Arc<(Mutex<bool>, Condvar)>,
    // Endpoints we have sent to (or tried to: recorded before the send, #347), each with when we
    // last did; entries expire after the list's expiry (#644). Not cleared by network_change().
    seen_endpoints: Arc<Mutex<seen_endpoints::SeenEndpoints>>,
    // Tracks success/failure of the most recent send to each known endpoint
    endpoint_status:
        Arc<Mutex<HashMap<crate::api::bingle_api::NetworkEndpointKey, EndpointStatus>>>,
    // Whether a direct IPv6 connection to each peer, by id, worked on this network (issue #501).
    // Cleared by network_change().
    direct_ipv6_paths: Mutex<HashMap<String, bool>>,
    // The deadline for a speculative direct IPv6 connection (issue #501).
    direct_ipv6_deadline: Mutex<std::time::Duration>,
    // Whether a loopback `endpoint6` may be published and connected to (issues #501, #611). Off
    // except in the loopback test topologies.
    allow_loopback_endpoint6: std::sync::atomic::AtomicBool,
    // Set once at start() via set_span(); read (cloned) on many paths.
    span: Mutex<tracing::Span>,
    // Optional custom message handler for tests: replaces DefaultPrintingHandler when set
    custom_message_handler: Mutex<Option<Arc<dyn MessageHandler + Send + Sync>>>,
    // Test-only: number of incoming relay Listen requests to drop (ignore) before responding, used
    // to deterministically force the client-side Listen retry. Always 0 in production.
    test_listen_drops: std::sync::atomic::AtomicUsize,
    // Periodic keep-alive towards our registered relay, refreshing the NAT mapping
    // (Mutex so it can be started/stopped through &self from the API wrappers)
    relay_keep_alive: Mutex<Option<crate::relay::relay_keep_alive::RelayKeepAliveSender>>,
    relay_keep_alive_interval: Mutex<std::time::Duration>,
    // The keep-alive interval when a NAT or firewall on the path to the relay forgets idle flows
    // (issues #601, #658).
    relay_keep_alive_stateful_interval: Mutex<std::time::Duration>,
    // Refusals received from peers that could not authenticate us, latest per peer (issue #313).
    // Shared with the DTLS handler closure, which records them as they arrive.
    peer_refusals: Arc<Mutex<Vec<crate::api::bingle_api::PeerRefusal>>>,
    // Whether a sender is a relay, for the relay-only message-origin check in the DTLS handler.
    // Shared with the handler closure; caches the on-chain allow_relay answer per sender.
    relay_origin: Arc<crate::relay::relay_origin::RelayOriginCache>,
    // NAT64 translation shared with the UDP mux (issue #496): the network's NAT64 prefixes and
    // whether it has an IPv4 route. Rediscovered at start and on a network change.
    nat64: Arc<crate::util::nat64::Nat64>,
    // Resolves the STUN server names at start and on a network change (issue #496). The system
    // resolver outside tests.
    stun_resolver: Arc<dyn crate::util::stun_servers::StunResolver>,
    // On a relay: the loop that evicts relays whose on-chain allow_relay was withdrawn (#120).
    relay_permission_refresher:
        Mutex<Option<crate::relay::relay_permission_refresh::RelayPermissionRefresher>>,
    relay_permission_refresh_interval: Mutex<std::time::Duration>,
    // Time to live of client adverts (issue #280); None when expiry and refresh are disabled.
    advert_ttl: Option<std::time::Duration>,
    // The advert registration this node last made, repeated by advert_refresher (#280).
    advert_registration: Mutex<Option<crate::ddb::AdvertRegistration>>,
    // The endpoint6 this node's advert carries (#499), shared by the threads that sign adverts.
    endpoint6_advert: Arc<endpoint6_advert::Endpoint6Advert>,
    // Dates every advert this node signs, shared with its DDB client, so they strictly increase
    // even if the clock steps back (#583).
    advert_dates: Arc<crate::ddb::AdvertDateSource>,
    // Background endpoint6 re-publishes still running (#499), joined by tests.
    endpoint6_publishers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    // On a client: re-registers the advert every third of advert_ttl so relays keep it (#280).
    advert_refresher: Mutex<Option<crate::util::periodic_task::PeriodicTask>>,
    // On a relay: deletes client adverts older than advert_ttl (#280).
    advert_sweeper: Mutex<Option<crate::util::periodic_task::PeriodicTask>>,
}

impl Engine {
    pub fn relay_state_str(&self) -> String {
        match self.relay_state() {
            RelayState::Unknown => "unknown".to_string(),
            RelayState::Off => "off".to_string(),
            RelayState::Starting => "starting".to_string(),
            RelayState::Loading => "loading".to_string(),
            RelayState::Loaded => "loaded".to_string(),
            RelayState::Available => "available".to_string(),
            RelayState::Own => "own".to_string(),
        }
    }

    fn relay_state_to_str_static(st: RelayState) -> &'static str {
        match st {
            RelayState::Unknown => "unknown",
            RelayState::Off => "off",
            RelayState::Starting => "starting",
            RelayState::Loading => "loading",
            RelayState::Loaded => "loaded",
            RelayState::Available => "available",
            RelayState::Own => "own",
        }
    }

    pub(crate) fn set_relay_state(&self, new_state: RelayState, reason: &str) {
        let span = self.span();
        let _guard = span.enter();
        let prev = self.relay_state();
        let prev_str = Self::relay_state_to_str_static(prev);
        let new_str = Self::relay_state_to_str_static(new_state);
        if prev != new_state {
            info_theme!(
                themes::ENGINE,
                "[Engine] relay_state change: {} -> {} reason={}",
                prev_str,
                new_str,
                reason
            );
        } else {
            info_theme!(
                themes::ENGINE,
                "[Engine] relay_state set to {} again reason={}",
                new_str,
                reason
            );
        }
        use std::sync::atomic::Ordering;
        self.relay_state.store(new_state as u8, Ordering::SeqCst);
    }

    /// The configured `static_ip`, which must be IPv4: a relay's IPv6 static endpoint is
    /// `static_ip6`. An IPv6 `static_ip` is refused with an error and treated as none.
    fn static_ip4(options: &StartOptions) -> Option<SocketAddrV4> {
        let addr = options.static_ip?;
        let v4 = crate::util::ip_addr::ipv4_socket_addr(addr);
        if v4.is_none() {
            tracing::error!(
                "[Engine] static_ip {} is IPv6; it must be IPv4 (give an IPv6 static endpoint as static_ip6)",
                addr
            );
        }
        v4
    }

    pub fn set_last_public_addr4(&self, addr: Option<SocketAddrV4>) {
        info_theme!(themes::ENGINE, "[Engine] set_last_public_addr4: {:?}", addr);
        if let Ok(mut g) = self.last_public_addr4_shared.lock() {
            *g = addr;
        } else {
            tracing::error!("[Engine] last_public_addr4_shared lock poisoned; dropping update");
        }
        // The DTLS layer breaks simultaneous-connect ties on this address (issue #288).
        self.packet_transport
            .dtls()
            .set_public_endpoint(crate::stun::AddrFamily::V4, addr.map(SocketAddr::V4));
    }

    /// Return the appropriate TURN handler for current role (client vs relay)
    pub fn get_approp_turn_handler(&self) -> Arc<dyn TurnHandler + Send + Sync> {
        if self.opts().am_relay {
            self.turn_handler_relay
                .lock()
                .unwrap()
                .clone()
                .expect("Relay must have turn_handler_relay")
        } else {
            self.turn_handler_client
                .lock()
                .unwrap()
                .clone()
                .expect("Non-relay must have turn_handler_client")
        }
    }

    /// Upsert a list of root relays into the in-memory DDB backend (as am_relay=true records).
    fn upsert_roots_into_backend(&self, roots: &[RelayInfo]) {
        if roots.is_empty() {
            return;
        }
        info_theme!(
            themes::ENGINE,
            "[Engine::upsert_roots_into_backend] upserting {} root relay record(s)",
            roots.len()
        );
        if let Ok(mut b) = self.ddb_backend.lock() {
            for r in roots {
                b.upsert(r.advert_record.clone());
            }
            tracing::info!("[Engine::upsert_roots_into_backend] upsert complete");
        } else {
            warn_theme!(
                themes::ENGINE,
                "[Engine::upsert_roots_into_backend] failed to lock ddb_backend for upsert"
            );
        }
    }

    /// Test helper to upsert provided roots into backend.
    pub fn upsert_root_relays_for_tests(&self, roots: Vec<RelayInfo>) {
        self.upsert_roots_into_backend(&roots);
    }

    /// Test helper to put a record straight into the backend, bypassing the ingest gate.
    pub fn ddb_backend_upsert_for_tests(&self, record: AdvertRecord) {
        if let Ok(mut b) = self.ddb_backend.lock() {
            b.upsert(record);
        }
    }

    /// Test helper to query backend for a given id.
    pub fn ddb_backend_lookup_for_tests(&self, id: &str) -> Option<AdvertRecord> {
        self.ddb_backend.lock().ok().and_then(|b| b.lookup(id))
    }
    /// The negative cache of unreachable relays shared by this engine's relay finders (#122).
    pub fn relay_probe_failures(
        &self,
    ) -> Arc<crate::relay::relay_probe_failures::RelayProbeFailures> {
        self.relay_probe_failures.clone()
    }
    pub fn ddb_client(&self) -> Arc<dyn crate::ddb::DdbClient> {
        self.ddb_client.lock().unwrap().clone()
    }

    pub(crate) fn get_signing_key(&self) -> Option<SigningKey> {
        let pass = self.opts().algo_passphrase.clone()?;
        let ops = AlgoOps::new_for_algorand(
            Some(pass.clone()),
            None,
            self.opts().algo_provider_config.clone(),
        );
        let sk_bytes = ops.private_key_bytes().ok()?;
        let sk_arr: [u8; 32] = sk_bytes.try_into().ok()?;
        Some(SigningKey::from_bytes(&sk_arr))
    }
    pub fn app_id(&self) -> Option<u64> {
        self.opts().app_id
    }
    pub fn algo_provider_config(&self) -> Option<AlgoChainConfig> {
        self.opts().algo_provider_config.clone()
    }

    /// Install or clear the application-level OnListening handler (set by API).
    pub fn set_on_listening_handler(
        &self,
        cb: Option<Arc<crate::api::bingle_api::OnListeningHandler>>,
    ) {
        if let Ok(mut g) = self.on_listening_cb.lock() {
            *g = cb;
        }
    }

    /// Notify the application-level OnListening handler, if installed.
    pub fn notify_listening(&self, listening: bool) {
        let report = self.listening_report(listening, self.nat_type());
        if let Ok(g) = self.on_listening_cb.lock()
            && let Some(cb) = &*g
        {
            cb(&report);
        }
    }

    /// Remember the listening flag last reported to the app (by this engine or by the API), so an
    /// IPv6-only change can be reported with it.
    pub(crate) fn note_listening(&self, listening: bool) {
        self.listening
            .store(listening, std::sync::atomic::Ordering::SeqCst);
    }

    /// Create a common TURN handler for both relay and client modes.
    ///
    /// Only the relay role needs our public address. A client behind a symmetric NAT (STUN
    /// Inconsistent) has none, and must still accept channel data from its relay, or nothing
    /// reaches it live through the relay (issue #600).
    fn create_turn_handler(&self) -> crate::dtls::network_mux_trait::HandleTurn {
        let am_relay = self.opts().am_relay;
        let turn: Arc<dyn TurnHandler + Send + Sync> = self.get_approp_turn_handler();
        let last_public_addr4_shared = self.last_public_addr4_shared.clone();

        Arc::new(
            move |source: &dyn NetworkMux, from: &SocketAddr, packet: &[u8]| {
                let last_public_addr4_locked = match last_public_addr4_shared.lock() {
                    Ok(g) => *g,
                    Err(_) => {
                        tracing::error!(
                            "[Engine][TURN] failed to lock last_public_addr4_shared; cannot handle TURN packet"
                        );
                        return;
                    }
                };
                if am_relay && last_public_addr4_locked.is_none() {
                    tracing::error!(
                        "[Engine][TURN relay] no last_public_addr4_shared; cannot handle TURN packet"
                    );
                    return;
                }

                // Parse/unwrap the TURN ChannelData using our handler
                if let Some(wrapped) = turn.handle_turn_incoming(
                    Some(from),
                    last_public_addr4_locked.map(SocketAddr::V4),
                    packet,
                ) {
                    if am_relay {
                        if wrapped.is_relay_local {
                            // This is the special case where a relay (us) is sending via another relay
                            if let Some(udp) = source.as_any().downcast_ref::<UdpNetworkMux>() {
                                tracing::info!(
                                    "[Engine][TURN relay] message for own relay node, re-injecting {} bytes from {}",
                                    wrapped.message.len(),
                                    wrapped.network_endpoint
                                );
                                udp.reprocess(&wrapped.network_endpoint, &wrapped.message);
                            } else {
                                tracing::warn!(
                                    "[Engine][TURN relay] message for own relay node but source is not UdpNetworkMux"
                                );
                            }
                        } else {
                            tracing::info!(
                                "[Engine][TURN] handle_turn_incoming (relay) {} bytes from {}:",
                                wrapped.message.len(),
                                wrapped.network_endpoint
                            );
                            // Relay role: forward stripped payload to resolved ip_address via concrete UDP mux
                            if let Some(udp) = source.as_any().downcast_ref::<UdpNetworkMux>() {
                                let nsk = NetworkEndpoint::new_direct(wrapped.ip_address);
                                // Here we forward the TURN packet including channel number to the resolved ip_address
                                if let Err(e) = udp.write(&nsk, packet) {
                                    tracing::warn!(
                                        "[Engine][TURN relay] forward to {} failed: {}",
                                        wrapped.ip_address,
                                        e
                                    );
                                } else {
                                    tracing::info!(
                                        "[Engine][TURN relay] forwarded {} bytes to {}",
                                        wrapped.message.len(),
                                        wrapped.ip_address
                                    );
                                }
                            } else {
                                tracing::warn!(
                                    "[Engine][TURN relay] source is not UdpNetworkMux; cannot forward"
                                );
                            }
                        }
                    } else {
                        tracing::info!(
                            "[Engine][TURN] handle_turn_incoming (not relay) {} bytes from {}:",
                            wrapped.message.len(),
                            wrapped.network_endpoint
                        );
                        // Non-relay role: this packet is for us. Re-inject the stripped payload into the UDP mux
                        if let Some(udp) = source.as_any().downcast_ref::<UdpNetworkMux>() {
                            udp.reprocess(&wrapped.network_endpoint, &wrapped.message);
                            tracing::info!(
                                "[Engine][TURN client] reprocessed {} bytes from {}",
                                wrapped.message.len(),
                                wrapped.network_endpoint
                            );
                        } else {
                            tracing::warn!(
                                "[Engine][TURN client] source is not UdpNetworkMux; cannot reprocess"
                            );
                        }
                    }
                } else {
                    tracing::warn!("[Engine][TURN] handle_turn_incoming returned None (ignored)");
                }
            },
        )
    }
}

// Adapter exposing minimal internal controls for handlers -> engine without referencing BingleApiImpl
// Removed: using BingleApiBoth directly via LockingApiWrapper in Router.

// Per-connection state holding a DTLS adapter bound to a specific peer
struct ConnectionEntry {
    last_seen: Instant,
    // Id of the peer on this connection, learned from authenticated inbound
    // messages. Lets us reply over the connection a peer is currently on
    // instead of re-resolving its id through the relay DDB. Tied to the
    // connection's lifetime, so it follows IP changes and is cleared when
    // connections are forgotten.
    peer_id: Option<String>,
}

/// Tracks the outcome of the most recent send attempt to a specific network endpoint.
#[derive(Clone)]
pub struct EndpointStatus {
    /// Timestamp of the last send attempt (success or failure).
    pub last_checked_timestamp: Instant,
    /// Whether the most recent send attempt succeeded.
    pub is_working: bool,
}

impl Engine {
    pub fn new(options: &StartOptions, api: crate::api::bingle_api::BingleApiBothType) -> Self {
        let dtls: Box<dyn Dtls + Send + Sync> = Box::new(
            DtlsOpenSsl::new(options.handle.clone())
                .with_dangerous_debug(options.dangerous_debug)
                .with_dtls13_accept(options.dtls13_accept)
                .with_dtls13_originate(options.dtls13_originate),
        );
        Self::new_with_dtls(options, api, dtls)
    }

    pub fn new_with_dtls(
        options: &StartOptions,
        api: crate::api::bingle_api::BingleApiBothType,
        dtls: Box<dyn Dtls + Send + Sync>,
    ) -> Self {
        tracing::info!("[Engine::new] options={}", options);
        #[allow(unused)]
        {}
        let advert_dates = Arc::new(crate::ddb::AdvertDateSource::new());
        // Build a DDB client now (always present); choose real or null implementation
        let ddb: Arc<dyn crate::ddb::DdbClient> = {
            let have_app = options.app_id.or_else(|| {
                std::env::var("BINGLE_APP_ID")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
            });
            if have_app.is_none() {
                tracing::error!("[Engine::new] no BINGLE_APP_ID set will use NullDdbClient");
            }
            if let Some(app_id) = have_app {
                Arc::new(
                    crate::ddb::DdbClientImpl::new(
                        api.clone(),
                        app_id,
                        options.algo_provider_config.clone(),
                    )
                    .with_advert_dates(advert_dates.clone()),
                )
            } else {
                Arc::new(crate::ddb::NullDdbClient::new())
            }
        };

        let eng = Self {
            relay_init_mutex: Mutex::new(None),
            options: RwLock::new(options.clone()),
            mux: Mutex::new(None),
            packet_transport: DtlsReliablePacketTransport::new(
                dtls,
                crate::packet_transport::FRPT_MTU,
            ),
            state: std::sync::atomic::AtomicU8::new(EngineState::StunIdentify as u8),
            relay_state: std::sync::atomic::AtomicU8::new(RelayState::Off as u8),
            last_public_addr4_shared: Arc::new(Mutex::new(None)),
            stun: Mutex::new(None),
            relay_finder: Mutex::new(None),
            relay_probe_failures: Arc::new(
                crate::relay::relay_probe_failures::RelayProbeFailures::new(),
            ),
            relay_suspects: Arc::new(crate::relay::relay_suspects::RelaySuspects::new()),
            relay_suspect_checker: Mutex::new(None),
            relay_suspect_check_interval: Mutex::new(
                crate::relay::relay_suspects::RELAY_SUSPECT_CHECK_INTERVAL,
            ),
            stun_intervals: Mutex::new((STUN_SEARCH_MS, STUN_REPOLL_MS)),
            stun_reresolver: Mutex::new(None),
            network_generation: std::sync::atomic::AtomicU64::new(0),
            nat64_recheck_delay: Mutex::new(NAT64_RECHECK_DELAY),
            test_no_route: Mutex::new(None),
            last_registered_relay: Mutex::new(None),
            last_reregister_at: Mutex::new(None),
            triangle_wait: Mutex::new(None),
            register_attempt_at: Mutex::new(None),
            send_via_bingle: Mutex::new(None),
            bingle_api: api.clone(),
            endpoint_ready: std::sync::atomic::AtomicBool::new(false),
            nat_restricted: std::sync::atomic::AtomicBool::new(false),
            registered: std::sync::atomic::AtomicBool::new(false),
            nat_type: std::sync::atomic::AtomicU8::new(NatType::Unknown as u8),
            nat_type_v6: std::sync::atomic::AtomicU8::new(NatTypeV6::Unknown as u8),
            relay_family: Mutex::new(crate::stun::AddrFamily::V4),
            last_public_addr6: Mutex::new(None),
            stun_v6: Mutex::new((crate::stun::StunState::None, None)),
            ipv6_round_unanswered: std::sync::atomic::AtomicBool::new(false),
            ipv6_no_route: std::sync::atomic::AtomicBool::new(false),
            stun_v4_state: Mutex::new(crate::stun::StunState::None),
            ipv6_register_pending: std::sync::atomic::AtomicBool::new(false),
            ipv4_settle_grace: Mutex::new(register_v6::IPV4_SETTLE_GRACE),
            ipv6_triangle: Mutex::new(Ipv6Triangle::Untested),
            ipv6_triangle_run: Mutex::new(None),
            ipv6_triangle_skip_logged: Mutex::new(None),
            ipv4_triangle_run: Mutex::new(None),
            triangle_relay: Mutex::new(None),
            local_addrs: Mutex::new(Arc::new(crate::util::local_addrs::SystemLocalAddrs)),
            listening: std::sync::atomic::AtomicBool::new(false),
            family_in_use_state: family_in_use::FamilyInUseState::default(),
            best_family_state: best_family::BestFamilyState::default(),
            connections: Arc::new(Mutex::new(HashMap::new())),
            pending_responses: Arc::new(Mutex::new(HashMap::new())),
            issuer: std::sync::OnceLock::new(),
            ddb_backend: Arc::new(Mutex::new(
                crate::ddb::InMemoryDdbBackend::with_advert_ttl(crate::ddb::effective_advert_ttl(
                    options.advert_ttl,
                ))
                .with_reject_legacy_dates(options.reject_legacy_advert_dates),
            )),
            router: Mutex::new(Arc::new(crate::messages::router::Router::new(api.clone()))),
            ddb_client: Mutex::new(ddb),
            turn_handler_client: Mutex::new(if options.am_relay {
                None
            } else {
                Some(Arc::new(
                    crate::turn::turn_client_handler_impl::TurnClientHandlerImpl::new(),
                ))
            }),
            turn_handler_relay: Mutex::new(if options.am_relay {
                Some(Arc::new(
                    crate::turn::turn_relay_handler_impl::TurnRelayHandlerImpl::new(),
                ))
            } else {
                None
            }),
            on_listening_cb: Arc::new(Mutex::new(None)),
            pending_ip_change: Mutex::new(None),
            ipv4_report_generation: std::sync::atomic::AtomicU64::new(0),
            pending_ip_confirm_delay: Mutex::new(PENDING_IP_CONFIRM_DELAY),
            peer_ddb_records: Mutex::new(None),
            signon_complete: Arc::new((Mutex::new(false), Condvar::new())),
            seen_endpoints: Arc::new(Mutex::new(seen_endpoints::SeenEndpoints::new())),
            endpoint_status: Arc::new(Mutex::new(HashMap::new())),
            direct_ipv6_paths: Mutex::new(HashMap::new()),
            direct_ipv6_deadline: Mutex::new(direct_ipv6::DIRECT_IPV6_DEADLINE),
            allow_loopback_endpoint6: std::sync::atomic::AtomicBool::new(false),
            span: Mutex::new(tracing::Span::none()),
            custom_message_handler: Mutex::new(None),
            test_listen_drops: std::sync::atomic::AtomicUsize::new(0),
            relay_keep_alive: Mutex::new(None),
            relay_keep_alive_interval: Mutex::new(
                crate::relay::relay_keep_alive::RELAY_KEEP_ALIVE_INTERVAL,
            ),
            relay_keep_alive_stateful_interval: Mutex::new(
                crate::relay::relay_keep_alive::RELAY_KEEP_ALIVE_STATEFUL_INTERVAL,
            ),
            peer_refusals: Arc::new(Mutex::new(Vec::new())),
            relay_origin: Arc::new(Self::new_relay_origin(api.clone())),
            nat64: Arc::new(Self::new_nat64(options)),
            stun_resolver: Arc::new(crate::util::stun_servers::SystemStunResolver),
            relay_permission_refresher: Mutex::new(None),
            relay_permission_refresh_interval: Mutex::new(
                crate::relay::relay_permission_refresh::RELAY_PERMISSION_REFRESH_INTERVAL,
            ),
            advert_ttl: crate::ddb::effective_advert_ttl(options.advert_ttl),
            advert_registration: Mutex::new(None),
            endpoint6_advert: Arc::new(endpoint6_advert::Endpoint6Advert::new()),
            advert_dates,
            endpoint6_publishers: Mutex::new(Vec::new()),
            advert_refresher: Mutex::new(None),
            advert_sweeper: Mutex::new(None),
        };
        eng.set_last_public_addr4(Self::static_ip4(options));

        // Wire the DTLS-rebuild reconnect trigger (issue #50): when a fresh outbound session is
        // established to our home relay, refresh the listener registration immediately instead of
        // waiting for the next periodic keep-alive tick. The callback fires on a DTLS worker thread
        // and must not block it or re-enter the engine synchronously, so it hands off to a spawned
        // thread that re-enters via with_engine — mirroring on_stun_consistent.
        let api_weak = eng.bingle_api.clone();
        eng.packet_transport
            .set_new_outbound_session_observer(Some(Arc::new(move |endpoint| {
                let Some(api) = api_weak.upgrade() else {
                    return;
                };
                let endpoint = endpoint.clone();
                std::thread::spawn(move || {
                    api.with_engine(&mut |e| e.on_outbound_session_established(&endpoint));
                });
            })));
        eng
    }

    /// Apply a closure to this Engine. Mirrors the `BingleAccess` helper used when the Engine was
    /// shared as `Arc<Engine>`; kept as an inherent method so existing `self.engine.access(..)`
    /// call sites work now that the API owns the Engine by value.
    pub fn access<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&Engine) -> R,
    {
        f(self)
    }

    /// Read-guard accessor for the (interior-mutable) start options.
    fn opts(&self) -> std::sync::RwLockReadGuard<'_, StartOptions> {
        self.options.read().unwrap()
    }

    /// Clone of the current tracing span.
    fn span(&self) -> tracing::Span {
        self.span.lock().unwrap().clone()
    }

    /// Set the tracing span (called once from the API during start).
    pub fn set_span(&self, span: tracing::Span) {
        *self.span.lock().unwrap() = span;
    }

    /// Clone of the current per-API router handle.
    fn router(&self) -> Arc<crate::messages::router::Router> {
        self.router.lock().unwrap().clone()
    }

    /// Provide a per-API router instance to avoid global state collisions across APIs/tests.
    pub fn set_router(&self, router: Arc<crate::messages::router::Router>) {
        *self.router.lock().unwrap() = router;
    }

    /// Test helper: Override retry delays on the packet transport (use short delays in unit tests).
    /// The largest FRPT packet this node sends (`packet_transport::FRPT_MTU`, issue #518).
    pub fn packet_transport_mtu(&self) -> usize {
        self.packet_transport.mtu()
    }

    pub fn set_retry_delays_for_packet_transport(&self, delays: Vec<Duration>) {
        self.packet_transport.set_retry_delays(delays);
    }

    /// Access the configured DTLS instance, if any (read-only).
    pub fn dtls(&self) -> &(dyn Dtls + Send + Sync) {
        self.packet_transport.dtls()
    }

    /// Test helper: Inject a custom DDB client.
    pub fn set_ddb_client_for_tests(&self, ddb: Arc<dyn crate::ddb::DdbClient>) {
        *self.ddb_client.lock().unwrap() = ddb;
    }

    /// Test helper: install a custom MessageHandler that replaces DefaultPrintingHandler
    /// during routing in `install_dtls_handler`.  Must be called before `install_dtls_handler`.
    pub fn set_custom_message_handler(&self, handler: Arc<dyn MessageHandler + Send + Sync>) {
        *self.custom_message_handler.lock().unwrap() = Some(handler);
    }

    /// NAT64 state for `options`: the configured `nat64_prefix` if valid, otherwise discovery
    /// through the system resolver.
    fn new_nat64(options: &StartOptions) -> crate::util::nat64::Nat64 {
        let configured = options.nat64_prefix.as_deref().and_then(|p| {
            p.parse::<crate::util::nat64::Nat64Prefix>()
                .map_err(|e| tracing::warn!("[Engine] ignoring nat64_prefix: {e}"))
                .ok()
        });
        crate::util::nat64::Nat64::new(
            Box::new(crate::util::nat64::SystemNat64Resolver),
            configured,
        )
    }

    /// Give `mux` the engine's NAT64 state and (re)discover the prefix in the background. An
    /// IPv4-only node gets the state too, so its mux records sends with no local route (#706),
    /// but discovers no prefix: it can't use one.
    fn attach_nat64(&self, mux: &UdpNetworkMux) {
        // Before discovery, so a STUN lookup it releases knows about the translator (#676).
        self.check_ipv4_translator();
        mux.set_nat64(self.nat64.clone());
        if self.opts().ip_family == crate::dtls::network_mux_udp::IpFamily::V4 {
            return;
        }
        // A change of prefix (a new network's, or a stale one dropped) refreshes the STUN
        // servers, so none stay synthesised under a prefix no longer in use (issue #626). On a
        // worker thread: the change can come from a send made inside the engine.
        let api_weak = self.bingle_api.clone();
        self.nat64.set_change_handler(Some(Arc::new(move || {
            let api_weak = api_weak.clone();
            std::thread::spawn(move || {
                if let Some(api) = api_weak.upgrade() {
                    api.with_engine(&mut |e| e.refresh_stun_servers("NAT64 prefixes changed"));
                }
            });
        })));
        self.rediscover_nat64_in_background();
    }

    fn rediscover_nat64_in_background(&self) {
        let nat64 = self.nat64.clone();
        std::thread::spawn(move || {
            nat64.rediscover();
        });
    }

    /// The STUN servers to query: the explicit `stun_servers` addresses if set, otherwise
    /// `stun_hosts` (or the built-in list) resolved now in both address families (issue #496).
    pub fn stun_server_addresses(options: &StartOptions) -> Vec<SocketAddr> {
        Self::stun_server_addresses_with(
            options,
            Arc::new(crate::util::stun_servers::SystemStunResolver),
        )
    }

    /// As [`stun_server_addresses`](Self::stun_server_addresses), resolving names through
    /// `resolver`.
    fn stun_server_addresses_with(
        options: &StartOptions,
        resolver: Arc<dyn crate::util::stun_servers::StunResolver>,
    ) -> Vec<SocketAddr> {
        if let Some(explicit) = options.stun_servers.as_ref()
            && !explicit.is_empty()
        {
            return explicit.clone();
        }
        let entries = crate::util::stun_servers::effective_entries(options.stun_hosts.as_deref());
        crate::util::stun_servers::resolve_stun_entries(
            &entries,
            resolver,
            crate::util::stun_servers::STUN_RESOLVE_DEADLINE,
        )
    }

    /// Tell `nat64` which address families the STUN names in `options` resolved to (`resolved`,
    /// as [`stun_server_addresses_with`](Self::stun_server_addresses_with) returned them), so an
    /// IPv6-only answer on a network with no NAT64 marks IPv4 unreachable (issue #674). Only
    /// addresses that came from looking a name up count: explicit `stun_servers` and literal
    /// entries say nothing about what the resolver returns.
    fn note_stun_lookup(
        nat64: &crate::util::nat64::Nat64,
        options: &StartOptions,
        resolved: &[SocketAddr],
    ) {
        if options.stun_servers.as_ref().is_some_and(|s| !s.is_empty())
            || options.ip_family == crate::dtls::network_mux_udp::IpFamily::V4
        {
            return;
        }
        let entries = crate::util::stun_servers::effective_entries(options.stun_hosts.as_deref());
        let literals: Vec<SocketAddr> = entries
            .iter()
            .filter_map(|e| e.parse::<SocketAddr>().ok())
            .map(crate::util::ip_addr::canonical_socket_addr)
            .collect();
        if literals.len() == entries.len() {
            return;
        }
        let (mut has_ipv4, mut has_ipv6) = (false, false);
        for addr in resolved.iter().filter(|a| !literals.contains(a)) {
            has_ipv4 |= addr.is_ipv4();
            has_ipv6 |= addr.is_ipv6();
        }
        nat64.note_stun_lookup(has_ipv4, has_ipv6);
    }

    /// React to a change of network (Wi-Fi to cellular, a new address): rediscover the NAT64
    /// prefix and forget whether IPv4 was routable, and re-resolve the STUN servers so translated
    /// and DNS64-synthesised addresses match the new network (issue #496). Runs in the background.
    pub fn network_change(&self) {
        tracing::info!(
            "[Engine::network_change] rediscovering NAT64 and re-resolving STUN servers"
        );
        // What worked or failed was for the old network (issue #501).
        self.forget_paths();
        self.check_ipv4_translator();
        self.nat64.note_network_change();
        self.rediscover_nat64_in_background();
        self.schedule_nat64_recheck();
        self.refresh_stun_servers("network change");
    }

    /// Look the STUN names up again and restart the finder with them (issue #526), keeping the
    /// last known servers of a family that resolves to nothing (#625) and dropping addresses
    /// synthesised under a NAT64 prefix no longer in use (#626). Runs on a worker thread. Not for
    /// explicit `stun_servers`.
    fn refresh_stun_servers(&self, reason: &'static str) {
        let options = self.opts().clone();
        let explicit = options.stun_servers.as_ref().is_some_and(|s| !s.is_empty());
        let Some(finder) = self.stun.lock().ok().and_then(|g| g.clone()) else {
            return;
        };
        if explicit {
            return;
        }
        tracing::info!("[Engine] refreshing STUN servers ({})", reason);
        let resolver = self.stun_resolver.clone();
        let nat64 = self.nat64.clone();
        let (search_ms, repoll_ms) = self.stun_intervals();
        std::thread::spawn(move || {
            let current = |addrs: Vec<SocketAddr>| -> Vec<SocketAddr> {
                addrs
                    .into_iter()
                    .filter(|a| !nat64.is_retired_synthesis(a))
                    .collect()
            };
            let resolved = current(Self::stun_server_addresses_with(&options, resolver));
            Self::note_stun_lookup(&nat64, &options, &resolved);
            let Ok(mut f) = finder.lock() else {
                return;
            };
            // A family with no route on the new network yet resolves to nothing: keep its last
            // known servers, so it is still polled and noticed when it comes back (issue #625).
            let servers = current(crate::util::stun_servers::carry_missing_families(
                resolved,
                &f.servers(),
            ));
            if servers.is_empty() {
                tracing::warn!(
                    "[Engine] no STUN servers resolved ({}); keeping the old list",
                    reason
                );
                return;
            }
            // A restart, not stop and start: the engine still holds the states the finder
            // reported on the old network, and a family the new network doesn't answer must be
            // reported as lost (issue #624).
            f.restart(servers, search_ms, repoll_ms);
        });
    }

    /// Discover NAT64 again [`NAT64_RECHECK_DELAY`] after a network change, unless another change
    /// comes first (issue #626). A discovery made mid-switch can return the old network's prefix;
    /// this corrects it even when no send through the stale prefix shows it. A changed prefix
    /// refreshes the STUN servers through the NAT64 change handler.
    fn schedule_nat64_recheck(&self) {
        use std::sync::atomic::Ordering;
        let generation = self.network_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let delay = match self.nat64_recheck_delay.lock() {
            Ok(g) => *g,
            Err(_) => NAT64_RECHECK_DELAY,
        };
        let api_weak = self.bingle_api.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let Some(api) = api_weak.upgrade() else {
                return;
            };
            api.with_engine(&mut |e| {
                if e.network_generation.load(Ordering::SeqCst) == generation {
                    tracing::info!(
                        "[Engine] checking the NAT64 prefix again after the network change"
                    );
                    // The device's addresses can settle after the change is reported, too.
                    e.check_ipv4_translator();
                    e.nat64.rediscover_in_background();
                }
            });
        });
    }

    /// Test helper: shorten the wait before NAT64 is discovered again after a network change.
    #[cfg(feature = "test-hooks")]
    pub fn test_set_nat64_recheck_delay(&self, delay: Duration) {
        if let Ok(mut g) = self.nat64_recheck_delay.lock() {
            *g = delay;
        }
    }

    /// Test helper: give the UDP mux `no_route` (see `UdpNetworkMux::set_no_route_for_tests`) as
    /// soon as `start` binds it, before the first STUN poll. Call before `start`.
    #[cfg(feature = "test-hooks")]
    pub fn test_set_no_route(
        &self,
        no_route: Option<crate::dtls::network_mux_udp::NoRouteForTests>,
    ) {
        if let Ok(mut g) = self.test_no_route.lock() {
            *g = no_route;
        }
    }

    /// Apply the routes `test_set_no_route` gave, if any. Without the `test-hooks` feature none
    /// can be given, so this does nothing.
    fn apply_test_routes(&self, mux: &UdpNetworkMux) {
        let rule = self.test_no_route.lock().ok().and_then(|g| g.clone());
        #[cfg(feature = "test-hooks")]
        if let Some(rule) = rule {
            mux.set_no_route_for_tests(Some(rule));
        }
        #[cfg(not(feature = "test-hooks"))]
        let _ = (rule, mux);
    }

    /// Test helper: the servers the running STUN finder polls.
    #[cfg(feature = "test-hooks")]
    pub fn stun_servers_for_tests(&self) -> Vec<SocketAddr> {
        self.stun
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .and_then(|f| f.lock().ok().map(|f| f.servers()))
            .unwrap_or_default()
    }

    /// The STUN finder's search and re-poll intervals, in milliseconds.
    fn stun_intervals(&self) -> (u64, u64) {
        match self.stun_intervals.lock() {
            Ok(g) => *g,
            Err(_) => (STUN_SEARCH_MS, STUN_REPOLL_MS),
        }
    }

    /// Test helper: shorten the STUN finder's search and re-poll intervals (and so the look-up of a
    /// missing family). Call before `start`.
    #[cfg(feature = "test-hooks")]
    pub fn test_set_stun_intervals(&self, search: Duration, repoll: Duration) {
        if let Ok(mut g) = self.stun_intervals.lock() {
            *g = (search.as_millis() as u64, repoll.as_millis() as u64);
        }
    }

    /// Start looking the STUN names up again while the finder's list lacks a family (issue #625).
    /// A list built while the host had no IPv4 route has no IPv4 servers, and without them IPv4
    /// coming back is never seen. Each pass resolves only when a family is missing, and adds the
    /// servers of the missing family that now resolve. Not for explicit `stun_servers`.
    fn start_stun_reresolver(&self) {
        let Ok(mut guard) = self.stun_reresolver.lock() else {
            tracing::error!("[Engine] stun_reresolver lock poisoned; not starting");
            return;
        };
        if guard.is_some() {
            return;
        }
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        let nat64 = self.nat64.clone();
        let pass: crate::util::periodic_task::PeriodicPass = Box::new(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                return false;
            };
            let mut found = None;
            api.with_engine(&mut |e| found = e.stun_finder_missing_a_family());
            // Resolve outside the engine: a lookup can take seconds.
            let Some((finder, options, resolver)) = found else {
                return true;
            };
            let resolved = Self::stun_server_addresses_with(&options, resolver);
            let resolved: Vec<SocketAddr> = resolved
                .into_iter()
                .filter(|a| !nat64.is_retired_synthesis(a))
                .collect();
            Self::note_stun_lookup(&nat64, &options, &resolved);
            if let Ok(mut f) = finder.lock() {
                let added =
                    crate::util::stun_servers::missing_family_addresses(&resolved, &f.servers());
                if !added.is_empty() {
                    tracing::info!(
                        "[Engine] STUN servers of a missing family resolve again: {:?}",
                        added
                    );
                    f.add_servers(added);
                }
            }
            true
        });
        let mut task = crate::util::periodic_task::PeriodicTask::new(
            "StunReresolver",
            Duration::from_millis(self.stun_intervals().1),
            crate::util::periodic_task::FirstPass::AfterInterval,
            pass,
        );
        task.start();
        *guard = Some(task);
    }

    /// The running finder, with what resolving its names needs, when its list has no servers in
    /// one address family; otherwise `None`.
    #[allow(
        clippy::type_complexity,
        reason = "a private tuple handed to one caller"
    )]
    fn stun_finder_missing_a_family(
        &self,
    ) -> Option<(
        SharedStunFinder,
        StartOptions,
        Arc<dyn crate::util::stun_servers::StunResolver>,
    )> {
        let finder = self.stun.lock().ok().and_then(|g| g.clone())?;
        let servers = finder.lock().ok()?.servers();
        let complete = servers.iter().any(|a| a.is_ipv4()) && servers.iter().any(|a| a.is_ipv6());
        if complete {
            return None;
        }
        Some((finder, self.opts().clone(), self.stun_resolver.clone()))
    }

    /// Stop looking the STUN names up again, if running.
    fn stop_stun_reresolver(&self) {
        let task = self.stun_reresolver.lock().ok().and_then(|mut g| g.take());
        if let Some(mut t) = task {
            t.stop();
        }
    }

    /// The engine's NAT64 state (for tests and diagnostics).
    pub fn nat64(&self) -> Arc<crate::util::nat64::Nat64> {
        self.nat64.clone()
    }

    /// The relay-origin cache, backed by the on-chain `allow_relay` flag read through `api`.
    fn new_relay_origin(
        api: crate::api::bingle_api::BingleApiBothType,
    ) -> crate::relay::relay_origin::RelayOriginCache {
        crate::relay::relay_origin::RelayOriginCache::new(Arc::new(move |id: &str| {
            let api = api.upgrade()?;
            crate::blockchain::algo_bingle::relay_permission(
                api.as_ref(),
                id,
                "Engine::relay_origin",
            )
        }))
    }

    /// Test helper: discover the NAT64 prefix through `nat64` and resolve STUN server names
    /// through `stun` instead of the system resolver (issue #526), so a test can change what the
    /// "network" answers and check that a network change picks it up. Call before `start`: the
    /// NAT64 state is replaced, keeping a configured `nat64_prefix`.
    #[cfg(feature = "test-hooks")]
    pub fn set_network_resolvers_for_tests(
        &mut self,
        nat64: Box<dyn crate::util::nat64::Nat64Resolver>,
        stun: Arc<dyn crate::util::stun_servers::StunResolver>,
    ) {
        let configured = self
            .opts()
            .nat64_prefix
            .as_deref()
            .and_then(|p| p.parse().ok());
        self.nat64 = Arc::new(crate::util::nat64::Nat64::new(nat64, configured));
        self.stun_resolver = stun;
    }

    /// Test helper: install `finder` as the running STUN endpoint finder, as `start` does, so a
    /// test can see what a network change restarts it with without starting the engine.
    #[cfg(feature = "test-hooks")]
    pub fn set_stun_finder_for_tests(&self, finder: Box<dyn StunEndpointFinder + Send + Sync>) {
        if let Ok(mut g) = self.stun.lock() {
            *g = Some(Arc::new(Mutex::new(finder)));
        }
    }

    /// Test helper: replace how the relay-only message-origin check decides whether a sender is a
    /// relay, instead of reading the chain.
    #[cfg(feature = "test-hooks")]
    pub fn set_relay_origin_lookup(&self, lookup: crate::relay::relay_origin::RelayLookup) {
        self.relay_origin.set_lookup(lookup);
    }

    /// Test helper: arm the relay to drop (ignore) the next `n` incoming Listen requests, forcing
    /// the client-side Listen retry to be exercised.
    pub fn arm_listen_drops(&self, n: usize) {
        self.test_listen_drops
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test hook: if a Listen drop is armed, consume one and return true (caller should drop the
    /// Listen without responding). Returns false in production (never armed).
    pub fn test_take_listen_drop(&self) -> bool {
        use std::sync::atomic::Ordering;
        // Decrement only while > 0, without underflowing.
        self.test_listen_drops
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                if v > 0 { Some(v - 1) } else { None }
            })
            .is_ok()
    }

    /// Test helper: get the local UDP bind address of the mux, if started.
    pub fn local_bind_addr_for_tests(&self) -> Option<SocketAddr> {
        if let Some(m) = self.mux.lock().unwrap().clone() {
            let mut addr = m.local_addr().ok()?;
            if addr.ip().is_unspecified() {
                addr.set_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
            }
            Some(addr)
        } else {
            None
        }
    }

    pub fn mux_for_tests(&self) -> Option<Arc<UdpNetworkMux>> {
        self.mux.lock().unwrap().clone()
    }

    /// Test helper: simulate receiving a message from the network.
    pub fn receive_message_for_tests(&self, from_ep: &NetworkEndpoint, data: &[u8]) {
        let msg = match from_json_str(&String::from_utf8_lossy(data)) {
            Ok(m) => m,
            Err(_) => {
                tracing::warn!(
                    "[Engine::receive_message_for_tests] failed to parse message ({} bytes)",
                    data.len()
                );
                return;
            }
        };
        let issuer = self.issuer.get().map(|i| i.as_str()).unwrap_or("test");
        self.router()
            .route_with_network(DefaultPrintingHandler, &msg, issuer, from_ep);
    }

    /// Apply a closure to the DTLS instance. The DTLS trait is now entirely `&self`
    /// (interior mutability), so shared access is sufficient for configuration too.
    pub fn with_dtls<F: FnOnce(&(dyn Dtls + Send + Sync))>(&self, f: F) {
        f(self.packet_transport.dtls())
    }

    /// Refusals received from peers that could not authenticate this node, latest per peer
    /// (issue #313). Empty when no peer has refused us.
    pub fn peer_refusals(&self) -> Vec<crate::api::bingle_api::PeerRefusal> {
        self.peer_refusals
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Test helper: install the DTLS message handler without starting the network stack.
    /// This allows unit tests to invoke the installed handler directly via `dtls.get_handle_message()`.
    pub fn install_dtls_handler_for_tests(&self) -> Result<(), BingleError> {
        self.install_dtls_handler()
    }

    /// Test helper: install the DTLS handler and call `dtls.start()` with a bound UDP mux,
    /// but skip all relay initialisation and STUN logic.  Suitable for unit tests that need
    /// a real installed handler without network side-effects.
    pub fn start_with_addr_for_tests(
        &self,
        options: &StartOptions,
        bind_addr: SocketAddr,
    ) -> Result<(), BingleError> {
        let mux = Arc::new(
            UdpNetworkMux::bind_all(bind_addr.port(), options.ip_family)
                .map_err(|e| BingleError::Other(format!("Failed to bind UDP mux: {}", e)))?,
        );
        self.attach_nat64(&mux);
        self.install_dtls_handler()?;
        self.packet_transport
            .dtls()
            .start(mux)
            .map_err(|e| BingleError::Other(format!("Failed to start DTLS: {}", e)))?;
        Ok(())
    }

    /// Set and get issuer moved from API layer.
    pub fn set_issuer(&self, issuer: String) {
        tracing::info!("[Engine::set_issuer] issuer={}", issuer);
        if self.issuer.set(Arc::from(issuer)).is_err() {
            tracing::warn!("[Engine::set_issuer] issuer already set; ignoring re-set");
        }
    }
    /// Return the issuer string (id + ISSUER_SUFFIX) or an error if not set. Logs a warning on None.
    pub fn issuer(&self) -> Result<&str, String> {
        if let Some(s) = self.issuer.get() {
            Ok(s.as_str())
        } else {
            tracing::warn!("[Engine::issuer] issuer not set");
            Err("issuer not set".to_string())
        }
    }

    /// Pending response registration/fulfillment helpers
    pub fn register_pending(&self, tag: Uuid) {
        tracing::info!("[Engine::register_pending] tag={:?}", tag);
        let pair = Arc::new((Mutex::new(ResponseWait::default()), Condvar::new()));
        if let Ok(mut m) = self.pending_responses.lock() {
            m.insert(tag, pair);
        }
    }
    pub fn fulfill_pending(&self, tag: &Uuid, response: serde_json::Value) -> bool {
        let pair_opt = {
            match self.pending_responses.lock() {
                Ok(m) => m.get(tag).cloned(),
                Err(_) => None,
            }
        };
        if let Some(pair) = pair_opt {
            let (lock, cvar) = (&pair.0, &pair.1);
            if let Ok(mut g) = lock.lock() {
                g.responded = true;
                g.response = Some(response);
                cvar.notify_all();
            }
            true
        } else {
            false
        }
    }

    /// Returns a clone of the pending responses map Arc to allow waiting without holding the Engine lock.
    pub fn pending_responses_arc(&self) -> PendingResponses {
        self.pending_responses.clone()
    }

    pub fn wait_for_response(&self, tag: &Uuid, timeout: Duration) -> Option<serde_json::Value> {
        let pending = self.pending_responses.clone();
        Self::wait_for_response_static(pending, tag, timeout)
    }

    /// Static version of wait_for_response that can be called without holding the Engine lock.
    pub fn wait_for_response_static(
        pending: PendingResponses,
        tag: &Uuid,
        timeout: Duration,
    ) -> Option<serde_json::Value> {
        let pair_opt = {
            match pending.lock() {
                Ok(m) => m.get(tag).cloned(),
                Err(_) => None,
            }
        };
        if let Some(pair) = pair_opt {
            let (lock, cvar) = (&pair.0, &pair.1);
            if let Ok(mut g) = lock.lock() {
                let start = Instant::now();
                loop {
                    if g.responded {
                        break;
                    }
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        break;
                    }
                    let (gg, res) = cvar
                        .wait_timeout(g, remaining)
                        .expect("condvar wait failed");
                    g = gg;
                    if res.timed_out() && !g.responded {
                        break;
                    }
                }
                let out = if g.responded { g.response.take() } else { None };
                drop(g);
                // cleanup
                if let Ok(mut m) = pending.lock() {
                    m.remove(tag);
                }
                out
            } else {
                tracing::warn!("[Engine::wait_for_response] failed to lock pending responses");
                None
            }
        } else {
            tracing::warn!(
                "[Engine::wait_for_response] no pending response for tag={:?}",
                tag
            );
            None
        }
    }
    pub fn remove_pending(&self, tag: &Uuid) -> bool {
        if let Ok(mut m) = self.pending_responses.lock() {
            m.remove(tag).is_some()
        } else {
            false
        }
    }

    pub fn signal_signon_complete(&self) {
        let (lock, cvar) = &*self.signon_complete;
        if let Ok(mut complete) = lock.lock() {
            tracing::info!("[Engine::signal_signon_complete] signaling complete=true");
            *complete = true;
            cvar.notify_all();
        }
    }

    pub fn reset_signon_complete(&self) {
        let (lock, _) = &*self.signon_complete;
        if let Ok(mut complete) = lock.lock() {
            tracing::info!("[Engine::reset_signon_complete] resetting complete=false");
            *complete = false;
        }
    }

    pub fn await_signon_complete(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.signon_complete;
        let mut complete = lock.lock().unwrap();
        let start = Instant::now();
        tracing::info!(
            "[Engine::await_signon_complete] awaiting signon completion with timeout {:?}",
            timeout
        );
        while !*complete {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                tracing::warn!("[Engine::await_signon_complete] timed out");
                return false;
            }
            let (new_complete, wait_res) = cvar.wait_timeout(complete, remaining).unwrap();
            complete = new_complete;
            if wait_res.timed_out() && !*complete {
                tracing::warn!("[Engine::await_signon_complete] wait_timeout returned timed out");
                return false;
            }
        }
        tracing::info!("[Engine::await_signon_complete] signon complete observed");
        true
    }

    /// Install a Bingle protocol sender callback for Engine-initiated messages.
    pub fn set_send_via_bingle(&self, cb: Option<SendViaBingle>) {
        *self.send_via_bingle.lock().unwrap() = cb;
    }

    /// Rebind the DDB client to the (immutable) BingleApi handle bound to this Engine.
    /// `bingle_api` itself is set once in `new()`; only the DDB client is (re)initialised here.
    pub fn set_bingle_api(&self, api: crate::api::bingle_api::BingleApiBothType) {
        // Initialize a DDB client bound to this API instance (always set; may be Null)
        let have_app = self.opts().app_id.or_else(|| {
            std::env::var("BINGLE_APP_ID")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
        });
        let new_client: Arc<dyn crate::ddb::DdbClient> = if let Some(app_id) = have_app {
            Arc::new(
                crate::ddb::DdbClientImpl::new(
                    api.clone(),
                    app_id,
                    self.opts().algo_provider_config.clone(),
                )
                .with_advert_dates(self.advert_dates.clone()),
            )
        } else {
            Arc::new(crate::ddb::NullDdbClient::new())
        };
        *self.ddb_client.lock().unwrap() = new_client;
    }

    /// Clear bindings to API instance and global router callbacks to avoid dangling pointers between tests.
    pub fn clear_api_bindings(&self) {
        // Clear per-API router instance only (no global fallbacks)
        self.router().clear_for_tests();
        // Also drop local references
        *self.send_via_bingle.lock().unwrap() = None;
    }

    /// Check whether the engine believes a connection to endpoint exists.
    pub fn has_connection(&self, endpoint: &NetworkEndpoint) -> bool {
        if let Some(key) = endpoint.get_key() {
            self.connections
                .lock()
                .map(|m| m.contains_key(&key))
                .unwrap_or(false)
        } else {
            false
        }
    }

    /// Testing helper: number of tracked connections.
    pub fn connections_len_for_tests(&self) -> usize {
        self.connections.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// Testing helper: the seen endpoints that haven't expired.
    pub fn seen_endpoints_for_tests(&self) -> Vec<InetSocketAddress> {
        self.current_seen_endpoints()
    }

    /// Testing helper: get a copy of the send_status map.
    pub fn endpoint_status_for_tests(
        &self,
    ) -> HashMap<crate::api::bingle_api::NetworkEndpointKey, EndpointStatus> {
        self.endpoint_status.lock().unwrap().clone()
    }

    /// Testing helper: insert an entry directly into the send_status map.
    pub fn set_endpoint_status_for_tests(
        &self,
        key: crate::api::bingle_api::NetworkEndpointKey,
        status: EndpointStatus,
    ) {
        self.endpoint_status.lock().unwrap().insert(key, status);
    }

    /// Send bytes to a peer and track the connection's last_seen.
    /// The destination is recorded as seen before the send, whatever its outcome (#347); if this
    /// is the first interaction with the peer, a connection entry is created on successful send.
    pub fn send_to_peer(&self, to: &NetworkEndpoint, data: &[u8]) -> Result<(), SendToPeerError> {
        // The payload may be a message the user wrote: log its kind and size only (#558).
        tracing::info!(
            "[Engine::send_to_peer] to={} data={}",
            to,
            crate::messages::LogPayload(data)
        );
        // Guard: reject incomplete relay endpoints (missing channel); fully-configured
        // relay endpoints (with channel+address) are handled by the TURN layer in DTLS.
        if to.is_relay() && to.relay_channel().is_none() {
            return Err(SendToPeerError::Rejected(format!(
                "[Engine::send_to_peer] rejecting incomplete relay endpoint (no channel): {}",
                to
            )));
        }
        // Guard: do not send to ourselves
        if let Some(target_addr) = to.inet_socket_address()
            && self.last_public_addr4().map(SocketAddr::V4) == Some(target_addr)
        {
            return Err(SendToPeerError::Rejected(format!(
                "[Engine::send_to_peer] rejecting send to self: {}",
                target_addr
            )));
        }
        // Guard: skip send if the peer recently failed (within SEND_FAIL_BACKOFF).
        // Placed after structural guards so that get_key() is only called for valid endpoints.
        if let Some(key) = to.get_key()
            && let Ok(status_map) = self.endpoint_status.lock()
            && let Some(status) = status_map.get(&key)
            && !status.is_working
            && status.last_checked_timestamp.elapsed() < SEND_FAIL_BACKOFF
        {
            return Err(SendToPeerError::Backoff);
        }
        // Track the endpoint as seen before sending, whatever the outcome. The first packet (a
        // DTLS ClientHello for a new peer) opens a path through our NAT to that address, even if
        // the handshake later fails or is still in progress; the triangle test excludes every
        // seen endpoint from its corner-node choice, so a missed one can fake a full cone (#347).
        if let Some(addr) = to.inet_socket_address() {
            self.record_seen_endpoint(addr.into());
        }
        // Perform the packet transport send using the configured transport (avoid pre-locking connections to
        // prevent rare OS mutex EINVAL during early send paths). We update the connection map only
        // after a successful send.
        let started = Instant::now();
        // The address the datagrams go to: the peer's own, or its relay's.
        let wire_addr = to.inet_socket_address().or_else(|| to.relay_address());
        let res = self.packet_transport.send(to, data).map_err(|e| {
            if wire_addr.is_some_and(|addr| self.nat64().no_route_to_since(addr, started)) {
                SendToPeerError::NoRoute(e)
            } else if crate::packet_transport::was_not_sent(&e) {
                SendToPeerError::NotConnected(e)
            } else {
                SendToPeerError::Failed(e)
            }
        });
        // A local "no route" says nothing about the endpoint, so it isn't put on backoff (#659).
        if let Err(SendToPeerError::NoRoute(e)) = &res {
            tracing::info!(
                "[Engine::send_to_peer] no local route to {:?}; not counted against it: {}",
                wire_addr,
                e
            );
            return res;
        }
        // Update send_status regardless of success or failure
        if let Some(key) = to.get_key() {
            match &res {
                Ok(_) => tracing::info!("[Engine::send_to_peer] sent to key={:?}", key),
                // Reported by the caller; an unreachable peer is not a fault here (issue #278).
                Err(e) => tracing::debug!(
                    "[Engine::send_to_peer] send failed key={:?} error={}",
                    key,
                    e
                ),
            }
            if let Ok(mut status_map) = self.endpoint_status.lock() {
                status_map.insert(
                    key.clone(),
                    EndpointStatus {
                        last_checked_timestamp: Instant::now(),
                        is_working: res.is_ok(),
                    },
                );
            } else {
                tracing::warn!("[Engine::send_to_peer] could not lock send_status");
            }
        }
        if res.is_ok() {
            // Track connection using NetworkEndpointKey derived from `to`
            if let Some(key) = to.get_key() {
                if let Ok(mut m) = self.connections.lock() {
                    use std::collections::hash_map::Entry;
                    match m.entry(key) {
                        Entry::Occupied(mut e) => {
                            // Refresh liveness; leave any peer_id learned from inbound.
                            e.get_mut().last_seen = Instant::now();
                        }
                        Entry::Vacant(v) => {
                            // Outbound send: the peer id on this endpoint is not
                            // known here; it is filled in from inbound messages.
                            v.insert(ConnectionEntry {
                                last_seen: Instant::now(),
                                peer_id: None,
                            });
                        }
                    }
                } else {
                    tracing::warn!("[Engine::send_to_peer] could not lock connections");
                }
            } else {
                tracing::warn!("[Engine::send_to_peer] could not get key from NetworkEndpoint");
            }
        }
        res
    }

    /// Send a message to all known relays (except ourselves and the message originator).
    pub fn ripple_message(
        &self,
        message: serde_json::Value,
        originator_id: String,
        ddb: &dyn DdbBackend,
    ) {
        tracing::info!("[Engine::ripple_message] originator={}", originator_id);
        let api = match self.bingle_api.upgrade() {
            Some(a) => a,
            None => {
                tracing::error!("[Engine::ripple_message] bingle_api upgrade failed");
                return;
            }
        };
        let my_id = match self.issuer() {
            Ok(iss) => iss
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string(),
            Err(_) => {
                tracing::warn!("[Engine::ripple_message] issuer not set, cannot ripple");
                return;
            }
        };
        let (relay_ids, relay_endpoints_opt) = ddb.make_epoch_info();

        tracing::debug!("[Engine::ripple_message] relay_ids={:?}", relay_ids);

        // Pair each relay with its endpoint: from make_epoch_info when every relay has one,
        // otherwise looked up individually.
        let targets: Vec<(String, Option<InetSocketAddress>)> = match relay_endpoints_opt {
            Some(endpoints) => relay_ids
                .into_iter()
                .zip(endpoints)
                .map(|(id, ep)| (id, Some(ep)))
                .collect(),
            None => relay_ids
                .into_iter()
                .map(|id| {
                    let ep = ddb.lookup(&id).and_then(|rec| rec.endpoint);
                    (id, ep)
                })
                .collect(),
        };

        for (id, endpoint) in targets {
            if id == my_id || id == originator_id {
                tracing::debug!(
                    "[Engine::ripple_message] skipping relay {} my_id={}, originator_id={}",
                    id,
                    my_id,
                    originator_id
                );
                continue;
            }
            // A ripple that does not reach a relay is logged at warn, so a peer relay that
            // stops receiving ripples shows at the default log level (#516).
            let suspect = if self.relay_suspects.is_suspect(&id) {
                " (suspect)"
            } else {
                ""
            };
            let Some(addr) = endpoint.and_then(|ep| SocketAddr::try_from(ep).ok()) else {
                tracing::warn!(
                    "[Engine::ripple_message] skipping relay {}{}: no usable endpoint",
                    id,
                    suspect
                );
                continue;
            };
            tracing::info!(
                "[Engine::ripple_message] sending to relay={} at {:?}",
                id,
                addr
            );
            let nsk = NetworkEndpoint::new_direct(addr);
            match api.send_message_to_network(&nsk, &id, message.clone(), None) {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    "[Engine::ripple_message] ripple to relay {}{} at {} was not sent",
                    id,
                    suspect,
                    addr
                ),
                Err(e) => tracing::warn!(
                    "[Engine::ripple_message] ripple to relay {}{} at {} failed: {}",
                    id,
                    suspect,
                    addr,
                    e
                ),
            }
        }
    }

    /// List all known relays using the current RelayFinder instance, if available.
    /// Returns an empty vector if the engine has not initialized discovery yet
    /// or if our issuer/id is not set.
    pub fn list_all_relays(&self, include_self: bool) -> Vec<RelayInfo> {
        let span = self.span();
        let _guard = span.enter();
        tracing::info!("[Engine::list_all_relays] include_self={}", include_self);
        let my_id = match self.issuer() {
            Ok(iss) => iss
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string(),
            Err(e) => {
                tracing::warn!("[Engine::list_all_relays] issuer unavailable: {}", e);
                return Vec::new();
            }
        };
        match self.relay_finder.lock().unwrap().clone() {
            Some(finder) => {
                let res = finder.list_all_relays(&my_id, include_self);
                tracing::info!("[Engine::list_all_relays] returning {} relays", res.len());
                res
            }
            None => {
                tracing::warn!("[Engine::list_all_relays] relay_finder not initialized");
                Vec::new()
            }
        }
    }

    /// Fields the receiving engine sets on each message from the DTLS session it arrived on: the
    /// cipher suite (issue #292), protocol version and key exchange group (issue #773).
    const SESSION_FIELDS: [&'static str; 3] =
        ["cipher_suite", "protocol_version", "key_exchange_group"];

    /// Set the session fields in raw JSON bytes, parse the message schema, and route to the router.
    ///
    /// This is the inner routing step that runs after the engine has validated the sender.
    /// Extracted to a standalone function so that it can be unit-tested independently of the full
    /// DTLS handler closure.
    ///
    /// The session fields come only from the session: any the sender put in the message are
    /// removed first, so a sender can't claim a suite or version its session didn't negotiate.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn route_incoming(
        data: &[u8],
        cipher_suite_opt: Option<&str>,
        protocol_opt: Option<&crate::dtls::dtls13::NegotiatedProtocol>,
        router: &Arc<crate::messages::router::Router>,
        issuer: &str,
        from: &NetworkEndpoint,
        custom_handler: Option<&Arc<dyn MessageHandler + Send + Sync>>,
        relay_origin: &crate::relay::relay_origin::RelayOriginCache,
    ) {
        match std::str::from_utf8(data) {
            Ok(s) => {
                let s_with_cipher = match serde_json::from_str::<serde_json::Value>(s) {
                    Ok(serde_json::Value::Object(mut obj)) => {
                        for field in Self::SESSION_FIELDS {
                            obj.remove(field);
                        }
                        let derived = [
                            ("cipher_suite", cipher_suite_opt),
                            ("protocol_version", protocol_opt.map(|p| p.version.as_str())),
                            ("key_exchange_group", protocol_opt.map(|p| p.group.as_str())),
                        ];
                        for (field, value) in derived {
                            if let Some(value) = value {
                                obj.insert(
                                    field.to_string(),
                                    serde_json::Value::String(value.to_string()),
                                );
                            }
                        }
                        serde_json::to_string(&obj).unwrap_or_else(|_| s.to_string())
                    }
                    _ => s.to_string(),
                };
                match from_json_str(&s_with_cipher) {
                    Ok(msg) => {
                        // A message type only a relay may send is dropped unless the sender is one.
                        let sender_id = issuer.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
                        if !crate::messages::router::origin_allowed(&msg, sender_id, |id| {
                            relay_origin.is_relay(id)
                        }) {
                            tracing::warn!(
                                "[Engine::route_incoming] dropping relay-only message from non-relay id={}",
                                sender_id
                            );
                            return;
                        }
                        tracing::info!("[Engine::route_incoming] routing message {:?}", msg);
                        if let Some(h) = custom_handler {
                            router.route(h.as_ref(), &msg, issuer, from);
                        } else {
                            router.route_with_network(DefaultPrintingHandler, &msg, issuer, from);
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            "[Engine::route_incoming] not valid json ({} bytes) {:?}",
                            s_with_cipher.len(),
                            e
                        );
                        DefaultPrintingHandler.on_unimplemented(&Message::Unknown(
                            serde_json::Value::String(s_with_cipher),
                        ));
                    }
                }
            }
            Err(e) => {
                tracing::warn!("[Engine::route_incoming] not UTF-8 {:?}", e);
                DefaultPrintingHandler.on_unimplemented(&Message::Unknown(serde_json::Value::Null));
            }
        }
    }

    /// Install or wrap the DTLS handle_message callback to delegate into the Engine routing logic.
    /// This avoids duplicating the same closure in different Engine start paths.
    fn install_dtls_handler(&self) -> Result<(), BingleError> {
        // Capture safe, shareable state for the handler closure (avoid raw self pointers)
        let connections = self.connections.clone();
        let endpoint_status = self.endpoint_status.clone();
        let pending_responses = self.pending_responses.clone();
        let _ = self.send_via_bingle.lock().unwrap().clone();
        let bingle_api = self.bingle_api.clone();
        let am_relay = self.opts().am_relay;
        let ddb_backend = self.ddb_backend.clone();
        let span = self.span();
        let custom_handler = self.custom_message_handler.lock().unwrap().clone();
        let peer_refusals = self.peer_refusals.clone();
        let relay_origin = self.relay_origin.clone();
        let relay_suspects = self.relay_suspects.clone();

        let router_arc = self.router();

        self.packet_transport
            .set_handle_message(Some(Arc::new(move |server, from, issuer, data| {
                let _guard = span.enter();
                tracing::info!("[Engine::install_dtls_handler][cb] invoked from={} issuer={} bytes={}", from, issuer, data.len());
                let dtls_handler_worker = || -> Result<Option<Vec<u8>>, String> {
                    // Validate identity (opted in and has handle)
                    let sender_id = issuer.trim_end_matches(crate::protocol::ISSUER_SUFFIX).to_string();
                    let api = match bingle_api.upgrade() {
                        Some(a) => a,
                        None => {
                            tracing::error!("[Engine::install_dtls_handler][cb] bingle_api upgrade failed");
                            return Ok(None);
                        }
                    };
                    let handle_opt = api.handle_lookup_by_id(&sender_id);
                    if handle_opt.is_none() {
                        let parsed = std::str::from_utf8(data)
                            .ok()
                            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
                        let claimed_handle = parsed
                            .as_ref()
                            .and_then(|v| v.get("handle").and_then(|hv| hv.as_str()).map(|h| h.to_string()));
                        tracing::warn!(
                            "[Engine::install_dtls_handler][cb] dropping message from unauthenticated id={} handle={}",
                            sender_id,
                            claimed_handle.as_deref().unwrap_or("<missing>")
                        );
                        // Answer a request (one carrying a `tag`) with an explicit refusal, so the
                        // sender can tell refusal from silence (issue #313). Untagged messages
                        // expect no reply, and a refusal carries no `tag`, so two nodes that cannot
                        // authenticate each other never refuse each other's refusals.
                        let request_tag = parsed
                            .as_ref()
                            .and_then(|v| v.get("tag").and_then(|t| t.as_str()).map(|t| t.to_string()));
                        if let Some(tag) = request_tag {
                            let refusal = serde_json::to_value(Fail::unauthenticated(Some(tag)))
                                .unwrap_or(serde_json::Value::Null);
                            let to = from.clone();
                            let to_id = sender_id.clone();
                            // Send off the DTLS receive thread, as router responses are.
                            std::thread::spawn(move || {
                                match api.send_message_to_network(&to, &to_id, refusal, None) {
                                    Ok(true) => tracing::info!("[Engine::install_dtls_handler] sent refusal to unauthenticated id={}", to_id),
                                    Ok(false) => tracing::warn!("[Engine::install_dtls_handler] refusal to unauthenticated id={} was not sent", to_id),
                                    Err(e) => tracing::warn!("[Engine::install_dtls_handler] refusal to unauthenticated id={} failed: {}", to_id, e),
                                }
                            });
                        }
                        return Ok(None);
                    }

                    // 1) Track connection last_seen and the peer id on this
                    //    connection (this message is authenticated), so replies
                    //    can go back over the same connection.
                    if let Ok(mut m) = connections.lock() {
                        use std::collections::hash_map::Entry;
                        let key_from = from
                            .get_key()
                            .expect("direct endpoint key");
                        match m.entry(key_from) {
                            Entry::Occupied(mut e) => {
                                let entry = e.get_mut();
                                entry.last_seen = Instant::now();
                                entry.peer_id = Some(sender_id.clone());
                            }
                            Entry::Vacant(v) => {
                                v.insert(ConnectionEntry {
                                    last_seen: Instant::now(),
                                    peer_id: Some(sender_id.clone()),
                                });
                            }
                        }
                    }

                    // 2) Mark endpoint as working: an arriving application packet confirms reachability
                    if let Some(key) = from.get_key() {
                        if let Ok(mut status_map) = endpoint_status.lock() {
                            tracing::debug!("[Engine::install_dtls_handler][cb] marking endpoint as working: {:?}", key);
                            status_map.insert(key, EndpointStatus {
                                last_checked_timestamp: Instant::now(),
                                is_working: true,
                            });
                        } else {
                            tracing::warn!("[Engine::install_dtls_handler][cb] could not lock endpoint_status");
                        }
                    }

                    // 2b) Any authenticated message from a suspect relay shows it is reachable
                    //     again (#516).
                    if am_relay && relay_suspects.clear(&sender_id) {
                        tracing::info!("[Engine::install_dtls_handler][cb] heard from suspect relay {}; no longer suspect", sender_id);
                    }

                    // No inline DDB handling; use Router + handlers instead

                    // 3) Provide per-message API bindings to router; sender remains as configured by API layer
                    router_arc.set_bingle_api(Some(bingle_api.clone()));
                    // Provide DDB/relay context to router
                    router_arc.set_am_relay(am_relay);
                    router_arc.set_ddb_backend(Some(ddb_backend.clone()));

                    // 4) Engine routing logic (inline to avoid &self)
                    // Try JSON parse to extract the response tag and fulfill waiters. A request's
                    // own `tag` travels with the parsed message into its handler, which echoes it
                    // back as `responseTag` (#675), and its handler gets the sender's endpoint in
                    // `FromStruct::network_source_key` (#682); neither is kept on the router.
                    if let Ok(s) = std::str::from_utf8(data)
                        && let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
                            tracing::info!(
                                "[Engine::install_dtls_handler][cb] checking for request/response tags in {}",
                                crate::messages::LogMessage(&v)
                            );
                            // If this is a response, fulfill waiter by responseTag only.
                            // This has been camelcased
                            let tag_str_opt = v.get("responseTag").and_then(|vv| vv.as_str());
                            if tag_str_opt.is_some() {
                                Engine::record_peer_refusal(&peer_refusals, &sender_id, &v);
                            }
                            if let Some(tag_str) = tag_str_opt {
                                if let Ok(tag_uuid) = Uuid::parse_str(tag_str) {
                                    if let Ok(map) = pending_responses.lock() {
                                        if let Some(wait) = map.get(&tag_uuid) {
                                            if let Ok(mut g) = wait.0.lock() {
                                                tracing::info!("[Engine::install_dtls_handler][cb] got response, returning");
                                                g.responded = true;
                                                g.response = Some(v.clone());
                                                wait.1.notify_all();
                                                return Ok(None); // consumed by waiter; do not forward
                                            }
                                            else {
                                                tracing::warn!("[Engine::install_dtls_handler][cb] could not lock response waiter");
                                                return Err("could not lock response waiter".to_string());
                                            }
                                        }
                                        else {
                                            // A response arriving after its waiter timed out: drop it
                                            // (issue #278). It was already ACKed by the transport.
                                            tracing::debug!("[Engine::install_dtls_handler][cb] no waiter found for responseTag={}; dropping late response", tag_str);
                                            return Ok(None);
                                        }
                                    }
                                    else {
                                        tracing::warn!("[Engine::install_dtls_handler][cb] pending_responses lock poisoned, ignoring response");
                                        return Err("pending_responses lock poisoned".to_string());
                                    }
                                }
                                else {
                                    tracing::warn!("[Engine::install_dtls_handler][cb] invalid responseTag={}", tag_str);
                                    return Err("invalid responseTag".to_string());
                                }
                            }
                            // No response tag is normal assuming we are an outbound message
                        }

                    // What the DTLS session with this endpoint negotiated
                    let cipher_suite_opt: Option<String> = server.get_cipher_suite(from);
                    let protocol_opt = server.get_negotiated_protocol(from);

                    // Route through the message framework for internal handlers (triangle tests etc.)
                    // Use a custom handler when injected (e.g. for tests), otherwise DefaultPrintingHandler.
                    Engine::route_incoming(
                        data,
                        cipher_suite_opt.as_deref(),
                        protocol_opt.as_ref(),
                        &router_arc,
                        issuer,
                        from,
                        custom_handler.as_ref(),
                        &relay_origin,
                    );

                    // Do not delegate to any previously-registered handler from API
                    // this replaces the handler
                    Ok(Some(data.to_vec()))
                };

                dtls_handler_worker()
            })));
        Ok(())
    }

    /// Record a refusal (issue #313) when `response` is a peer's `fail` answer refusing to
    /// authenticate us, replacing any earlier refusal from the same peer. Returns whether one was
    /// recorded.
    fn record_peer_refusal(
        store: &Mutex<Vec<crate::api::bingle_api::PeerRefusal>>,
        peer_id: &str,
        response: &serde_json::Value,
    ) -> bool {
        let Some(reason) = Fail::reason_of(response) else {
            return false;
        };
        if reason != crate::api::bingle_api::REFUSAL_UNAUTHENTICATED {
            return false;
        }
        tracing::warn!(
            "[Engine::install_dtls_handler] peer {} refused our request: it cannot authenticate this account ({})",
            peer_id,
            reason
        );
        let Ok(mut g) = store.lock() else {
            return false;
        };
        g.retain(|r| r.peer_id != peer_id);
        g.push(crate::api::bingle_api::PeerRefusal {
            peer_id: peer_id.to_string(),
            reason,
        });
        true
    }

    /// Start the engine using the provided StartOptions.
    /// Implements static endpoint path or STUN-based discovery when not provided.
    pub fn start(&self, options: &StartOptions) -> Result<(), BingleError> {
        let span = self.span();
        let _guard = span.enter();
        // Keep a copy of options
        *self.options.write().unwrap() = options.clone();

        if let Some(static_addr) = options.static_ip {
            return self.start_with_addr(options, static_addr);
        }

        // STUN path
        self.set_state_field(EngineState::StunIdentify);

        // Bind UDP on every local address of the configured family; the OS assigns an ephemeral port
        let mut mux0 = UdpNetworkMux::bind_all(0, self.opts().ip_family)
            .map_err(|e| BingleError::Other(format!("Failed to bind UDP mux: {}", e)))?;
        self.attach_nat64(&mux0);
        self.apply_test_routes(&mux0);
        let _local_addr: SocketAddr = mux0
            .local_addr()
            .map_err(|e| format!("Failed to get local addr: {}", e))?;

        // Use the pre-configured DTLS instance provided by the API and install message handler
        // We'll detect RelayTriangleTest3 to unblock waiters while still routing to default
        let triangle_signal: Arc<(Mutex<bool>, Condvar)> =
            Arc::new((Mutex::new(false), Condvar::new()));
        let _triangle_signal_clone = triangle_signal.clone();
        // Install the common DTLS handler wrapper
        self.install_dtls_handler()?;

        // Install STUN endpoint finder and hook into mux STUN handler
        let finder: Arc<Mutex<Box<dyn StunEndpointFinder + Send + Sync>>> =
            Arc::new(Mutex::new(Box::new(StunEndpointFinderImpl::new())));
        // Hook STUN packets directly to the finder via a capturing closure
        let finder_for_stun = finder.clone();
        mux0.set_handle_stun(Some(Arc::new(
            move |source: &dyn NetworkMux, from: &SocketAddr, data: &[u8]| {
                let _ = source.as_any(); // silence unused param warning
                if let Ok(mut guard) = finder_for_stun.lock() {
                    guard.process_packet(*from, data);
                }
            },
        )));

        // Configure TURN ChannelData handler based on role (relay vs client)
        tracing::info!("[Engine] set_handle_turn from start");
        let th = self.create_turn_handler();
        mux0.set_handle_turn(Some(&th));

        // Now wrap mux in Arc
        let mut mux0 = mux0;
        mux0.span = self.span();
        let mux = Arc::new(mux0);

        // Start mux thread first so DTLS accept loop can receive
        mux.start()
            .map_err(|e| BingleError::Other(format!("Failed to start UDP mux: {}", e)))?;

        // Start DTLS with mux so that we can send/receive triangle messages over DTLS if needed later
        self.packet_transport
            .dtls()
            .start(mux.clone())
            .map_err(|e| BingleError::Other(format!("Failed to start DTLS: {}", e)))?;

        // Persist mux, STUN finder, and triangle wait handle before initializing STUN
        *self.mux.lock().unwrap() = Some(mux.clone());
        *self.stun.lock().unwrap() = Some(finder.clone());
        // Store triangle wait handle for later awaits
        *self.triangle_wait.lock().unwrap() = Some((triangle_signal, Instant::now()));

        // After DTLS and mux are running, configure and start STUN finder logic
        self.start_stun_find(options, &finder, &mux)?;
        Ok(())
    }

    pub(crate) fn initialize_relay(&self) {
        let span = self.span();
        let _guard = span.enter();
        tracing::info!("[Engine::initialize_relay] starts for {:?}", self.issuer);

        let finder_arc = match self.relay_finder.lock().unwrap().clone() {
            Some(f) => f,
            None => {
                tracing::error!(
                    "[Engine::initialize_relay] relay_finder not initialized; cannot proceed"
                );
                return;
            }
        };

        self.set_relay_state(
            RelayState::Off,
            "initialize_relay: starting sequence (set Off before delay)",
        );

        tracing::info!("[Engine::initialize_relay] using existing RelayFinder");

        let finder = &*finder_arc;

        // Determine our id for exclusion
        let my_id = if let Some(iss) = self.issuer.get().map(|s| s.as_str()) {
            iss.trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string()
        } else {
            self.opts().handle.clone()
        };
        tracing::info!("[Engine::initialize_relay] resolved my_id={}", my_id);

        let mut all_relays = finder.list_all_relays(&my_id, true);
        if !all_relays.iter().any(|r| r.id() == my_id) {
            let addr = self
                .last_public_addr4()
                .unwrap_or_else(|| "0.0.0.0:0".parse().expect("valid fallback addr"));
            if let Some(signing_key) = self.get_signing_key() {
                let record = AdvertRecord::new(
                    my_id.clone(),
                    Some(InetSocketAddress::from(SocketAddr::V4(addr))),
                    Some(true),
                    None,
                    None,
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    &signing_key,
                );
                all_relays.push(RelayInfo::root_with(
                    record,
                    Some(RelayState::Starting),
                    None,
                ));
            }
        }

        // Count peer states (excluding self)
        let (avail_cnt, starting_cnt) = count_peer_states(finder, &my_id);
        tracing::info!(
            "[Engine::initialize_relay] peer states after load: available={} starting={}",
            avail_cnt,
            starting_cnt
        );

        // Build peer id list including self for the mutex
        tracing::info!(
            "[Engine::initialize_relay] discovered {:?} relays (including self)",
            all_relays
        );
        let mut ids: Vec<String> = all_relays
            .iter()
            .filter(|r| r.state != Some(RelayState::Off))
            .map(|r| r.id().to_string())
            .collect();
        ids.sort();
        ids.dedup();
        tracing::info!(
            "[Engine::initialize_relay] mutex participants: {}",
            ids.len()
        );

        // Build the distributed mutex with its message-transport wiring (kept in
        // the relay_init_mutex submodule to keep this method focused). It replies
        // over the live connection a peer is on (via the connections map) rather
        // than re-resolving the id through the relay DDB.
        let mtx = relay_init_mutex::build(
            my_id.clone(),
            ids,
            self.bingle_api.clone(),
            self.connections.clone(),
        );
        *self.relay_init_mutex.lock().unwrap() = Some(Arc::new(mtx));
        tracing::info!("[Engine::initialize_relay] created distributed mutex");

        // Use the mutex to serialize initialization of the DDB one node at a time.
        // NOTE: fetch the handle via distributed_mutex() so the relay_init_mutex field guard is
        // NOT held across the blocking m.acquire() below — otherwise the inbound grant handler
        // (mutex_handle_response), which needs the same field lock, deadlocks.
        let ddb_backend_arc = self.ddb_backend.clone();
        let roots_copy = all_relays.clone();
        if let Some(m) = self.distributed_mutex() {
            let finder_arc_for_mtx = finder_arc.clone();
            let my_id_for_mtx = my_id.clone();
            m.acquire(|| {
                self.set_relay_state(RelayState::Starting, "initialize_relay: mark self Starting before peer discovery and coordination");
                tracing::info!("[Engine::initialize_relay] entering CS: relay state set to Starting: {}", my_id_for_mtx);

                // Re-count peer states under the mutex to decide initialization strategy
                finder_arc_for_mtx.clear_state_cache();
                finder.list_all_relays(&my_id, true);
                tracing::info!("[Engine::initialize_relay] cleared finder state cache");
                let (avail_cnt, starting_cnt) = count_peer_states(&*finder_arc_for_mtx, &my_id_for_mtx);
                tracing::info!("[Engine::initialize_relay] Peer state count: available={}, starting={}", avail_cnt, starting_cnt);
                if avail_cnt == 0 {
                    tracing::info!("[Engine::initialize_relay] No peers available; initializing DDB directly");
                    // No available peers: upsert roots into backend as bootstrap
                    if let Ok(mut b) = ddb_backend_arc.lock() {
                        for r in &roots_copy {
                            b.upsert(r.advert_record.clone());
                        }
                        tracing::info!("[Engine::initialize_relay] upserted {} root relay record(s) into backend", roots_copy.len());
                    } else {
                        tracing::warn!("[Engine::initialize_relay] failed to lock ddb_backend during upsert");
                    }
                } else {
                    // Peers available: start DDB load from a peer
                    // Choose a preferred root peer (not self)
                    let relays = finder_arc_for_mtx.list_root_relays(&my_id_for_mtx, false);
                    if let Some(first) = relays.first() {
                        let peer_id: String = first.id().to_string();
                        // Reset signon signal before starting load
                        self.reset_signon_complete();
                        let count_res = self.ddb_client().start_load_from_peer(&peer_id);
                        match count_res {
                            Ok(n) => {
                                *self.peer_ddb_records.lock().unwrap() = Some(n);
                                self.set_relay_state(RelayState::Loading, "initialize_relay: started DDB load from peer");
                                tracing::info!("[Engine::initialize_relay] started DDB load from peer {} with {} records", peer_id, n);

                                // Wait for signon to complete (signaled from MessageHandler::on_ddb_signon_response)
                                if !self.await_signon_complete(Duration::from_secs(60)) {
                                    tracing::warn!("[Engine::initialize_relay] Timed out waiting for signon completion");
                                }

                                // After loading the peer's DDB state, upsert an AdvertRecord
                                // for ourselves so the DDB contains both the old state and our
                                // new relay entry.
                                let self_addr = self
                                    .last_public_addr4()
                                    .unwrap_or_else(|| "0.0.0.0:0".parse().expect("valid fallback addr"));
                                let self_host = self_addr.ip().to_string();
                                let date = self.advert_dates.next_date();
                                let endpoint = Some(InetSocketAddress { host: self_host, port: self_addr.port() });
                                let self_rec = if let Some(sk) = self.get_signing_key() {
                                    AdvertRecord::new(
                                        my_id_for_mtx.clone(),
                                        endpoint,
                                        Some(true),
                                        None,
                                        None,
                                        date,
                                        &sk,
                                    )
                                } else {
                                    AdvertRecord::new_unsigned(
                                        my_id_for_mtx.clone(),
                                        endpoint,
                                        Some(true),
                                        None,
                                        None,
                                        date,
                                    )
                                };
                                if let Ok(mut b) = ddb_backend_arc.lock() {
                                    b.upsert(self_rec);
                                    tracing::info!(
                                        "[Engine::initialize_relay] upserted self AdvertRecord into DDB after peer load (id={})",
                                        my_id_for_mtx
                                    );
                                } else {
                                    tracing::warn!("[Engine::initialize_relay] failed to lock ddb_backend for self upsert after peer load");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("[Engine::initialize_relay] start_load_from_peer failed for {}: {}", peer_id, e);
                            }
                        }
                    } else {
                        tracing::warn!("[Engine::initialize_relay] no peer selected for DDB load");
                    }
                }
                // Need to await DDB load complete here and signon response
                tracing::info!("[Engine::initialize_relay] relay initialization CS complete {}", my_id_for_mtx);
            });
            // After critical section completes, mark as Available
            self.set_relay_state(
                RelayState::Available,
                "initialize_relay: DDB initialized under mutex",
            );
            tracing::info!(
                "[Engine::initialize_relay] stage complete: DDB initialized and relay marked Available"
            );
            self.start_relay_permission_refresh();
            self.start_advert_expiry_sweep();
        }
        tracing::info!("[Engine::initialize_relay] complete for {:?}", self.issuer);
    }

    fn start_with_addr(
        &self,
        _options: &StartOptions,
        bind_addr: SocketAddr,
    ) -> Result<(), BingleError> {
        tracing::info!("[Engine] start_with_addr: bind_addr={:?}", bind_addr);

        let Some(static_ip4) = Self::static_ip4(&self.opts()) else {
            return Err(BingleError::Other(
                "start_with_addr needs an IPv4 static_ip (an IPv6 static endpoint is static_ip6)"
                    .to_string(),
            ));
        };
        self.set_last_public_addr4(Some(static_ip4));

        // Always bind UDP to every local address of the configured family at <port>, so that we
        // listen on all interfaces even when a static external IP is configured. The static
        // address is used for signaling and routing outside any firewall, not for local bind.
        let port = bind_addr.port();
        let family = self.opts().ip_family;
        tracing::info!(
            "[Engine] start_with_addr: requested={:?} binding port {} family {}",
            bind_addr,
            port,
            family
        );

        let mut mux0 = UdpNetworkMux::bind_all(port, family)
            .map_err(|e| BingleError::Other(format!("Failed to bind UDP mux: {}", e)))?;
        self.attach_nat64(&mux0);
        self.apply_test_routes(&mux0);
        // Determine the concrete local address after bind (handles port 0)
        let _local_addr: SocketAddr = mux0
            .local_addr()
            .map_err(|e| BingleError::Other(format!("Failed to get local addr: {}", e)))?;

        // Install the common DTLS handler wrapper
        self.install_dtls_handler()?;

        // Configure TURN ChannelData handler based on role (relay vs client)
        tracing::info!("[Engine] set_handle_turn from start_with_addr");
        let th = self.create_turn_handler();
        mux0.set_handle_turn(Some(&th));

        // Now wrap mux in Arc
        let mut mux0 = mux0;
        mux0.span = self.span();
        let mux = Arc::new(mux0);

        // Start the UDP mux background loop first
        mux.start()
            .map_err(|e| BingleError::Other(format!("Failed to start UDP mux: {}", e)))?;

        // Start DTLS accept loop with the mux
        self.packet_transport
            .dtls()
            .start(mux.clone())
            .map_err(|e| BingleError::Other(format!("Failed to start DTLS: {}", e)))?;

        // Initialize the relay finder now that we have a known static address.
        let app_id_opt = self.opts().app_id.or_else(|| {
            std::env::var("BINGLE_APP_ID")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
        });
        if let Some(app_id) = app_id_opt {
            let cfg = self.opts().algo_provider_config.clone();
            let api = match self.bingle_api.upgrade() {
                Some(a) => a,
                None => {
                    let err = "bingle_api upgrade failed for accounts cache".to_string();
                    tracing::error!("[Engine::start_with_addr] {}", err);
                    return Err(BingleError::Other(err));
                }
            };
            let cache = api.get_accounts_cache();
            let discover = crate::relay::discovery::indexer_discover_closure(app_id, cfg, cache);
            let finder = RelayFinder::new(self.bingle_api.clone(), discover);
            tracing::info!("[Engine::start_with_addr] RelayFinder constructed");
            *self.relay_finder.lock().unwrap() = Some(Arc::new(finder));
        }

        self.set_nat_type(NatType::FullCone);
        let static_addr = self
            .opts()
            .static_ip
            .expect("start_with_address when no static address");

        match self.bingle_api.upgrade() {
            Some(api) => {
                if let Err(e) = api.ddb_register_ip(static_addr, false) {
                    tracing::warn!(
                        "[Engine::start_with_addr] initial ddb_register_ip(false) failed: {}",
                        e
                    );
                }
            }
            None => {
                tracing::error!(
                    "[Engine::start_with_addr] bingle_api upgrade failed for initial ddb_register_ip"
                );
            }
        }

        // Publish the mux before spawning the relay-init thread below. That thread reaches back
        // into this Engine, so every plain-field write here must happen-before the spawn; assigning
        // self.mux after the spawn would be a data race with the background thread.
        *self.mux.lock().unwrap() = Some(mux);

        if self.opts().am_relay {
            if self.relay_finder.lock().unwrap().is_some() {
                let span = self.span();
                let api_weak = self.bingle_api.clone();
                std::thread::spawn(move || {
                    let _guard = span.enter();
                    let Some(api) = api_weak.upgrade() else {
                        tracing::warn!(
                            "[Engine::start_with_addr] api dropped, skipping background process"
                        );
                        return;
                    };
                    api.with_engine(&mut |e| e.initialize_relay());

                    tracing::info!(
                        "[Engine::start_with_addr] second ddb_register_ip {}, true",
                        static_addr
                    );
                    if let Err(e) = api.ddb_register_ip(static_addr, true) {
                        tracing::warn!(
                            "[Engine::start_with_addr] second ddb_register_ip({}, true) failed: {}",
                            static_addr,
                            e
                        );
                    } else {
                        tracing::info!(
                            "[Engine::start_with_addr] relay DDB registration successful: {}",
                            static_addr
                        );
                    }
                    api.set_state(EngineState::Registered);
                    api.notify_listening(true, NatType::FullCone);
                });
            } else {
                tracing::warn!(
                    "[Engine::start_with_addr] app_id not configured; skipping relay discovery and marking Available directly"
                );
                self.set_relay_state(
                    RelayState::Available,
                    "start_with_addr: no app_id; skipping discovery",
                );
                self.notify_listening(true);
                self.set_state_internal(EngineState::Registered);
            }
        } else {
            self.notify_listening(true);
            self.set_state_internal(EngineState::Registered);
        }

        tracing::info!("[Engine] start_with_addr: done");
        Ok(())
    }

    fn on_stun_consistent(&self, public_addr: Option<SocketAddr>) {
        // Spawn a worker thread to process STUN-consistent follow-up to avoid blocking inbound packet path
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] on_stun_consistent: api dropped, skipping process");
                return;
            };
            api.with_engine(&mut |e| e.stun_consistent_process(public_addr));
        });
    }

    /// Clear any in-progress candidate IP-change debounce (flap resolved / no longer relevant).
    fn clear_pending_ip_change(&self) {
        if let Ok(mut g) = self.pending_ip_change.lock() {
            *g = None;
        }
    }

    /// Classify a newly observed STUN-consistent `new_addr` against the committed `prev_addr`,
    /// advancing the IP-change debounce counter as a side effect. See `PublicAddrChange` and
    /// issue #40. A port-only change on a stable IP is never a reset; a genuinely new IP is
    /// debounced over `PENDING_IP_CHANGE_POLLS` polls before it counts as a confirmed change.
    fn classify_public_addr_change(
        &self,
        prev_addr: Option<SocketAddrV4>,
        new_addr: Option<SocketAddrV4>,
    ) -> PublicAddrChange {
        // No prior address: this is a first identification, not a change.
        let Some(prev) = prev_addr else {
            self.clear_pending_ip_change();
            return PublicAddrChange::Unchanged;
        };

        match new_addr {
            // Address lost entirely — a genuine change; reset immediately (not debounced).
            None => {
                self.clear_pending_ip_change();
                PublicAddrChange::Reset
            }
            // Identical address — nothing changed.
            Some(new) if new == prev => {
                self.clear_pending_ip_change();
                PublicAddrChange::Unchanged
            }
            // Same IP, different port — benign symmetric-NAT port remap. Do not tear down.
            Some(new) if new.ip() == prev.ip() => {
                self.clear_pending_ip_change();
                tracing::info!(
                    "[Engine] STUN port-only change {:?} -> {:?} (IP stable); keeping listening, no reset",
                    prev,
                    new
                );
                PublicAddrChange::PortOnly
            }
            // New IP — debounce: require it to persist for PENDING_IP_CHANGE_POLLS polls.
            Some(new) => {
                let Ok(mut g) = self.pending_ip_change.lock() else {
                    // Lock poisoned: err on the side of not tearing down.
                    return PublicAddrChange::PendingIpDebounce;
                };
                let count = match *g {
                    Some((ip, n)) if ip == *new.ip() => n + 1,
                    _ => 1,
                };
                if count >= PENDING_IP_CHANGE_POLLS {
                    *g = None;
                    tracing::warn!(
                        "[Engine] STUN IP change {:?} -> {:?} confirmed after {} polls; resetting",
                        prev,
                        new,
                        count
                    );
                    PublicAddrChange::Reset
                } else {
                    *g = Some((*new.ip(), count));
                    drop(g);
                    tracing::info!(
                        "[Engine] STUN IP change candidate {:?} -> {:?} ({}/{} polls); waiting for stability before reset",
                        prev,
                        new,
                        count,
                        PENDING_IP_CHANGE_POLLS
                    );
                    self.schedule_pending_ip_confirm(new);
                    PublicAddrChange::PendingIpDebounce
                }
            }
        }
    }

    /// Confirm the pending public IP change to `new` after [`PENDING_IP_CONFIRM_DELAY`], unless
    /// another IPv4 STUN report comes first (issue #721). The finder reports only changes, so no
    /// report means its repolls still map to `new`.
    fn schedule_pending_ip_confirm(&self, new: SocketAddrV4) {
        use std::sync::atomic::Ordering;
        let generation = self.ipv4_report_generation.load(Ordering::SeqCst);
        let delay = self
            .pending_ip_confirm_delay
            .lock()
            .map(|g| *g)
            .unwrap_or(PENDING_IP_CONFIRM_DELAY);
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            std::thread::sleep(delay);
            let Some(api) = api_weak.upgrade() else {
                return;
            };
            api.with_engine(&mut |e| e.confirm_pending_ip_change(new, generation));
        });
    }

    /// Commit the pending public IP change to `new` when it is still pending, no IPv4 STUN report
    /// has come since `generation`, and IPv4 STUN still agrees on an address (issue #721): as if
    /// the remaining polls had been reported, which resets and re-registers on the new address.
    fn confirm_pending_ip_change(&self, new: SocketAddrV4, generation: u64) {
        use std::sync::atomic::Ordering;
        if self.ipv4_report_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if !matches!(
            self.stun_v4_state(),
            crate::stun::StunState::Consistent | crate::stun::StunState::Single
        ) {
            return;
        }
        {
            let Ok(mut g) = self.pending_ip_change.lock() else {
                return;
            };
            match *g {
                Some((ip, _)) if ip == *new.ip() => {
                    *g = Some((ip, PENDING_IP_CHANGE_POLLS - 1));
                }
                _ => return,
            }
        }
        tracing::info!(
            "[Engine] STUN IP change to {} unchanged for {:?}; confirming",
            new,
            self.pending_ip_confirm_delay
                .lock()
                .map(|g| *g)
                .unwrap_or(PENDING_IP_CONFIRM_DELAY)
        );
        self.stun_consistent_process(Some(SocketAddr::V4(new)));
    }

    /// Test helper: shorten the wait before a pending public IP change is confirmed.
    pub fn test_set_pending_ip_confirm_delay(&self, delay: Duration) {
        if let Ok(mut g) = self.pending_ip_confirm_delay.lock() {
            *g = delay;
        }
    }

    fn stun_consistent_process(&self, public_addr: Option<SocketAddr>) {
        tracing::info!("[Engine] on_stun_consistent: public_addr={:?}", public_addr);

        // This path drives the IPv4 state. An IPv6 address belongs to the IPv6 state, and must
        // never be compared with the IPv4 address, which would read a change of family as a NAT
        // rebind and tear the IPv4 session down (issue #498).
        if let Some(addr) = public_addr
            && crate::stun::AddrFamily::of(&addr) == crate::stun::AddrFamily::V6
        {
            tracing::info!(
                "[Engine] on_stun_consistent: {} is IPv6; updating the IPv6 state only",
                addr
            );
            self.stun_v6_process(crate::stun::StunState::Consistent, Some(addr));
            return;
        }

        // IPv4 answers: if registration went over IPv6 meanwhile, go back to IPv4 (issue #551).
        let returned_to_ipv4 =
            public_addr.is_some() && self.return_relays_to_ipv4("IPv4 STUN answered");

        // A Consistent result means the NAT is no longer symmetric (a network change): forget
        // Symmetric so the triangle test classifies it afresh (issue #600).
        if self.nat_type() == NatType::Symmetric {
            tracing::info!("[Engine] on_stun_consistent: no longer symmetric; NAT type Unknown");
            self.set_nat_type(NatType::Unknown);
        }

        // Detect a public-address change that warrants tearing down and re-handshaking. A
        // port-randomising (symmetric) NAT flaps the mapped port on every STUN poll while the
        // public IP stays constant; reacting to each with a full reset traps the engine in an
        // endless teardown/re-listen loop (listening stuck false, NAT Unknown — issue #40). So a
        // port-only change on a stable IP is treated as benign endpoint churn (no reset), and a
        // genuinely new IP is debounced over several polls before we commit to the reset.
        // IPv6 went to the IPv6 state above, so what is left is IPv4.
        let public_addr = public_addr.and_then(crate::util::ip_addr::ipv4_socket_addr);
        let prev_addr = self.last_public_addr4();
        let change = self.classify_public_addr_change(prev_addr, public_addr);
        // The seen list follows the address, to know which NAT each IPv4 send went through (#721).
        self.observe_public_ipv4_for_seen_endpoints(prev_addr, public_addr, change);
        let addr_changed = change == PublicAddrChange::Reset;
        if addr_changed {
            tracing::warn!(
                "[Engine] public address changed: {:?} -> {:?}; resetting peers",
                prev_addr,
                public_addr
            );
            self.set_state_field(EngineState::TrianglePing);
            self.set_nat_type(NatType::Unknown);
            self.notify_listening(false);
            // Our relay registration is tied to the old public address; stop refreshing it.
            self.stop_relay_keep_alive();
            // Forget all DTLS peer connections so fresh handshakes are performed.
            self.packet_transport.dtls().forget_peers();
            // Clear engine-level connection tracking.
            if let Ok(mut conns) = self.connections.lock() {
                conns.clear();
            }
            // A triangle test 3 for the old address says nothing about the new one (#705).
            self.forget_ipv4_triangle();
        }

        // Commit the observed public address — except while an IP change is still being debounced,
        // where we must keep the previously committed address so the debounce can accumulate
        // across polls (otherwise the candidate becomes "current" and never confirms). Issue #40.
        if change != PublicAddrChange::PendingIpDebounce {
            self.set_last_public_addr4(public_addr);
        }

        // On a public-endpoint change while we were already registered, re-register with the
        // same relay on the new mapping directly (no re-discovery) to restart the keep-alive.
        // The previous registration and keep-alive were torn down above because they were bound
        // to the old address. Using the remembered relay avoids a full triangle re-drive (which
        // needs the indexer/app_id) when we already know our relay. See last_registered_relay.
        if addr_changed {
            let remembered = self.last_registered_relay.lock().unwrap().clone();
            if let Some(relay) = remembered {
                tracing::info!(
                    "[Engine] public endpoint changed; re-registering with remembered relay {:?} (id={}) on new mapping",
                    self.relay_addr(&relay),
                    relay.id()
                );
                if self.reregister_or_switch(relay) {
                    // The registration says nothing about the new address's NAT: test it, or a
                    // device that moved networks keeps the old network's type until a restart
                    // (issue #721).
                    self.retest_ipv4_after_move(public_addr);
                    return;
                }
            }
        }

        // IPv4 came back while registered over IPv6: register over IPv4 with the same home relay
        // at once, as on an endpoint change, rather than waiting for the app to come to the
        // foreground (issue #707). The registration stays in the IPv4 family
        // `return_relays_to_ipv4` chose, and stores the IPv4 type it reports in place of the
        // `NoConnection` left from while IPv4 was down. The family ranking (issue #601) then moves
        // it to IPv6 if IPv6 ranks better. Without a remembered relay that has an IPv4 address,
        // the triangle test below registers as on a first start.
        if returned_to_ipv4 && !addr_changed {
            // A relay remembered from a registration over IPv6 can carry its IPv6 address in
            // place of the IPv4 one, so it is used only with a real IPv4 address.
            let remembered = self
                .last_registered_relay
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .filter(|r| {
                    r.address_for(crate::stun::AddrFamily::V4)
                        .is_some_and(|a| a.is_ipv4())
                });
            if let Some(relay) = remembered {
                tracing::info!(
                    "[Engine] IPv4 back; re-registering over IPv4 with home relay (id={})",
                    relay.id()
                );
                // An IPv4 STUN server answered, so IPv4 peers can be reached: without this, the
                // registration could still go to the relay's IPv6 address (issue #659) when no
                // other IPv4 send has gone out since the loss.
                self.nat64().note_ipv4_reached();
                if self.register_with_relay_in_family(Some(relay)) {
                    return;
                }
            }
        }

        // Transition to TrianglePing and perform the relay triangle test.
        //
        // The triangle handshake is normally one-shot: once we've begun it (raw state
        // TrianglePing) we don't re-run it. There are two exceptions:
        //   - the public endpoint changed (`addr_changed`) — e.g. a network reconnection that
        //     rebound us to a new IP:port. The previous triangle result, NAT mapping and relay
        //     registration are all tied to the old address, so we always re-run the full triangle
        //     test against the new endpoint rather than trusting the stale registration.
        //   - it is still genuinely pending (derived state still TrianglePing, not progressed to
        //     NATRestricted/EndpointAvailable/Registered) and has been for longer than
        //     REGISTER_WATCHDOG, so a relay that failed to answer the first TriangleTest1 can
        //     self-heal instead of leaving us stranded.
        if !addr_changed && self.state_field() == EngineState::TrianglePing {
            let stuck = self.state() == EngineState::TrianglePing;
            let stale = self
                .register_attempt_at
                .lock()
                .unwrap()
                .map(|t| t.elapsed() >= REGISTER_WATCHDOG)
                .unwrap_or(false);
            if !stuck || !stale {
                tracing::info!(
                    "[Engine] triangle test in progress (stuck={}, stale={}); not re-driving",
                    stuck,
                    stale
                );
                return;
            }
            tracing::warn!(
                "[Engine] triangle test pending > {:?}; re-driving TriangleTest1",
                REGISTER_WATCHDOG
            );
        }

        let prev = self.state_field();
        self.set_state_field(EngineState::TrianglePing);
        *self.register_attempt_at.lock().unwrap() = Some(Instant::now());
        tracing::info!("[Engine] state change: {:?} -> TrianglePing", prev);
        #[allow(unused)]
        {}

        // Do NOT mark EndpointAvailable here; proceed with the triangle process and only
        // transition to EndpointAvailable once TriangleTest3 is observed.

        // Create/use a RelayFinder and use find_relay to obtain our relay address.
        // For now, discovery is stubbed to the provided public_addr (if any) and RelayCheck always returns available.
        let mut relay_target: Option<RelayInfo> = None;
        if let Some(addr) = public_addr {
            let _a2 = addr;
            // Use our id (Algorand address) for relay selection, not the user-visible handle.
            // Prefer the issuer set earlier by BingleApiImpl::start (issuer = id + ISSUER_SUFFIX).
            let my_id: String = if let Some(iss) = self.issuer.get().map(|s| s.as_str()) {
                iss.trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                    .to_string()
            } else {
                // Fallback: if issuer is not set, use the handle (best-effort; may yield suboptimal selection).
                self.opts().handle.clone()
            };

            // Reuse an existing RelayFinder when we already have one: it caches discovered root
            // relays (refreshed by its own TTLs), so re-driving the triangle test — e.g. after a
            // reconnection with a changed public endpoint — does not rebuild it from scratch. Only
            // build a fresh finder via indexer discovery when we have none. Reuse also lets tests
            // inject a finder to exercise this path without the indexer.
            let finder: Arc<RelayFinder> = if let Some(existing) =
                self.relay_finder.lock().unwrap().clone()
            {
                existing
            } else {
                // Use the real BingleApi provided via router
                let api = self.bingle_api.clone();
                // Use Indexer-based discovery when available. Prefer app_id from StartOptions;
                // fallback to env var for legacy tests.
                let discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync> = {
                    let opt_app_id = self.opts().app_id;
                    let opt_cfg = self.opts().algo_provider_config.clone();
                    let app_id_opt = opt_app_id.or_else(|| {
                        std::env::var("BINGLE_APP_ID")
                            .ok()
                            .and_then(|s| s.parse::<u64>().ok())
                    });
                    if let Some(app_id) = app_id_opt {
                        let api = match self.bingle_api.upgrade() {
                            Some(a) => a,
                            None => {
                                tracing::error!(
                                    "[Engine::stun_consistent_process] bingle_api upgrade failed for accounts cache"
                                );
                                return;
                            }
                        };
                        let cache = api.get_accounts_cache();
                        crate::relay::discovery::indexer_discover_closure(app_id, opt_cfg, cache)
                    } else {
                        // No app id and no injected/cached finder: we cannot discover a relay.
                        // Log and bail rather than panic — a hard panic here crashes the engine
                        // worker thread on a recoverable condition. A later STUN event or the
                        // registration watchdog will retry. Mirrors register_with_relay's handling
                        // of the same missing-app_id case.
                        tracing::warn!(
                            "[Engine::stun_consistent_process] no app id and no relay finder; cannot discover relay"
                        );
                        return;
                    }
                };
                Arc::new(RelayFinder::new(api.clone(), discover))
            };

            // If configured as a relay, update the in-memory DDB with all root relays discovered
            if self.opts().am_relay {
                let roots = finder.list_root_relays(&my_id, true);
                tracing::info!(
                    "[Engine::stun_consistent_process] discovered {} root relays (excluding self)",
                    roots.len()
                );
                self.upsert_roots_into_backend(&roots);
                tracing::info!(
                    "[Engine::stun_consistent_process] upserted root relays into backend"
                );
            }

            let relay = finder.find_relay(&my_id);
            if let Ok(r) = relay {
                relay_target = Some(r.clone());
                tracing::info!("[Engine] chosen relay {} (id={})", r.address(), r.id());
            } else {
                tracing::warn!("[Engine] no relay found; setting NoConnection");
                self.set_nat_type(NatType::NoConnection);
                self.set_state_field(EngineState::StunIdentify);
                self.notify_listening(false);
                self.reset_stun_finder();
                return;
            }
            *self.relay_finder.lock().unwrap() = Some(finder);
        }

        // Send TriangleTest1 to the discovered relay using the Bingle API callback if installed
        if let Some(target) = relay_target {
            if let Ok(mut g) = self.triangle_relay.lock() {
                *g = Some(target.clone());
            }
            // The IPv6 test can go to the same relay now it is known, and goes first so a reachable
            // IPv6 address is published as early as possible (#643; a no-op unless the option is
            // on or the IPv6 mapping isn't consistent yet).
            self.maybe_start_ipv6_triangle();
            self.send_ipv4_triangle_test1(&target, public_addr);
        } else {
            tracing::warn!(
                "[Engine][WARN] TrianglePing path active but no destination to send TriangleTest1; setting NoConnection"
            );
            self.set_nat_type(NatType::NoConnection);
            self.set_state_field(EngineState::StunIdentify);
            self.notify_listening(false);
            self.reset_stun_finder();
        }
    }

    /// Send `TriangleTest1` for the public IPv4 endpoint `public_addr` to `target`, over IPv4, and
    /// wait for the response on a thread. Without a public address, the relay's own address is
    /// sent as the endpoint to check, as before.
    fn send_ipv4_triangle_test1(&self, target: &RelayInfo, public_addr: Option<SocketAddrV4>) {
        let to_addr = target.address();
        let checking_ep = public_addr.map(SocketAddr::V4).unwrap_or(to_addr);
        // Only sends that may have gone through the NAT under test can fake its result (#721).
        let seen = self.ipv4_test_seen_endpoints(public_addr.or_else(|| self.last_public_addr4()));
        let nsk = NetworkEndpoint::new_direct(to_addr);
        let Some(cb) = self.send_via_bingle.lock().ok().and_then(|g| g.clone()) else {
            tracing::info!(
                "[Engine][WARN] send_via_bingle not installed; cannot send TriangleTest1 to {}",
                to_addr
            );
            return;
        };
        // A tagged run (#705): only a test 3 carrying this tag, from an address this node hasn't
        // sent to, sets FullCone. Start it before sending so a fast test 3 finds it.
        let tag = self.begin_ipv4_triangle(checking_ep);
        let msg = Message::Relay(RelayMessage::TriangleTest1(RelayTriangleTest1 {
            app: None,
            checking_endpoint: checking_ep.into(),
            do_not_use_endpoints: seen,
            tag: Some(tag.to_string()),
        }));
        let json_val = crate::messages::marshal::to_json_value(&msg);
        // Use the relay's actual Algorand address (base32) as the user id.
        let uid = target.id().to_string();
        let ok = cb(&nsk, &uid, json_val);
        tracing::info!(
            "[Engine] TriangleTest1 send_via_bingle to {} (uid=base32 relay id, tag={}) -> {}",
            to_addr,
            tag,
            ok
        );
        if ok {
            self.await_ipv4_triangle_response(tag);
        } else {
            self.remove_pending(&tag);
        }
    }

    /// After a committed public IPv4 address change re-registered with the home relay, run the
    /// IPv4 triangle test for the new address through that relay (issue #721), over IPv4 to the
    /// relay's IPv4 address, as at a start. A test 3 for the new address makes it `FullCone`;
    /// without one the registration fallback makes it `Restricted`.
    ///
    /// It runs whatever family the registration uses. The move reset the IPv4 type, so a
    /// registration over IPv6 is the usual result, and skipping the test then left IPv4 at
    /// `NoConnection` while its STUN answered at the new address. Not run with no public IPv4
    /// address, saying so in the log.
    fn retest_ipv4_after_move(&self, public_addr: Option<SocketAddrV4>) {
        let Some(public_addr) = public_addr else {
            tracing::info!("[Engine] IPv4 triangle after a move: no public IPv4 address; not run");
            return;
        };
        let Some(relay) = self
            .last_registered_relay
            .lock()
            .ok()
            .and_then(|g| g.clone())
        else {
            tracing::info!("[Engine] IPv4 triangle after a move: no home relay; not run");
            return;
        };
        tracing::info!(
            "[Engine] IPv4 triangle after a move: testing {} through home relay {}",
            public_addr,
            relay.id()
        );
        if let Ok(mut g) = self.triangle_relay.lock() {
            *g = Some(relay.clone());
        }
        self.send_ipv4_triangle_test1(&relay, Some(public_addr));
    }

    /// Reset the STUN finder's state to None, so its next answers are reported as state changes
    /// and the engine, back in StunIdentify, identifies and registers again. Without it, answers
    /// that match what the finder already holds change nothing, and the engine waits for ever
    /// (issue #657).
    ///
    /// Never call it from the finder's state-change handler: the finder is locked while the
    /// handler runs.
    pub(crate) fn reset_stun_finder(&self) {
        let finder = self.stun.lock().ok().and_then(|g| g.clone());
        if let Some(stun_arc) = finder
            && let Ok(mut finder) = stun_arc.lock()
        {
            finder.reset_state();
        }
    }

    pub(crate) fn on_stun_inconsistent(&self) {
        // Spawn a worker thread so we don't block the STUN callback path.
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] on_stun_inconsistent: api dropped, skipping process");
                return;
            };
            api.with_engine(&mut |e| e.stun_inconsistent_process());
        });
    }

    fn stun_inconsistent_process(&self) {
        self.stun_inconsistent_register(None);
    }

    /// `relay_info_override` as in `register_with_relay`.
    fn stun_inconsistent_register(&self, relay_info_override: Option<RelayInfo>) {
        // IPv4 answered: if registration went over IPv6 meanwhile, go back to IPv4 (issue #551).
        // It registers below, which reports the type it finds.
        let _ = self.return_relays_to_ipv4("IPv4 STUN answered (inconsistent)");
        // STUN servers saw a different mapped port each: a symmetric NAT, which can only be
        // reached through a relay. Report it as such, not as Restricted (issue #600).
        tracing::info!(
            "[Engine] on_stun_inconsistent: symmetric NAT; attempting relay registration"
        );
        // Set before registering, which reports the NAT type it finds. A failed registration
        // leaves the node unreachable, so it puts back the type it had.
        let previous = self.nat_type();
        self.set_nat_type(NatType::Symmetric);
        if !self.register_with_relay(relay_info_override) {
            self.set_nat_type(previous);
        }
    }

    /// Find the best relay (using the cached relay_finder if available, or relay_info_override
    /// if provided) and register with it: send Relay::Listen, handle ListenResponse, call
    /// ddb_register_relay, set state Registered.
    /// Extracted from post_triangle_relay_register in handlers.rs so it can be reused here.
    ///
    /// `relay_info_override`: when Some, skips relay discovery and uses the provided relay directly
    /// (used by test helpers to avoid real network relay checks).
    ///
    /// Registers over the current relay family; [`Engine::register_with_relay`] chooses the
    /// family first when ranking is on (issue #601).
    pub(crate) fn register_with_relay_in_family(
        &self,
        relay_info_override: Option<RelayInfo>,
    ) -> bool {
        use crate::relay::relay_finder::RelayInfo;

        // Resolve my_id from issuer (strip suffix) or options handle.
        let my_id: String = if let Some(iss) = self.issuer.get().map(|s| s.as_str()) {
            iss.trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string()
        } else {
            self.opts().handle.clone()
        };

        // Use override if provided; otherwise use the cached relay_finder or build a fresh one.
        let relay_info: RelayInfo = if let Some(info) = relay_info_override {
            info
        } else if let Some(finder) = self.relay_finder.lock().unwrap().clone() {
            match finder.find_relay(&my_id) {
                Ok(info) => info,
                Err(e) => {
                    tracing::warn!(
                        "[Engine::register_with_relay] find_relay (cached finder) failed: {}",
                        e
                    );
                    return false;
                }
            }
        } else {
            // Build a fresh finder using the indexer — requires app_id.
            let app_id = match self.opts().app_id.or_else(|| {
                std::env::var("BINGLE_APP_ID")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
            }) {
                Some(id) => id,
                None => {
                    tracing::warn!(
                        "[Engine::register_with_relay] app_id missing; cannot discover relay"
                    );
                    return false;
                }
            };
            let api = match self.bingle_api.upgrade() {
                Some(a) => a,
                None => {
                    tracing::error!(
                        "[Engine::register_with_relay] bingle_api upgrade failed for accounts cache"
                    );
                    return false;
                }
            };
            let cache = api.get_accounts_cache();
            let discover = crate::relay::discovery::indexer_discover_closure(
                app_id,
                self.opts().algo_provider_config.clone(),
                cache,
            );
            let finder = RelayFinder::new(self.bingle_api.clone(), discover);
            match finder.find_relay(&my_id) {
                Ok(info) => info,
                Err(e) => {
                    tracing::warn!("[Engine::register_with_relay] find_relay failed: {}", e);
                    return false;
                }
            }
        };

        tracing::info!(
            "[Engine::register_with_relay] chosen relay {:?} (id={})",
            self.relay_addr(&relay_info),
            relay_info.id()
        );

        // Upgrade the API weak reference.
        let api = match self.bingle_api.upgrade() {
            Some(a) => a,
            None => {
                tracing::error!("[Engine::register_with_relay] bingle_api weak reference is gone");
                return false;
            }
        };

        if !self.send_relay_listen(&api, &relay_info) {
            return false;
        }

        // Register relay association in DDB and mark registered.
        if let Err(e) = api.ddb_register_relay(relay_info.id().to_string(), None) {
            tracing::warn!(
                "[Engine::register_with_relay] ddb_register_relay failed: {}",
                e
            );
        } else {
            tracing::info!(
                "[Engine::register_with_relay] ddb_register_relay succeeded for relay_id={}",
                relay_info.id()
            );
            api.set_state(EngineState::Registered);
            // Registered over IPv6 because IPv4 never answered (issue #551), the IPv4 type is
            // NoConnection; registered over IPv6 because it ranks better (issue #601), IPv4 keeps
            // its own type. Over IPv4, a symmetric NAT stays Symmetric through re-registration
            // (issue #600); anything else reached through a relay is Restricted.
            let nat = match self.relay_family() {
                crate::stun::AddrFamily::V6 => match self.nat_type() {
                    kept @ (NatType::Restricted | NatType::Symmetric) => kept,
                    _ => NatType::NoConnection,
                },
                crate::stun::AddrFamily::V4 if self.nat_type() == NatType::Symmetric => {
                    NatType::Symmetric
                }
                crate::stun::AddrFamily::V4 => NatType::Restricted,
            };
            // Store a type that was missing, so later reports and `getNatType` agree with this
            // one (#707). A known type is kept: it came from STUN or the triangle test.
            if matches!(self.nat_type(), NatType::NoConnection | NatType::Unknown) {
                self.set_nat_type(nat);
            }
            api.notify_listening(true, nat);
            // Remember the relay so we can re-register with it directly if our public endpoint
            // later changes (NAT port remap) without repeating relay discovery.
            *self.last_registered_relay.lock().unwrap() = Some(relay_info.clone());
            // Keep the NAT mapping towards this relay alive so inbound relayed data
            // is deliverable even after long idle periods.
            // The Listen above went to this address, so it has one.
            if let Some(relay_addr) = self.relay_addr(&relay_info) {
                self.start_relay_keep_alive(relay_info.id().to_string(), relay_addr);
            }
            // The registration relay can now run the IPv6 test (a no-op unless the option is on).
            self.maybe_start_ipv6_triangle();
            return true;
        }
        false
    }

    /// Re-register with `relay` directly; if that fails, stop using it and register with another
    /// relay found by discovery, so a home relay that has gone doesn't leave this client
    /// unreachable (issue #381). Returns whether the client is registered with a relay.
    fn reregister_or_switch(&self, relay: RelayInfo) -> bool {
        let relay_id = relay.id().to_string();
        self.register_with_relay(Some(relay)) || self.switch_home_relay(&relay_id)
    }

    /// Drop a home relay that failed to register us and register with another (issue #381).
    ///
    /// When the relay failed because IPv4 peers can't be reached at all while IPv6 STUN answers,
    /// this is IPv4 loss, not a relay fault: the registration moves to IPv6, as `on_stun_none`
    /// would move it, instead of searching relays over IPv4 (issue #624).
    fn switch_home_relay(&self, failed_relay_id: &str) -> bool {
        if self.ipv4_unreachable_while_ipv6_answers() {
            tracing::warn!(
                "[Engine::switch_home_relay] home relay {} unreachable: no IPv4 route, IPv6 answers; moving registration to IPv6",
                failed_relay_id
            );
            return self.move_registration_to_ipv6_unless_pending();
        }
        tracing::warn!(
            "[Engine::switch_home_relay] home relay {} failed; finding another",
            failed_relay_id
        );
        self.relay_finder_remove_relay(failed_relay_id);
        self.register_with_relay(None)
    }

    /// Send Relay::Listen to `relay`, with the bounded retry registration uses, and record the
    /// listener mapping on success.
    fn send_relay_listen(&self, api: &Arc<dyn BingleApiBoth>, relay: &RelayInfo) -> bool {
        // Send Relay::Listen and expect a ListenResponse. Retry a bounded number of times so a
        // transient relay non-response doesn't strand us in NATRestricted (registration is
        // otherwise one-shot). Mirrors the retry in handlers::post_triangle_relay_register.
        let Some(relay_addr) = self.relay_addr(relay) else {
            tracing::warn!(
                "[Engine::send_relay_listen] relay {} has no {:?} address; not sending Listen",
                relay.id(),
                self.relay_family()
            );
            return false;
        };
        let nsk = NetworkEndpoint::new_direct(relay_addr);
        let uid = relay.id().to_string();
        const LISTEN_ATTEMPTS: usize = 3;
        let mut listen_ok = false;
        for attempt in 1..=LISTEN_ATTEMPTS {
            let listen = crate::messages::types::RelayListen {
                app: None,
                tag: None,
            };
            let json = crate::messages::marshal::to_json_value(&Message::Relay(
                RelayMessage::Listen(listen),
            ));
            match api.send_message_to_network_with_response(&nsk, &uid, json, None) {
                Ok(resp) => {
                    let ty_ok = resp.get("type").and_then(|v| v.as_str()) == Some("ListenResponse");
                    if !ty_ok {
                        tracing::warn!(
                            "[Engine::send_relay_listen] unexpected response to Listen: {}",
                            crate::messages::LogMessage(&resp)
                        );
                        return false;
                    }
                    tracing::info!(
                        "[Engine::send_relay_listen] Relay ListenResponse received (attempt {}); registering relay listener",
                        attempt
                    );
                    api.turn_client_handle_listen_response(relay_addr, relay.id().to_string());
                    self.note_relay_exchange(crate::stun::AddrFamily::of(&relay_addr), true);
                    listen_ok = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        "[Engine::send_relay_listen] Listen attempt {}/{} failed: {}",
                        attempt,
                        LISTEN_ATTEMPTS,
                        e
                    );
                    if attempt < LISTEN_ATTEMPTS {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            }
        }
        if !listen_ok {
            tracing::warn!(
                "[Engine::send_relay_listen] Listen failed after {} attempts",
                LISTEN_ATTEMPTS
            );
            self.note_relay_exchange(crate::stun::AddrFamily::of(&relay_addr), false);
        }
        listen_ok
    }

    /// Handle the notification that a fresh outbound DTLS session was established to `endpoint`
    /// (issue #50). If it is a rebuild of the session to our home relay while we believe we are
    /// registered, the relay has almost certainly lost our listener registration (the old session
    /// went stale over background/idle), so refresh it immediately rather than waiting for the next
    /// periodic keep-alive tick. Sessions to any other peer are ignored.
    pub(crate) fn on_outbound_session_established(&self, endpoint: &NetworkEndpoint) {
        let remembered = self.last_registered_relay.lock().unwrap().clone();
        let Some(relay) = remembered else {
            // Not registered with any relay yet; the normal registration path owns this.
            return;
        };
        let relay_addr = self.relay_addr(&relay);
        if relay_addr.is_none() || endpoint.inet_socket_address() != relay_addr {
            // A rebuild to some other peer/relay — not our listener registration.
            return;
        }
        tracing::info!(
            "[Engine::on_outbound_session_established] home relay {:?} session rebuilt; refreshing registration",
            relay_addr
        );
        self.refresh_relay_registration("dtls-rebuild");
    }

    /// Re-run the relay listener registration on the remembered home relay, coalescing the
    /// reconnect triggers (app foreground, DTLS rebuild, keep-alive failure — issue #50) behind a
    /// single debounced path. No-op unless we are Registered with a remembered relay; skipped if a
    /// refresh already ran within REREGISTER_DEBOUNCE so overlapping signals don't stack.
    pub(crate) fn refresh_relay_registration(&self, reason: &str) {
        if self.state() != EngineState::Registered {
            tracing::debug!(
                "[Engine::refresh_relay_registration] state={:?} (not Registered); skipping refresh ({})",
                self.state(),
                reason
            );
            return;
        }
        let remembered = self.last_registered_relay.lock().unwrap().clone();
        let Some(relay) = remembered else {
            tracing::debug!(
                "[Engine::refresh_relay_registration] no remembered relay; skipping refresh ({})",
                reason
            );
            return;
        };

        // Debounce check-and-set under a single lock so concurrent triggers collapse to one refresh.
        {
            let mut last = self.last_reregister_at.lock().unwrap();
            if let Some(t) = *last
                && t.elapsed() < REREGISTER_DEBOUNCE
            {
                tracing::debug!(
                    "[Engine::refresh_relay_registration] last refresh {:?} ago < {:?}; skipping ({})",
                    t.elapsed(),
                    REREGISTER_DEBOUNCE,
                    reason
                );
                return;
            }
            *last = Some(Instant::now());
        }

        tracing::info!(
            "[Engine::refresh_relay_registration] re-registering with home relay {:?} (id={}) [{}]",
            self.relay_addr(&relay),
            relay.id(),
            reason
        );
        self.reregister_or_switch(relay);
    }

    /// Renew the listen on the home relay ahead of an advert refresh, so a relay that restarted
    /// and lost its listener table has it back before the advert sends senders there (issue #381).
    /// Returns whether the caller should go on to repeat its advert. If the home relay doesn't
    /// answer, this switches relay, which publishes a new advert, and returns false. A client not
    /// registered with a known relay has no listen to renew.
    pub(crate) fn renew_home_relay_listen(&self) -> bool {
        if self.state() != EngineState::Registered {
            return true;
        }
        let remembered = self.last_registered_relay.lock().unwrap().clone();
        let Some(relay) = remembered else {
            return true;
        };
        let Some(api) = self.bingle_api.upgrade() else {
            return true;
        };
        if self.send_relay_listen(&api, &relay) {
            return true;
        }
        self.switch_home_relay(relay.id());
        false
    }

    /// Start (or restart) the periodic keep-alive towards the relay we just registered
    /// with. Any previously running sender is stopped first so re-registration never
    /// leaves two live loops.
    pub(crate) fn start_relay_keep_alive(&self, relay_id: String, relay_addr: SocketAddr) {
        let Ok(mut guard) = self.relay_keep_alive.lock() else {
            tracing::error!("[Engine::start_relay_keep_alive] relay_keep_alive mutex poisoned");
            return;
        };
        if let Some(mut old) = guard.take() {
            old.stop();
        }
        let interval = self.relay_keep_alive_interval_for(relay_addr);
        tracing::info!(
            "[Engine::start_relay_keep_alive] keep-alive to relay {} ({}) every {:?}",
            relay_id,
            relay_addr,
            interval
        );
        let mut sender = crate::relay::relay_keep_alive::RelayKeepAliveSender::new(
            self.bingle_api.clone(),
            relay_id,
            relay_addr,
            interval,
        );
        sender.start();
        *guard = Some(sender);
    }

    /// Stop the periodic relay keep-alive, if running.
    pub(crate) fn stop_relay_keep_alive(&self) {
        let old = self.relay_keep_alive.lock().ok().and_then(|mut g| g.take());
        if let Some(mut old) = old {
            old.stop();
        }
    }

    /// Start (or restart) the loop that evicts relays whose on-chain `allow_relay` permission has
    /// been withdrawn from this relay's set (issue #120). It runs one pass now, which also clears
    /// any disabled relay re-added from the root list during initialisation.
    pub(crate) fn start_relay_permission_refresh(&self) {
        let Ok(mut guard) = self.relay_permission_refresher.lock() else {
            tracing::error!(
                "[Engine::start_relay_permission_refresh] relay_permission_refresher mutex poisoned"
            );
            return;
        };
        if let Some(mut old) = guard.take() {
            old.stop();
        }
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        let pass: crate::relay::relay_permission_refresh::RefreshPass = Box::new(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                return false;
            };
            api.with_engine(&mut |e| {
                e.evict_disallowed_relays();
            });
            // Discovery may query a relay, so it runs outside with_engine.
            let mut finder = None;
            api.with_engine(&mut |e| finder = e.relay_finder.lock().ok().and_then(|g| g.clone()));
            if let Some(finder) = finder {
                Self::restore_missing_relays(&api, finder.as_ref());
            }
            true
        });
        let mut refresher = crate::relay::relay_permission_refresh::RelayPermissionRefresher::new(
            *self.relay_permission_refresh_interval.lock().unwrap(),
            pass,
        );
        refresher.start();
        *guard = Some(refresher);
    }

    /// Stop the relay permission refresh loop, if running.
    pub(crate) fn stop_relay_permission_refresh(&self) {
        let old = self
            .relay_permission_refresher
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(mut old) = old {
            old.stop();
        }
    }

    /// Evict relays from this node's DDB whose on-chain `allow_relay` permission is withdrawn, so
    /// they leave the relay set used for ripple and getRelaysStatus (issue #120). A relay whose
    /// permission cannot be read (chain unreachable) is kept. Returns the evicted ids.
    pub fn evict_disallowed_relays(&self) -> Vec<String> {
        let Some(api) = self.bingle_api.upgrade() else {
            tracing::warn!("[Engine::evict_disallowed_relays] bingle_api dropped; skipping");
            return Vec::new();
        };
        let my_id = match self.issuer() {
            Ok(iss) => iss
                .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
                .to_string(),
            Err(_) => {
                tracing::warn!("[Engine::evict_disallowed_relays] issuer not set; skipping");
                return Vec::new();
            }
        };
        let evicted = crate::ddb::evict_disallowed_relays(&self.ddb_backend, &my_id, |id| {
            crate::blockchain::algo_bingle::relay_permission(
                api.as_ref(),
                id,
                "Engine::evict_disallowed_relays",
            )
        });
        if !evicted.is_empty() {
            info_theme!(
                themes::ENGINE,
                "[Engine::evict_disallowed_relays] evicted {} relay(s) no longer permitted on chain: {:?}",
                evicted.len(),
                evicted
            );
        }
        evicted
    }

    /// Put back permitted relays that are missing from this relay's DDB, found by `finder`'s
    /// discovery, so a relay that left the relay set rejoins it without a restart (issue #516).
    /// Runs outside `with_engine`: discovery may query a relay. Returns the added ids.
    fn restore_missing_relays(
        api: &Arc<dyn crate::api::bingle_api::BingleApiBoth>,
        finder: &dyn crate::relay::relay_finder::RelayFinderTrait,
    ) -> Vec<String> {
        let Some(my_id) = api.get_my_id() else {
            tracing::warn!("[Engine::restore_missing_relays] my id not set; skipping");
            return Vec::new();
        };
        let my_id = my_id
            .trim_end_matches(crate::protocol::ISSUER_SUFFIX)
            .to_string();
        let mut backend = None;
        api.with_engine(&mut |e| backend = Some(e.ddb_backend.clone()));
        let Some(backend) = backend else {
            return Vec::new();
        };
        let candidates = finder.list_root_relays(&my_id, false);
        let added = crate::ddb::restore_missing_relays(&backend, &candidates, &my_id, |id| {
            crate::blockchain::algo_bingle::relay_permission(
                api.as_ref(),
                id,
                "Engine::restore_missing_relays",
            )
        });
        if !added.is_empty() {
            info_theme!(
                themes::ENGINE,
                "[Engine::restore_missing_relays] added {} relay(s) back to the relay set: {:?}",
                added.len(),
                added
            );
        }
        added
    }

    /// Peer relays reported failed and not heard from since (issue #516).
    pub fn relay_suspects(&self) -> Arc<crate::relay::relay_suspects::RelaySuspects> {
        self.relay_suspects.clone()
    }

    /// Handle a peer relay that was reported failed and failed its check, or that a peer relay
    /// rippled as failed (issue #516). A relay whose on-chain `allow_relay` is withdrawn is
    /// removed, as the permission refresh would. Any other relay stays in the relay set, so
    /// ripples to it resume when it is reachable, and is marked suspect: re-checked with backoff
    /// until it answers, or until a message arrives from it. Returns `true` when this changed
    /// anything, `false` when the relay was already suspect.
    pub fn relay_mark_suspect(&self, relay_id: &str) -> bool {
        let Some(api) = self.bingle_api.upgrade() else {
            tracing::warn!("[Engine::relay_mark_suspect] bingle_api dropped; skipping");
            return false;
        };
        let permission = crate::blockchain::algo_bingle::relay_permission(
            api.as_ref(),
            relay_id,
            "Engine::relay_mark_suspect",
        );
        if permission == Some(false) {
            self.ddb_delete_record(relay_id);
            self.relay_finder_remove_relay(relay_id);
            self.relay_suspects.clear(relay_id);
            warn_theme!(
                themes::ENGINE,
                "[Engine::relay_mark_suspect] removed relay {}: reported failed and allow_relay is not set on chain",
                relay_id
            );
            return true;
        }
        if !self.relay_suspects.mark(relay_id) {
            tracing::info!(
                "[Engine::relay_mark_suspect] relay {} is already suspect",
                relay_id
            );
            return false;
        }
        warn_theme!(
            themes::ENGINE,
            "[Engine::relay_mark_suspect] relay {} reported failed: kept in the relay set as suspect, re-checking in {:?}",
            relay_id,
            crate::relay::relay_suspects::RELAY_SUSPECT_FIRST_RECHECK
        );
        self.start_relay_suspect_checker();
        true
    }

    /// The suspect relays due a re-check, each with the address in its DDB record, if any.
    fn relay_suspect_recheck_targets(&self) -> Vec<(String, Option<SocketAddr>)> {
        let due = self.relay_suspects.due();
        if due.is_empty() {
            return Vec::new();
        }
        let Ok(b) = self.ddb_backend.lock() else {
            tracing::error!("[Engine::relay_suspect_recheck_targets] ddb_backend lock poisoned");
            return Vec::new();
        };
        due.into_iter()
            .map(|id| {
                let addr = b
                    .lookup(&id)
                    .and_then(|rec| rec.endpoint)
                    .and_then(|ep| SocketAddr::try_from(ep).ok());
                (id, addr)
            })
            .collect()
    }

    /// One pass of the suspect relay re-check (issue #516): probe each suspect relay that is due,
    /// clear it when it answers Available, and back off when it does not. Probes run outside
    /// `with_engine`, as each waits on a response.
    fn recheck_suspect_relays(api: &Arc<dyn crate::api::bingle_api::BingleApiBoth>) {
        let mut targets = Vec::new();
        let mut suspects = None;
        api.with_engine(&mut |e| {
            targets = e.relay_suspect_recheck_targets();
            suspects = Some(e.relay_suspects());
        });
        let Some(suspects) = suspects else {
            return;
        };
        for (id, addr) in targets {
            let Some(addr) = addr else {
                // Nothing to ripple to: the permission refresh puts the relay back if it is
                // still allowed on chain.
                suspects.clear(&id);
                warn_theme!(
                    themes::ENGINE,
                    "[Engine::recheck_suspect_relays] relay {} is no longer in the relay set; no longer suspect",
                    id
                );
                continue;
            };
            match crate::relay::relay_suspects::probe_relay_state(api.as_ref(), &id, addr) {
                Ok(RelayState::Available) => {
                    if suspects.clear(&id) {
                        info_theme!(
                            themes::ENGINE,
                            "[Engine::recheck_suspect_relays] relay {} answered Available; no longer suspect",
                            id
                        );
                    }
                }
                outcome => {
                    let reason = match outcome {
                        Ok(state) => format!("answered {state:?}"),
                        Err(e) => e,
                    };
                    if let Some(wait) = suspects.recheck_failed(&id) {
                        info_theme!(
                            themes::ENGINE,
                            "[Engine::recheck_suspect_relays] relay {} still suspect ({}); next re-check in {:?}",
                            id,
                            reason,
                            wait
                        );
                    }
                }
            }
        }
    }

    /// Start the loop that re-checks suspect relays, if it is not already running (issue #516).
    fn start_relay_suspect_checker(&self) {
        let Ok(mut guard) = self.relay_suspect_checker.lock() else {
            tracing::error!(
                "[Engine::start_relay_suspect_checker] relay_suspect_checker mutex poisoned"
            );
            return;
        };
        if guard.is_some() {
            return;
        }
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        let pass: crate::util::periodic_task::PeriodicPass = Box::new(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                return false;
            };
            Self::recheck_suspect_relays(&api);
            true
        });
        let mut checker = crate::util::periodic_task::PeriodicTask::new(
            "RelaySuspectChecker",
            *self.relay_suspect_check_interval.lock().unwrap(),
            crate::util::periodic_task::FirstPass::AfterInterval,
            pass,
        );
        checker.start();
        *guard = Some(checker);
    }

    /// Stop the suspect relay re-check loop, if running.
    pub(crate) fn stop_relay_suspect_checker(&self) {
        let old = self
            .relay_suspect_checker
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(mut old) = old {
            old.stop();
        }
    }

    /// Start the relay keep-alive towards the remembered home relay if it is not already running.
    /// Used on foreground to resume the keep-alive that backgrounding paused, without disturbing a
    /// keep-alive that is already live.
    fn ensure_relay_keep_alive_running(&self) {
        let already_running = self
            .relay_keep_alive
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        if already_running {
            return;
        }
        let remembered = self.last_registered_relay.lock().unwrap().clone();
        if let Some(relay) = remembered {
            match self.relay_addr(&relay) {
                Some(relay_addr) => self.start_relay_keep_alive(relay.id().to_string(), relay_addr),
                None => tracing::warn!(
                    "[Engine::ensure_relay_keep_alive_running] home relay {} has no {:?} address",
                    relay.id(),
                    self.relay_family()
                ),
            }
        }
    }

    /// The host app returned to the foreground (issue #50). Refresh the relay listener registration
    /// immediately so inbound recovers without waiting for the next periodic tick, and ensure the
    /// keep-alive (which `on_background` may have paused) is running again. This is the primary,
    /// proactive reconnect trigger; the DTLS-rebuild and keep-alive-failure paths are fallbacks for
    /// when the app cannot deliver this signal.
    pub fn on_foreground(&self) {
        tracing::info!("[Engine::on_foreground] app resumed; refreshing relay registration");
        self.refresh_relay_registration("foreground");
        self.ensure_relay_keep_alive_running();
    }

    /// The host app went to the background (issue #50). Pause the periodic keep-alive to avoid
    /// waking the radio while suspended (the OS freezes the thread anyway); `on_foreground` restarts
    /// it. The relay registration itself is left intact so a short background does not force a
    /// re-registration on return.
    pub fn on_background(&self) {
        tracing::info!("[Engine::on_background] app backgrounded; pausing relay keep-alive");
        self.stop_relay_keep_alive();
    }

    pub(crate) fn on_stun_blocked(&self) {
        self.stop_relay_keep_alive();
        self.set_nat_type(NatType::NoConnection);
        self.set_state_field(EngineState::StunIdentify);
        self.notify_listening(false);
    }

    /// Called when the STUN finder reports IPv4 as None: no IPv4 server answered for the
    /// no-response timeout (default 30s), or for a whole re-poll round while IPv6 servers kept
    /// answering (issue #549).
    ///
    /// When IPv6 still answers, a client keeps its registration by moving it to IPv6 (issue #551,
    /// see `register_v6`); already registered over IPv6, it stays as it is and reports IPv4 as
    /// having no connection (issue #673). Otherwise this is a network outage or IP change: the
    /// engine resets to StunIdentify, so it re-identifies its NAT type once servers answer again.
    pub(crate) fn on_stun_none(&self) {
        use register_v6::Ipv4LossAction;
        match self.ipv4_loss_action() {
            Ipv4LossAction::Stay => {
                tracing::info!(
                    "[Engine] on_stun_none: no IPv4 STUN answers; staying registered over IPv6"
                );
                self.report_ipv4_lost_while_on_ipv6();
            }
            Ipv4LossAction::MoveToIpv6 => self.spawn_move_registration_to_ipv6(),
            Ipv4LossAction::Reset => self.reset_to_stun_identify(),
        }
    }

    /// Drop registration and go back to StunIdentify, telling the app it isn't listening. Relays
    /// are reached over IPv4 again.
    pub(crate) fn reset_to_stun_identify(&self) {
        use std::sync::atomic::Ordering;
        tracing::info!(
            "[Engine] no working STUN answers (silence timeout or a whole re-poll round); resetting to StunIdentify"
        );
        self.set_relay_family(crate::stun::AddrFamily::V4);
        self.stop_relay_keep_alive();
        self.set_nat_type(NatType::Unknown);
        // Clear registered/endpoint_ready/nat_restricted flags so state() returns StunIdentify.
        self.registered.store(false, Ordering::SeqCst);
        self.endpoint_ready.store(false, Ordering::SeqCst);
        self.nat_restricted.store(false, Ordering::SeqCst);
        self.set_state_field(EngineState::StunIdentify);
        self.notify_listening(false);
    }

    /// The STUN finder's state-change handler: each family's state goes to the engine, through a
    /// weak handle to the owning API, as the STUN worker thread reports it.
    fn stun_state_change_handler(&self) -> crate::stun::stun_endpoint_finder::StateChangeHandler {
        let api_weak = self.bingle_api.clone();
        Arc::new(move |family, st, ep| {
            let Some(api) = api_weak.upgrade() else {
                return;
            };
            api.with_engine(&mut |e| {
                if family == crate::stun::AddrFamily::V6 {
                    e.stun_v6_process(st, ep);
                    return;
                }
                e.note_stun_v4_state(st);
                // An IPv4 state change is also the first chance to see that the host has no
                // IPv6 route at all, when no IPv6 server ever answers.
                e.reclassify_nat_v6();
                if st == crate::stun::stun_endpoint_finder::StunState::Consistent {
                    e.on_stun_consistent(ep);
                } else if st == crate::stun::stun_endpoint_finder::StunState::Inconsistent {
                    e.on_stun_inconsistent();
                } else if st == crate::stun::stun_endpoint_finder::StunState::Blocked {
                    e.on_stun_blocked();
                } else if st == crate::stun::stun_endpoint_finder::StunState::None {
                    e.on_stun_none();
                }
            });
        })
    }

    /// Configure STUN send/state handlers and start the finder after DTLS and mux are running.
    fn start_stun_find(
        &self,
        options: &StartOptions,
        finder: &Arc<Mutex<Box<dyn StunEndpointFinder + Send + Sync>>>,
        mux: &Arc<UdpNetworkMux>,
    ) -> Result<(), BingleError> {
        if let Ok(mut f) = finder.lock() {
            // Route STUN outbound packets through the UDP mux
            let mux_clone = mux.clone();
            f.set_send_packet_handler(Some(Arc::new(move |host, port, payload| {
                // Resolve host string to IP and wrap into NetworkSourceKey for direct UDP send
                match host.parse::<IpAddr>() {
                    Ok(ip) => {
                        let addr = SocketAddr::new(ip, port);
                        let nsk = NetworkEndpoint::new_direct(addr);
                        // A write failure here is expected while the transport is
                        // briefly down (e.g. the socket is mid-rebind after a
                        // network drop). Log and continue — panicking would kill
                        // the STUN worker thread and stop endpoint discovery from
                        // ever recovering.
                        if let Err(e) = mux_clone.write(&nsk, payload) {
                            tracing::debug!(
                                "[Engine::start] STUN send_packet_handler: mux write failed (transport down?): {}",
                                e
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            "[Engine::start] STUN send_packet_handler: invalid host '{}': {}",
                            host,
                            e
                        );
                    }
                }
            })));

            // Wire STUN state changes into Engine handlers.
            f.set_state_change_handler(Some(self.stun_state_change_handler()));

            // Kick off STUN polling using provided servers
            let servers = Self::stun_server_addresses_with(options, self.stun_resolver.clone());
            // With no IPv4 route there are no IPv4 servers, so no IPv4 send fails to show it: the
            // lookup is the evidence (issue #674).
            Self::note_stun_lookup(&self.nat64, options, &servers);
            if servers.is_empty() {
                return Err(BingleError::Other(
                    "No STUN servers resolved (none configured resolve, and no built-in server answered DNS)".to_string(),
                ));
            }
            let (search_ms, repoll_ms) = self.stun_intervals();
            f.start(servers, search_ms, repoll_ms);
        }
        let explicit = options.stun_servers.as_ref().is_some_and(|s| !s.is_empty());
        if !explicit {
            self.start_stun_reresolver();
        }
        Ok(())
    }

    /// Stop the engine and background tasks if started.
    pub fn stop(&self) {
        let last_addr = self.last_public_addr4();
        tracing::info!("[Engine::stop] starting {:?}:{:?}", self.issuer, last_addr);
        // Stop the relay keep-alive first so no send races the teardown below
        self.stop_relay_keep_alive();
        self.stop_relay_permission_refresh();
        self.stop_relay_suspect_checker();
        self.stop_stun_reresolver();
        self.stop_advert_refresh();
        self.stop_advert_expiry_sweep();
        // Clear any API pointers and global router callbacks to avoid dangling references across tests
        self.clear_api_bindings();
        tracing::info!("[Engine::stop] stop dtls");
        self.packet_transport.dtls().stop().unwrap_or_else(|_| {
            panic!(
                "DTLS stop failed in Engine::stop {}:{}",
                self.issuer.get().map(|s| s.as_str()).unwrap_or("None"),
                last_addr
                    .map(|addr| addr.to_string())
                    .unwrap_or_else(|| "None".to_string())
            )
        });

        tracing::info!("[Engine::stop] stopped dtls, stopping mux");

        if let Some(mux) = self.mux.lock().unwrap().clone() {
            mux.stop();
        } else {
            tracing::warn!(
                "[Engine::stop] mux is not running at stop time {:?}:{:?}",
                self.issuer,
                last_addr
            );
        }
        tracing::info!("[Engine::stop] stopped mux, stopping STUN finder");

        if let Some(stun_arc) = self.stun.lock().unwrap().clone() {
            tracing::info!("[Engine::stop] locking STUN finder");
            if let Ok(mut finder) = stun_arc.lock() {
                tracing::info!("[Engine::stop] stopping STUN finder");
                finder.stop();
            } else {
                tracing::error!(
                    "[Engine::stop] STUN finder lock failed {:?}:{:?}",
                    self.issuer,
                    last_addr
                );
            }
        } else {
            tracing::warn!(
                "[Engine::stop] STUN finder is not running at stop time {:?}:{:?}",
                self.issuer,
                last_addr
            );
        }
        *self.mux.lock().unwrap() = None;
        *self.stun.lock().unwrap() = None;

        // Reset runtime identification state. The Engine object is reused across a
        // stop/start cycle (the app can restart the node without recreating the Engine), so
        // if we leave stale state here — in particular self.state == TrianglePing left over
        // from a prior registration — the next stun_consistent_process on restart hits the
        // `if self.state == TrianglePing { return }` guard and early-returns ("already in
        // TrianglePing"), never re-sending TriangleTest1 and never re-registering. Clearing
        // last_public_addr4 too means the first STUN-consistent after restart is treated as a
        // fresh identification (addr_changed == false) rather than an address change.
        self.set_state_field(EngineState::StunIdentify);
        self.registered
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.endpoint_ready
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.nat_restricted
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.set_nat_type(NatType::Unknown);
        self.set_last_public_addr4(None);
        *self.last_registered_relay.lock().unwrap() = None;
        if let Ok(mut g) = self.triangle_relay.lock() {
            *g = None;
        }
        self.reset_ipv6_state();
        self.note_stun_v4_state(crate::stun::StunState::None);
        self.set_relay_family(crate::stun::AddrFamily::V4);
        self.forget_paths();
        self.note_listening(false);

        tracing::info!("[Engine::stop] done {:?}:{:?}", self.issuer, last_addr);
    }

    pub fn state(&self) -> EngineState {
        use std::sync::atomic::Ordering;
        if self.registered.load(Ordering::SeqCst) {
            EngineState::Registered
        } else if self.endpoint_ready.load(Ordering::SeqCst) {
            EngineState::EndpointAvailable
        } else if self.nat_restricted.load(Ordering::SeqCst) {
            EngineState::NATRestricted
        } else {
            self.state_field()
        }
    }

    /// Decode the early-lifecycle `state` atomic into an `EngineState`.
    fn state_field(&self) -> EngineState {
        use std::sync::atomic::Ordering;
        match self.state.load(Ordering::SeqCst) {
            1 => EngineState::TrianglePing,
            2 => EngineState::EndpointAvailable,
            3 => EngineState::Registered,
            4 => EngineState::NATRestricted,
            _ => EngineState::StunIdentify,
        }
    }

    /// Store the early-lifecycle `state` atomic.
    fn set_state_field(&self, s: EngineState) {
        use std::sync::atomic::Ordering;
        self.state.store(s as u8, Ordering::SeqCst);
    }

    /// Decode the `relay_state` atomic into a `RelayState`.
    pub(crate) fn relay_state(&self) -> RelayState {
        use std::sync::atomic::Ordering;
        match self.relay_state.load(Ordering::SeqCst) {
            1 => RelayState::Off,
            2 => RelayState::Starting,
            3 => RelayState::Loading,
            4 => RelayState::Loaded,
            5 => RelayState::Available,
            6 => RelayState::Own,
            _ => RelayState::Unknown,
        }
    }
    pub fn last_public_addr4(&self) -> Option<SocketAddrV4> {
        self.last_public_addr4_shared.lock().ok().and_then(|g| *g)
    }

    pub fn last_public_addr4_shared_for_tests(&self) -> Option<SocketAddrV4> {
        self.last_public_addr4_shared.lock().ok().and_then(|g| *g)
    }

    pub fn peer_ddb_records(&self) -> Option<usize> {
        *self.peer_ddb_records.lock().unwrap()
    }

    pub fn ddb_upsert_record(&self, record: AdvertRecord) {
        if !record.verify() {
            tracing::warn!(
                "[Engine::ddb_upsert_record] signature verification failed for record id={}",
                record.id
            );
            return;
        }

        if record.am_relay.unwrap_or(false) {
            let api = match self.bingle_api.upgrade() {
                Some(a) => a,
                None => {
                    tracing::warn!(
                        "[Engine::ddb_upsert_record] BingleApi not available; rejecting relay record id={}",
                        record.id
                    );
                    return;
                }
            };
            if crate::blockchain::algo_bingle::check_relay_allowed(
                api.as_ref(),
                &record.id,
                "Engine::ddb_upsert_record",
            ) == RelayGate::Rejected
            {
                return;
            }
        }

        if let Ok(mut b) = self.ddb_backend.lock() {
            b.upsert(record);
        }
    }

    pub fn ddb_delete_record(&self, id: &str) {
        if let Ok(mut b) = self.ddb_backend.lock() {
            b.delete(id);
        }
    }

    pub fn relay_finder_remove_relay(&self, relay_id: &str) {
        if let Some(finder) = self.relay_finder.lock().unwrap().clone() {
            finder.remove_relay(relay_id);
        } else {
            tracing::warn!(
                "[Engine::relay_finder_remove_relay] relay_finder not initialized, cannot remove relay {}",
                relay_id
            );
        }
    }

    pub fn relay_finder_clear_state_cache(&self) {
        if let Some(finder) = self.relay_finder.lock().unwrap().clone() {
            finder.clear_state_cache();
        } else {
            tracing::warn!(
                "[Engine::relay_finder_clear_state_cache] relay_finder not initialized, cannot clear state cache"
            );
        }
    }

    pub fn ddb_backend_size(&self) -> usize {
        if let Ok(b) = self.ddb_backend.lock() {
            b.len()
        } else {
            0
        }
    }

    pub fn test_force_stun_consistent(&self, addr: SocketAddr) {
        self.on_stun_consistent(Some(addr));
    }

    pub fn test_force_stun_inconsistent(&self) {
        self.on_stun_inconsistent();
    }

    /// Synchronous variant for unit tests: calls stun_inconsistent_process directly
    /// without spawning a thread, so assertions run after the work completes.
    pub fn test_force_stun_inconsistent_sync(&self) {
        self.stun_inconsistent_process();
    }

    /// Test helper: the STUN Inconsistent path, registering with the given relay directly.
    pub fn test_stun_inconsistent_with_relay(&self, relay_info: RelayInfo) {
        self.stun_inconsistent_register(Some(relay_info));
    }

    /// Test helper: the TURN ChannelData handler the engine installs on its mux.
    pub fn turn_handler_for_tests(&self) -> crate::dtls::network_mux_trait::HandleTurn {
        self.create_turn_handler()
    }

    /// Synchronous variant for unit tests: registers with the given relay directly,
    /// bypassing relay discovery so no real network relay check is needed.
    pub fn test_register_with_relay_direct(&self, relay_info: RelayInfo) {
        self.register_with_relay(Some(relay_info));
    }

    /// Test helper: drive the fresh-outbound-session reconnect trigger (issue #50) synchronously.
    pub fn test_on_outbound_session_established(&self, endpoint: &NetworkEndpoint) {
        self.on_outbound_session_established(endpoint);
    }

    /// Test helper: drive the relay-registration refresh funnel (issue #50) synchronously.
    pub fn test_refresh_relay_registration(&self, reason: &str) {
        self.refresh_relay_registration(reason);
    }

    /// Test helper: pre-load a relay finder with a fixed relay list so that
    /// on_stun_inconsistent can register without hitting the real indexer.
    pub fn test_set_relay_finder_for_inconsistent(&self, relays: Vec<RelayInfo>) {
        let api = self.bingle_api.clone();
        let discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync> =
            Arc::new(move || relays.clone());
        let finder = RelayFinder::new(api, discover);
        *self.relay_finder.lock().unwrap() = Some(Arc::new(finder));
    }

    /// Test helper: remember a home relay without registering with it (#381).
    pub fn test_set_last_registered_relay(&self, relay: RelayInfo) {
        *self.last_registered_relay.lock().unwrap() = Some(relay);
    }

    /// Test helper: override the relay keep-alive interval, for every path (short for sender
    /// tests, long to keep sends from firing during engine lifecycle tests).
    pub fn test_set_relay_keep_alive_interval(&self, interval: std::time::Duration) {
        *self.relay_keep_alive_interval.lock().unwrap() = interval;
        *self.relay_keep_alive_stateful_interval.lock().unwrap() = interval;
    }

    /// Test helper: override the two keep-alive intervals separately: `open` for a path with
    /// nothing that expires idle flows, `stateful` for one through a NAT or firewall.
    pub fn test_set_relay_keep_alive_intervals(
        &self,
        open: std::time::Duration,
        stateful: std::time::Duration,
    ) {
        *self.relay_keep_alive_interval.lock().unwrap() = open;
        *self.relay_keep_alive_stateful_interval.lock().unwrap() = stateful;
    }

    /// The running keep-alive's interval, if one is running.
    pub fn relay_keep_alive_interval_for_tests(&self) -> Option<std::time::Duration> {
        self.relay_keep_alive
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.interval()))
    }

    /// The keep-alive interval for the relay at `relay_addr`: the short one when a NAT or a
    /// stateful firewall on the path forgets idle flows, on either family (issues #601, #658).
    fn relay_keep_alive_interval_for(&self, relay_addr: SocketAddr) -> std::time::Duration {
        let stateful = crate::relay::relay_keep_alive::path_expires_idle_flows(
            crate::stun::AddrFamily::of(&relay_addr),
            self.nat_type(),
            self.nat64().ipv4_through_nat64(),
            self.nat_type_v6(),
        );
        let interval = if stateful {
            &self.relay_keep_alive_stateful_interval
        } else {
            &self.relay_keep_alive_interval
        };
        interval
            .lock()
            .map(|g| *g)
            .unwrap_or(crate::relay::relay_keep_alive::RELAY_KEEP_ALIVE_STATEFUL_INTERVAL)
    }

    /// Test helper: override the relay permission refresh interval (#120).
    pub fn test_set_relay_permission_refresh_interval(&self, interval: std::time::Duration) {
        *self.relay_permission_refresh_interval.lock().unwrap() = interval;
    }

    /// Test helper: set how often suspect relays are looked at, before one is marked.
    pub fn test_set_relay_suspect_check_interval(&self, interval: std::time::Duration) {
        *self.relay_suspect_check_interval.lock().unwrap() = interval;
    }

    /// Test helper: whether the relay permission refresh loop is running (#120).
    pub fn relay_permission_refresh_running_for_tests(&self) -> bool {
        self.relay_permission_refresher
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    /// Test helper: the (relay_id, relay_addr) the running keep-alive targets, if any.
    pub fn relay_keep_alive_target_for_tests(&self) -> Option<(String, SocketAddr)> {
        self.relay_keep_alive.lock().ok().and_then(|g| {
            g.as_ref()
                .map(|s| (s.relay_id().to_string(), s.relay_addr()))
        })
    }

    pub fn test_force_stun_blocked(&self) {
        self.on_stun_blocked();
    }

    pub fn test_force_stun_none(&self) {
        self.on_stun_none();
    }

    pub fn test_stun_consistent_process_no_addr(&self) {
        self.stun_consistent_process(None);
    }

    pub fn test_stun_consistent_process_with_addr(&self, addr: SocketAddr) {
        self.stun_consistent_process(Some(addr));
    }

    /// Test helper: drive stun_consistent_process with a given address and a fixed relay list,
    /// bypassing the indexer/app_id requirement and relay_check network calls.
    /// Relays are available if `relays` is non-empty; the first relay is used directly.
    pub fn test_stun_consistent_process_with_relays(
        &self,
        addr: SocketAddr,
        relays: Vec<RelayInfo>,
    ) {
        if let Some(r) = relays.first() {
            tracing::info!(
                "[Engine::test_stun_consistent_process_with_relays] relay found: {}",
                r.address()
            );
            let discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync> =
                Arc::new(move || relays.clone());
            let api = self.bingle_api.clone();
            let finder = RelayFinder::new(api, discover);
            *self.relay_finder.lock().unwrap() = Some(Arc::new(finder));
            self.set_last_public_addr4(crate::util::ip_addr::ipv4_socket_addr(addr));
            let prev = self.state_field();
            self.set_state_field(EngineState::TrianglePing);
            tracing::info!("[Engine] test state change: {:?} -> TrianglePing", prev);
            self.notify_listening(true);
        } else {
            tracing::warn!(
                "[Engine::test_stun_consistent_process_with_relays] no relay found; setting NoConnection"
            );
            self.set_nat_type(NatType::NoConnection);
            self.set_state_field(EngineState::StunIdentify);
            self.notify_listening(false);
        }
    }

    pub fn set_nat_type(&self, nat: NatType) {
        use std::sync::atomic::Ordering;
        let old = self.nat_type.swap(nat as u8, Ordering::SeqCst);
        if old != nat as u8 {
            // The best family for the relay registration may have changed (issue #601).
            self.maybe_schedule_rerank();
        }
    }
    pub fn nat_type(&self) -> NatType {
        use std::sync::atomic::Ordering;
        match self.nat_type.load(Ordering::SeqCst) {
            1 => NatType::NoConnection,
            2 => NatType::Symmetric,
            3 => NatType::Restricted,
            4 => NatType::FullCone,
            _ => NatType::Unknown,
        }
    }

    /// IPv6 reachability (issue #498), independent of the IPv4 `nat_type`.
    pub fn nat_type_v6(&self) -> NatTypeV6 {
        use std::sync::atomic::Ordering;
        NatTypeV6::from_u8(self.nat_type_v6.load(Ordering::SeqCst))
    }

    /// The address family this node reaches relays over (issue #551): IPv4 unless switched.
    pub fn relay_family(&self) -> crate::stun::AddrFamily {
        match self.relay_family.lock() {
            Ok(g) => *g,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Set the address family this node reaches relays over (issue #551).
    pub(crate) fn set_relay_family(&self, family: crate::stun::AddrFamily) {
        let mut g = match self.relay_family.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *g != family {
            *g = family;
            tracing::info!("[Engine] relay family -> {:?}", family);
        }
    }

    /// Test helper: set the address family this node reaches relays over (issue #551).
    pub fn test_set_relay_family(&self, family: crate::stun::AddrFamily) {
        self.set_relay_family(family);
    }

    /// The address to reach `relay` at over this node's relay family, if it has one.
    pub(crate) fn relay_addr(&self, relay: &RelayInfo) -> Option<SocketAddr> {
        relay.address_for(self.relay_family())
    }

    /// As [`Engine::relay_addr`], but over IPv6 when this device is known to have no IPv4 route
    /// and no NAT64 to carry IPv4 (an IPv4 send failed that way), so a send that can't leave the
    /// device isn't tried (issue #659). Falls back to the relay-family address when the relay has
    /// no IPv6 one.
    pub fn routable_relay_addr(&self, relay: &RelayInfo) -> Option<SocketAddr> {
        if self.relay_family() == crate::stun::AddrFamily::V4
            && self.nat64().ipv4_unreachable()
            && let Some(v6) = relay.address_for(crate::stun::AddrFamily::V6)
        {
            return Some(v6);
        }
        self.relay_addr(relay)
    }

    /// The address to reach the relay `relay_id` at over this node's relay family, from the relay
    /// finder's discovered relays (issue #551). `None` without a finder, or when the relay isn't
    /// known or has no address in the family.
    pub fn relay_address_by_id(&self, relay_id: &str) -> Option<SocketAddr> {
        let finder = self.relay_finder.lock().ok().and_then(|g| g.clone())?;
        finder
            .lookup_root_id(relay_id)
            .and_then(|nsk| nsk.inet_socket_address())
    }

    /// The IPv6 public address from STUN, kept apart from the IPv4 `last_public_addr4`.
    pub fn last_public_addr6(&self) -> Option<SocketAddr> {
        match self.last_public_addr6.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] last_public_addr6 lock poisoned");
                None
            }
        }
    }

    /// Record the IPv6 triangle test outcome (#499) for the current IPv6 address and reclassify.
    /// Only a success can make IPv6 `Open`.
    pub fn set_ipv6_triangle_result(&self, result: Ipv6Triangle) {
        tracing::info!("[Engine] IPv6 triangle result: {:?}", result);
        if let Ok(mut g) = self.ipv6_triangle.lock() {
            *g = result;
        }
        self.reclassify_nat_v6();
    }

    /// Replace the source of the host's IPv6 addresses. Used in tests.
    pub fn set_local_addrs_for_tests(
        &self,
        source: Arc<dyn crate::util::local_addrs::LocalAddrSource>,
    ) {
        if let Ok(mut g) = self.local_addrs.lock() {
            *g = source;
        }
    }

    /// Drive the IPv6 STUN handler as the finder would. Used in tests.
    pub fn test_stun_v6_process(&self, state: crate::stun::StunState, ep: Option<SocketAddr>) {
        self.stun_v6_process(state, ep);
    }

    /// Handle an IPv6 STUN state change: track the IPv6 public address on its own, forget the
    /// triangle result when that address changes, and reclassify.
    pub(crate) fn stun_v6_process(&self, state: crate::stun::StunState, ep: Option<SocketAddr>) {
        use crate::stun::StunState;
        tracing::info!("[Engine] IPv6 STUN state {:?} endpoint={:?}", state, ep);
        let addr = match state {
            StunState::Single | StunState::Consistent => ep,
            StunState::None | StunState::Inconsistent | StunState::Blocked => None,
        };
        if let Ok(mut g) = self.last_public_addr6.lock()
            && *g != addr
        {
            info_theme!(
                themes::ENGINE,
                "[Engine] last_public_addr6: {:?} -> {:?}",
                *g,
                addr
            );
            *g = addr;
            // The simultaneous-connect tie-break with an IPv6 peer compares IPv6 endpoints (#501).
            self.packet_transport
                .dtls()
                .set_public_endpoint(crate::stun::AddrFamily::V6, addr);
            // A triangle result is for one address; a new address has not been tested.
            if let Ok(mut t) = self.ipv6_triangle.lock() {
                *t = Ipv6Triangle::Untested;
            }
            if let Ok(mut r) = self.ipv6_triangle_run.lock() {
                *r = None;
            }
        }
        if let Ok(mut g) = self.stun_v6.lock() {
            *g = (state, ep);
        }
        // The finder reports None only when a round closes with no IPv6 answer (issue #676).
        self.ipv6_round_unanswered.store(
            state == StunState::None,
            std::sync::atomic::Ordering::SeqCst,
        );
        // A STUN server answered over IPv6, so IPv6 has a route again (issue #720).
        if matches!(
            state,
            StunState::Single | StunState::Consistent | StunState::Inconsistent
        ) {
            self.clear_ipv6_no_route();
        }
        self.reclassify_nat_v6();
        // A new mapping is tested again (a no-op unless the option is on).
        self.maybe_start_ipv6_triangle();
        // With no IPv4 answer, IPv6 carries registration (issue #551), until it too is lost.
        self.on_ipv6_lost();
        self.maybe_schedule_ipv6_registration();
    }

    /// Note that an exchange with the home relay over IPv6 failed for lack of any route
    /// (issue #720), and reclassify IPv6, which reports it. Returns whether it was new.
    pub(crate) fn mark_ipv6_no_route(&self) -> bool {
        let new = !self
            .ipv6_no_route
            .swap(true, std::sync::atomic::Ordering::SeqCst);
        if new {
            tracing::info!("[Engine] no route to the home relay over IPv6; IPv6 -> NoConnection");
            self.reclassify_nat_v6();
        }
        new
    }

    /// Forget a no-route finding over IPv6 (issue #720) and reclassify IPv6 when there was one.
    pub(crate) fn clear_ipv6_no_route(&self) {
        if self
            .ipv6_no_route
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            tracing::info!("[Engine] IPv6 has a route again; reclassifying IPv6");
            self.reclassify_nat_v6();
        }
    }

    /// Recompute the IPv6 classification and report it to the app when it changed.
    pub(crate) fn reclassify_nat_v6(&self) {
        use std::sync::atomic::Ordering;
        let Ok((state, ep)) = self.stun_v6.lock().map(|g| *g) else {
            tracing::error!("[Engine] stun_v6 lock poisoned; IPv6 state not updated");
            return;
        };
        let Ok(triangle) = self.ipv6_triangle.lock().map(|g| *g) else {
            tracing::error!("[Engine] ipv6_triangle lock poisoned; IPv6 state not updated");
            return;
        };
        let Ok(source) = self.local_addrs.lock().map(|g| g.clone()) else {
            tracing::error!("[Engine] local_addrs lock poisoned; IPv6 state not updated");
            return;
        };
        let local = source.local_ipv6();
        let round_unanswered = self.ipv6_round_unanswered.load(Ordering::SeqCst);
        let new = nat_v6::no_route_nat_v6(
            nat_v6::settle_nat_v6(
                nat_v6::classify_nat_v6(state, ep, &local, triangle),
                state,
                round_unanswered,
            ),
            self.ipv6_no_route.load(Ordering::SeqCst),
        );
        let old = NatTypeV6::from_u8(self.nat_type_v6.swap(new as u8, Ordering::SeqCst));
        if new != old {
            tracing::info!(
                "[Engine] nat_type_v6 {:?} -> {:?} (stun={:?} mapped={:?} triangle={:?} round_unanswered={})",
                old,
                new,
                state,
                ep,
                triangle,
                round_unanswered
            );
            // IPv6 settling with no answer is told to the app only while it is listening, as
            // IPv4 losing its connection is (issue #673); other changes are told either way.
            let listening = self.listening.load(Ordering::SeqCst);
            let settled_unanswered =
                new == NatTypeV6::NoConnection && state == crate::stun::StunState::None;
            if listening || !settled_unanswered {
                self.notify_listening(listening);
            }
            // The best family for the relay registration may have changed (issue #601).
            self.maybe_schedule_rerank();
        }
        // Publish or withdraw endpoint6 when the address reachable unsolicited changed (#499; a
        // no-op unless the option is on).
        self.sync_endpoint6_advert();
    }

    /// Forget all IPv6 state (on stop).
    fn reset_ipv6_state(&self) {
        use std::sync::atomic::Ordering;
        self.nat_type_v6
            .store(NatTypeV6::Unknown as u8, Ordering::SeqCst);
        if let Ok(mut g) = self.last_public_addr6.lock() {
            *g = None;
        }
        self.packet_transport
            .dtls()
            .set_public_endpoint(crate::stun::AddrFamily::V6, None);
        if let Ok(mut g) = self.stun_v6.lock() {
            *g = (crate::stun::StunState::None, None);
        }
        self.ipv6_round_unanswered.store(false, Ordering::SeqCst);
        self.ipv6_no_route.store(false, Ordering::SeqCst);
        if let Ok(mut g) = self.ipv6_triangle.lock() {
            *g = Ipv6Triangle::Untested;
        }
        if let Ok(mut g) = self.ipv6_triangle_run.lock() {
            *g = None;
        }
        // The advert was signed off; a restarted node publishes endpoint6 only after a new test.
        self.endpoint6_advert.reset();
    }

    /// Internal setter used by BingleApiInternal to update engine state in a thread-safe way.
    /// Currently supports transitioning to EndpointAvailable.
    pub fn set_state_internal(&self, new_state: EngineState) -> bool {
        use std::sync::atomic::Ordering;
        match new_state {
            EngineState::EndpointAvailable => {
                self.endpoint_ready.store(true, Ordering::SeqCst);
                true
            }
            EngineState::Registered => {
                self.registered.store(true, Ordering::SeqCst);
                true
            }
            EngineState::NATRestricted => {
                // Only meaningful if endpoint is not yet available
                if !self.endpoint_ready.load(Ordering::SeqCst) {
                    self.nat_restricted.store(true, Ordering::SeqCst);
                    return true;
                }
                false
            }
            _ => {
                // Other transitions not supported concurrently
                false
            }
        }
    }
}

impl Engine {
    /// Test-only accessors to the TURN handler instances (exposed for integration tests).
    pub fn turn_client_handler_for_tests(
        &self,
    ) -> Arc<crate::turn::turn_client_handler_impl::TurnClientHandlerImpl> {
        self.turn_handler_client
            .lock()
            .unwrap()
            .clone()
            .expect("In turn_client_handler_for_tests must have turn_handler_client")
    }
    pub fn turn_relay_handler_for_tests(
        &self,
    ) -> Arc<crate::turn::turn_relay_handler_impl::TurnRelayHandlerImpl> {
        self.turn_handler_relay
            .lock()
            .unwrap()
            .clone()
            .expect("In turn_relay_handler_for_tests must have turn_handler_relay")
    }
}

impl Engine {
    /// Relay-side: register a listener relay id -> address mapping (non-test API)
    pub fn turn_relay_handle_listen(&self, relay_id: &str, relay_addr: &SocketAddr) -> bool {
        self.turn_handler_relay
            .lock()
            .unwrap()
            .clone()
            .expect("In turn_relay_handle_listen must have turn_handler_relay")
            .handle_listen(relay_id, relay_addr)
    }

    /// Relay-side: lookup address by id (non-test API)
    pub fn turn_relay_lookup_addr_by_id(&self, relay_id: &str) -> Option<SocketAddr> {
        self.turn_handler_relay
            .lock()
            .unwrap()
            .clone()
            .expect("In turn_relay_lookup_addr_by_id must have turn_handler_relay")
            .lookup_addr_by_id(relay_id)
    }

    /// Relay-side: handle a Call by allocating channel (non-test API)
    pub fn turn_relay_handle_call(
        &self,
        source_id: &str,
        dest_id: &str,
        source: SocketAddr,
        dest: SocketAddr,
    ) -> i32 {
        crate::turn::turn_handler::TurnRelayHandler::handle_call(
            &*self
                .turn_handler_relay
                .lock()
                .unwrap()
                .clone()
                .expect("In turn_relay_handle_call must have turn_handler_relay"),
            source_id,
            dest_id,
            &source,
            &dest,
        )
    }

    /// Client-side: record ListenResponse mapping (non-test API)
    pub fn turn_client_handle_listen_response(&self, relay_addr: SocketAddr, relay_id: &str) {
        crate::turn::turn_handler::TurnClientHandler::handle_listen_response(
            &*self
                .turn_handler_client
                .lock()
                .unwrap()
                .clone()
                .expect("In turn_client_handle_listen_response must have turn_handler_client"),
            &relay_addr,
            relay_id,
        );
    }

    /// Record CallResponse mapping (non-test API)
    pub fn turn_handle_call_response(
        &self,
        source: SocketAddr,
        dest: SocketAddr,
        channel: u16,
        relay_id: &str,
    ) {
        use crate::turn::turn_handler::TurnHandler;
        if let Some(h) = self.turn_handler_client.lock().unwrap().clone() {
            h.handle_call_response(&source, &dest, channel, relay_id);
        }
        if let Some(h) = self.turn_handler_relay.lock().unwrap().clone() {
            h.handle_call_response(&source, &dest, channel, relay_id);
        }
    }

    /// Client-side: record Called mapping (non-test API)
    pub fn turn_client_handle_called(&self, source: SocketAddr, dest: SocketAddr, channel: u16) {
        crate::turn::turn_handler::TurnClientHandler::handle_called(
            &*self
                .turn_handler_client
                .lock()
                .unwrap()
                .clone()
                .expect("In turn_client_handle_called must have turn_handler_client"),
            &source,
            &dest,
            channel,
        );
    }

    /// Clone the distributed-mutex handle out of its field lock.
    ///
    /// Callers MUST NOT hold the `relay_init_mutex` field guard across a call into the mutex:
    /// `acquire()` blocks until grants arrive, and grants are delivered by `mutex_handle_response`
    /// on another thread which also needs this field lock. Cloning the `Arc` out (dropping the
    /// guard immediately) breaks that deadlock.
    fn distributed_mutex(
        &self,
    ) -> Option<Arc<crate::distributed_mutex::ModifiedLamportDistributedMutex>> {
        self.relay_init_mutex.lock().unwrap().clone()
    }

    // Mutex message handlers - delegate to the distributed mutex instance if it exists
    pub fn mutex_handle_request(&self, from_id: &str, req: &crate::messages::types::MutexRequest) {
        if let Some(m) = self.distributed_mutex() {
            m.handle_request(from_id, req);
        }
    }
    pub fn mutex_handle_response(
        &self,
        from_id: &str,
        resp: &crate::messages::types::MutexResponse,
    ) {
        if let Some(m) = self.distributed_mutex() {
            m.handle_reply(from_id, resp);
        }
    }
    pub fn mutex_handle_release(&self, from_id: &str, rel: &crate::messages::types::MutexRelease) {
        if let Some(m) = self.distributed_mutex() {
            m.handle_release(from_id, rel);
        }
    }
}
