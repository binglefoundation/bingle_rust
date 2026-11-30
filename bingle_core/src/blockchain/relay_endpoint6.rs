//! The on-chain IPv6 static endpoint record of a relay (issue #500).
//!
//! A static relay publishes its IPv4 endpoint as the six-field CSV in `static_endpoint` /
//! `static_endpoint_x`, unchanged so older clients keep discovering it. Its IPv6 endpoint goes in a
//! separate record in the account's `rsvd_l_b0` local byte-slice, written by
//! [`register_endpoint6`](crate::blockchain::algo_bingle::AlgoBingle::register_endpoint6). A CSV
//! record with `endpoint6` would not fit the contract's storage, and older clients reject a CSV
//! with a seventh field.
//!
//! # Layout
//!
//! The record is stored as raw binary (91 bytes; base64 would take 124, more than a local value's
//! 119):
//!
//! - `byte 0` — version,
//!   [`ENDPOINT6_VERSION`](crate::blockchain::relay_endpoint6::ENDPOINT6_VERSION) (`0x81`).
//!   `0x81` can never start valid UTF-8, so algo_ops always returns the value as `0x` plus hex
//!   rather than as text, and
//!   [`SignedRelayEndpoint6::from_state_value`](crate::blockchain::relay_endpoint6::SignedRelayEndpoint6::from_state_value)
//!   decodes it unambiguously.
//! - `16` bytes — IPv6 address.
//! - `2` bytes — port (big-endian).
//! - `8` bytes — timestamp (big-endian Unix seconds).
//! - `64` bytes — Ed25519 signature by the account key over
//!   [`SignedRelayEndpoint6::signing_message`](crate::blockchain::relay_endpoint6::SignedRelayEndpoint6::signing_message).
//!
//! The signed message starts with a domain tag and the app id, so the signature can't be replayed
//! as a DDB `AdvertRecord` signature or from one network's app on another.

use std::net::{Ipv6Addr, SocketAddrV6};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

use crate::ddb::is_advertisable_ipv6;

/// The record's version byte.
pub const ENDPOINT6_VERSION: u8 = 0x81;

/// Length of an encoded record in bytes.
pub const ENDPOINT6_RECORD_LEN: usize = 1 + 16 + 2 + 8 + 64;

/// The most bytes the contract stores under `rsvd_l_b0`: an Algorand local key and value together
/// hold 128 bytes, and the key takes 9.
pub const ENDPOINT6_MAX_STORED_LEN: usize = 119;

/// Prefix of every signed message, keeping these signatures distinct from any other signature made
/// with the account key.
const DOMAIN_TAG: &[u8] = b"bingle-relay-endpoint6\0";

/// A relay's signed IPv6 static endpoint, as stored on chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedRelayEndpoint6 {
    /// The relay's IPv6 address and port.
    pub endpoint: SocketAddrV6,
    /// When the record was signed, in Unix seconds.
    pub timestamp: u64,
    /// Ed25519 signature over [`Self::signing_message`].
    pub signature: [u8; 64],
}

impl SignedRelayEndpoint6 {
    /// Sign `endpoint` for `app_id` with the account key. Returns `None` when the address is not
    /// one a node may advertise (see [`is_advertisable_ipv6`]).
    pub fn new_signed(
        endpoint: SocketAddrV6,
        timestamp: u64,
        app_id: u64,
        signing_key: &SigningKey,
    ) -> Option<Self> {
        if !is_advertisable_ipv6(endpoint.ip()) {
            return None;
        }
        let account_key = signing_key.verifying_key().to_bytes();
        let message = Self::signing_message(&endpoint, timestamp, app_id, &account_key);
        Some(Self {
            endpoint,
            timestamp,
            signature: signing_key.sign(&message).to_bytes(),
        })
    }

    /// The bytes the signature covers: the domain tag, the app id (big-endian), the account's public
    /// key, then the record's fields in stored order.
    pub fn signing_message(
        endpoint: &SocketAddrV6,
        timestamp: u64,
        app_id: u64,
        account_key: &[u8; 32],
    ) -> Vec<u8> {
        let mut message = Vec::with_capacity(DOMAIN_TAG.len() + 8 + 32 + 27);
        message.extend_from_slice(DOMAIN_TAG);
        message.extend_from_slice(&app_id.to_be_bytes());
        message.extend_from_slice(account_key);
        message.push(ENDPOINT6_VERSION);
        message.extend_from_slice(&endpoint.ip().octets());
        message.extend_from_slice(&endpoint.port().to_be_bytes());
        message.extend_from_slice(&timestamp.to_be_bytes());
        message
    }

    /// The stored form, [`ENDPOINT6_RECORD_LEN`] bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(ENDPOINT6_RECORD_LEN);
        bytes.push(ENDPOINT6_VERSION);
        bytes.extend_from_slice(&self.endpoint.ip().octets());
        bytes.extend_from_slice(&self.endpoint.port().to_be_bytes());
        bytes.extend_from_slice(&self.timestamp.to_be_bytes());
        bytes.extend_from_slice(&self.signature);
        bytes
    }

    /// Parse the stored form. Returns `None` for a wrong length or version. Doesn't check the
    /// signature: use [`Self::verify`].
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != ENDPOINT6_RECORD_LEN || bytes[0] != ENDPOINT6_VERSION {
            return None;
        }
        let octets: [u8; 16] = bytes[1..17].try_into().ok()?;
        let port = u16::from_be_bytes(bytes[17..19].try_into().ok()?);
        let timestamp = u64::from_be_bytes(bytes[19..27].try_into().ok()?);
        let signature: [u8; 64] = bytes[27..91].try_into().ok()?;
        Some(Self {
            endpoint: SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0),
            timestamp,
            signature,
        })
    }

    /// Parse a local-state value as algo_ops returns it: `0x` followed by lowercase or uppercase
    /// hex. Returns `None` for anything else, including a value that decoded as text.
    pub fn from_state_value(value: &str) -> Option<Self> {
        let hex = value.strip_prefix("0x")?;
        if hex.len() % 2 != 0 {
            return None;
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
            .collect::<Option<Vec<u8>>>()?;
        Self::from_bytes(&bytes)
    }

    /// Whether the signature is by `account_address`'s key for `app_id`.
    pub fn verify(&self, app_id: u64, account_address: &str) -> bool {
        let Ok(account_key) = algo_ops::address_to_byte_key(account_address) else {
            return false;
        };
        let Ok(verifying_key) = VerifyingKey::from_bytes(&account_key) else {
            return false;
        };
        let message = Self::signing_message(&self.endpoint, self.timestamp, app_id, &account_key);
        verifying_key
            .verify(&message, &Signature::from_bytes(&self.signature))
            .is_ok()
    }
}
