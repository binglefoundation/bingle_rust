//! Bingle's algorithm identifiers, and the check that a signature was made for an address.
//!
//! `spec/algorithm_ids.md` is the registry; this module is its code. Every signed or encrypted
//! format names its algorithm by one of these identifiers (or carries a version that fixes it), the
//! code picks the implementation from the identifier, and an identifier this build doesn't know is
//! an explicit error, never a guess.
//!
//! - **Signature schemes** and **typed keys and signatures** come from the shared
//!   `blockchain_address_auth` crate (re-exported through `algo_ops`), so Bingle and Sidewinder
//!   read the same identifiers: [`SigScheme`], [`TypedPublicKey`], [`TypedSignature`]. Records
//!   read typed keys and signatures through [`Schemes`] (`Schemes::new()` in production), so a test
//!   can register a dummy scheme and show a record handles a new scheme with no other change.
//! - **Envelope suites** are Bingle's own: [`SuiteId`], the store-and-forward envelope's `suite_id`.
//! - **Address-bound verification**: [`verify_for_address`] checks a signature with the signer's key
//!   and then asks an [`AddressAuthority`] whether that key may sign for the address.
//!   [`BingleAuthority`] is Bingle's: the address's Algorand `auth-addr` if it is rekeyed, else its
//!   own key. Device keys join it with device linking.

use std::fmt;
use std::sync::Arc;

pub use algo_ops::blockchain_address_auth::{
    AddressAuthority, AlgorandAddress, AuthRule, AuthSnapshot, AuthState, AuthStates,
    Authorisation, Authorities, Decision, DenyReason, MemoryAuthStates, Schemes, SigScheme,
    TypedPublicKey, TypedSignature, VerifyError, verify_for_address,
};

/// An identifier this build doesn't implement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AlgError {
    /// A signature scheme identifier that isn't registered, or is reserved but not implemented.
    #[error("signature scheme 0x{0:04x} is not supported")]
    UnknownScheme(u16),
    /// An envelope suite identifier that isn't registered, or is reserved but not implemented.
    #[error("envelope suite 0x{0:04x} is not supported")]
    UnknownSuite(u16),
}

/// The signature scheme for identifier `id`, or [`AlgError::UnknownScheme`].
pub fn sig_scheme(id: u16) -> Result<SigScheme, AlgError> {
    SigScheme::from_id(id).map_err(|_| AlgError::UnknownScheme(id))
}

/// A store-and-forward envelope suite: one hybrid public key encryption (HPKE, RFC 9180) key
/// encapsulation mechanism (KEM), key derivation function (KDF) and authenticated encryption with
/// associated data (AEAD), named by the envelope's 16-bit `suite_id`.
///
/// Only the suites this build implements are variants. Reserved identifiers (see
/// `spec/algorithm_ids.md`) are refused by [`SuiteId::from_id`] like any unknown one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SuiteId {
    /// `0x0001`: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305.
    HpkeX25519Sha256ChaCha20Poly1305,
}

impl SuiteId {
    /// Every suite this build implements, in identifier order.
    pub const ALL: [SuiteId; 1] = [SuiteId::HpkeX25519Sha256ChaCha20Poly1305];

    /// The suite's 16-bit identifier, as the envelope carries it.
    pub const fn id(self) -> u16 {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => 0x0001,
        }
    }

    /// The suite for identifier `id`, or [`AlgError::UnknownSuite`].
    pub fn from_id(id: u16) -> Result<Self, AlgError> {
        Self::ALL
            .into_iter()
            .find(|suite| suite.id() == id)
            .ok_or(AlgError::UnknownSuite(id))
    }

    /// The suite's name.
    pub const fn name(self) -> &'static str {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => {
                "HPKE[DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305]"
            }
        }
    }

    /// The HPKE KEM identifier (RFC 9180 §7.1).
    pub const fn kem_id(self) -> u16 {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => 0x0020,
        }
    }

    /// The HPKE KDF identifier (RFC 9180 §7.2).
    pub const fn kdf_id(self) -> u16 {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => 0x0001,
        }
    }

    /// The HPKE AEAD identifier (RFC 9180 §7.3).
    pub const fn aead_id(self) -> u16 {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => 0x0003,
        }
    }

    /// The length of the KEM's encapsulated key, in bytes.
    pub const fn enc_len(self) -> usize {
        match self {
            SuiteId::HpkeX25519Sha256ChaCha20Poly1305 => 32,
        }
    }
}

impl fmt::Display for SuiteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (0x{:04x})", self.name(), self.id())
    }
}

/// Bingle's address authority: which keys may sign for an address.
///
/// Today these are Algorand's own rules: the key of the address's `auth-addr` (or a member of a
/// 1-of-N multisig it is rekeyed to) when the address is rekeyed, else the address's own key, and
/// only while a current snapshot of the address's rekey state is held. Device keys listed against
/// the address on chain join as a rule in front of these, with device linking.
///
/// The snapshots come from `states`, which the caller keeps current, for example with
/// `algo_ops::AuthStateScan` over the Bingle application's opted-in accounts.
pub struct BingleAuthority {
    rules: Authorities,
}

impl BingleAuthority {
    /// The authority over the rekey snapshots in `states`.
    pub fn new(states: Arc<dyn AuthStates>) -> Self {
        BingleAuthority {
            rules: Authorities::algorand(states),
        }
    }
}

impl BingleAuthority {
    /// The authority a store-and-forward reader uses (issue #751): Algorand's rules over `states`,
    /// and, while no snapshot is held for an address, its own key.
    ///
    /// A reader doesn't keep every sender's rekey state yet. Without a snapshot, [`Self::new`]
    /// refuses every key, so an envelope from a sender the reader knows nothing about could never
    /// be read. This accepts the address's own key in that case, which is what envelope version 1
    /// trusts: its sender is identified by that key. When a snapshot is held, Algorand's rules
    /// decide, so a rekeyed sender's authorised key is accepted and its old key refused. Once
    /// readers keep senders' rekey state (#794), this fallback goes.
    pub fn reading_envelopes(states: Arc<dyn AuthStates>) -> Self {
        BingleAuthority {
            rules: Authorities::algorand(states.clone()).first(OwnKeyWhileUnknown { states }),
        }
    }
}

impl AddressAuthority for BingleAuthority {
    fn decide(&self, address: &AlgorandAddress, signer: &TypedPublicKey) -> Decision {
        self.rules.decide(address, signer)
    }
}

/// Accepts an address's own Ed25519 key while no snapshot of the address's rekey state is held,
/// and abstains otherwise (see [`BingleAuthority::reading_envelopes`]).
struct OwnKeyWhileUnknown {
    states: Arc<dyn AuthStates>,
}

impl AddressAuthority for OwnKeyWhileUnknown {
    fn decide(&self, address: &AlgorandAddress, signer: &TypedPublicKey) -> Decision {
        if AlgorandAddress::of_key(signer) == Some(*address)
            && self.states.snapshot(address).is_none()
        {
            Decision::Allow(Authorisation {
                rule: AuthRule::OwnKey,
                round: None,
            })
        } else {
            Decision::Abstain
        }
    }
}
