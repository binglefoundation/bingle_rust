//! The content-free `/alert` body, the canonical `bingle-notify:v2` signer shared with `/register`,
//! and the freshness helpers.
//!
//! Version 2 (issue #590) names accounts by address, which is the public key, so the gateway checks
//! the signature without looking anything up. The bytes match the gateway's `verify.ts` and the
//! committed cross-impl vector.

use algo_ops::AlgoOps;
use base64::{Engine as _, engine::general_purpose};
use bingle_core::api::bingle_api::BingleError;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// How far ahead the alert envelope's `exp` is set. Kept short (the contract allows up to 60s) so a
/// captured envelope cannot be replayed long after give-up.
const ALERT_EXP_SECS: i64 = 45;

/// Number of random bytes in a fresh nonce. The contract requires at least 16 bytes of entropy.
const NONCE_BYTES: usize = 16;

/// The envelope version: the number in a body's `v`, and in the signed message's prefix.
pub const ENVELOPE_VERSION: u32 = 2;

/// Sign the canonical envelope with `ops`' key, returning the base64 signature.
///
/// The signed message is the newline-delimited UTF-8 string
/// `"bingle-notify:v2"\nroute\niss\naudience\nbodyHash\nnonce\nexp`, where `iss` and `audience` are
/// addresses and `bodyHash` is the lowercase hex SHA-256 of `body`. It is signed as
/// `Ed25519(sk, "MX" || message)`, Algorand's byte signing, which `algosdk.verifyBytes` checks.
/// `iss` is always the signer's own address, so it can't disagree with the key.
#[doc(hidden)]
pub fn sign_envelope(
    ops: &AlgoOps,
    route: &str,
    audience: &str,
    body: &str,
    nonce: &str,
    exp: i64,
) -> Result<SignedEnvelope, BingleError> {
    let iss = ops.address_str().map_err(BingleError::from_anyhow)?;
    let body_hash: String = Sha256::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let message = format!(
        "MXbingle-notify:v{ENVELOPE_VERSION}\n{route}\n{iss}\n{audience}\n{body_hash}\n{nonce}\n{exp}"
    );
    let sig = ops
        .sign_bytes(message.as_bytes())
        .map_err(BingleError::from_anyhow)?;
    Ok(SignedEnvelope {
        iss,
        sig: general_purpose::STANDARD.encode(sig),
    })
}

/// The signer's address and its signature, from [`sign_envelope`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedEnvelope {
    /// The signer's address.
    pub iss: String,
    /// Base64 Ed25519 signature.
    pub sig: String,
}

/// Body of a `POST /alert` to the notify gateway. Content-free: it carries no preview or ciphertext
/// and no handle — only the signed envelope identifying `(iss, audience)` and its freshness. Field
/// names match the gateway's request schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertRequest {
    /// The envelope version, [`ENVELOPE_VERSION`].
    pub v: u32,
    /// The address of the account that gave up (envelope issuer).
    pub iss: String,
    /// The address of the recipient to wake.
    pub audience: String,
    /// Fresh per-request nonce (base64 of >=16 random bytes).
    pub nonce: String,
    /// Absolute expiry (unix seconds), a short window ahead of now.
    pub exp: i64,
    /// Base64 Ed25519 signature over the canonical alert message.
    pub sig: String,
}

/// Build and sign the canonical content-free `/alert` envelope for the account at `audience`, issued
/// by the account `ops` signs for. Fails if `audience` isn't a valid address.
#[doc(hidden)]
pub fn build_alert_request(
    ops: &AlgoOps,
    audience: &str,
    nonce: &str,
    exp: i64,
) -> Result<AlertRequest, BingleError> {
    // Decoding doesn't check the checksum, so compare with the address the key makes.
    let key = algo_ops::address_to_byte_key(audience).map_err(BingleError::from_anyhow)?;
    let canonical = algo_ops::byte_key_to_address(&key).map_err(BingleError::from_anyhow)?;
    if canonical != audience {
        return Err(BingleError::Other(
            "the alert's recipient is not a valid address".to_string(),
        ));
    }
    let signed = sign_envelope(ops, "alert", audience, "", nonce, exp)?;
    Ok(AlertRequest {
        v: ENVELOPE_VERSION,
        iss: signed.iss,
        audience: audience.to_string(),
        nonce: nonce.to_string(),
        exp,
        sig: signed.sig,
    })
}

/// A fresh nonce: base64 (no padding) of [`NONCE_BYTES`] random bytes. Random per request so the
/// gateway can reject replays.
#[doc(hidden)]
pub fn fresh_nonce() -> String {
    let mut bytes = [0u8; NONCE_BYTES];
    // getrandom draws from the OS CSPRNG; on the astronomically unlikely failure fall back to a
    // time-derived value rather than panic in the best-effort give-up path.
    if getrandom::getrandom(&mut bytes).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes[..16].copy_from_slice(&now.to_le_bytes());
    }
    general_purpose::STANDARD_NO_PAD.encode(bytes)
}

/// The alert envelope expiry: a short window ([`ALERT_EXP_SECS`]) ahead of `now_secs`.
#[doc(hidden)]
pub fn alert_exp(now_secs: i64) -> i64 {
    now_secs + ALERT_EXP_SECS
}

/// Current unix time in seconds.
#[doc(hidden)]
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Whether a gateway HTTP status counts as an accepted best-effort alert. A `2xx` (delivered/queued)
/// and the gateway's coalescing/rate-limiting `429` are all fine; any other status is treated as a
/// rejection that is logged and ignored — never retried (the nudge fires only once, on give-up).
#[doc(hidden)]
pub fn alert_status_accepted(status: u16) -> bool {
    (200..300).contains(&status) || status == 429
}
