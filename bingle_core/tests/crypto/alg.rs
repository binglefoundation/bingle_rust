// Tests for the algorithm identifier registry and Bingle's address authority (issue #749).

use std::sync::Arc;
use std::time::Duration;

use bingle_core::crypto::alg::{
    AlgError, AlgorandAddress, AuthSnapshot, AuthState, BingleAuthority, DenyReason,
    MemoryAuthStates, SigScheme, SuiteId, TypedPublicKey, TypedSignature, VerifyError, sig_scheme,
    verify_for_address,
};
use bingle_core::crypto::hpke_seal::ENC_LEN;
use bingle_core::crypto::sealed_envelope::{
    SUITE_HPKE_X25519_HKDF_SHA256_CHACHA20POLY1305, suite_name,
};
use ed25519_dalek::{Signer as _, SigningKey, Verifier as _};
use rand_core::OsRng;

fn signing_key() -> SigningKey {
    SigningKey::generate(&mut OsRng)
}

fn typed_key(key: &SigningKey) -> TypedPublicKey {
    TypedPublicKey::ed25519(key.verifying_key().to_bytes()).unwrap()
}

fn typed_sign(key: &SigningKey, message: &[u8]) -> TypedSignature {
    TypedSignature::ed25519(key.sign(message).to_bytes())
}

fn address_of(key: &SigningKey) -> AlgorandAddress {
    AlgorandAddress::from_bytes(key.verifying_key().to_bytes())
}

fn states() -> Arc<MemoryAuthStates> {
    Arc::new(MemoryAuthStates::new(Duration::from_secs(3600)))
}

#[test]
fn ed25519_through_the_typed_path_verifies_as_ed25519_dalek_does() {
    let key = signing_key();
    let message = b"hello bingle";
    let signature = key.sign(message);
    let typed = TypedSignature::ed25519(signature.to_bytes());

    assert!(key.verifying_key().verify(message, &signature).is_ok());
    assert!(typed_key(&key).verify(message, &typed).is_ok());

    // A changed message fails both ways.
    let other = b"hello bingle!";
    assert!(key.verifying_key().verify(other, &signature).is_err());
    assert_eq!(
        typed_key(&key).verify(other, &typed),
        Err(VerifyError::BadSignature)
    );

    // Another key's signature fails both ways.
    let stranger = signing_key();
    let stranger_sig = stranger.sign(message);
    assert!(key.verifying_key().verify(message, &stranger_sig).is_err());
    assert_eq!(
        typed_key(&key).verify(message, &TypedSignature::ed25519(stranger_sig.to_bytes())),
        Err(VerifyError::BadSignature)
    );
}

#[test]
fn registered_signature_schemes_resolve_by_identifier() {
    assert_eq!(sig_scheme(0x0807), Ok(SigScheme::Ed25519));
    assert_eq!(sig_scheme(0x0403), Ok(SigScheme::EcdsaP256Sha256));
}

#[test]
fn an_unregistered_signature_scheme_is_refused() {
    // 0x0808 is TLS's Ed448, which Bingle doesn't register; 0xfe00 is in the private-use range.
    assert_eq!(sig_scheme(0x0808), Err(AlgError::UnknownScheme(0x0808)));
    assert_eq!(sig_scheme(0xfe00), Err(AlgError::UnknownScheme(0xfe00)));
}

#[test]
fn the_envelope_suite_maps_to_its_hpke_identifiers() {
    let suite = SuiteId::from_id(0x0001).unwrap();
    assert_eq!(suite, SuiteId::HpkeX25519Sha256ChaCha20Poly1305);
    assert_eq!(suite.kem_id(), 0x0020);
    assert_eq!(suite.kdf_id(), 0x0001);
    assert_eq!(suite.aead_id(), 0x0003);
    assert_eq!(suite.enc_len(), ENC_LEN);
}

#[test]
fn the_envelope_reads_its_suite_from_the_registry() {
    let suite = SuiteId::HpkeX25519Sha256ChaCha20Poly1305;
    assert_eq!(SUITE_HPKE_X25519_HKDF_SHA256_CHACHA20POLY1305, suite.id());
    assert_eq!(suite_name(suite.id()), Some(suite.name()));
    assert_eq!(suite_name(0x0002), None);
}

#[test]
fn every_registered_suite_round_trips_its_identifier() {
    for suite in SuiteId::ALL {
        assert_eq!(SuiteId::from_id(suite.id()), Ok(suite));
    }
}

#[test]
fn an_unregistered_or_reserved_suite_is_refused() {
    // 0x0002 and 0x0003 are reserved (DHKEM P-256, the ML-KEM hybrid) but not implemented.
    for id in [0x0000, 0x0002, 0x0003, 0xffff] {
        assert_eq!(SuiteId::from_id(id), Err(AlgError::UnknownSuite(id)));
    }
}

#[test]
fn an_address_that_is_not_rekeyed_signs_with_its_own_key() {
    let key = signing_key();
    let address = address_of(&key);
    let states = states();
    states.insert(
        address,
        AuthSnapshot {
            state: AuthState::NotRekeyed,
            round: 10,
        },
    );
    let authority = BingleAuthority::new(states);

    let message = b"signed for the address";
    let authorised = verify_for_address(
        &address,
        message,
        &typed_key(&key),
        &typed_sign(&key, message),
        &authority,
    )
    .expect("the address's own key signs while it isn't rekeyed");
    assert_eq!(authorised.round, Some(10));
}

#[test]
fn a_rekeyed_address_accepts_its_authorised_key_and_refuses_its_own() {
    let original = signing_key();
    let authorised = signing_key();
    let address = address_of(&original);
    let states = states();
    states.insert(
        address,
        AuthSnapshot {
            state: AuthState::RekeyedTo {
                auth_addr: address_of(&authorised),
                multisig: None,
            },
            round: 20,
        },
    );
    let authority = BingleAuthority::new(states);
    let message = b"after the rekey";

    assert!(
        verify_for_address(
            &address,
            message,
            &typed_key(&authorised),
            &typed_sign(&authorised, message),
            &authority,
        )
        .is_ok()
    );
    assert_eq!(
        verify_for_address(
            &address,
            message,
            &typed_key(&original),
            &typed_sign(&original, message),
            &authority,
        ),
        Err(VerifyError::NotAuthorised(DenyReason::Rekeyed {
            round: 20
        }))
    );
}

#[test]
fn an_address_with_no_snapshot_is_refused() {
    let key = signing_key();
    let address = address_of(&key);
    let authority = BingleAuthority::new(states());
    let message = b"no state held";

    assert_eq!(
        verify_for_address(
            &address,
            message,
            &typed_key(&key),
            &typed_sign(&key, message),
            &authority,
        ),
        Err(VerifyError::NotAuthorised(DenyReason::StateUnknown))
    );
}

#[test]
fn a_bad_signature_is_refused_before_the_authority_decides() {
    let key = signing_key();
    let address = address_of(&key);
    let states = states();
    states.insert(
        address,
        AuthSnapshot {
            state: AuthState::NotRekeyed,
            round: 1,
        },
    );
    let authority = BingleAuthority::new(states);

    assert_eq!(
        verify_for_address(
            &address,
            b"what was signed",
            &typed_key(&key),
            &typed_sign(&key, b"something else"),
            &authority,
        ),
        Err(VerifyError::BadSignature)
    );
}
