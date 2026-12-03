use std::fmt;
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Key type that identifies a network endpoint either by direct socket address
/// or by a relay id (when the channel/address allocation has not happened yet).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkEndpointKey {
    /// Direct socket address if the endpoint is directly reachable.
    pub inet_socket_address: Option<SocketAddr>,
    /// Relay id for endpoints that are identified by relay id.
    #[serde(default)]
    pub relay_id: Option<String>,
    /// TURN relay channel number (16-bit) when using a relay endpoint.
    #[serde(default)]
    pub relay_channel: Option<u16>,
}

impl fmt::Display for NetworkEndpointKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(addr) = self.inet_socket_address {
            write!(f, "NetworkEndpointKey(inetSocketAddress={:?})", addr)
        } else if let (Some(id), Some(ch)) = (&self.relay_id, self.relay_channel) {
            write!(
                f,
                "NetworkEndpointKey(relayId={:?}, relayChannel={})",
                id, ch
            )
        } else if let Some(id) = &self.relay_id {
            // Backward-compat logging (should not occur for new relay keys)
            write!(f, "NetworkEndpointKey(relayId={:?})", id)
        } else {
            write!(f, "NetworkEndpointKey(<empty>)")
        }
    }
}

/// NetworkEndpoint identifies where to send network traffic (direct or via relay).
/// Translated from the provided Kotlin data class.
///
/// Equality, hashing and serialisation ignore `connect_deadline`, which is a hint for one send,
/// not part of the address.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkEndpoint {
    /// Direct socket address if sending directly.
    inet_socket_address: Option<SocketAddr>,
    /// TURN relay channel number if using a relay (16-bit per RFC 5766).
    relay_channel: Option<u16>,
    /// Relay server socket address (IP:port) if using a relay.
    relay_address: Option<SocketAddr>,
    /// Optional relay id (Algorand base32 address) used when a channel has not yet been allocated.
    #[serde(default)]
    relay_id: Option<String>,
    /// How long a new DTLS connection to this endpoint may take, when shorter than the usual
    /// deadline: a speculative direct IPv6 attempt with a fallback (issue #501).
    #[serde(skip)]
    connect_deadline: Option<Duration>,
}

impl PartialEq for NetworkEndpoint {
    fn eq(&self, other: &Self) -> bool {
        self.inet_socket_address == other.inet_socket_address
            && self.relay_channel == other.relay_channel
            && self.relay_address == other.relay_address
            && self.relay_id == other.relay_id
    }
}

impl Eq for NetworkEndpoint {}

impl Hash for NetworkEndpoint {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inet_socket_address.hash(state);
        self.relay_channel.hash(state);
        self.relay_address.hash(state);
        self.relay_id.hash(state);
    }
}

impl NetworkEndpoint {
    /// Construct a direct (non-relay) endpoint key.
    pub fn new_direct(addr: SocketAddr) -> Self {
        Self {
            inet_socket_address: Some(addr),
            relay_channel: None,
            relay_address: None,
            relay_id: None,
            connect_deadline: None,
        }
    }

    /// Construct an empty endpoint (no fields set).
    pub fn new_unset() -> Self {
        Self {
            inet_socket_address: None,
            relay_channel: None,
            relay_address: None,
            relay_id: None,
            connect_deadline: None,
        }
    }

    /// Construct a relay endpoint key.
    pub fn new_relay(
        relay_id: String,
        relay_address: Option<SocketAddr>,
        relay_channel: Option<u16>,
    ) -> Self {
        Self {
            inet_socket_address: None,
            relay_channel,
            relay_address,
            relay_id: Some(relay_id),
            connect_deadline: None,
        }
    }

    /// This endpoint with a shorter deadline for a new DTLS connection to it (issue #501).
    pub fn with_connect_deadline(mut self, deadline: Duration) -> Self {
        self.connect_deadline = Some(deadline);
        self
    }

    /// The deadline for a new DTLS connection to this endpoint, when one was set.
    pub fn connect_deadline(&self) -> Option<Duration> {
        self.connect_deadline
    }

    /// True for a direct IPv6 endpoint (issue #501).
    pub fn is_direct_ipv6(&self) -> bool {
        !self.is_relay() && self.inet_socket_address.is_some_and(|a| a.is_ipv6())
    }

    /// True if this key represents a relay endpoint.
    pub fn is_relay(&self) -> bool {
        self.relay_id.is_some()
    }

    /// The direct internet socket address of this endpoint, if known.
    pub fn inet_socket_address(&self) -> Option<SocketAddr> {
        self.inet_socket_address
    }
    /// The relay channel this endpoint is reached on, for relay endpoints.
    pub fn relay_channel(&self) -> Option<u16> {
        self.relay_channel
    }
    /// The socket address of the relay serving this endpoint, for relay endpoints.
    pub fn relay_address(&self) -> Option<SocketAddr> {
        self.relay_address
    }
    /// The identifier of the relay serving this endpoint, for relay endpoints.
    pub fn relay_id(&self) -> Option<&str> {
        self.relay_id.as_deref()
    }

    /// Set the relay address for this endpoint.
    pub fn set_relay_address(&mut self, addr: Option<SocketAddr>) {
        self.relay_address = addr;
    }
    /// Set the relay channel for this endpoint.
    pub fn set_relay_channel(&mut self, ch: Option<u16>) {
        self.relay_channel = ch;
    }

    /// Build a NetworkEndpointKey from this endpoint.
    /// For relay endpoints, both relay_id and relay_channel must be present.
    pub fn get_key(&self) -> Option<NetworkEndpointKey> {
        if let Some(addr) = self.inet_socket_address {
            Some(NetworkEndpointKey {
                inet_socket_address: Some(addr),
                relay_id: None,
                relay_channel: None,
            })
        } else if let (Some(relay_id), Some(ch)) = (self.relay_id.as_ref(), self.relay_channel) {
            Some(NetworkEndpointKey {
                inet_socket_address: None,
                relay_id: Some(relay_id.clone()),
                relay_channel: Some(ch),
            })
        } else if self.relay_id.is_some() || self.relay_channel.is_some() {
            // Relay endpoint must include both id and channel per requirement
            panic!(
                "NetworkEndpointKey (relay) requires both relay_id and relay_channel: {:?}",
                self
            );
        } else {
            // No fields set; cannot construct a key
            None
        }
    }
}

impl fmt::Display for NetworkEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_relay() {
            write!(
                f,
                "NetworkSourceKey(relayChannel={:?}, relayAddress={:?}, relayId={:?})",
                self.relay_channel, self.relay_address, self.relay_id
            )
        } else if self.relay_id.is_some() {
            write!(f, "NetworkSourceKey(relayId={:?})", self.relay_id)
        } else {
            write!(
                f,
                "NetworkSourceKey(inetSocketAddress={:?})",
                self.inet_socket_address
            )
        }
    }
}
