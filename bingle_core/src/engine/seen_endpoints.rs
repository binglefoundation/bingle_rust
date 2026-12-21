//! The endpoints this node has sent to, which the triangle test keeps out of its corner choice
//! (issues #347, #644).
//!
//! A packet to an address opens a path back through this node's NAT or firewall from that address,
//! so a corner relay this node has sent to could fake an open result. Each entry keeps the time
//! this node last sent to the address. An entry older than [`SEEN_ENDPOINT_EXPIRY`] no longer
//! counts: by then any NAT mapping or firewall pinhole it opened has timed out. A network change
//! doesn't clear the list, since an address change on the same network, or rejoining a network
//! within its timeout, leaves the old pinholes open.
//!
//! An IPv4 send opens its path in the NAT behind the public IPv4 address the node had then. After
//! a move to a network with another public address (#721), sends made from the old one opened
//! nothing in the new NAT, so the IPv4 test of the new address doesn't exclude them: otherwise a
//! node that had sent to every relay found no corner, and settled at `Restricted` until a restart.
//!
//! Which NAT a send went through is known only from STUN, so each public IPv4 address has a
//! window of sends that may have used its NAT ([`Ipv4Window`]): from the last STUN confirmation of
//! the address before it, to the first STUN sight of the address after it. The gap between those
//! (the move itself, before STUN noticed) belongs to both. An IPv4 test of an address excludes
//! every send in one of its windows, and every send in no window at all, which is every send
//! until the first public address is known. A move back to an earlier network finds its window
//! again while the entries last. IPv6 sends always count.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use super::{Engine, PublicAddrChange};
use crate::ddb::InetSocketAddress;

/// How long a send to an address keeps it out of the triangle test's corner choice: longer than
/// any common UDP NAT or firewall timeout (typically 30 seconds to 5 minutes).
pub const SEEN_ENDPOINT_EXPIRY: Duration = Duration::from_secs(10 * 60);

/// The span of sends that may have gone through the NAT behind public IPv4 address `ip`. `from`
/// of `None` reaches back to the start, and `to` of `None` is still open.
#[derive(Debug, Clone, Copy)]
struct Ipv4Window {
    ip: Ipv4Addr,
    from: Option<Instant>,
    to: Option<Instant>,
}

impl Ipv4Window {
    fn covers(&self, at: Instant) -> bool {
        self.from.is_none_or(|from| at >= from) && self.to.is_none_or(|to| at <= to)
    }
}

/// The addresses this node has sent to, each with when it last did, and how long an entry counts;
/// and the public IPv4 windows that say which NAT an IPv4 send went through.
pub(crate) struct SeenEndpoints {
    sent: HashMap<InetSocketAddress, Instant>,
    expiry: Duration,
    windows: Vec<Ipv4Window>,
    /// When STUN last saw the committed public IPv4 address.
    last_confirmed: Option<Instant>,
    /// A new public IPv4 address STUN has seen but the engine hasn't committed, and when it was
    /// first seen.
    candidate: Option<(Ipv4Addr, Instant)>,
    /// When the last window closed with no address after it (IPv4 lost).
    closed_at: Option<Instant>,
}

impl SeenEndpoints {
    /// An empty list whose entries count for [`SEEN_ENDPOINT_EXPIRY`].
    pub(crate) fn new() -> Self {
        Self {
            sent: HashMap::new(),
            expiry: SEEN_ENDPOINT_EXPIRY,
            windows: Vec::new(),
            last_confirmed: None,
            candidate: None,
            closed_at: None,
        }
    }

    /// Record a send to `addr` at `now`, renewing its entry, and drop entries that have expired.
    fn record(&mut self, addr: InetSocketAddress, now: Instant) {
        let expiry = self.expiry;
        self.sent
            .retain(|_, sent| now.duration_since(*sent) < expiry);
        self.sent.insert(addr, now);
    }

    /// The addresses sent to within the expiry.
    fn current(&self) -> Vec<InetSocketAddress> {
        self.live().map(|(addr, _)| addr.clone()).collect()
    }

    /// The addresses an IPv4 test of public address `public_ipv4` must exclude: every IPv6 entry,
    /// and every IPv4 entry that may have gone through that address's NAT.
    fn current_for_ipv4(&self, public_ipv4: Ipv4Addr) -> Vec<InetSocketAddress> {
        self.live()
            .filter(|(addr, at)| !is_ipv4(addr) || self.may_have_used(**at, public_ipv4))
            .map(|(addr, _)| addr.clone())
            .collect()
    }

    /// Whether a send at `at` may have gone through the NAT behind `ip`: it falls in one of `ip`'s
    /// windows, or in no window, when nothing is known about the NAT it used.
    fn may_have_used(&self, at: Instant, ip: Ipv4Addr) -> bool {
        let mut covered = false;
        for window in self.windows.iter().filter(|w| w.covers(at)) {
            if window.ip == ip {
                return true;
            }
            covered = true;
        }
        !covered
    }

    /// Follow the engine's public IPv4 address through a STUN observation: `prev` is the
    /// committed address, `new` the observed one, and `change` how the engine classified it.
    fn observe(
        &mut self,
        prev: Option<Ipv4Addr>,
        new: Option<Ipv4Addr>,
        change: PublicAddrChange,
        now: Instant,
    ) {
        match (prev, new, change) {
            // The first address, or the first after IPv4 was lost.
            (None, Some(ip), _) => {
                self.open(ip, self.closed_at);
                self.last_confirmed = Some(now);
                self.candidate = None;
            }
            (Some(_), Some(_), PublicAddrChange::Unchanged | PublicAddrChange::PortOnly) => {
                self.last_confirmed = Some(now);
                self.candidate = None;
            }
            (Some(_), Some(ip), PublicAddrChange::PendingIpDebounce) => {
                if self.candidate.is_none_or(|(seen, _)| seen != ip) {
                    self.candidate = Some((ip, now));
                }
            }
            (Some(_), Some(ip), PublicAddrChange::Reset) => {
                let first_seen = self
                    .candidate
                    .filter(|(seen, _)| *seen == ip)
                    .map_or(now, |(_, at)| at);
                self.close(first_seen);
                self.open(ip, self.last_confirmed);
                self.last_confirmed = Some(now);
                self.candidate = None;
            }
            (Some(_), None, _) => {
                self.close(now);
                self.closed_at = Some(now);
                self.candidate = None;
            }
            (None, None, _) => {}
        }
        self.prune(now);
    }

    fn open(&mut self, ip: Ipv4Addr, from: Option<Instant>) {
        self.windows.push(Ipv4Window { ip, from, to: None });
    }

    fn close(&mut self, at: Instant) {
        for window in self.windows.iter_mut().filter(|w| w.to.is_none()) {
            window.to = Some(at);
        }
    }

    /// Drop windows that ended before any entry still counted could have been sent.
    fn prune(&mut self, now: Instant) {
        let expiry = self.expiry;
        self.windows
            .retain(|w| w.to.is_none_or(|to| now.duration_since(to) < expiry));
    }

    fn live(&self) -> impl Iterator<Item = (&InetSocketAddress, &Instant)> {
        self.sent
            .iter()
            .filter(|(_, sent)| sent.elapsed() < self.expiry)
    }
}

/// Whether `addr` is an IPv4 address (an IPv4-mapped IPv6 address counts as IPv4).
fn is_ipv4(addr: &InetSocketAddress) -> bool {
    SocketAddr::try_from(addr.clone()).is_ok_and(|a| a.ip().to_canonical().is_ipv4())
}

impl Engine {
    /// Record a send to `addr`, renewing its entry, and drop entries that have expired.
    pub(crate) fn record_seen_endpoint(&self, addr: InetSocketAddress) {
        match self.seen_endpoints.lock() {
            Ok(mut seen) => seen.record(addr, Instant::now()),
            Err(_) => tracing::error!("[Engine] seen_endpoints lock poisoned"),
        }
    }

    /// The addresses this node has sent to within [`SEEN_ENDPOINT_EXPIRY`], for the triangle
    /// test's `do_not_use_endpoints`.
    pub fn current_seen_endpoints(&self) -> Vec<InetSocketAddress> {
        match self.seen_endpoints.lock() {
            Ok(seen) => seen.current(),
            Err(_) => {
                tracing::error!("[Engine] seen_endpoints lock poisoned");
                Vec::new()
            }
        }
    }

    /// The seen addresses the IPv4 triangle test of public address `public` excludes: those
    /// whose send may have gone through its NAT (#721). With no public address, every one.
    pub fn ipv4_test_seen_endpoints(&self, public: Option<SocketAddrV4>) -> Vec<InetSocketAddress> {
        let Some(public) = public else {
            return self.current_seen_endpoints();
        };
        match self.seen_endpoints.lock() {
            Ok(seen) => seen.current_for_ipv4(*public.ip()),
            Err(_) => {
                tracing::error!("[Engine] seen_endpoints lock poisoned");
                Vec::new()
            }
        }
    }

    /// Follow a STUN observation of the public IPv4 address, classified as `change` against the
    /// committed `prev`, so the seen list knows which NAT each IPv4 send went through (#721).
    pub(super) fn observe_public_ipv4_for_seen_endpoints(
        &self,
        prev: Option<SocketAddrV4>,
        new: Option<SocketAddrV4>,
        change: PublicAddrChange,
    ) {
        match self.seen_endpoints.lock() {
            Ok(mut seen) => seen.observe(
                prev.map(|a| *a.ip()),
                new.map(|a| *a.ip()),
                change,
                Instant::now(),
            ),
            Err(_) => tracing::error!("[Engine] seen_endpoints lock poisoned"),
        }
    }

    /// Test helper: shorten how long a send keeps an address in the seen list.
    pub fn test_set_seen_endpoint_expiry(&self, expiry: Duration) {
        if let Ok(mut seen) = self.seen_endpoints.lock() {
            seen.expiry = expiry;
        }
    }
}
