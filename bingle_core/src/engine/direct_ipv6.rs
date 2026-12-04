//! Direct IPv6 to a peer before its relay (issue #501).
//!
//! When a peer advertises `endpoint6` and this node can send over IPv6, `lookup_candidates` lists
//! that direct endpoint first. A send tries it with a short connect deadline, so a peer whose
//! advert is stale, or whose IPv6 is filtered, costs little before the relay is used. The engine
//! remembers per peer whether the direct attempt worked, so later sends don't repeat a failure,
//! and forgets on `network_change()`, along with the endpoint backoff cache.

use std::collections::HashMap;
use std::time::Duration;

use super::Engine;

/// The connect deadline for a direct IPv6 attempt that has a fallback. A DTLS handshake to a
/// reachable peer takes well under a second; the usual deadline is 10 s.
pub const DIRECT_IPV6_DEADLINE: Duration = Duration::from_secs(3);

impl Engine {
    /// Whether a direct IPv6 connection to `peer_id` worked on this network: `None` before one
    /// has been tried.
    pub fn direct_ipv6_worked(&self, peer_id: &str) -> Option<bool> {
        match self.direct_ipv6_paths.lock() {
            Ok(g) => g.get(peer_id).copied(),
            Err(_) => {
                tracing::error!("[Engine] direct_ipv6_paths lock poisoned");
                None
            }
        }
    }

    /// Remember whether a direct IPv6 connection to `peer_id` worked.
    pub fn remember_direct_ipv6(&self, peer_id: &str, worked: bool) {
        match self.direct_ipv6_paths.lock() {
            Ok(mut g) => {
                if g.insert(peer_id.to_string(), worked) != Some(worked) {
                    tracing::info!(
                        "[Engine] direct IPv6 to {} {}",
                        peer_id,
                        if worked {
                            "works"
                        } else {
                            "failed; using the next path"
                        }
                    );
                }
            }
            Err(_) => tracing::error!("[Engine] direct_ipv6_paths lock poisoned; not remembered"),
        }
    }

    /// Forget which paths worked: the remembered direct IPv6 results and the per-endpoint send
    /// backoff, which describe the old network.
    pub(crate) fn forget_paths(&self) {
        match self.direct_ipv6_paths.lock() {
            Ok(mut g) => g.clear(),
            Err(_) => tracing::error!("[Engine] direct_ipv6_paths lock poisoned; not cleared"),
        }
        match self.endpoint_status.lock() {
            Ok(mut g) => g.clear(),
            Err(_) => tracing::error!("[Engine] endpoint_status lock poisoned; not cleared"),
        }
        self.packet_transport.forget_legacy_peers();
    }

    /// The connect deadline for a direct IPv6 attempt that has a fallback.
    pub fn direct_ipv6_deadline(&self) -> Duration {
        match self.direct_ipv6_deadline.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] direct_ipv6_deadline lock poisoned");
                DIRECT_IPV6_DEADLINE
            }
        }
    }

    /// Test helper: shorten the direct IPv6 deadline.
    pub fn test_set_direct_ipv6_deadline(&self, deadline: Duration) {
        if let Ok(mut g) = self.direct_ipv6_deadline.lock() {
            *g = deadline;
        }
    }

    /// Whether a loopback `endpoint6` (`::1`) may be published and connected to. Only the
    /// loopback test topologies allow it (issues #501, #611): a real node never publishes
    /// loopback, and a peer's loopback `endpoint6` would point at a port on this device.
    pub fn allows_loopback_endpoint6(&self) -> bool {
        self.allow_loopback_endpoint6
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Test-only: let this node publish a loopback `endpoint6` and connect to a peer's, for the
    /// loopback test topologies (issues #501, #611).
    #[cfg(feature = "test-hooks")]
    pub fn set_allow_loopback_endpoint6_for_tests(&self, allow: bool) {
        self.allow_loopback_endpoint6
            .store(allow, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether `addr` may be used as an `endpoint6`, published or connected to: a global unicast
    /// IPv6 address, or loopback when [`Engine::allows_loopback_endpoint6`].
    pub fn endpoint6_usable(&self, addr: &std::net::SocketAddr) -> bool {
        crate::ddb::is_emittable_endpoint6(addr)
            || (addr.is_ipv6() && addr.ip().is_loopback() && self.allows_loopback_endpoint6())
    }

    /// Test helper: the remembered direct IPv6 results.
    pub fn direct_ipv6_paths_for_tests(&self) -> HashMap<String, bool> {
        self.direct_ipv6_paths
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}
