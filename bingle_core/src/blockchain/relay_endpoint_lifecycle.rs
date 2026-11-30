//! A static relay's on-chain endpoint records over its lifetime (issue #500).
//!
//! A relay started with `--static-ip` publishes its IPv4 static endpoint (the compact
//! [`AdvertRecord`](crate::ddb::AdvertRecord) CSV in `static_endpoint` / `static_endpoint_x`)
//! and, with `--static-ip6`, its signed IPv6 record
//! ([`SignedRelayEndpoint6`](crate::blockchain::relay_endpoint6::SignedRelayEndpoint6) in
//! `rsvd_l_b0`):
//!
//! - at start,
//!   [`register_at_start`](crate::blockchain::relay_endpoint_lifecycle::register_at_start)
//!   writes both in one atomic transaction group, and clears a stale IPv6 record left by an
//!   earlier run when this run has no IPv6 address;
//! - at shutdown,
//!   [`clear_at_shutdown`](crate::blockchain::relay_endpoint_lifecycle::clear_at_shutdown)
//!   clears each record only while it is still the one this process wrote, so a replacement
//!   task's newer records survive the redeploy race.
//!
//! The decisions are pure functions, tested without a chain:
//! [`endpoint6_write_at_start`](crate::blockchain::relay_endpoint_lifecycle::endpoint6_write_at_start),
//! [`endpoint_calls`](crate::blockchain::relay_endpoint_lifecycle::endpoint_calls) and
//! [`shutdown_clears`](crate::blockchain::relay_endpoint_lifecycle::shutdown_clears).

use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

use chrono::{DateTime, Utc};
use ed25519_dalek::SigningKey;

use crate::blockchain::algo_bingle::AlgoBingle;
use crate::blockchain::relay_endpoint6::SignedRelayEndpoint6;
use crate::ddb::{AdvertRecord, InetSocketAddress};

/// ARC-4 signature of the contract method that writes the IPv4 static endpoint.
pub const REGISTER_ENDPOINT_METHOD: &str = "register_endpoint(string)void";

/// ARC-4 signature of the contract method that writes the IPv6 static endpoint record.
pub const REGISTER_ENDPOINT6_METHOD: &str = "register_endpoint6(byte[])void";

/// What one write does to the account's IPv6 static endpoint record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint6Write {
    /// Leave the record as it is (no `register_endpoint6` call).
    Keep,
    /// Publish this record.
    Set(SignedRelayEndpoint6),
    /// Delete the record (an empty `register_endpoint6` value).
    Clear,
}

impl std::fmt::Display for Endpoint6Write {
    /// Log form: the record's endpoint rather than its signature bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Endpoint6Write::Keep => write!(f, "unchanged"),
            Endpoint6Write::Set(record) => write!(f, "{}", record.endpoint),
            Endpoint6Write::Clear => write!(f, "cleared"),
        }
    }
}

/// The records this process registered at start; shutdown clears only these.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisteredEndpoints {
    /// The IPv4 compact record, when its registration succeeded.
    pub ipv4: Option<String>,
    /// The IPv6 record, when its registration succeeded.
    pub ipv6: Option<SignedRelayEndpoint6>,
}

/// An account's static endpoint records as currently stored on chain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnChainEndpoints {
    /// The IPv4 compact record (`static_endpoint` + `static_endpoint_x`), if any.
    pub ipv4: Option<String>,
    /// The IPv6 record (`rsvd_l_b0`), if present and validly signed for this account and app.
    pub ipv6: Option<SignedRelayEndpoint6>,
}

/// Which records shutdown clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownClears {
    /// Clear the IPv4 record.
    pub ipv4: bool,
    /// Clear the IPv6 record.
    pub ipv6: bool,
}

/// The IPv6 write a relay makes at start: its own record when it has one; otherwise clear a record
/// still on chain from an earlier run (so discovery never offers an address the relay no longer
/// has); otherwise nothing.
pub fn endpoint6_write_at_start(
    ours: Option<SignedRelayEndpoint6>,
    on_chain: Option<&SignedRelayEndpoint6>,
) -> Endpoint6Write {
    match (ours, on_chain) {
        (Some(record), _) => Endpoint6Write::Set(record),
        (None, Some(_)) => Endpoint6Write::Clear,
        (None, None) => Endpoint6Write::Keep,
    }
}

/// The app-calls, as (method signature, unframed payload), that one atomic group carries: the IPv4
/// write first (`None` leaves it alone, `Some("")` clears it), then the IPv6 write.
pub fn endpoint_calls(
    ipv4: Option<&str>,
    endpoint6: &Endpoint6Write,
) -> Vec<(&'static str, Vec<u8>)> {
    let mut calls = Vec::with_capacity(2);
    if let Some(record) = ipv4 {
        calls.push((REGISTER_ENDPOINT_METHOD, record.as_bytes().to_vec()));
    }
    match endpoint6 {
        Endpoint6Write::Keep => {}
        Endpoint6Write::Set(record) => calls.push((REGISTER_ENDPOINT6_METHOD, record.to_bytes())),
        Endpoint6Write::Clear => calls.push((REGISTER_ENDPOINT6_METHOD, Vec::new())),
    }
    calls
}

/// Which records shutdown clears. Each is cleared only while the on-chain record is the one this
/// process registered ([`AlgoBingle::should_clear_static_endpoint`],
/// [`AlgoBingle::should_clear_endpoint6`]). When the on-chain state can't be read (`on_chain` is
/// `None`), the IPv4 record is cleared anyway, as before #500, and the IPv6 record is cleared when
/// this process registered one.
pub fn shutdown_clears(
    registered: &RegisteredEndpoints,
    on_chain: Option<&OnChainEndpoints>,
) -> ShutdownClears {
    match on_chain {
        Some(current) => ShutdownClears {
            ipv4: AlgoBingle::should_clear_static_endpoint(
                registered.ipv4.as_deref(),
                current.ipv4.as_deref(),
            ),
            ipv6: AlgoBingle::should_clear_endpoint6(
                registered.ipv6.as_ref(),
                current.ipv6.as_ref(),
            ),
        },
        None => ShutdownClears {
            ipv4: true,
            ipv6: registered.ipv6.is_some(),
        },
    }
}

/// What [`register_at_start`] needs to sign and register a relay's static endpoints.
pub struct RelayEndpointsAtStart<'a> {
    /// The Bingle app id.
    pub app_id: u64,
    /// The relay's account address.
    pub address: &'a str,
    /// The relay's account key, which signs both records.
    pub signing_key: &'a SigningKey,
    /// The `--static-ip` endpoint.
    pub static_ip: SocketAddr,
    /// The `--static-ip6` address, published on the `static_ip` port.
    pub static_ip6: Option<Ipv6Addr>,
    /// Whether the node runs as a relay (the IPv4 record's `am_relay`).
    pub am_relay: bool,
    /// The signing time, in Unix seconds (both records' date).
    pub unix_secs: u64,
}

/// The signed IPv4 compact record for `start`.
fn ipv4_record(start: &RelayEndpointsAtStart<'_>) -> String {
    let date = i64::try_from(start.unix_secs)
        .ok()
        .and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0))
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    AdvertRecord::new(
        start.address.to_string(),
        Some(InetSocketAddress::from(start.static_ip)),
        Some(start.am_relay),
        None,
        None,
        date,
        start.signing_key,
    )
    .serialize_csv()
}

/// The signed IPv6 record for `start`, if it has a `static_ip6`.
fn ipv6_record(start: &RelayEndpointsAtStart<'_>) -> Option<SignedRelayEndpoint6> {
    let ip = start.static_ip6?;
    let endpoint = SocketAddrV6::new(ip, start.static_ip.port(), 0, 0);
    let record = SignedRelayEndpoint6::new_signed(
        endpoint,
        start.unix_secs,
        start.app_id,
        start.signing_key,
    );
    if record.is_none() {
        tracing::warn!(
            "[relay_endpoints] IPv6 address {} is not one a relay may advertise; not publishing it",
            IpAddr::V6(ip)
        );
    }
    record
}

/// Register a relay's static endpoints at start (issue #500): the IPv4 record and, with a
/// `static_ip6`, the IPv6 record, in one atomic group. Without a `static_ip6`, a valid IPv6 record
/// already on chain for the account is cleared in the same group.
///
/// If a group with an IPv6 call fails (for example, the app does not have `register_endpoint6`
/// yet), the IPv4 record is registered alone, so the relay stays discoverable over IPv4. Failures
/// are logged, never fatal: the returned [`RegisteredEndpoints`] holds what was registered.
pub fn register_at_start(
    bingle: &AlgoBingle,
    start: &RelayEndpointsAtStart<'_>,
) -> RegisteredEndpoints {
    let ipv4 = ipv4_record(start);
    let ours6 = ipv6_record(start);
    // Without our own record, find out whether a stale one needs clearing. A failed read leaves the
    // IPv6 record alone rather than failing start.
    let on_chain6 = match ours6 {
        Some(_) => None,
        None => match bingle.get_endpoint6(start.app_id, start.address) {
            Ok(current) => current,
            Err(e) => {
                tracing::warn!(
                    "[relay_endpoints] could not read the IPv6 static endpoint ({}); leaving it as it is",
                    e
                );
                None
            }
        },
    };
    let endpoint6 = endpoint6_write_at_start(ours6, on_chain6.as_ref());

    match bingle.write_relay_endpoints(start.app_id, Some(&ipv4), &endpoint6) {
        Ok(txid) => {
            tracing::info!(
                "[relay_endpoints] Registered static endpoints {} (IPv6 {}) for app_id {} (tx: {:?})",
                start.static_ip,
                endpoint6,
                start.app_id,
                txid
            );
            RegisteredEndpoints {
                ipv4: Some(ipv4),
                ipv6: ours6,
            }
        }
        Err(e) if endpoint6 != Endpoint6Write::Keep => {
            tracing::warn!(
                "[relay_endpoints] Failed to register static endpoints {} with IPv6 {} ({}); retrying with the IPv4 record alone",
                start.static_ip,
                endpoint6,
                e
            );
            match bingle.write_relay_endpoints(start.app_id, Some(&ipv4), &Endpoint6Write::Keep) {
                Ok(txid) => {
                    tracing::info!(
                        "[relay_endpoints] Registered static endpoints {} (IPv4 only) for app_id {} (tx: {:?})",
                        start.static_ip,
                        start.app_id,
                        txid
                    );
                    RegisteredEndpoints {
                        ipv4: Some(ipv4),
                        ipv6: None,
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "[relay_endpoints] Failed to register static endpoint '{}': {}",
                        start.static_ip,
                        e
                    );
                    RegisteredEndpoints::default()
                }
            }
        }
        Err(e) => {
            tracing::warn!(
                "[relay_endpoints] Failed to register static endpoint '{}': {}",
                start.static_ip,
                e
            );
            RegisteredEndpoints::default()
        }
    }
}

/// Clear a relay's static endpoints at shutdown (issue #500): each record only while it is still
/// the one this process registered (see [`shutdown_clears`]), together in one group. `address` is
/// the relay's account; `None` is treated like an unreadable state. Failures are logged.
pub fn clear_at_shutdown(
    bingle: &AlgoBingle,
    app_id: u64,
    address: Option<&str>,
    registered: &RegisteredEndpoints,
) {
    let on_chain = match address {
        Some(addr) => match bingle.relay_endpoints(app_id, addr) {
            Ok(current) => Some(current),
            Err(e) => {
                tracing::warn!(
                    "[relay_endpoints] Could not read the current static endpoints ({}); clearing anyway",
                    e
                );
                None
            }
        },
        None => None,
    };
    let clears = shutdown_clears(registered, on_chain.as_ref());
    if !clears.ipv4 || (registered.ipv6.is_some() && !clears.ipv6) {
        tracing::info!(
            "[relay_endpoints] Skipping static endpoints this process did not register or that a newer record replaced: clear IPv4 {}, clear IPv6 {} (registered IPv4 {:?}, on chain IPv4 {:?}, registered IPv6 {:?}, on chain IPv6 {:?})",
            clears.ipv4,
            clears.ipv6,
            registered.ipv4,
            on_chain.as_ref().and_then(|c| c.ipv4.as_deref()),
            registered.ipv6.map(|r| r.endpoint),
            on_chain
                .as_ref()
                .and_then(|c| c.ipv6.map(|r| (r.endpoint, r.timestamp))),
        );
    }
    let ipv4 = clears.ipv4.then_some("");
    let endpoint6 = if clears.ipv6 {
        Endpoint6Write::Clear
    } else {
        Endpoint6Write::Keep
    };
    match bingle.write_relay_endpoints(app_id, ipv4, &endpoint6) {
        Ok(Some(txid)) => tracing::info!(
            "[relay_endpoints] Cleared static endpoints for app_id {} (IPv4 {}, IPv6 {}) (tx: {})",
            app_id,
            clears.ipv4,
            clears.ipv6,
            txid
        ),
        Ok(None) => tracing::debug!("[relay_endpoints] No static endpoints to clear"),
        Err(e) => tracing::warn!(
            "[relay_endpoints] Failed to clear static endpoints for app_id {}: {}",
            app_id,
            e
        ),
    }
}
