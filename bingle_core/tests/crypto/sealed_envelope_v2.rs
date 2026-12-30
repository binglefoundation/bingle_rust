// Envelope version 2 (issue #751): suite dispatch, a length-prefixed encapsulated key, and a typed
// inner signature checked against the sender's address.

use std::sync::Arc;
use std::time::Duration;

use bingle_core::crypto::alg::{
    AlgorandAddress, AuthSnapshot, AuthState, BingleAuthority, DenyReason, MemoryAuthStates,
    Schemes, VerifyError,
};
use bingle_core::crypto::envelope_suite::{EnvelopeSuite, SuiteError, Suites};
use bingle_core::crypto::sealed_envelope::{
    self, ENVELOPE_V2, ENVELOPE_VERSION, EnvelopeOpenError, EnvelopeReader, EnvelopeSealError,
    SEAL_SUITE_ID,
};
use ed25519_dalek::SigningKey;

const SENT_TIME: i64 = 1_700_000_000_123;
const TEXT: &str = "the post-quantum train leaves at dawn";
/// A test-only suite's encapsulated key: longer than X25519's 32 bytes.
const DUMMY_ENC_LEN: usize = 48;
const DUMMY_SUITE: u16 = 0xfe10;
const OTHER_DUMMY_SUITE: u16 = 0xfe11;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn public(key: &SigningKey) -> [u8; 32] {
    key.verifying_key().to_bytes()
}

fn sender() -> SigningKey {
    key(0x11)
}

fn recipient() -> SigningKey {
    key(0x22)
}

fn states() -> Arc<MemoryAuthStates> {
    Arc::new(MemoryAuthStates::new(Duration::from_secs(3600)))
}

/// A reader with these suites and rekey snapshots.
fn reader_with(suites: Suites, states: Arc<MemoryAuthStates>) -> EnvelopeReader {
    EnvelopeReader::new(
        suites,
        Schemes::new(),
        Box::new(BingleAuthority::reading_envelopes(states)),
    )
}

/// The reader a client uses today: production suites, no rekey snapshots.
fn reader() -> EnvelopeReader {
    reader_with(Suites::new(), states())
}

/// A version 2 envelope with suite `0x0001`, from `sender_id`, signed by `signer`.
fn seal_as(sender_id: [u8; 32], signer: &SigningKey) -> Vec<u8> {
    sealed_envelope::seal_v2(
        &Suites::new(),
        SEAL_SUITE_ID,
        public(&recipient()),
        sender_id,
        signer,
        SENT_TIME,
        TEXT,
    )
    .expect("seal")
}

/// A test-only suite with a 48-byte encapsulated key. Not encryption: it XORs the plaintext with
/// the recipient's identity key and prefixes the associated data, so a wrong key or changed
/// associated data fails to open.
struct Dummy(u16);

impl EnvelopeSuite for Dummy {
    fn suite_id(&self) -> u16 {
        self.0
    }

    fn enc_len(&self) -> usize {
        DUMMY_ENC_LEN
    }

    fn seal(
        &self,
        recipient_identity: &[u8; 32],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), SuiteError> {
        let mut ciphertext = aad.to_vec();
        ciphertext.extend(xor(recipient_identity, plaintext));
        Ok((vec![recipient_identity[0]; DUMMY_ENC_LEN], ciphertext))
    }

    fn open(
        &self,
        identity: &SigningKey,
        enc: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, SuiteError> {
        let me = public(identity);
        if enc != vec![me[0]; DUMMY_ENC_LEN].as_slice() || !ciphertext.starts_with(aad) {
            return Err(SuiteError::Other("dummy authentication failed".into()));
        }
        Ok(xor(&me, &ciphertext[aad.len()..]))
    }
}

fn xor(key: &[u8; 32], bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .zip(key.iter().cycle())
        .map(|(b, k)| b ^ k)
        .collect()
}

fn with_dummies() -> Suites {
    Suites::new()
        .with(Arc::new(Dummy(DUMMY_SUITE)))
        .with(Arc::new(Dummy(OTHER_DUMMY_SUITE)))
}

fn seal_dummy(suite: u16) -> Vec<u8> {
    sealed_envelope::seal_v2(
        &with_dummies(),
        suite,
        public(&recipient()),
        public(&sender()),
        &sender(),
        SENT_TIME,
        TEXT,
    )
    .expect("seal with the dummy suite")
}

#[test]
fn this_build_reads_version_2() {
    assert_eq!(ENVELOPE_VERSION, ENVELOPE_V2);
}

#[test]
fn version_2_seals_and_opens_with_suite_0001_and_ed25519() {
    let bytes = sealed_envelope::seal_v2_from_private_key(
        [0x11; 32],
        public(&recipient()),
        SENT_TIME,
        TEXT,
    )
    .expect("seal");
    assert_eq!(bytes[0], ENVELOPE_V2);
    assert_eq!(u16::from_be_bytes([bytes[1], bytes[2]]), SEAL_SUITE_ID);
    assert_eq!(u16::from_be_bytes([bytes[3], bytes[4]]), 32);

    let opened = reader()
        .open_with_private_key([0x22; 32], &bytes)
        .expect("open");
    assert_eq!(opened.text, TEXT);
    assert_eq!(opened.sent_time, SENT_TIME);
    assert_eq!(opened.sender_id, public(&sender()));
    assert_eq!(opened.suite_id, SEAL_SUITE_ID);
    assert_ne!(opened.signature, [0u8; 64]);
}

#[test]
fn the_reader_still_opens_version_1() {
    let bytes = sealed_envelope::seal(public(&recipient()), &sender(), SENT_TIME, TEXT).unwrap();
    let opened = reader().open(&recipient(), &bytes).expect("open");
    assert_eq!(opened.text, TEXT);
    assert_eq!(opened.sender_id, public(&sender()));
}

#[test]
fn a_suite_with_a_longer_encapsulated_key_needs_no_framing_change() {
    let bytes = seal_dummy(DUMMY_SUITE);
    assert_eq!(u16::from_be_bytes([bytes[1], bytes[2]]), DUMMY_SUITE);
    assert_eq!(
        usize::from(u16::from_be_bytes([bytes[3], bytes[4]])),
        DUMMY_ENC_LEN
    );
    let opened = reader_with(with_dummies(), states())
        .open(&recipient(), &bytes)
        .expect("open with the dummy suite");
    assert_eq!(opened.text, TEXT);
    assert_eq!(opened.suite_id, DUMMY_SUITE);
}

#[test]
fn an_unregistered_suite_is_refused() {
    let err = sealed_envelope::seal_v2(
        &Suites::new(),
        DUMMY_SUITE,
        public(&recipient()),
        public(&sender()),
        &sender(),
        SENT_TIME,
        TEXT,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeSealError::UnknownSuite(DUMMY_SUITE)));

    let err = reader()
        .open(&recipient(), &seal_dummy(DUMMY_SUITE))
        .unwrap_err();
    assert!(matches!(err, EnvelopeOpenError::UnknownSuite(DUMMY_SUITE)));
}

#[test]
fn changing_the_header_fails() {
    let reader = reader_with(with_dummies(), states());

    // The suite id is bound: another suite with the same key length can't open it.
    let mut bytes = seal_dummy(DUMMY_SUITE);
    bytes[1..3].copy_from_slice(&OTHER_DUMMY_SUITE.to_be_bytes());
    assert!(matches!(
        reader.open(&recipient(), &bytes),
        Err(EnvelopeOpenError::Suite(_))
    ));

    // The encapsulated key's length, and so where the ciphertext starts.
    let bytes = seal_as(public(&sender()), &sender());
    for enc_len in [31u16, 33, 40] {
        let mut changed = bytes.clone();
        changed[3..5].copy_from_slice(&enc_len.to_be_bytes());
        assert!(
            reader.open(&recipient(), &changed).is_err(),
            "enc_len {enc_len} opened"
        );
    }

    // The version: read as version 1, or as one this build doesn't know.
    let mut as_v1 = bytes.clone();
    as_v1[0] = 1;
    assert!(reader.open(&recipient(), &as_v1).is_err());
    let mut as_v3 = bytes.clone();
    as_v3[0] = 3;
    assert!(matches!(
        reader.open(&recipient(), &as_v3),
        Err(EnvelopeOpenError::UnknownVersion(3))
    ));

    // The ciphertext.
    let mut changed = bytes.clone();
    let last = changed.len() - 1;
    changed[last] ^= 0x01;
    assert!(matches!(
        reader.open(&recipient(), &changed),
        Err(EnvelopeOpenError::Suite(_))
    ));
}

#[test]
fn a_cut_short_envelope_is_refused() {
    let bytes = seal_as(public(&sender()), &sender());
    for len in [0, 1, 4, 20] {
        assert!(matches!(
            reader().open(&recipient(), &bytes[..len]),
            Err(EnvelopeOpenError::Parse(_))
        ));
    }
}

#[test]
fn only_the_recipient_opens_it() {
    let bytes = seal_as(public(&sender()), &sender());
    assert!(matches!(
        reader().open(&key(0x33), &bytes),
        Err(EnvelopeOpenError::Suite(_))
    ));
}

#[test]
fn a_rekeyed_sender_signs_with_its_authorised_key() {
    let original = sender();
    let authorised = key(0x44);
    let address = AlgorandAddress::from_bytes(public(&original));
    let states = states();
    states.insert(
        address,
        AuthSnapshot {
            state: AuthState::RekeyedTo {
                auth_addr: AlgorandAddress::from_bytes(public(&authorised)),
                multisig: None,
            },
            round: 30,
        },
    );
    let reader = reader_with(Suites::new(), states);

    let opened = reader
        .open(&recipient(), &seal_as(public(&original), &authorised))
        .expect("the authorised key signs for the rekeyed address");
    assert_eq!(opened.sender_id, public(&original));

    // Its old key no longer may.
    assert!(matches!(
        reader.open(&recipient(), &seal_as(public(&original), &original)),
        Err(EnvelopeOpenError::SignerRefused(
            VerifyError::NotAuthorised(DenyReason::Rekeyed { round: 30 })
        ))
    ));
}

#[test]
fn without_rekey_state_only_the_address_own_key_is_accepted() {
    // The reader holds no snapshot: the sender's own key is accepted, as version 1 accepts it.
    assert!(
        reader()
            .open(&recipient(), &seal_as(public(&sender()), &sender()))
            .is_ok()
    );
    // Any other key is refused, including one a rekeyed sender now signs with, until the reader
    // keeps senders' rekey state.
    assert!(matches!(
        reader().open(&recipient(), &seal_as(public(&sender()), &key(0x44))),
        Err(EnvelopeOpenError::SignerRefused(
            VerifyError::NotAuthorised(DenyReason::NoRule)
        ))
    ));
}

#[test]
fn a_signature_that_does_not_verify_is_refused() {
    // Seal a valid envelope with the dummy suite, then change the text inside it: the dummy suite
    // has no integrity of its own, so the signature is what catches it.
    let mut bytes = seal_dummy(DUMMY_SUITE);
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    assert!(matches!(
        reader_with(with_dummies(), states()).open(&recipient(), &bytes),
        Err(EnvelopeOpenError::BadSignature | EnvelopeOpenError::Parse(_))
    ));
}
