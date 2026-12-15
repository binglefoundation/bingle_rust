//! NAT64 address translation (issue #496), so a node on an IPv6-only network with NAT64/DNS64 (as
//! App Review uses) can reach IPv4 peers, relays and STUN servers by their IPv4 literals.
//!
//! Rust never passes an IPv4 literal through the system resolver, so nothing synthesises its NAT64
//! form. This module discovers the network's NAT64 prefix (RFC 7050: the `ipv4only.arpa` AAAA
//! answer embeds 192.0.0.170/171) and embeds or extracts IPv4 addresses per RFC 6052. The UDP mux
//! uses it at the socket: a send to an IPv4 peer with no IPv4 route goes to the synthesised IPv6
//! address, and a datagram from a synthesised address is reported as its IPv4 peer, so everything
//! above the socket keeps one IPv4 identity per peer.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The well-known name whose AAAA answer reveals the NAT64 prefix (RFC 7050).
pub const IPV4ONLY_ARPA: &str = "ipv4only.arpa";
/// The two IPv4 addresses `ipv4only.arpa` resolves to (RFC 7050 §2.2).
const WELL_KNOWN_IPV4: [Ipv4Addr; 2] =
    [Ipv4Addr::new(192, 0, 0, 170), Ipv4Addr::new(192, 0, 0, 171)];
/// How long a "no IPv4 route" finding holds before the next IPv4 send tries the native route again.
/// Short enough that a brief Wi-Fi drop (which also gives "no route" errors) doesn't divert IPv4
/// traffic for long; long enough that an IPv6-only network isn't re-probed on every send.
pub const NO_IPV4_ROUTE_HOLD: Duration = Duration::from_secs(60);

/// How long a prefix found unreachable (a send through it had no route) is refused when discovery
/// reports it again, as a cached DNS64 answer from the network just left can (issue #626).
pub const STALE_PREFIX_HOLD: Duration = Duration::from_secs(60);

/// How many no-route failures in a row through NAT64 a prefix survives, outside the window after a
/// network change: a brief Wi-Fi drop on a real NAT64 network gives the same error, and must not
/// cost the translator (issue #626). The next failure drops it.
pub const STALE_PREFIX_FAILURES: u32 = 3;

/// How long after a network change one no-route failure through NAT64 is enough to drop the
/// prefix, and a prefix dropped then is refused by discovery for [`STALE_PREFIX_HOLD`]: a discovery
/// made mid-switch can return the network just left's cached answer (issue #626).
pub const NETWORK_CHANGE_WINDOW: Duration = Duration::from_secs(60);

/// Whether `ip` is in `192.0.0.0/29`, the range RFC 7335 reserves for a host's own IPv4-to-IPv6
/// translator (CLAT, the client side of 464XLAT, RFC 6877). iOS gives its translator `192.0.0.2`
/// on an IPv6-only network: the app's IPv4 packets leave as IPv6 and cross the network's NAT64
/// (issue #676).
pub fn is_ipv4_translator_addr(ip: Ipv4Addr) -> bool {
    let [a, b, c, d] = ip.octets();
    a == 192 && b == 0 && c == 0 && d < 8
}

/// How many retired prefixes are remembered, to recognise addresses synthesised under them.
const RETIRED_PREFIXES_KEPT: usize = 8;

/// Called when the prefixes in use change (issue #626).
pub type Nat64ChangeHandler = Arc<dyn Fn() + Send + Sync>;

/// A prefix no longer in use: replaced by discovery, or found unreachable at `unreachable_at`.
#[derive(Clone, Copy)]
struct Retired {
    prefix: Nat64Prefix,
    unreachable_at: Option<Instant>,
}
/// Prefix lengths RFC 6052 §2.2 allows.
const PREFIX_LENGTHS: [u8; 6] = [32, 40, 48, 56, 64, 96];

/// A NAT64 prefix (RFC 6052): the leading `len` bits of `addr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nat64Prefix {
    addr: Ipv6Addr,
    len: u8,
}

/// The byte positions of the 4 embedded IPv4 bytes for each prefix length (RFC 6052 §2.2). Bits
/// 64–71 (byte 8, the "u" octet) are never used, so the shorter prefixes split around it.
fn embed_positions(len: u8) -> Option<[usize; 4]> {
    match len {
        32 => Some([4, 5, 6, 7]),
        40 => Some([5, 6, 7, 9]),
        48 => Some([6, 7, 9, 10]),
        56 => Some([7, 9, 10, 11]),
        64 => Some([9, 10, 11, 12]),
        96 => Some([12, 13, 14, 15]),
        _ => None,
    }
}

impl Nat64Prefix {
    /// A prefix of `len` bits (one of 32, 40, 48, 56, 64, 96) taken from `addr`. Bits after the
    /// prefix are ignored.
    pub fn new(addr: Ipv6Addr, len: u8) -> Option<Self> {
        embed_positions(len)?;
        let mut o = addr.octets();
        for (i, b) in o.iter_mut().enumerate() {
            if i * 8 >= len as usize {
                *b = 0;
            }
        }
        Some(Self {
            addr: Ipv6Addr::from(o),
            len,
        })
    }

    /// The prefix length in bits.
    pub fn len(&self) -> u8 {
        self.len
    }

    /// Always false: a prefix has one of the RFC 6052 lengths.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The IPv6 address that carries `v4` under this prefix.
    pub fn embed(&self, v4: Ipv4Addr) -> Ipv6Addr {
        let mut o = self.addr.octets();
        if let Some(pos) = embed_positions(self.len) {
            for (p, b) in pos.iter().zip(v4.octets()) {
                o[*p] = b;
            }
        }
        Ipv6Addr::from(o)
    }

    /// The IPv4 address embedded in `v6`, if `v6` lies under this prefix.
    pub fn extract(&self, v6: Ipv6Addr) -> Option<Ipv4Addr> {
        let pos = embed_positions(self.len)?;
        let o = v6.octets();
        let p = self.addr.octets();
        let prefix_bytes = self.len as usize / 8;
        if o[..prefix_bytes] != p[..prefix_bytes] {
            return None;
        }
        Some(Ipv4Addr::new(o[pos[0]], o[pos[1]], o[pos[2]], o[pos[3]]))
    }
}

impl std::str::FromStr for Nat64Prefix {
    type Err = String;
    /// Parse `addr/len`, e.g. `64:ff9b::/96`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (a, l) = s
            .split_once('/')
            .ok_or_else(|| format!("invalid NAT64 prefix '{s}': expected addr/len"))?;
        let addr: Ipv6Addr = a
            .parse()
            .map_err(|e| format!("invalid NAT64 prefix '{s}': {e}"))?;
        let len: u8 = l
            .parse()
            .map_err(|e| format!("invalid NAT64 prefix '{s}': {e}"))?;
        Self::new(addr, len).ok_or_else(|| {
            format!("invalid NAT64 prefix '{s}': length must be 32, 40, 48, 56, 64 or 96")
        })
    }
}

impl std::fmt::Display for Nat64Prefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.len)
    }
}

/// The prefixes under which an `ipv4only.arpa` answer embeds one of its well-known IPv4 addresses
/// (RFC 7050 §3). Each address is tried at every RFC 6052 length.
pub fn prefixes_from_ipv4only_answer(answer: &[Ipv6Addr]) -> Vec<Nat64Prefix> {
    let mut found = Vec::new();
    for a in answer {
        for len in PREFIX_LENGTHS {
            if let Some(p) = Nat64Prefix::new(*a, len)
                && let Some(v4) = p.extract(*a)
                && WELL_KNOWN_IPV4.contains(&v4)
                && !found.contains(&p)
            {
                found.push(p);
                break;
            }
        }
    }
    found
}

/// Name resolution for NAT64 prefix discovery, injectable so tests don't depend on the network.
pub trait Nat64Resolver: Send + Sync {
    /// The IPv6 addresses `host` resolves to through the system resolver.
    fn aaaa(&self, host: &str) -> Vec<Ipv6Addr>;
    /// The address the platform itself synthesises for an IPv4 literal, where it does (Apple's
    /// `getaddrinfo` with `AI_DEFAULT` on a NAT64 network); `None` elsewhere.
    fn synthesise(&self, v4: Ipv4Addr) -> Option<Ipv6Addr>;
}

/// The system resolver: `getaddrinfo` through std for names, and on Apple platforms `getaddrinfo`
/// with `AI_DEFAULT` for literals.
pub struct SystemNat64Resolver;

impl Nat64Resolver for SystemNat64Resolver {
    fn aaaa(&self, host: &str) -> Vec<Ipv6Addr> {
        match (host, 0).to_socket_addrs() {
            Ok(it) => it
                .filter_map(|a| match a.ip() {
                    IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => Some(v6),
                    _ => None,
                })
                .collect(),
            Err(e) => {
                tracing::debug!("[nat64] resolving {host} failed: {e}");
                Vec::new()
            }
        }
    }

    #[cfg(target_vendor = "apple")]
    fn synthesise(&self, v4: Ipv4Addr) -> Option<Ipv6Addr> {
        apple_synthesise(v4)
    }

    #[cfg(not(target_vendor = "apple"))]
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

/// Apple's documented path for IPv4 literals on NAT64 networks: `getaddrinfo` on the dotted-quad
/// string with `AI_DEFAULT` returns the synthesised IPv6 address when the network has NAT64.
#[cfg(target_vendor = "apple")]
fn apple_synthesise(v4: Ipv4Addr) -> Option<Ipv6Addr> {
    use std::ffi::CString;
    let host = CString::new(v4.to_string()).ok()?;
    // SAFETY: zeroed addrinfo is a valid "no hints" value; we set the fields we need.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_UNSPEC;
    hints.ai_socktype = libc::SOCK_DGRAM;
    hints.ai_flags = libc::AI_DEFAULT;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: host and hints outlive the call; res is freed below with freeaddrinfo.
    let rc = unsafe { libc::getaddrinfo(host.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 || res.is_null() {
        return None;
    }
    let mut found = None;
    let mut cur = res;
    while !cur.is_null() {
        // SAFETY: cur is a node of the list getaddrinfo returned.
        let ai = unsafe { &*cur };
        if ai.ai_family == libc::AF_INET6 && !ai.ai_addr.is_null() {
            // SAFETY: an AF_INET6 entry's ai_addr points at a sockaddr_in6.
            let sa = unsafe { &*(ai.ai_addr as *const libc::sockaddr_in6) };
            let v6 = Ipv6Addr::from(sa.sin6_addr.s6_addr);
            if v6.to_ipv4_mapped().is_none() {
                found = Some(v6);
                break;
            }
        }
        cur = ai.ai_next;
    }
    // SAFETY: res came from getaddrinfo and is freed once.
    unsafe { libc::freeaddrinfo(res) };
    found
}

/// The node's NAT64 state: the discovered (or configured) prefixes, and whether this network has
/// shown it has no IPv4 route. Owned by the engine and shared with the UDP mux.
pub struct Nat64 {
    resolver: Box<dyn Nat64Resolver>,
    configured: Option<Nat64Prefix>,
    prefixes: Mutex<Vec<Nat64Prefix>>,
    /// When a send last showed this network has no IPv4 route; `None` when it hasn't, or the
    /// finding was cleared. It holds for `hold`, then IPv4 is tried natively again.
    no_ipv4_route_since: Mutex<Option<Instant>>,
    hold: Duration,
    /// Whether IPv4 peers can't be reached at all: the latest send to one failed because the
    /// network has no IPv4 route, with no NAT64 prefix to carry it (issue #624), or the STUN names
    /// resolved to IPv6 addresses only on a network discovery found no NAT64 on (issue #674).
    /// Cleared by a send to an IPv4 peer that goes out, by a lookup that returns IPv4 addresses,
    /// and on a network change.
    ipv4_unreachable: AtomicBool,
    /// Whether the latest STUN name lookup returned IPv6 addresses but no IPv4 one: with no IPv4
    /// route, the system resolver returns no A records (issue #674). Kept apart from
    /// `ipv4_unreachable` because the lookup can finish before NAT64 discovery does, and
    /// discovery clears that flag.
    stun_lookup_lacks_ipv4: AtomicBool,
    /// Whether discovery has finished since the last network change, so that no prefix means
    /// this network has no NAT64 rather than that it isn't known yet.
    discovered: AtomicBool,
    /// Whether the device's own IPv4 address is its IPv4-to-IPv6 translator's (`192.0.0.0/29`,
    /// see [`is_ipv4_translator_addr`]): every IPv4 send goes out through the network's NAT64,
    /// although the engine sends to plain IPv4 addresses (issue #676). Set by the engine from the
    /// device's addresses, at start and on each network change.
    ipv4_translator: AtomicBool,
    /// Prefixes no longer in use, newest last, so STUN addresses synthesised under them can be
    /// dropped and a prefix found unreachable isn't taken back at once (issue #626).
    retired: Mutex<Vec<Retired>>,
    stale_hold: Duration,
    /// Set by the engine: told when the prefixes in use change.
    on_change: Mutex<Option<Nat64ChangeHandler>>,
    /// Whether a discovery started by `rediscover_in_background` is running.
    rediscovering: Arc<AtomicBool>,
    /// No-route failures in a row through NAT64; a send through it that goes out resets it.
    nat64_failures: AtomicU32,
    /// When the engine last reported a network change.
    network_changed_at: Mutex<Option<Instant>>,
    /// Destinations a send failed to because this device had no route to them (either family),
    /// with when, so the engine can tell a local "no route" from a peer that didn't answer (issue
    /// #659). Entries older than [`NO_ROUTE_RECORD_TTL`] are dropped as new ones come in.
    no_route_to: Mutex<std::collections::HashMap<SocketAddr, Instant>>,
}

/// How long a no-route failure to a destination is remembered.
pub const NO_ROUTE_RECORD_TTL: Duration = Duration::from_secs(60);

impl Nat64 {
    /// NAT64 state using `resolver` for discovery. A `configured` prefix (the `nat64_prefix` start
    /// option, for lab networks without DNS64) replaces discovery.
    pub fn new(resolver: Box<dyn Nat64Resolver>, configured: Option<Nat64Prefix>) -> Self {
        Self {
            resolver,
            configured,
            prefixes: Mutex::new(configured.into_iter().collect()),
            no_ipv4_route_since: Mutex::new(None),
            hold: NO_IPV4_ROUTE_HOLD,
            ipv4_unreachable: AtomicBool::new(false),
            stun_lookup_lacks_ipv4: AtomicBool::new(false),
            discovered: AtomicBool::new(false),
            ipv4_translator: AtomicBool::new(false),
            retired: Mutex::new(Vec::new()),
            stale_hold: STALE_PREFIX_HOLD,
            on_change: Mutex::new(None),
            rediscovering: Arc::new(AtomicBool::new(false)),
            nat64_failures: AtomicU32::new(0),
            network_changed_at: Mutex::new(None),
            no_route_to: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Note that the device's network changed: for [`NETWORK_CHANGE_WINDOW`], a single no-route
    /// failure through NAT64 means the prefix is the old network's. What the STUN names resolved
    /// to, and whether discovery has run, were the old network's too.
    pub fn note_network_change(&self) {
        if let Ok(mut g) = self.network_changed_at.lock() {
            *g = Some(Instant::now());
        }
        self.stun_lookup_lacks_ipv4.store(false, Ordering::SeqCst);
        self.discovered.store(false, Ordering::SeqCst);
    }

    fn just_changed_network(&self) -> bool {
        self.network_changed_at
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|t| t.elapsed() < NETWORK_CHANGE_WINDOW)
    }

    /// Note that a send through NAT64 went out: the translator works, so earlier no-route failures
    /// were passing.
    pub fn note_nat64_send_ok(&self) {
        self.nat64_failures.store(0, Ordering::SeqCst);
    }

    /// As [`new`](Self::new), with a different hold for a prefix found unreachable (tests).
    pub fn with_stale_prefix_hold(mut self, hold: Duration) -> Self {
        self.stale_hold = hold;
        self
    }

    /// Call `handler` whenever the prefixes in use change: discovery finds different ones, or one
    /// is dropped as unreachable. It runs on the thread that made the change, so it should hand
    /// any real work to another thread.
    pub fn set_change_handler(&self, handler: Option<Nat64ChangeHandler>) {
        if let Ok(mut g) = self.on_change.lock() {
            *g = handler;
        }
    }

    fn notify_change(&self) {
        let handler = self.on_change.lock().ok().and_then(|g| g.clone());
        if let Some(h) = handler {
            h();
        }
    }

    /// Replace the prefixes in use with `new`, retiring the old ones that aren't in it, and tell
    /// the change handler if they changed.
    fn replace_prefixes(&self, new: Vec<Nat64Prefix>, unreachable_at: Option<Instant>) {
        let old = match self.prefixes.lock() {
            Ok(mut p) => std::mem::replace(&mut *p, new.clone()),
            Err(_) => return,
        };
        if old == new {
            return;
        }
        if let Ok(mut r) = self.retired.lock() {
            for prefix in old.iter().filter(|p| !new.contains(p)) {
                r.retain(|x| x.prefix != *prefix);
                r.push(Retired {
                    prefix: *prefix,
                    unreachable_at,
                });
            }
            r.retain(|x| !new.contains(&x.prefix));
            let excess = r.len().saturating_sub(RETIRED_PREFIXES_KEPT);
            r.drain(..excess);
        }
        tracing::info!("[nat64] prefixes changed: {:?} -> {:?}", old, new);
        self.notify_change();
    }

    /// Whether `prefix` was found unreachable within the stale-prefix hold.
    fn recently_unreachable(&self, prefix: &Nat64Prefix) -> bool {
        self.retired.lock().is_ok_and(|r| {
            r.iter().any(|x| {
                x.prefix == *prefix
                    && x.unreachable_at
                        .is_some_and(|t| t.elapsed() < self.stale_hold)
            })
        })
    }

    /// Note that a send through NAT64 found no route to the synthesised address. That means the
    /// translator is gone, typically because the device left the NAT64 network and discovery ran
    /// before the new one settled (issue #626), but a brief Wi-Fi drop gives the same error. So the
    /// discovered prefixes are dropped (a configured one stays) only on the first failure within
    /// [`NETWORK_CHANGE_WINDOW`] of a network change, or after more than
    /// [`STALE_PREFIX_FAILURES`] failures in a row otherwise. Dropping also forgets the "no IPv4
    /// route" finding, so IPv4 is tried natively. Only a prefix dropped just after a network change
    /// is refused by discovery for [`STALE_PREFIX_HOLD`]. Returns whether the prefixes were
    /// dropped; the caller then runs discovery again.
    pub fn note_prefix_no_route(&self) -> bool {
        if self.configured.is_some() || self.prefixes().is_empty() {
            return false;
        }
        let failures = self.nat64_failures.fetch_add(1, Ordering::SeqCst) + 1;
        let after_change = self.just_changed_network();
        if !after_change && failures <= STALE_PREFIX_FAILURES {
            tracing::info!(
                "[nat64] no route through the NAT64 prefix ({}/{} before it is dropped)",
                failures,
                STALE_PREFIX_FAILURES + 1
            );
            return false;
        }
        tracing::warn!(
            "[nat64] no route through the NAT64 prefix ({}); dropping it as stale",
            if after_change {
                "just after a network change"
            } else {
                "repeatedly"
            }
        );
        self.nat64_failures.store(0, Ordering::SeqCst);
        self.clear_no_ipv4_route();
        self.replace_prefixes(Vec::new(), after_change.then(Instant::now));
        true
    }

    /// Run [`rediscover`](Self::rediscover) on a worker thread, unless one is already running.
    pub fn rediscover_in_background(self: &Arc<Self>) {
        if self.rediscovering.swap(true, Ordering::SeqCst) {
            return;
        }
        let nat64 = self.clone();
        std::thread::spawn(move || {
            nat64.rediscover();
            nat64.rediscovering.store(false, Ordering::SeqCst);
        });
    }

    /// Whether `addr` is synthesised under a prefix no longer in use: a STUN address resolved
    /// through the DNS64 of a network the device has left (issue #626).
    pub fn is_retired_synthesis(&self, addr: &SocketAddr) -> bool {
        let SocketAddr::V6(v6) = addr else {
            return false;
        };
        let current = self.prefixes();
        self.retired.lock().is_ok_and(|r| {
            r.iter()
                .any(|x| !current.contains(&x.prefix) && x.prefix.extract(*v6.ip()).is_some())
        })
    }

    /// As [`new`](Self::new), with a different hold for the "no IPv4 route" finding (tests).
    pub fn with_no_route_hold(mut self, hold: Duration) -> Self {
        self.hold = hold;
        self
    }

    /// Discover the network's NAT64 prefixes (RFC 7050), replacing any earlier result, and forget
    /// whether IPv4 was routable. Blocking (a DNS lookup): run it off the hot path, at start and on
    /// a network change. Returns the prefixes now in use.
    pub fn rediscover(&self) -> Vec<Nat64Prefix> {
        self.clear_no_ipv4_route();
        // A STUN lookup that finishes meanwhile is held until the prefixes are known.
        self.discovered.store(false, Ordering::SeqCst);
        self.ipv4_unreachable.store(false, Ordering::SeqCst);
        self.nat64_failures.store(0, Ordering::SeqCst);
        let found = if let Some(p) = self.configured {
            vec![p]
        } else {
            let mut found = prefixes_from_ipv4only_answer(&self.resolver.aaaa(IPV4ONLY_ARPA));
            if found.is_empty() {
                // Some networks (and Apple's own synthesis) answer for literals but not the name;
                // learn the prefix from the platform's synthesis of a well-known address.
                let synthesised: Vec<Ipv6Addr> = WELL_KNOWN_IPV4
                    .iter()
                    .filter_map(|v4| self.resolver.synthesise(*v4))
                    .collect();
                found = prefixes_from_ipv4only_answer(&synthesised);
            }
            found
        };
        // A prefix that just had no route is refused for a while: discovery made straight after
        // leaving a NAT64 network can return the old network's cached answer (issue #626).
        let (refused, found): (Vec<Nat64Prefix>, Vec<Nat64Prefix>) = found
            .into_iter()
            .partition(|p| self.recently_unreachable(p));
        if !refused.is_empty() {
            tracing::info!(
                "[nat64] ignoring prefixes found unreachable recently: {:?}",
                refused
            );
        }
        tracing::info!("[nat64] prefixes: {:?}", found);
        self.replace_prefixes(found.clone(), None);
        self.discovered.store(true, Ordering::SeqCst);
        // A STUN lookup that finished before discovery found no IPv4 addresses (issue #674).
        self.apply_stun_lookup();
        found
    }

    /// Note which address families a lookup of the STUN names returned (issue #674). IPv6
    /// addresses with no IPv4 one, on a network with no NAT64 prefix, is the same evidence as a
    /// failed IPv4 send: there is no IPv4 route, so IPv4 peers can't be reached. A lookup with
    /// IPv4 addresses clears that, however it was found; a lookup that returned nothing (no
    /// network, or DNS down) says nothing about IPv4 in particular and changes nothing. Until
    /// discovery has run on this network, an IPv6-only lookup is held, and applied when discovery
    /// finds no prefix.
    pub fn note_stun_lookup(&self, has_ipv4: bool, has_ipv6: bool) {
        if has_ipv4 {
            self.stun_lookup_lacks_ipv4.store(false, Ordering::SeqCst);
            if self.ipv4_unreachable.swap(false, Ordering::SeqCst) {
                tracing::info!("[nat64] STUN names resolve to IPv4 again; trying IPv4 peers");
            }
        } else if has_ipv6 {
            self.stun_lookup_lacks_ipv4.store(true, Ordering::SeqCst);
            self.apply_stun_lookup();
        }
    }

    /// Mark IPv4 peers unreachable if the latest STUN lookup found no IPv4 address and discovery
    /// has found no NAT64 prefix on this network. Not behind the device's own IPv4 translator
    /// (issue #676): it carries IPv4 sockets through the network's NAT64 even when DNS answers
    /// only AAAA records.
    fn apply_stun_lookup(&self) {
        if self.stun_lookup_lacks_ipv4.load(Ordering::SeqCst)
            && self.discovered.load(Ordering::SeqCst)
            && self.prefixes().is_empty()
            && !self.ipv4_translator()
        {
            tracing::debug!("[nat64] the STUN names resolve to IPv6 addresses only");
            self.note_ipv4_unreachable();
        }
    }

    /// The prefixes in use (configured or last discovered).
    pub fn prefixes(&self) -> Vec<Nat64Prefix> {
        self.prefixes.lock().map(|p| p.clone()).unwrap_or_default()
    }

    /// Note that a send to an IPv4 address failed for lack of a route, so IPv4 sends go through
    /// NAT64 for the next [`NO_IPV4_ROUTE_HOLD`]. Only recorded when a NAT64 prefix is known: on a
    /// network without a translator a "no route" error (e.g. a brief Wi-Fi drop) is just a failed
    /// send, and diverting IPv4 would make every later send fail too. Returns whether NAT64 is now
    /// in use for IPv4.
    pub fn mark_no_ipv4_route(&self) -> bool {
        if self.prefixes().is_empty() {
            return false;
        }
        if let Ok(mut since) = self.no_ipv4_route_since.lock() {
            if since.is_none() {
                tracing::info!(
                    "[nat64] no IPv4 route; IPv4 peers go through NAT64 for {:?}",
                    self.hold
                );
            }
            *since = Some(Instant::now());
        }
        true
    }

    /// Forget a "no IPv4 route" finding, so the next IPv4 send tries the native route: on a network
    /// change, or when the socket recovers from a network error.
    pub fn clear_no_ipv4_route(&self) {
        if let Ok(mut since) = self.no_ipv4_route_since.lock() {
            *since = None;
        }
    }

    /// Whether IPv4 sends currently go through NAT64: a "no IPv4 route" finding within the hold
    /// period, with a prefix still known.
    pub fn no_ipv4_route(&self) -> bool {
        let recent = self
            .no_ipv4_route_since
            .lock()
            .ok()
            .and_then(|since| *since)
            .is_some_and(|at| at.elapsed() < self.hold);
        recent && !self.prefixes().is_empty()
    }

    /// Note the device's IPv4 address on its active interface (`None` when it has no IPv4 route),
    /// and so whether it is behind its own IPv4-to-IPv6 translator (issue #676). The translator
    /// carries IPv4, so finding it clears an earlier "IPv4 peers unreachable". Returns whether
    /// that changed.
    pub fn note_local_ipv4(&self, local: Option<Ipv4Addr>) -> bool {
        let translator = local.is_some_and(is_ipv4_translator_addr);
        let changed = self.ipv4_translator.swap(translator, Ordering::SeqCst) != translator;
        if changed {
            tracing::info!(
                "[nat64] local IPv4 {:?}: {}",
                local,
                if translator {
                    "the device's own translator; IPv4 goes through NAT64"
                } else {
                    "no device translator"
                }
            );
        }
        if translator && self.ipv4_unreachable.swap(false, Ordering::SeqCst) {
            tracing::info!("[nat64] IPv4 peers reachable through the device's translator");
        }
        changed
    }

    /// Whether the device's own IPv4 address is its IPv4-to-IPv6 translator's (issue #676).
    pub fn ipv4_translator(&self) -> bool {
        self.ipv4_translator.load(Ordering::SeqCst)
    }

    /// Whether IPv4 traffic goes through NAT64 now: the engine sends IPv4 through a NAT64 prefix
    /// (a "no IPv4 route" finding), or the device's own translator does (issue #676). This is
    /// what the app is told and what the family ranking uses; the UDP mux decides whether to
    /// synthesise from [`no_ipv4_route`](Self::no_ipv4_route) alone.
    pub fn ipv4_through_nat64(&self) -> bool {
        self.no_ipv4_route() || self.ipv4_translator()
    }

    /// Note that a send to an IPv4 peer failed because this network has no IPv4 route and no NAT64
    /// prefix to reach it through (issue #624).
    pub fn note_ipv4_unreachable(&self) {
        if !self.ipv4_unreachable.swap(true, Ordering::SeqCst) {
            tracing::info!("[nat64] IPv4 peers unreachable: no IPv4 route and no NAT64 prefix");
        }
    }

    /// Note that a send to an IPv4 peer went out, natively or through NAT64.
    pub fn note_ipv4_reached(&self) {
        if self.ipv4_unreachable.load(Ordering::SeqCst)
            && self.ipv4_unreachable.swap(false, Ordering::SeqCst)
        {
            tracing::info!("[nat64] IPv4 peers reachable again");
        }
    }

    /// Whether the latest send to an IPv4 peer failed for lack of any route to it.
    pub fn ipv4_unreachable(&self) -> bool {
        self.ipv4_unreachable.load(Ordering::SeqCst)
    }

    /// Note that a send to `to` failed because this device has no route to it (issue #659).
    pub fn note_no_route_to(&self, to: SocketAddr) {
        if let Ok(mut g) = self.no_route_to.lock() {
            g.retain(|_, at| at.elapsed() < NO_ROUTE_RECORD_TTL);
            g.insert(to, Instant::now());
        }
    }

    /// Note that a send to `to` went out, so a no-route record for it no longer holds.
    pub fn note_route_to(&self, to: SocketAddr) {
        if let Ok(mut g) = self.no_route_to.lock()
            && !g.is_empty()
        {
            g.remove(&to);
        }
    }

    /// Whether a send to `to` failed for lack of a local route at or after `since`: the device,
    /// not the peer, was the problem.
    pub fn no_route_to_since(&self, to: SocketAddr, since: Instant) -> bool {
        self.no_route_to
            .lock()
            .ok()
            .and_then(|g| g.get(&to).copied())
            .is_some_and(|at| at >= since)
    }

    /// The synthesised IPv6 destination for IPv4 peer `to`, under the first prefix in use.
    pub fn synthesise(&self, to: SocketAddr) -> Option<SocketAddr> {
        let SocketAddr::V4(v4) = to else {
            return None;
        };
        let prefix = *self.prefixes.lock().ok()?.first()?;
        Some(SocketAddr::new(
            IpAddr::V6(prefix.embed(*v4.ip())),
            v4.port(),
        ))
    }

    /// The IPv4 peer behind `from`, if `from` is an address synthesised under a prefix in use;
    /// otherwise `from` unchanged.
    pub fn unsynthesise(&self, from: SocketAddr) -> SocketAddr {
        let SocketAddr::V6(v6) = from else {
            return from;
        };
        if let Ok(prefixes) = self.prefixes.lock() {
            for p in prefixes.iter() {
                if let Some(v4) = p.extract(*v6.ip()) {
                    return SocketAddr::new(IpAddr::V4(v4), v6.port());
                }
            }
        }
        from
    }
}

/// Whether a send error means the network has no route for the address family, as against one
/// host being unreachable: the signal that IPv4 peers can't be reached at all (issue #624).
pub fn is_network_unreachable_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::AddrNotAvailable
    ) || matches!(e.raw_os_error(), Some(code) if code == libc::EAFNOSUPPORT)
}

/// Whether a send error means "no route to that address family or host", the signal that this
/// network can't reach IPv4 natively.
pub fn is_no_route_error(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::AddrNotAvailable
    ) || matches!(e.raw_os_error(), Some(code) if code == libc::EAFNOSUPPORT)
}
