// Offline unit tests for a relay's signed IPv6 static endpoint record and its shutdown clear guard
// (issue #500). Pure, no network.

use std::net::{Ipv6Addr, SocketAddrV6};

use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_core::blockchain::relay_endpoint6::{
    ENDPOINT6_MAX_STORED_LEN, ENDPOINT6_RECORD_LEN, ENDPOINT6_VERSION, SignedRelayEndpoint6,
};
use bingle_core::ddb::{AdvertRecord, InetSocketAddress};
use ed25519_dalek::{Signature, SigningKey, Verifier};

const APP_ID: u64 = 771_828_003;
const TIMESTAMP: u64 = 1_764_460_800;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn address(key: &SigningKey) -> String {
    algo_ops::byte_key_to_address(&key.verifying_key().to_bytes()).expect("address")
}

fn endpoint() -> SocketAddrV6 {
    SocketAddrV6::new(
        Ipv6Addr::new(
            0x2600, 0x1f18, 0xcd8, 0xba00, 0xa42d, 0xe4c9, 0x3870, 0x77e3,
        ),
        12121,
        0,
        0,
    )
}

fn signed() -> SignedRelayEndpoint6 {
    SignedRelayEndpoint6::new_signed(endpoint(), TIMESTAMP, APP_ID, &key(7)).expect("sign")
}

fn to_state_value(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
    format!("0x{}", hex)
}

/// The stored form of [`signed`]. Ed25519 signatures are deterministic, so a change here means the
/// layout or the signed message changed, and records already on chain would no longer verify.
const GOLDEN: &str = "0x8126001f180cd8ba00a42de4c9387077e32f5900000000692b8900\
    f7f4ff322ab71cf94e9f92db2e77c001b081046a1fe582e6c47f27d038fb44c632fa17aca166509537772445fcdbba9e8700d3a14e959895587d688a0734ed0d";

#[test]
pub fn round_trips_through_the_stored_form_and_verifies() {
    let record = signed();
    let bytes = record.to_bytes();
    assert_eq!(bytes.len(), ENDPOINT6_RECORD_LEN);
    assert_eq!(bytes[0], ENDPOINT6_VERSION);
    let decoded = SignedRelayEndpoint6::from_bytes(&bytes).expect("decode");
    assert_eq!(decoded, record);
    assert!(decoded.verify(APP_ID, &address(&key(7))));
}

#[test]
pub fn the_record_fits_the_contract_limit() {
    assert_eq!(ENDPOINT6_RECORD_LEN, 91);
    assert!(signed().to_bytes().len() <= ENDPOINT6_MAX_STORED_LEN);
    assert_eq!(ENDPOINT6_MAX_STORED_LEN, 128 - "rsvd_l_b0".len());
}

#[test]
pub fn the_stored_form_matches_the_golden_vector() {
    // Version, address, port, timestamp, then the signature.
    assert_eq!(
        to_state_value(&signed().to_bytes()),
        GOLDEN,
        "golden vector changed"
    );
    // And the golden record decodes and verifies.
    let golden = SignedRelayEndpoint6::from_state_value(GOLDEN).expect("decode golden");
    assert_eq!(golden.endpoint, endpoint());
    assert_eq!(golden.timestamp, TIMESTAMP);
    assert!(golden.verify(APP_ID, &address(&key(7))));
}

#[test]
pub fn decodes_the_hex_form_algo_ops_returns() {
    let bytes = signed().to_bytes();
    assert_eq!(
        SignedRelayEndpoint6::from_state_value(&to_state_value(&bytes)),
        Some(signed())
    );
    let upper = format!(
        "0x{}",
        bytes
            .iter()
            .map(|b| format!("{:02X}", b))
            .collect::<String>()
    );
    assert_eq!(
        SignedRelayEndpoint6::from_state_value(&upper),
        Some(signed())
    );
}

#[test]
pub fn the_version_byte_is_never_valid_utf8_so_algo_ops_returns_hex() {
    // algo_ops returns a byte value as text when it is valid UTF-8; a record starting with 0x81
    // never is, so the hex form above is the only form a reader sees.
    assert!(String::from_utf8(signed().to_bytes()).is_err());
}

#[test]
pub fn rejects_garbage() {
    let bytes = signed().to_bytes();
    let hex = to_state_value(&bytes);
    for bad in [
        "".to_string(),
        "0x".to_string(),
        "1.2.3.4:5678,T,,,2026-11-30T00:00:00Z,c2ln".to_string(),
        hex.trim_start_matches("0x").to_string(),
        format!("{}0", hex),
        hex.replacen("0x81", "0x82", 1),
        format!("0x{}", "zz".repeat(ENDPOINT6_RECORD_LEN)),
        to_state_value(&bytes[..ENDPOINT6_RECORD_LEN - 1]),
        to_state_value(&[bytes.as_slice(), &[0]].concat()),
    ] {
        assert_eq!(
            SignedRelayEndpoint6::from_state_value(&bad),
            None,
            "accepted {bad:?}"
        );
    }
}

#[test]
pub fn rejects_a_record_for_another_app() {
    assert!(!signed().verify(APP_ID + 1, &address(&key(7))));
}

#[test]
pub fn rejects_a_record_for_another_account() {
    assert!(!signed().verify(APP_ID, &address(&key(8))));
    assert!(!signed().verify(APP_ID, "not an address"));
}

#[test]
pub fn rejects_a_changed_field() {
    let mut moved = signed();
    moved.endpoint.set_port(12122);
    assert!(!moved.verify(APP_ID, &address(&key(7))));
    let mut later = signed();
    later.timestamp += 1;
    assert!(!later.verify(APP_ID, &address(&key(7))));
}

#[test]
pub fn refuses_to_sign_an_address_a_node_may_not_advertise() {
    for ip in [
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::UNSPECIFIED,
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0102, 0x0304),
    ] {
        let endpoint = SocketAddrV6::new(ip, 12121, 0, 0);
        assert_eq!(
            SignedRelayEndpoint6::new_signed(endpoint, TIMESTAMP, APP_ID, &key(7)),
            None,
            "signed {ip}"
        );
    }
}

#[test]
pub fn an_advert_record_signature_does_not_verify_as_an_endpoint6_record_and_back() {
    // An AdvertRecord for the same account and address, signed with the same key.
    let advert = AdvertRecord::new(
        address(&key(7)),
        Some(InetSocketAddress::from(
            std::net::SocketAddr::V6(endpoint()),
        )),
        Some(true),
        None,
        None,
        "2026-11-30T00:00:00Z".to_string(),
        &key(7),
    );
    let advert_sig: [u8; 64] = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        advert.sig.as_ref().expect("advert sig"),
    )
    .expect("base64")
    .try_into()
    .expect("64 bytes");
    let forged = SignedRelayEndpoint6 {
        signature: advert_sig,
        ..signed()
    };
    assert!(!forged.verify(APP_ID, &address(&key(7))));

    // And the endpoint6 signature doesn't verify over the AdvertRecord's signed bytes.
    let mut unsigned = advert.clone();
    unsigned.sig = None;
    let advert_bytes = serde_json::to_vec(&unsigned).expect("json");
    assert!(
        key(7)
            .verifying_key()
            .verify(&advert_bytes, &Signature::from_bytes(&signed().signature))
            .is_err()
    );
}

#[test]
pub fn shutdown_clears_only_the_record_this_process_registered() {
    let ours = signed();
    let replacement =
        SignedRelayEndpoint6::new_signed(endpoint(), TIMESTAMP + 60, APP_ID, &key(7)).unwrap();
    assert!(AlgoBingle::should_clear_endpoint6(Some(&ours), Some(&ours)));
    assert!(!AlgoBingle::should_clear_endpoint6(
        Some(&ours),
        Some(&replacement)
    ));
    assert!(!AlgoBingle::should_clear_endpoint6(Some(&ours), None));
    assert!(!AlgoBingle::should_clear_endpoint6(None, Some(&ours)));
}

/// Decoded local state holding `rsvd_l_b0` = `value` beside an IPv4 record, as the indexer scan and
/// algod both return it.
fn local_state(value: &str) -> Vec<(String, String)> {
    vec![
        (
            "static_endpoint".to_string(),
            "203.0.113.7:12121,T,,,2026-11-30T00:00:00Z,c2ln".to_string(),
        ),
        ("rsvd_l_b0".to_string(), value.to_string()),
    ]
}

#[test]
pub fn local_state_yields_a_record_signed_by_the_account_for_this_app() {
    let state = local_state(&to_state_value(&signed().to_bytes()));
    assert_eq!(
        AlgoBingle::endpoint6_from_local_state(APP_ID, &address(&key(7)), &state),
        Some(signed())
    );
}

#[test]
pub fn local_state_ignores_a_record_for_another_app_or_account() {
    let state = local_state(&to_state_value(&signed().to_bytes()));
    assert_eq!(
        AlgoBingle::endpoint6_from_local_state(APP_ID + 1, &address(&key(7)), &state),
        None,
        "a record signed for another app"
    );
    assert_eq!(
        AlgoBingle::endpoint6_from_local_state(APP_ID, &address(&key(8)), &state),
        None,
        "a record under an account that didn't sign it"
    );
}

#[test]
pub fn local_state_ignores_garbage_and_a_missing_or_empty_record() {
    for value in ["0xzz", "0x81", "not hex", "", "0x"] {
        assert_eq!(
            AlgoBingle::endpoint6_from_local_state(APP_ID, &address(&key(7)), &local_state(value)),
            None,
            "value {value:?}"
        );
    }
    let ipv4_only = vec![(
        "static_endpoint".to_string(),
        "203.0.113.7:12121,T,,,2026-11-30T00:00:00Z,c2ln".to_string(),
    )];
    assert_eq!(
        AlgoBingle::endpoint6_from_local_state(APP_ID, &address(&key(7)), &ipv4_only),
        None
    );
}
