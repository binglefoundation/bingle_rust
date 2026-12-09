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

/// The addresses this node has sent to, each with when it last did.
pub(crate) type SeenEndpoints = HashMap<InetSocketAddress, Instant>;

impl Engine {
    /// Record a send to `addr`, renewing its entry, and drop entries that have expired.
    pub(crate) fn record_seen_endpoint(&self, addr: InetSocketAddress) {
        let expiry = self.seen_endpoint_expiry();
        match self.seen_endpoints.lock() {
            Ok(mut seen) => {
                let now = Instant::now();
                seen.retain(|_, sent| now.duration_since(*sent) < expiry);
                seen.insert(addr, now);
            }
            Err(_) => tracing::error!("[Engine] seen_endpoints lock poisoned"),
        }
    }

    /// The addresses this node has sent to within [`SEEN_ENDPOINT_EXPIRY`], for the triangle
    /// test's `do_not_use_endpoints`.
    pub fn current_seen_endpoints(&self) -> Vec<InetSocketAddress> {
        let expiry = self.seen_endpoint_expiry();
        match self.seen_endpoints.lock() {
            Ok(seen) => seen
                .iter()
                .filter(|(_, sent)| sent.elapsed() < expiry)
                .map(|(addr, _)| addr.clone())
                .collect(),
            Err(_) => {
                tracing::error!("[Engine] seen_endpoints lock poisoned");
                Vec::new()
            }
        }
    }

    fn seen_endpoint_expiry(&self) -> Duration {
        match self.seen_endpoint_expiry.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] seen_endpoint_expiry lock poisoned");
                SEEN_ENDPOINT_EXPIRY
            }
        }
    }

    /// Test helper: shorten how long a send keeps an address in the seen list.
    pub fn test_set_seen_endpoint_expiry(&self, expiry: Duration) {
        if let Ok(mut g) = self.seen_endpoint_expiry.lock() {
            *g = expiry;
        }
    }
}
