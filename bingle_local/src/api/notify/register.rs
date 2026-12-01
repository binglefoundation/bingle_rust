//! The `/register` envelope: its body type and the builder that signs it.
//!
//! Registers one APNs device token for the local account so the gateway can fan out `/alert` nudges
//! to it. Signed with the canonical signer shared with `/alert`
//! ([`sign_envelope`]).

use algo_ops::AlgoOps;

use super::envelope::{ENVELOPE_VERSION, SignedEnvelope, fresh_nonce, now_secs, sign_envelope};
use bingle_core::api::bingle_api::BingleError;
use serde::Serialize;

/// Body of a `POST /register` to the notify gateway. Field names match the gateway's request schema
/// (`bingle_notify/src/handlers/register.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisterRequest {
    /// The envelope version, [`ENVELOPE_VERSION`].
    pub v: u32,
    /// The address of the account registering a device (envelope issuer).
    pub iss: String,
    /// Lowercase-hex APNs device token (64 hex chars).
    pub token: String,
    /// APNs environment the token belongs to: `"sandbox"` or `"production"`.
    pub env: String,
    /// APNs topic (the app's bundle ID) the gateway pushes this token to. Absent means the
    /// gateway's default topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Fresh per-request nonce (base64 of >=16 random bytes).
    pub nonce: String,
    /// Absolute expiry (unix seconds), a short window ahead of now.
    pub exp: i64,
    /// Base64 Ed25519 signature over the canonical register message.
    pub sig: String,
}

/// Hex-encode a raw APNs device token exactly as APNs expects it (lowercase, no separators).
///
/// This is the single place the raw `Data` from iOS becomes a token string — keeping it out of the
/// Swift bridge means the encoding can't be mis-captured on the way through. Modern APNs device
/// tokens are no longer a fixed 32 bytes, so length is not validated beyond rejecting an empty
/// token: APNs is the authority on validity (a bad token is pruned on the 410 at fan-out), matching
/// the gateway's `/register` contract (bingle_notify: relax token validation).
#[doc(hidden)]
pub fn encode_apns_token(raw: &[u8]) -> Result<String, BingleError> {
    if raw.is_empty() {
        return Err(BingleError::Other(
            "APNs device token must not be empty".to_string(),
        ));
    }
    let mut hex = String::with_capacity(raw.len() * 2);
    for byte in raw {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

/// Sign the `/register` envelope for `token`, issued by the account `ops` signs for.
///
/// The register `bodyHash` preimage is `token + "\n" + env`, with `"\n" + topic` appended when the
/// client names its APNs topic (the gateway's `bodyHash` in `verify.ts`). An absent topic and an
/// empty one differ: an empty topic still appends the delimiter. This is the one place that knows
/// the preimage.
#[doc(hidden)]
pub fn sign_register_envelope(
    ops: &AlgoOps,
    token: &str,
    env: &str,
    topic: Option<&str>,
    nonce: &str,
    exp: i64,
) -> Result<SignedEnvelope, BingleError> {
    let body = match topic {
        Some(topic) => format!("{token}\n{env}\n{topic}"),
        None => format!("{token}\n{env}"),
    };
    sign_envelope(ops, "register", "", &body, nonce, exp)
}

/// Build and sign the `/register` envelope for `token`, issued by the account `ops` signs for.
///
/// `token` is the lowercase-hex device token; `env` is `"sandbox"`/`"production"`; `topic` is the
/// app's bundle ID, or `None` for the gateway's default. Signed by [`sign_register_envelope`], so
/// the bytes are byte-for-byte identical to the gateway's `verify.ts`. No new crypto.
#[doc(hidden)]
pub fn build_register_request(
    ops: &AlgoOps,
    token: &str,
    env: &str,
    topic: Option<&str>,
    nonce: &str,
    exp: i64,
) -> Result<RegisterRequest, BingleError> {
    let signed = sign_register_envelope(ops, token, env, topic, nonce, exp)?;
    Ok(RegisterRequest {
        v: ENVELOPE_VERSION,
        iss: signed.iss,
        token: token.to_string(),
        env: env.to_string(),
        topic: topic.map(str::to_string),
        nonce: nonce.to_string(),
        exp,
        sig: signed.sig,
    })
}

/// How far ahead a register envelope's `exp` is set by [`build_fresh_register_request`]. The same
/// short window as an alert; the gateway accepts up to 60 s ahead.
const REGISTER_EXP_SECS: i64 = 45;

/// Build and sign the `/register` envelope with a fresh nonce (from the OS CSPRNG) and an `exp`
/// counted from now (issue #392).
///
/// Call this once the signing ops are in hand, so the expiry window starts when the envelope is
/// signed: a caller that set `exp` before waiting for the engine's lock could sign an envelope that
/// had already expired.
pub fn build_fresh_register_request(
    ops: &AlgoOps,
    token: &str,
    env: &str,
    topic: Option<&str>,
) -> Result<RegisterRequest, BingleError> {
    let nonce = fresh_nonce();
    let exp = now_secs() + REGISTER_EXP_SECS;
    build_register_request(ops, token, env, topic, &nonce, exp)
}
