//! The DTLS MTU (maximum transmission unit) every session uses (issue #790).
//!
//! OpenSSL sizes handshake datagrams from the MTU its BIO (I/O layer) reports. tokio-openssl's
//! in-memory BIO can't report one, so without a fixed MTU OpenSSL falls back to its minimum and
//! splits every handshake into datagrams of about 256 bytes: 20 for a DTLS 1.2 handshake and 37 for
//! a DTLS 1.3 one with the `X25519MLKEM768` key shares (#737). Each session instead sets this MTU
//! (`SslRef::set_mtu`) and `SslOptions::NO_QUERY_MTU`: OpenSSL clears a DTLS connection when its
//! handshake starts, and keeps a set MTU through that only with `NO_QUERY_MTU`.
//!
//! `NO_QUERY_MTU` also turns off OpenSSL's own fallback, which lowers the MTU after a third
//! handshake timeout. A path that drops datagrams this large (an IPv4 tunnel or VPN with a link MTU
//! under 1,253 bytes) therefore fails the handshake instead of finishing it slowly; a fallback in
//! Bingle's retransmit timer is #791.
//!
//! It comes from the budget `packet_transport::FRPT_MTU` uses (#518):
//!
//! | Layer | Bytes |
//! |---|---:|
//! | IPv6 minimum MTU | 1,280 |
//! | IPv6 header | −40 |
//! | UDP header | −8 |
//! | **UDP payload that crosses any IPv6 path** | **1,232** |
//! | TURN ChannelData header, for a relayed datagram | −4 |
//! | ChannelData padding to 4 bytes (worst case) | −3 |
//! | **DTLS datagram** | **1,225** |
//!
//! So every handshake datagram fits any IPv6 path, direct or relayed, and any IPv4 path with the
//! usual 1,500-byte MTU. IPv4 and IPv6 share the size: IPv4 paths often carry more, but nothing
//! guarantees it, a relay or NAT64 can change the family mid-path, and a larger size would save
//! only a datagram or two per handshake.

/// The UDP payload that always crosses an IPv6 path: the 1,280-byte IPv6 minimum MTU less 40 bytes
/// of IPv6 header and 8 of UDP header.
pub const UDP_PAYLOAD_BUDGET: usize = 1232;

/// What a relay adds to a datagram it forwards: the 4-byte TURN ChannelData header and up to 3
/// bytes of padding to a 4-byte boundary.
pub const CHANNEL_DATA_OVERHEAD: usize = 4 + 3;

/// The largest datagram a DTLS session sends during its handshake, set on every `Ssl`.
pub const DTLS_MTU: u32 = (UDP_PAYLOAD_BUDGET - CHANNEL_DATA_OVERHEAD) as u32;
