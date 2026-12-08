use std::net::SocketAddr;
use std::sync::Arc;

/// States of the endpoint discovery across STUN servers
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StunState {
    None,
    Single,
    Inconsistent,
    Consistent,
    Blocked,
}

pub use crate::util::ip_addr::AddrFamily;

/// Called when the state or endpoint of one address family changes. Each family is tracked on its
/// own, so a dual-stack host reports an IPv4 and an IPv6 state rather than one Inconsistent state.
/// The endpoint is `Some` in `Consistent` (the agreed mapped address) and `Single` (the one mapped
/// address seen so far), and `None` otherwise.
pub type StateChangeHandler =
    Arc<dyn Fn(AddrFamily, StunState, Option<SocketAddr>) + Send + Sync + 'static>;
pub type ErrorHandler = Arc<dyn Fn(String) + Send + Sync + 'static>;
/// Handler to send a packet given a hostname, port and payload bytes.
pub type SendPacketHandler = Arc<dyn Fn(&str, u16, &[u8]) + Send + Sync + 'static>;

/// Trait describing a STUN endpoint finder that polls servers and evaluates consistency
pub trait StunEndpointFinder: Send + Sync {
    /// Initialize the internal state with the provided servers and timing parameters.
    /// Does not start the background thread.
    fn init(&mut self, servers: Vec<SocketAddr>, search_time_ms: u64, repeat_time_ms: u64);

    /// Start a thread that polls the provided list of STUN servers.
    /// search_time_ms is used when state is NONE or SINGLE.
    /// repeat_time_ms is used when state is CONSISTENT or INCONSISTENT.
    fn start(&mut self, servers: Vec<SocketAddr>, search_time_ms: u64, repeat_time_ms: u64);

    /// Restart polling with a new server list after a network change (issue #624), starting the
    /// thread if it isn't running. Unlike `stop` then `start`, a family whose state the handler was
    /// told is kept for one confirmation round, so the handler's view stays in step with the
    /// finder's: a family that the new servers confirm is not reported again, one that changes is
    /// reported, and one that has no answer by the end of the round is reported as None.
    fn restart(&mut self, servers: Vec<SocketAddr>, search_time_ms: u64, repeat_time_ms: u64);

    /// Add `servers` that aren't already polled to the server list, keeping every state as it is:
    /// a family the list was built without (its names didn't resolve then) gains its servers once
    /// they resolve (issue #625). The next poll includes them.
    fn add_servers(&mut self, servers: Vec<SocketAddr>);

    /// The servers polled now: those configured, less any pruned for never answering.
    fn servers(&self) -> Vec<SocketAddr>;

    /// Stop the background thread and clean up resources.
    fn stop(&mut self);

    /// Process an incoming STUN packet. Update the source server status, recompute state
    /// and invoke the state_change_handler if the state has changed.
    fn process_packet(&mut self, from: SocketAddr, data: &[u8]);

    /// Set the state change handler callback.
    fn set_state_change_handler(&mut self, handler: Option<StateChangeHandler>);

    /// Set the error handler callback.
    fn set_error_handler(&mut self, handler: Option<ErrorHandler>);

    /// Set the send packet handler callback used to transmit STUN requests.
    fn set_send_packet_handler(&mut self, handler: Option<SendPacketHandler>);

    /// Reset the internal state to None so that a future STUN response can trigger the state
    /// change handler again (e.g. after a transient "no relay" condition).
    fn reset_state(&mut self);
}
