//! Bingle's Algorand integration: app/asset operations ([`AlgoBingle`](algo_bingle::AlgoBingle)) such as handle
//! registration and lookup, built on the generic [`AlgoOps`](algo_ops::AlgoOps) helpers from the
//! external `algo_ops` crate.

/// Bingle's Algorand application and asset operations,
/// [`AlgoBingle`](crate::blockchain::algo_bingle::AlgoBingle).
pub mod algo_bingle;

/// One account's on-chain registration facts (Bingle$ opt-in, `Handle`, balance against the
/// required funding), read through [`AlgoBingle`](crate::blockchain::algo_bingle::AlgoBingle)
/// (issue #388).
pub mod account_status;

/// The shared Sidewinder node-endpoint record codec
/// ([`SidewinderEndpointRecord`](crate::blockchain::sidewinder_endpoint::SidewinderEndpointRecord)),
/// byte-compatible with Sidewinder `sw-membership`'s `EndpointRecord` (issue #237).
pub mod sidewinder_endpoint;

/// A relay's signed IPv6 static endpoint record
/// ([`SignedRelayEndpoint6`](crate::blockchain::relay_endpoint6::SignedRelayEndpoint6)), stored on
/// chain beside its IPv4 CSV record (issue #500).
pub mod relay_endpoint6;

/// A static relay's on-chain endpoint records over its lifetime: registered together at start in one
/// atomic group, and cleared at shutdown only while still the relay's own (issue #500).
pub mod relay_endpoint_lifecycle;

/// Checking and co-signing the registration service's unsigned registration and handle clash
/// recovery groups (issue #344).
pub mod registration_group;
