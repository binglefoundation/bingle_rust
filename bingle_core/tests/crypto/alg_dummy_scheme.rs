// A test-only dummy signature scheme (issue #749): registered from the test, it is read from the
// typed wire form and verified through `bingle_core::crypto::alg` with no other change. Production
// code reads through `Schemes::new()`; registration needs `blockchain_address_auth`'s
// `test-support` feature, enabled only in bingle_core's dev-dependencies.

use std::sync::Arc;
use std::time::Duration;

use bingle_core::crypto::alg::{
    AlgError, AlgorandAddress, AuthSnapshot, AuthState, BingleAuthority, DenyReason,
    MemoryAuthStates, Schemes, SigScheme, VerifyError, sig_scheme, verify_for_address,
};
use blockchain_address_auth::{Error, RegisteredScheme};

const DUMMY_ID: u16 = 0xfeff;
const DUMMY: SigScheme = SigScheme::Registered {
    id: DUMMY_ID,
    name: "test-dummy",
};

/// A made-up scheme with no security: an 8-byte key, and a signature that is the key XORed with
/// the message folded into 8 bytes.
#[derive(Debug)]
struct Dummy;

fn dummy_signature(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut folded = [0u8; 8];
    for (i, byte) in message.iter().enumerate() {
        folded[i % 8] = folded[i % 8].wrapping_add(*byte);
    }
    key.iter().zip(folded).map(|(k, m)| k ^ m).collect()
}

impl RegisteredScheme for Dummy {
    fn scheme(&self) -> SigScheme {
        DUMMY
    }

    fn canonical_key(&self, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        if bytes.len() != 8 {
            return Err(Error::InvalidKey {
                scheme: DUMMY,
                reason: "a dummy key is 8 bytes",
            });
        }
        Ok(bytes.to_vec())
    }

    fn check_signature(&self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() != 8 {
            return Err(Error::InvalidSignature {
                scheme: DUMMY,
                reason: "a dummy signature is 8 bytes",
            });
        }
        Ok(())
    }

    fn verify(&self, key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), VerifyError> {
        if dummy_signature(key, message) == signature {
            Ok(())
        } else {
            Err(VerifyError::BadSignature)
        }
    }
}

const KEY: [u8; 8] = [8, 7, 6, 5, 4, 3, 2, 1];

/// The typed wire form, `scheme:u16 | len:u16 | bytes`, as a record would carry it.
fn wire(id: u16, bytes: &[u8]) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    out
}

fn with_dummy() -> Schemes {
    Schemes::new().with(Arc::new(Dummy))
}

#[test]
fn a_dummy_scheme_is_read_and_verified_with_no_other_change() {
    let message = b"signed with a scheme the code has never seen";
    let key = with_dummy().key_from_bytes(&wire(DUMMY_ID, &KEY)).unwrap();
    let signature = with_dummy()
        .signature_from_bytes(&wire(DUMMY_ID, &dummy_signature(&KEY, message)))
        .unwrap();

    assert_eq!(key.scheme(), DUMMY);
    assert_eq!(key.verify(message, &signature), Ok(()));
    assert_eq!(
        key.verify(b"a different message", &signature),
        Err(VerifyError::BadSignature)
    );
}

#[test]
fn without_registration_the_dummy_scheme_is_refused() {
    assert!(matches!(
        Schemes::new().key_from_bytes(&wire(DUMMY_ID, &KEY)),
        Err(Error::UnknownScheme(DUMMY_ID))
    ));
    assert_eq!(sig_scheme(DUMMY_ID), Err(AlgError::UnknownScheme(DUMMY_ID)));
}

#[test]
fn bingle_authority_does_not_authorise_a_dummy_key_for_an_account() {
    // The signature verifies, but no Bingle rule lets a key that isn't an Algorand account key sign
    // for an address yet: device keys join with device linking.
    let address = AlgorandAddress::from_bytes([9; 32]);
    let states = Arc::new(MemoryAuthStates::new(Duration::from_secs(3600)));
    states.insert(
        address,
        AuthSnapshot {
            state: AuthState::NotRekeyed,
            round: 1,
        },
    );
    let message = b"for the address";
    let key = with_dummy().key(DUMMY_ID, &KEY).unwrap();
    let signature = with_dummy()
        .signature(DUMMY_ID, &dummy_signature(&KEY, message))
        .unwrap();

    let result = verify_for_address(
        &address,
        message,
        &key,
        &signature,
        &BingleAuthority::new(states),
    );
    assert!(
        matches!(result, Err(VerifyError::NotAuthorised(DenyReason::NoRule))),
        "{result:?}"
    );
}
