//! Envelope suites chosen by identifier (issue #751).
//!
//! Envelope version 2 names its suite (`suite_id`) and length-prefixes the encapsulated key, so the
//! envelope code doesn't know any suite's key encapsulation. It looks the suite up here and calls
//! it. Adding a suite means a registry entry (`spec/algorithm_ids.md`), an [`EnvelopeSuite`] and a
//! line in [`Suites::new`]; the framing doesn't change.
//!
//! Production code reads suites through [`Suites::new`]. A test adds a dummy suite with
//! `Suites::with` (only with the `test-hooks` feature), to show a suite with a different
//! encapsulated-key length needs no other change.

use std::sync::Arc;

use ed25519_dalek::SigningKey;

use crate::crypto::alg::{AlgError, SuiteId};
use crate::crypto::hpke_seal::{self, ENC_LEN, SealError, UnsealError};
use crate::crypto::key_convert::{
    KeyConvertError, ed25519_pub_to_x25519, ed25519_secret_to_x25519,
};

/// One envelope suite: how a sender seals to a recipient and how the recipient opens it.
pub trait EnvelopeSuite: Send + Sync {
    /// The suite's 16-bit identifier, as the envelope carries it.
    fn suite_id(&self) -> u16;

    /// The length of the suite's encapsulated key, in bytes.
    fn enc_len(&self) -> usize;

    /// Seal `plaintext` to the recipient whose Algorand identity key is `recipient_identity`,
    /// binding `aad`. Returns the encapsulated key and the ciphertext.
    ///
    /// # Errors
    ///
    /// Returns [`SuiteError`] if the recipient's key can't be used or sealing fails.
    fn seal(
        &self,
        recipient_identity: &[u8; 32],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), SuiteError>;

    /// Open `ciphertext` with the recipient's identity key, the encapsulated key `enc` and `aad`.
    ///
    /// # Errors
    ///
    /// Returns [`SuiteError`] if `enc` isn't the suite's, or authentication fails.
    fn open(
        &self,
        identity: &SigningKey,
        enc: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SuiteError>;
}

/// Why a suite couldn't seal or open.
#[derive(Debug, thiserror::Error)]
pub enum SuiteError {
    /// The recipient's identity key couldn't be converted for the suite.
    #[error("invalid recipient identity key: {0}")]
    KeyConvert(KeyConvertError),
    /// Sealing failed.
    #[error("seal failed: {0}")]
    Seal(SealError),
    /// Opening failed: a wrong key, or tampered ciphertext or framing.
    #[error("decryption failed: {0}")]
    Open(UnsealError),
    /// The encapsulated key isn't the length the suite's key encapsulation gives.
    #[error("encapsulated key is {got} bytes; the suite's is {expected}")]
    EncLength {
        /// The length carried.
        got: usize,
        /// The suite's length.
        expected: usize,
    },
    /// Another suite's failure, described.
    #[error("{0}")]
    Other(String),
}

/// Suite `0x0001`: HPKE base mode with DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and
/// ChaCha20-Poly1305, sealed to the X25519 key derived from the recipient's identity key.
#[derive(Debug, Clone, Copy, Default)]
pub struct X25519Suite;

impl EnvelopeSuite for X25519Suite {
    fn suite_id(&self) -> u16 {
        SuiteId::HpkeX25519Sha256ChaCha20Poly1305.id()
    }

    fn enc_len(&self) -> usize {
        ENC_LEN
    }

    fn seal(
        &self,
        recipient_identity: &[u8; 32],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), SuiteError> {
        let recipient =
            ed25519_pub_to_x25519(*recipient_identity).map_err(SuiteError::KeyConvert)?;
        let (enc, ciphertext) =
            hpke_seal::seal(&recipient, aad, plaintext).map_err(SuiteError::Seal)?;
        Ok((enc.to_vec(), ciphertext))
    }

    fn open(
        &self,
        identity: &SigningKey,
        enc: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SuiteError> {
        let enc: &[u8; ENC_LEN] = enc.try_into().map_err(|_| SuiteError::EncLength {
            got: enc.len(),
            expected: ENC_LEN,
        })?;
        let secret = ed25519_secret_to_x25519(identity);
        hpke_seal::unseal(&secret, enc, aad, ciphertext).map_err(SuiteError::Open)
    }
}

/// The envelope suites a build reads and writes, by identifier.
#[derive(Clone)]
pub struct Suites {
    suites: Vec<Arc<dyn EnvelopeSuite>>,
}

impl Suites {
    /// The suites this build implements.
    pub fn new() -> Self {
        Suites {
            suites: vec![Arc::new(X25519Suite)],
        }
    }

    /// These suites and `suite`, which replaces one with the same identifier. For tests only.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn with(mut self, suite: Arc<dyn EnvelopeSuite>) -> Self {
        let id = suite.suite_id();
        self.suites.retain(|s| s.suite_id() != id);
        self.suites.push(suite);
        self
    }

    /// The suite with identifier `id`, or [`AlgError::UnknownSuite`].
    pub fn get(&self, id: u16) -> Result<&dyn EnvelopeSuite, AlgError> {
        self.suites
            .iter()
            .find(|s| s.suite_id() == id)
            .map(|s| s.as_ref())
            .ok_or(AlgError::UnknownSuite(id))
    }
}

impl Default for Suites {
    fn default() -> Self {
        Self::new()
    }
}
