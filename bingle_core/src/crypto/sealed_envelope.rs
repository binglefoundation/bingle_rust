//! The versioned store-and-forward envelope: the actual bytes posted to the Sidewinder Mailbox.
//!
//! This wraps hybrid public key encryption (HPKE) into the message format described in the
//! store-and-forward design (§3.3 / §3.4 / §7): a versioned binary frame carrying the sender's
//! authenticity signature and the ordering metadata, all opaque to the sidechain.
//!
//! # Wire format
//!
//! Version 1 carries only suite `0x0001`, whose encapsulated key is 32 bytes:
//!
//! ```text
//! SealedEnvelope v1 = version:u8 (1) | suite_id:u16(BE) | enc:[32] | ciphertext(AEAD(InnerPayload)+16-tag)
//! InnerPayload v1   = sender_id:[32] | sent_time:i64(BE) | message_id:[16] | signature:[64] | text
//! ```
//!
//! Version 2 (issue #751) length-prefixes the encapsulated key, so any suite fits, and its inner
//! signature names its scheme:
//!
//! ```text
//! SealedEnvelope v2 = version:u8 (2) | suite_id:u16(BE) | enc_len:u16(BE) | enc:[enc_len] | ciphertext
//! InnerPayload v2   = sender_id:[32] | sent_time:i64(BE) | message_id:[16] | signer:TypedPublicKey | signature:TypedSignature | text
//! ```
//!
//! The clear header (`version`, `suite_id` and, in version 2, `enc_len`) is bound into the
//! AEAD's associated data, so it can't be changed without breaking authentication; everything else
//! lives inside the ciphertext. Keeping `sender_id` / `sent_time` / `message_id` under the AEAD
//! avoids leaking the social graph and timing to sidechain observers and makes `sent_time`
//! tamper-proof. The recipient id is not on the wire — the Mailbox owner implies it, and the
//! reader reconstructs it from its own key.
//!
//! # Authenticity
//!
//! The inner payload carries the sender's signature over the canonical field set `{ sender_id,
//! recipient_id, text, sent_time }` (see [`canonical_signed_message`]). This is the #94-aligned
//! non-repudiation artifact: one signature serves live, stored, and reported messages.
//!
//! - **Version 1:** an Ed25519 signature, and `sender_id` *is* the sender's Ed25519 public key, so
//!   [`unseal`] verifies it with no lookup.
//! - **Version 2:** `sender_id` is the sender's address, and the payload carries the signer's typed
//!   key. The signature is checked with `verify_for_address`, so the key may be one the address is
//!   rekeyed to ([`EnvelopeReader`]).
//!
//! # Scope
//!
//! Posting to / reading from the Mailbox and replay-dedup bookkeeping are orchestration (issue
//! #200). Perfect forward secrecy is a deferred follow-up — the `version` tag reserves room for it.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::{OsRng, RngCore};

use crate::crypto::alg::{
    AddressAuthority, AlgorandAddress, Authorisation, Schemes, SuiteId, TypedPublicKey,
    TypedSignature, VerifyError, verify_for_address,
};
use crate::crypto::envelope_suite::{SuiteError, Suites};
use crate::crypto::hpke_seal::{self, ENC_LEN};
use crate::crypto::key_convert::{ed25519_pub_to_x25519, ed25519_secret_to_x25519};

/// Envelope version 1: suite `0x0001` only, with a fixed 32-byte encapsulated key and an Ed25519
/// inner signature.
pub const ENVELOPE_V1: u8 = 1;

/// Envelope version 2 (#751): any suite, a length-prefixed encapsulated key, and a typed inner
/// signature.
pub const ENVELOPE_V2: u8 = 2;

/// The newest envelope version this build reads. A newer one is refused with
/// [`EnvelopeOpenError::UnknownVersion`].
pub const ENVELOPE_VERSION: u8 = ENVELOPE_V2;

/// Cipher-suite identifier for HPKE base mode over `DHKEM(X25519, HKDF-SHA256)`, HKDF-SHA256, and
/// ChaCha20-Poly1305 — the one suite implemented by [`crate::crypto::hpke_seal`]. Its registry
/// entry is [`SuiteId::HpkeX25519Sha256ChaCha20Poly1305`].
pub const SUITE_HPKE_X25519_HKDF_SHA256_CHACHA20POLY1305: u16 =
    SuiteId::HpkeX25519Sha256ChaCha20Poly1305.id();

/// The suite [`SealedEnvelope::seal`] uses, and so the suite of every envelope this client posts
/// to a Mailbox (issue #295).
pub const SEAL_SUITE_ID: u16 = SUITE_HPKE_X25519_HKDF_SHA256_CHACHA20POLY1305;

/// Length of an Algorand identity key (a 32-byte Ed25519 public key).
const ID_LEN: usize = 32;
/// Length of the per-message identifier used for the reader's replay dedup.
const MESSAGE_ID_LEN: usize = 16;
/// Length of an Ed25519 signature.
const SIGNATURE_LEN: usize = 64;
/// Length of a big-endian `i64` timestamp.
const SENT_TIME_LEN: usize = 8;

/// Fixed-size portion of an [`InnerPayload`] preceding the variable-length text.
const INNER_HEADER_LEN: usize = ID_LEN + SENT_TIME_LEN + MESSAGE_ID_LEN + SIGNATURE_LEN;
/// Fixed-size portion of a version 1 [`SealedEnvelope`] preceding the variable-length ciphertext.
const ENVELOPE_HEADER_LEN: usize = 1 + 2 + ENC_LEN;
/// The part of a version 2 envelope before the encapsulated key: version, suite and its length.
const V2_HEADER_LEN: usize = 1 + 2 + 2;
/// The part of a version 2 inner payload before the signer's key.
const V2_INNER_FIXED_LEN: usize = ID_LEN + SENT_TIME_LEN + MESSAGE_ID_LEN;

/// Returns the human-readable cipher-suite name for `suite_id`, or `None` if it is not a suite this
/// build understands (see [`SuiteId::from_id`]).
pub fn suite_name(suite_id: u16) -> Option<&'static str> {
    SuiteId::from_id(suite_id).ok().map(SuiteId::name)
}

/// Builds the canonical byte encoding of the signed field set `{ sender_id, recipient_id, text,
/// sent_time }`, shared with the Engine message-signing story (issue #94).
///
/// The encoding is the plain concatenation `sender_id | recipient_id | sent_time(BE i64) | text`,
/// with `text` last so its variable length is unambiguous. It is signed with pure Ed25519 (no
/// separate prehash), which is what verifies it. `sender_id` and `recipient_id` are not both on the
/// wire — the verifier reconstructs `recipient_id` from the Mailbox owner (its own key).
pub fn canonical_signed_message(
    sender_id: &[u8; ID_LEN],
    recipient_id: &[u8; ID_LEN],
    sent_time: i64,
    text: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(ID_LEN + ID_LEN + SENT_TIME_LEN + text.len());
    out.extend_from_slice(sender_id);
    out.extend_from_slice(recipient_id);
    out.extend_from_slice(&sent_time.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    out
}

/// The plaintext sealed inside a version 1 [`SealedEnvelope`]: the sender's identity, the ordering
/// metadata, the authenticity signature, and the message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerPayload {
    /// Sender's Algorand identity (their 32-byte Ed25519 public key).
    pub sender_id: [u8; ID_LEN],
    /// Sender-asserted send time (epoch milliseconds), authenticated by the signature.
    pub sent_time: i64,
    /// Random per-message identifier for the reader's replay dedup.
    pub message_id: [u8; MESSAGE_ID_LEN],
    /// Ed25519 signature over [`canonical_signed_message`].
    pub signature: [u8; SIGNATURE_LEN],
    /// The message text.
    pub text: String,
}

impl InnerPayload {
    /// Builds an inner payload and signs it with `sender_key` over the canonical field set.
    ///
    /// `recipient_id` is the recipient's Algorand identity; it is folded into the signature but not
    /// stored in the payload (the reader reconstructs it from its own key).
    pub fn new_signed(
        sender_key: &SigningKey,
        recipient_id: &[u8; ID_LEN],
        sent_time: i64,
        message_id: [u8; MESSAGE_ID_LEN],
        text: String,
    ) -> InnerPayload {
        let sender_id = sender_key.verifying_key().to_bytes();
        let message = canonical_signed_message(&sender_id, recipient_id, sent_time, &text);
        let signature = sender_key.sign(&message).to_bytes();
        InnerPayload {
            sender_id,
            sent_time,
            message_id,
            signature,
            text,
        }
    }

    /// Serializes the payload to its canonical wire bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(INNER_HEADER_LEN + self.text.len());
        out.extend_from_slice(&self.sender_id);
        out.extend_from_slice(&self.sent_time.to_be_bytes());
        out.extend_from_slice(&self.message_id);
        out.extend_from_slice(&self.signature);
        out.extend_from_slice(self.text.as_bytes());
        out
    }

    /// Parses an inner payload from its wire bytes.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeParseError::InnerTooShort`] if `bytes` is shorter than the fixed header, or
    /// [`EnvelopeParseError::InvalidText`] if the trailing text is not valid UTF-8.
    pub fn from_bytes(bytes: &[u8]) -> Result<InnerPayload, EnvelopeParseError> {
        if bytes.len() < INNER_HEADER_LEN {
            return Err(EnvelopeParseError::InnerTooShort);
        }
        let (sender_id, sent_time, message_id) = read_inner_fixed(bytes);

        let sig_start = V2_INNER_FIXED_LEN;
        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(&bytes[sig_start..sig_start + SIGNATURE_LEN]);

        let text = String::from_utf8(bytes[INNER_HEADER_LEN..].to_vec())
            .map_err(|_| EnvelopeParseError::InvalidText)?;

        Ok(InnerPayload {
            sender_id,
            sent_time,
            message_id,
            signature,
            text,
        })
    }

    /// Verifies the inner signature against `recipient_id` (the opener's own identity).
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::BadSenderKey`] if `sender_id` is not a valid Ed25519 public key,
    /// or [`EnvelopeOpenError::BadSignature`] if the signature does not verify — including when any
    /// signed field (`sender_id`, `recipient_id`, `text`, `sent_time`) has been altered.
    pub fn verify(&self, recipient_id: &[u8; ID_LEN]) -> Result<(), EnvelopeOpenError> {
        let sender_key =
            VerifyingKey::from_bytes(&self.sender_id).map_err(EnvelopeOpenError::BadSenderKey)?;
        let message =
            canonical_signed_message(&self.sender_id, recipient_id, self.sent_time, &self.text);
        let signature = Signature::from_bytes(&self.signature);
        sender_key
            .verify(&message, &signature)
            .map_err(|_| EnvelopeOpenError::BadSignature)
    }
}

/// Reads the fields both inner payload versions start with: `sender_id | sent_time | message_id`.
/// `bytes` must be at least [`V2_INNER_FIXED_LEN`] long.
fn read_inner_fixed(bytes: &[u8]) -> ([u8; ID_LEN], i64, [u8; MESSAGE_ID_LEN]) {
    let mut sender_id = [0u8; ID_LEN];
    sender_id.copy_from_slice(&bytes[0..ID_LEN]);

    let mut sent_time_bytes = [0u8; SENT_TIME_LEN];
    sent_time_bytes.copy_from_slice(&bytes[ID_LEN..ID_LEN + SENT_TIME_LEN]);
    let sent_time = i64::from_be_bytes(sent_time_bytes);

    let id_start = ID_LEN + SENT_TIME_LEN;
    let mut message_id = [0u8; MESSAGE_ID_LEN];
    message_id.copy_from_slice(&bytes[id_start..id_start + MESSAGE_ID_LEN]);
    (sender_id, sent_time, message_id)
}

/// The plaintext sealed inside a version 2 envelope (#751): as version 1, but the sender is its
/// address and the signature is typed, made by `signer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerPayloadV2 {
    /// The sender's Algorand address.
    pub sender_id: [u8; ID_LEN],
    /// Sender-asserted send time (epoch milliseconds), authenticated by the signature.
    pub sent_time: i64,
    /// Random per-message identifier for the reader's replay dedup.
    pub message_id: [u8; MESSAGE_ID_LEN],
    /// The key that signed: the address's own, or one the address authorises.
    pub signer: TypedPublicKey,
    /// The signature over [`canonical_signed_message`].
    pub signature: TypedSignature,
    /// The message text.
    pub text: String,
}

impl InnerPayloadV2 {
    /// Builds a payload from `sender_id` (the sender's address), signed by `signer` over the
    /// canonical field set. `recipient_id` is folded into the signature but not stored.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeSealError::Signer`] if the signer's key isn't a valid Ed25519 key.
    pub fn new_signed(
        sender_id: [u8; ID_LEN],
        signer: &SigningKey,
        recipient_id: &[u8; ID_LEN],
        sent_time: i64,
        message_id: [u8; MESSAGE_ID_LEN],
        text: String,
    ) -> Result<InnerPayloadV2, EnvelopeSealError> {
        let signer_key = TypedPublicKey::ed25519(signer.verifying_key().to_bytes())
            .map_err(|e| EnvelopeSealError::Signer(e.to_string()))?;
        let message = canonical_signed_message(&sender_id, recipient_id, sent_time, &text);
        let signature = TypedSignature::ed25519(signer.sign(&message).to_bytes());
        Ok(InnerPayloadV2 {
            sender_id,
            sent_time,
            message_id,
            signer: signer_key,
            signature,
            text,
        })
    }

    /// Serializes the payload to its wire bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let signer = self.signer.to_bytes();
        let signature = self.signature.to_bytes();
        let mut out = Vec::with_capacity(
            V2_INNER_FIXED_LEN + signer.len() + signature.len() + self.text.len(),
        );
        out.extend_from_slice(&self.sender_id);
        out.extend_from_slice(&self.sent_time.to_be_bytes());
        out.extend_from_slice(&self.message_id);
        out.extend_from_slice(&signer);
        out.extend_from_slice(&signature);
        out.extend_from_slice(self.text.as_bytes());
        out
    }

    /// Parses a payload from its wire bytes, reading the typed key and signature through
    /// `schemes`.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeParseError::InnerTooShort`] if the fixed fields are missing,
    /// [`EnvelopeParseError::InvalidSigner`] / [`EnvelopeParseError::InvalidSignature`] if the
    /// typed key or signature can't be read, or [`EnvelopeParseError::InvalidText`].
    pub fn from_bytes(bytes: &[u8], schemes: &Schemes) -> Result<Self, EnvelopeParseError> {
        if bytes.len() < V2_INNER_FIXED_LEN {
            return Err(EnvelopeParseError::InnerTooShort);
        }
        let (sender_id, sent_time, message_id) = read_inner_fixed(bytes);
        let rest = &bytes[V2_INNER_FIXED_LEN..];
        let (signer, used) = schemes
            .read_key(rest)
            .map_err(|_| EnvelopeParseError::InvalidSigner)?;
        let rest = &rest[used..];
        let (signature, used) = schemes
            .read_signature(rest)
            .map_err(|_| EnvelopeParseError::InvalidSignature)?;
        let text = String::from_utf8(rest[used..].to_vec())
            .map_err(|_| EnvelopeParseError::InvalidText)?;
        Ok(InnerPayloadV2 {
            sender_id,
            sent_time,
            message_id,
            signer,
            signature,
            text,
        })
    }

    /// Checks the signature against `recipient_id` (the opener's own identity), and that
    /// `authority` lets the signer sign for the sender's address.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::BadSignature`] if the signature doesn't verify, or
    /// [`EnvelopeOpenError::SignerRefused`] if the signer may not sign for the sender.
    pub fn verify(
        &self,
        recipient_id: &[u8; ID_LEN],
        authority: &dyn AddressAuthority,
    ) -> Result<Authorisation, EnvelopeOpenError> {
        let message =
            canonical_signed_message(&self.sender_id, recipient_id, self.sent_time, &self.text);
        verify_for_address(
            &AlgorandAddress::from_bytes(self.sender_id),
            &message,
            &self.signer,
            &self.signature,
            authority,
        )
        .map_err(|e| match e {
            VerifyError::BadSignature => EnvelopeOpenError::BadSignature,
            other => EnvelopeOpenError::SignerRefused(other),
        })
    }
}

/// The versioned binary envelope posted to the Mailbox, in version 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEnvelope {
    /// Framing version (see [`ENVELOPE_V1`]).
    pub version: u8,
    /// Cipher-suite identifier (see [`suite_name`]).
    pub suite_id: u16,
    /// HPKE encapsulated key.
    pub enc: [u8; ENC_LEN],
    /// AEAD ciphertext over the [`InnerPayload`] (includes the 16-byte tag).
    pub ciphertext: Vec<u8>,
}

impl SealedEnvelope {
    /// Seals `inner` for `recipient_ed25519_pub` (a decoded Algorand address), producing the
    /// envelope. The version and suite id are bound into the AEAD's associated data.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeSealError::KeyConvert`] if the recipient key is not a valid identity key,
    /// or [`EnvelopeSealError::Hpke`] if the HPKE seal fails.
    pub fn seal(
        recipient_ed25519_pub: [u8; ID_LEN],
        inner: &InnerPayload,
    ) -> Result<SealedEnvelope, EnvelopeSealError> {
        let recipient_x =
            ed25519_pub_to_x25519(recipient_ed25519_pub).map_err(EnvelopeSealError::KeyConvert)?;
        let aad = associated_data(ENVELOPE_V1, SEAL_SUITE_ID);
        let (enc, ciphertext) = hpke_seal::seal(&recipient_x, &aad, &inner.to_bytes())
            .map_err(EnvelopeSealError::Hpke)?;
        Ok(SealedEnvelope {
            version: ENVELOPE_V1,
            suite_id: SEAL_SUITE_ID,
            enc,
            ciphertext,
        })
    }

    /// Decrypts the envelope with `recipient_ed25519_key`, returning the inner payload *without*
    /// verifying its signature (callers use [`InnerPayload::verify`], as [`unseal`] does).
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::UnknownVersion`] / [`EnvelopeOpenError::UnknownSuite`] if the
    /// framing is not version 1 with a suite this build understands, [`EnvelopeOpenError::Unseal`]
    /// if AEAD authentication fails (wrong key or tampered ciphertext / framing), or
    /// [`EnvelopeOpenError::Parse`] if the decrypted inner bytes are malformed.
    pub fn unseal(
        &self,
        recipient_ed25519_key: &SigningKey,
    ) -> Result<InnerPayload, EnvelopeOpenError> {
        if self.version != ENVELOPE_V1 {
            return Err(EnvelopeOpenError::UnknownVersion(self.version));
        }
        if suite_name(self.suite_id).is_none() {
            return Err(EnvelopeOpenError::UnknownSuite(self.suite_id));
        }
        let recipient_x = ed25519_secret_to_x25519(recipient_ed25519_key);
        let aad = associated_data(self.version, self.suite_id);
        let inner_bytes = hpke_seal::unseal(&recipient_x, &self.enc, &aad, &self.ciphertext)
            .map_err(EnvelopeOpenError::Unseal)?;
        InnerPayload::from_bytes(&inner_bytes).map_err(EnvelopeOpenError::Parse)
    }

    /// Serializes the envelope to its wire bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + self.ciphertext.len());
        out.push(self.version);
        out.extend_from_slice(&self.suite_id.to_be_bytes());
        out.extend_from_slice(&self.enc);
        out.extend_from_slice(&self.ciphertext);
        out
    }

    /// Parses an envelope from its wire bytes. Structural only: version and suite id are checked at
    /// [`SealedEnvelope::unseal`] / [`unseal`] time.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeParseError::EnvelopeTooShort`] if `bytes` is shorter than the fixed header.
    pub fn from_bytes(bytes: &[u8]) -> Result<SealedEnvelope, EnvelopeParseError> {
        if bytes.len() < ENVELOPE_HEADER_LEN {
            return Err(EnvelopeParseError::EnvelopeTooShort);
        }
        let version = bytes[0];
        let suite_id = u16::from_be_bytes([bytes[1], bytes[2]]);
        let mut enc = [0u8; ENC_LEN];
        enc.copy_from_slice(&bytes[3..3 + ENC_LEN]);
        let ciphertext = bytes[ENVELOPE_HEADER_LEN..].to_vec();
        Ok(SealedEnvelope {
            version,
            suite_id,
            enc,
            ciphertext,
        })
    }

    /// Returns this envelope's cipher-suite name, or `None` if the suite id is unknown.
    pub fn suite_name(&self) -> Option<&'static str> {
        suite_name(self.suite_id)
    }
}

/// A version 2 envelope (#751): any suite, with a length-prefixed encapsulated key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEnvelopeV2 {
    /// Cipher-suite identifier, looked up in [`Suites`].
    pub suite_id: u16,
    /// The suite's encapsulated key.
    pub enc: Vec<u8>,
    /// AEAD ciphertext over the [`InnerPayloadV2`].
    pub ciphertext: Vec<u8>,
}

impl SealedEnvelopeV2 {
    /// Seals `inner` with suite `suite_id` for the recipient whose identity key is
    /// `recipient_identity`. The version, suite and encapsulated key's length are bound into the
    /// AEAD's associated data.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeSealError::UnknownSuite`] for a suite not in `suites`,
    /// [`EnvelopeSealError::Suite`] if sealing fails, or [`EnvelopeSealError::EncTooLong`] if the
    /// encapsulated key doesn't fit its 16-bit length.
    pub fn seal(
        suites: &Suites,
        suite_id: u16,
        recipient_identity: [u8; ID_LEN],
        inner: &InnerPayloadV2,
    ) -> Result<SealedEnvelopeV2, EnvelopeSealError> {
        let suite = suites
            .get(suite_id)
            .map_err(|_| EnvelopeSealError::UnknownSuite(suite_id))?;
        // The associated data binds the encapsulated key's length, which the suite fixes.
        let enc_len = u16::try_from(suite.enc_len())
            .map_err(|_| EnvelopeSealError::EncTooLong(suite.enc_len()))?;
        let aad = associated_data_v2(suite_id, enc_len);
        let (enc, ciphertext) = suite
            .seal(&recipient_identity, &aad, &inner.to_bytes())
            .map_err(EnvelopeSealError::Suite)?;
        if enc.len() != suite.enc_len() {
            return Err(EnvelopeSealError::Suite(SuiteError::EncLength {
                got: enc.len(),
                expected: suite.enc_len(),
            }));
        }
        Ok(SealedEnvelopeV2 {
            suite_id,
            enc,
            ciphertext,
        })
    }

    /// Decrypts the envelope with the recipient's identity key, returning the inner payload bytes
    /// without parsing or verifying them.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::UnknownSuite`] for a suite not in `suites`, or
    /// [`EnvelopeOpenError::Suite`] if authentication fails.
    pub fn open(
        &self,
        suites: &Suites,
        identity: &SigningKey,
    ) -> Result<Vec<u8>, EnvelopeOpenError> {
        let suite = suites
            .get(self.suite_id)
            .map_err(|_| EnvelopeOpenError::UnknownSuite(self.suite_id))?;
        let enc_len = u16::try_from(self.enc.len())
            .map_err(|_| EnvelopeOpenError::Parse(EnvelopeParseError::EnvelopeTooShort))?;
        let aad = associated_data_v2(self.suite_id, enc_len);
        suite
            .open(identity, &self.enc, &aad, &self.ciphertext)
            .map_err(EnvelopeOpenError::Suite)
    }

    /// Serializes the envelope to its wire bytes. The encapsulated key is at most `u16::MAX`
    /// bytes, as [`SealedEnvelopeV2::seal`] checks.
    pub fn to_bytes(&self) -> Vec<u8> {
        let enc_len = u16::try_from(self.enc.len()).unwrap_or(u16::MAX);
        let mut out = Vec::with_capacity(V2_HEADER_LEN + self.enc.len() + self.ciphertext.len());
        out.push(ENVELOPE_V2);
        out.extend_from_slice(&self.suite_id.to_be_bytes());
        out.extend_from_slice(&enc_len.to_be_bytes());
        out.extend_from_slice(&self.enc);
        out.extend_from_slice(&self.ciphertext);
        out
    }

    /// Parses a version 2 envelope from its wire bytes. Structural only: the suite is checked when
    /// it is opened.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::UnknownVersion`] if the version isn't 2, or
    /// [`EnvelopeOpenError::Parse`] if the header or encapsulated key is cut short.
    pub fn from_bytes(bytes: &[u8]) -> Result<SealedEnvelopeV2, EnvelopeOpenError> {
        let too_short = EnvelopeOpenError::Parse(EnvelopeParseError::EnvelopeTooShort);
        let Some(&version) = bytes.first() else {
            return Err(too_short);
        };
        if version != ENVELOPE_V2 {
            return Err(EnvelopeOpenError::UnknownVersion(version));
        }
        if bytes.len() < V2_HEADER_LEN {
            return Err(too_short);
        }
        let suite_id = u16::from_be_bytes([bytes[1], bytes[2]]);
        let enc_len = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
        let Some(enc) = bytes.get(V2_HEADER_LEN..V2_HEADER_LEN + enc_len) else {
            return Err(too_short);
        };
        Ok(SealedEnvelopeV2 {
            suite_id,
            enc: enc.to_vec(),
            ciphertext: bytes[V2_HEADER_LEN + enc_len..].to_vec(),
        })
    }
}

/// A message recovered and verified by [`unseal`] or an [`EnvelopeReader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedMessage {
    /// Verified sender identity: their Algorand address bytes.
    pub sender_id: [u8; ID_LEN],
    /// Authenticated send time (epoch milliseconds).
    pub sent_time: i64,
    /// Per-message identifier for the reader's replay dedup (issue #200).
    pub message_id: [u8; MESSAGE_ID_LEN],
    /// The message text.
    pub text: String,
    /// The retained Ed25519 signature, for later attachment to a report. Reports carry typed
    /// signatures from #752; until then a version 2 envelope's signature must be Ed25519.
    pub signature: [u8; SIGNATURE_LEN],
    /// The cipher suite the envelope was sealed with (see [`suite_name`]), so the reader can report
    /// what protected the message (issue #292).
    pub suite_id: u16,
}

/// Seals `text` for `recipient_ed25519_pub`, signing it with `sender_ed25519_key`, and returns the
/// wire bytes of a version 1 [`SealedEnvelope`].
///
/// A random `message_id` is generated for the reader's replay dedup, and a fresh HPKE ephemeral is
/// drawn per call, so sealing the same text twice yields different bytes.
///
/// # Errors
///
/// Returns [`EnvelopeSealError`] if the recipient key is invalid or the HPKE seal fails.
pub fn seal(
    recipient_ed25519_pub: [u8; ID_LEN],
    sender_ed25519_key: &SigningKey,
    sent_time: i64,
    text: &str,
) -> Result<Vec<u8>, EnvelopeSealError> {
    let inner = InnerPayload::new_signed(
        sender_ed25519_key,
        &recipient_ed25519_pub,
        sent_time,
        random_message_id(),
        text.to_string(),
    );
    Ok(SealedEnvelope::seal(recipient_ed25519_pub, &inner)?.to_bytes())
}

/// Seals `text` for `recipient_ed25519_pub` using the sender's 32-byte Ed25519 private key
/// `sender_private_key` (the account secret, as returned by
/// `algo_ops::AlgoOps::seed_from_passphrase`), and returns the wire bytes of a version 1
/// [`SealedEnvelope`].
///
/// A convenience over [`seal`] for callers that hold the raw account private key rather than a
/// [`SigningKey`] — it builds the signing key from the private key so the caller (e.g.
/// `bingle_local`'s store-and-forward post, issue #214) need not depend on `ed25519_dalek`. The
/// private key's derived public key is the account's Algorand address, matching how
/// `address_from_passphrase` derives it.
///
/// # Errors
///
/// Returns [`EnvelopeSealError`] if the recipient key is invalid or the HPKE seal fails.
pub fn seal_from_private_key(
    sender_private_key: [u8; ID_LEN],
    recipient_ed25519_pub: [u8; ID_LEN],
    sent_time: i64,
    text: &str,
) -> Result<Vec<u8>, EnvelopeSealError> {
    let signing_key = SigningKey::from_bytes(&sender_private_key);
    seal(recipient_ed25519_pub, &signing_key, sent_time, text)
}

/// Seals `text` in a version 2 envelope with suite `suite_id`, for the recipient whose identity key
/// is `recipient_identity`, from the sender at address `sender_id`, signed by `signer` (the
/// address's own key, or one it authorises). Returns the wire bytes.
///
/// # Errors
///
/// Returns [`EnvelopeSealError`] for an unknown suite, an invalid key, or a failed seal.
pub fn seal_v2(
    suites: &Suites,
    suite_id: u16,
    recipient_identity: [u8; ID_LEN],
    sender_id: [u8; ID_LEN],
    signer: &SigningKey,
    sent_time: i64,
    text: &str,
) -> Result<Vec<u8>, EnvelopeSealError> {
    let inner = InnerPayloadV2::new_signed(
        sender_id,
        signer,
        &recipient_identity,
        sent_time,
        random_message_id(),
        text.to_string(),
    )?;
    Ok(SealedEnvelopeV2::seal(suites, suite_id, recipient_identity, &inner)?.to_bytes())
}

/// Seals `text` in a version 2 envelope with suite `0x0001` for `recipient_identity`, from the
/// account whose 32-byte Ed25519 private key is `sender_private_key`. The counterpart of
/// [`seal_from_private_key`] for version 2.
///
/// # Errors
///
/// Returns [`EnvelopeSealError`] if the recipient key is invalid or the seal fails.
pub fn seal_v2_from_private_key(
    sender_private_key: [u8; ID_LEN],
    recipient_identity: [u8; ID_LEN],
    sent_time: i64,
    text: &str,
) -> Result<Vec<u8>, EnvelopeSealError> {
    let signer = SigningKey::from_bytes(&sender_private_key);
    seal_v2(
        &Suites::new(),
        SEAL_SUITE_ID,
        recipient_identity,
        signer.verifying_key().to_bytes(),
        &signer,
        sent_time,
        text,
    )
}

/// Unseals the wire bytes of a version 1 [`SealedEnvelope`] with `recipient_ed25519_key`,
/// verifying the sender's signature, and returns the recovered [`OpenedMessage`]. The inverse of
/// [`seal`]. An [`EnvelopeReader`] opens every version.
///
/// # Errors
///
/// Returns [`EnvelopeOpenError`] on malformed framing, an unknown version or suite, a wrong
/// recipient key, tampered ciphertext / framing, malformed inner bytes, or a bad inner signature.
pub fn unseal(
    recipient_ed25519_key: &SigningKey,
    bytes: &[u8],
) -> Result<OpenedMessage, EnvelopeOpenError> {
    let envelope = SealedEnvelope::from_bytes(bytes).map_err(EnvelopeOpenError::Parse)?;
    let suite_id = envelope.suite_id;
    let inner = envelope.unseal(recipient_ed25519_key)?;
    let recipient_id = recipient_ed25519_key.verifying_key().to_bytes();
    inner.verify(&recipient_id)?;
    Ok(OpenedMessage {
        sender_id: inner.sender_id,
        sent_time: inner.sent_time,
        message_id: inner.message_id,
        text: inner.text,
        signature: inner.signature,
        suite_id,
    })
}

/// Unseals the wire bytes of a version 1 [`SealedEnvelope`] with the recipient's 32-byte Ed25519
/// private key `recipient_private_key` (the account secret, as returned by
/// `algo_ops::AlgoOps::seed_from_passphrase`), verifying the sender's signature, and returns the
/// recovered [`OpenedMessage`].
///
/// A convenience over [`unseal`] for callers that hold the raw account private key rather than a
/// [`SigningKey`]. The counterpart to [`seal_from_private_key`].
///
/// # Errors
///
/// Returns [`EnvelopeOpenError`] on the same conditions as [`unseal`].
pub fn unseal_with_private_key(
    recipient_private_key: [u8; ID_LEN],
    bytes: &[u8],
) -> Result<OpenedMessage, EnvelopeOpenError> {
    let signing_key = SigningKey::from_bytes(&recipient_private_key);
    unseal(&signing_key, bytes)
}

/// Opens envelopes of every version this build reads: the suites, signature schemes and address
/// authority a version 2 envelope needs.
pub struct EnvelopeReader {
    suites: Suites,
    schemes: Schemes,
    authority: Box<dyn AddressAuthority>,
}

impl EnvelopeReader {
    /// A reader with these suites, schemes and authority. Production code passes
    /// `Suites::new()`, `Schemes::new()` and `BingleAuthority::reading_envelopes`.
    pub fn new(suites: Suites, schemes: Schemes, authority: Box<dyn AddressAuthority>) -> Self {
        EnvelopeReader {
            suites,
            schemes,
            authority,
        }
    }

    /// Opens an envelope with the recipient's identity key and verifies its sender.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeOpenError::UnknownVersion`] for a version this build doesn't read, and
    /// otherwise as [`unseal`] for version 1, or for version 2 also
    /// [`EnvelopeOpenError::SignerRefused`] when the signer may not sign for the sender.
    pub fn open(
        &self,
        recipient_key: &SigningKey,
        bytes: &[u8],
    ) -> Result<OpenedMessage, EnvelopeOpenError> {
        match bytes.first() {
            Some(&ENVELOPE_V1) => unseal(recipient_key, bytes),
            Some(&ENVELOPE_V2) => self.open_v2(recipient_key, bytes),
            Some(&other) => Err(EnvelopeOpenError::UnknownVersion(other)),
            None => Err(EnvelopeOpenError::Parse(
                EnvelopeParseError::EnvelopeTooShort,
            )),
        }
    }

    /// As [`EnvelopeReader::open`], with the recipient's 32-byte Ed25519 private key.
    ///
    /// # Errors
    ///
    /// As [`EnvelopeReader::open`].
    pub fn open_with_private_key(
        &self,
        recipient_private_key: [u8; ID_LEN],
        bytes: &[u8],
    ) -> Result<OpenedMessage, EnvelopeOpenError> {
        self.open(&SigningKey::from_bytes(&recipient_private_key), bytes)
    }

    fn open_v2(
        &self,
        recipient_key: &SigningKey,
        bytes: &[u8],
    ) -> Result<OpenedMessage, EnvelopeOpenError> {
        let envelope = SealedEnvelopeV2::from_bytes(bytes)?;
        let inner_bytes = envelope.open(&self.suites, recipient_key)?;
        let inner = InnerPayloadV2::from_bytes(&inner_bytes, &self.schemes)
            .map_err(EnvelopeOpenError::Parse)?;
        let recipient_id = recipient_key.verifying_key().to_bytes();
        inner.verify(&recipient_id, self.authority.as_ref())?;
        let signature: [u8; SIGNATURE_LEN] = inner
            .signature
            .as_bytes()
            .try_into()
            .map_err(|_| EnvelopeOpenError::Parse(EnvelopeParseError::InvalidSignature))?;
        Ok(OpenedMessage {
            sender_id: inner.sender_id,
            sent_time: inner.sent_time,
            message_id: inner.message_id,
            text: inner.text,
            signature,
            suite_id: envelope.suite_id,
        })
    }
}

/// A random per-message identifier for the reader's replay dedup.
fn random_message_id() -> [u8; MESSAGE_ID_LEN] {
    let mut message_id = [0u8; MESSAGE_ID_LEN];
    OsRng.fill_bytes(&mut message_id);
    message_id
}

/// Associated data bound into a version 1 envelope's AEAD: the clear framing header
/// `version | suite_id(BE)`, so the two cannot be swapped without breaking authentication.
fn associated_data(version: u8, suite_id: u16) -> [u8; 3] {
    let [hi, lo] = suite_id.to_be_bytes();
    [version, hi, lo]
}

/// Associated data bound into a version 2 envelope's AEAD: its clear header
/// `version | suite_id(BE) | enc_len(BE)`.
fn associated_data_v2(suite_id: u16, enc_len: u16) -> [u8; V2_HEADER_LEN] {
    let [s_hi, s_lo] = suite_id.to_be_bytes();
    let [e_hi, e_lo] = enc_len.to_be_bytes();
    [ENVELOPE_V2, s_hi, s_lo, e_hi, e_lo]
}

/// Error returned when sealing an envelope.
#[derive(Debug, thiserror::Error)]
pub enum EnvelopeSealError {
    /// The recipient's Ed25519 identity key could not be converted to X25519.
    #[error("invalid recipient identity key: {0}")]
    KeyConvert(crate::crypto::key_convert::KeyConvertError),
    /// The underlying HPKE seal failed.
    #[error("envelope seal failed: {0}")]
    Hpke(hpke_seal::SealError),
    /// The suite isn't one this build implements.
    #[error("unknown cipher suite id: {0:#06x}")]
    UnknownSuite(u16),
    /// The suite failed to seal.
    #[error("envelope seal failed: {0}")]
    Suite(SuiteError),
    /// The suite's encapsulated key is longer than a version 2 envelope's 16-bit length.
    #[error("encapsulated key of {0} bytes is too long")]
    EncTooLong(usize),
    /// The signer's key isn't valid for its scheme.
    #[error("invalid signer key: {0}")]
    Signer(String),
}

/// Error returned when parsing envelope or inner-payload bytes.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EnvelopeParseError {
    /// The envelope is shorter than its fixed header, or its encapsulated key is cut short.
    #[error("sealed envelope is too short")]
    EnvelopeTooShort,
    /// The decrypted inner payload is shorter than its fixed header.
    #[error("inner payload is too short")]
    InnerTooShort,
    /// The inner payload's trailing text is not valid UTF-8.
    #[error("inner payload text is not valid UTF-8")]
    InvalidText,
    /// The version 2 inner payload's signer key can't be read, or names an unknown scheme.
    #[error("inner payload signer key is invalid")]
    InvalidSigner,
    /// The version 2 inner payload's signature can't be read, or names an unknown scheme.
    #[error("inner payload signature is invalid")]
    InvalidSignature,
}

/// Error returned when opening an envelope.
#[derive(Debug, thiserror::Error)]
pub enum EnvelopeOpenError {
    /// The envelope or inner bytes were malformed.
    #[error("malformed envelope: {0}")]
    Parse(EnvelopeParseError),
    /// The framing version is not one this build reads (see [`ENVELOPE_VERSION`]).
    #[error("unknown envelope version: {0}")]
    UnknownVersion(u8),
    /// The suite id is not one this build understands.
    #[error("unknown cipher suite id: {0:#06x}")]
    UnknownSuite(u16),
    /// AEAD authentication failed on a version 1 envelope: a wrong recipient key, or tampered
    /// ciphertext / framing.
    #[error("envelope decryption failed: {0}")]
    Unseal(hpke_seal::UnsealError),
    /// A version 2 envelope's suite failed to open it: a wrong recipient key, or tampered
    /// ciphertext / framing.
    #[error("envelope decryption failed: {0}")]
    Suite(SuiteError),
    /// The recovered `sender_id` is not a valid Ed25519 public key.
    #[error("invalid sender identity key: {0}")]
    BadSenderKey(ed25519_dalek::SignatureError),
    /// The inner signature did not verify against the signed field set.
    #[error("inner signature verification failed")]
    BadSignature,
    /// The signature verified, but the signer may not sign for the sender's address.
    #[error("the signer may not sign for the sender: {0}")]
    SignerRefused(VerifyError),
}
