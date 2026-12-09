//! The endpoints this node has sent to, which the triangle test keeps out of its corner choice
//! (issues #347, #644).
//!
//! A packet to an address opens a path back through this node's NAT or firewall from that address,
//! so a corner relay this node has sent to could fake an open result. Each entry keeps the time
//! this node last sent to the address. An entry older than [`SEEN_ENDPOINT_EXPIRY`] no longer
//! counts: by then any NAT mapping or firewall pinhole it opened has timed out. A network change
//! doesn't clear the list, since an address change on the same network, or rejoining a network
//! within its timeout, leaves the old pinholes open.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::Engine;
use crate::ddb::InetSocketAddress;

/// How long a send to an address keeps it out of the triangle test's corner choice: longer than
/// any common UDP NAT or firewall timeout (typically 30 seconds to 5 minutes).
pub const SEEN_ENDPOINT_EXPIRY: Duration = Duration::from_secs(10 * 60);

/// The addresses this node has sent to, each with when it last did, and how long an entry counts.
pub(crate) struct SeenEndpoints {
    sent: HashMap<InetSocketAddress, Instant>,
    expiry: Duration,
}

impl SeenEndpoints {
    /// An empty list whose entries count for [`SEEN_ENDPOINT_EXPIRY`].
    pub(crate) fn new() -> Self {
        Self {
            sent: HashMap::new(),
            expiry: SEEN_ENDPOINT_EXPIRY,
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
        self.sent
            .iter()
            .filter(|(_, sent)| sent.elapsed() < self.expiry)
            .map(|(addr, _)| addr.clone())
            .collect()
    }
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

    /// Test helper: shorten how long a send keeps an address in the seen list.
    pub fn test_set_seen_endpoint_expiry(&self, expiry: Duration) {
        if let Ok(mut seen) = self.seen_endpoints.lock() {
            seen.expiry = expiry;
        }
    }
}
