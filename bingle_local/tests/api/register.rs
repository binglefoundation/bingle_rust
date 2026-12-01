//! Tests for the APNs `/register` path: raw-token → hex → signed envelope → poster (bingle_notify #i).

use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::BingleError;
use bingle_local::api::notify::RegisterPoster;
use bingle_local::api::notify::now_secs;
use bingle_local::api::notify::register::{
    RegisterRequest, build_fresh_register_request, encode_apns_token, sign_register_envelope,
};
use bingle_local::api::{BingleApiLocalImpl, BingleLocalApi, LocalApiConfig};

const TEST_MNEMONIC: &str = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";
const OWN_HANDLE: &str = "alice";
const ISS: &str = "JH2CPATVR25EJ4B2CQD7P5436MHXJOU2MZGIWPFPAB3JBNVX3CGQDLDENU";
const GATEWAY: &str = "https://gw.example";

/// Test poster: records every `/register` it is handed and reports acceptance, instead of hitting a
/// live gateway.
#[derive(Default)]
struct RecordingRegisterPoster {
    calls: Mutex<Vec<(String, RegisterRequest)>>,
}

impl RecordingRegisterPoster {
    fn calls(&self) -> Vec<(String, RegisterRequest)> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl RegisterPoster for RecordingRegisterPoster {
    fn post_register(&self, gateway_url: &str, body: RegisterRequest) -> Result<bool, BingleError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push((gateway_url.to_string(), body));
        Ok(true)
    }
}

/// A register-ready API: the test keypair imported, the local handle seeded, a recording poster
/// injected, and the given gateway/env configured.
fn register_api(
    gateway_url: Option<&str>,
    notify_env: &str,
) -> (BingleApiLocalImpl, Arc<RecordingRegisterPoster>) {
    let config = LocalApiConfig {
        notify_gateway_url: gateway_url.map(|s| s.to_string()),
        notify_env: notify_env.to_string(),
        ..LocalApiConfig::default()
    };
    let mut api = BingleApiLocalImpl::new(config);
    let poster = Arc::new(RecordingRegisterPoster::default());
    api.set_register_poster(poster.clone());
    api.import_keypair(TEST_MNEMONIC.to_string())
        .expect("import test keypair");
    api.seed_own_handle_for_tests(OWN_HANDLE.to_string());
    (api, poster)
}

/// A representative 32-byte token whose ascending bytes make the expected hex obvious.
fn ascending_token() -> Vec<u8> {
    (0u8..32).collect()
}

#[test]
fn encode_apns_token_is_lowercase_hex() {
    let hex = encode_apns_token(&ascending_token()).expect("32 bytes encodes");
    assert_eq!(
        hex,
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
    );
    assert_eq!(hex.len(), 64, "32 bytes -> 64 hex chars");
}

#[test]
fn encode_apns_token_accepts_variable_length() {
    // Modern APNs tokens are no longer a fixed 32 bytes, so any non-empty length is accepted and
    // hex-encoded (2 chars per byte); APNs is the authority on validity.
    for len in [1usize, 31, 33, 80] {
        let hex = encode_apns_token(&vec![0u8; len]).expect("non-empty token encodes");
        assert_eq!(hex.len(), len * 2, "{len} bytes -> {} hex chars", len * 2);
    }
    // Only an empty token is rejected — there is nothing to register.
    assert!(encode_apns_token(&[]).is_err(), "empty token must fail");
}

#[test]
#[cfg(not(target_os = "ios"))]
fn register_posts_signed_envelope_with_hex_token() {
    let (api, poster) = register_api(Some(GATEWAY), "sandbox");
    let accepted = api
        .register_apns_token(ascending_token())
        .expect("register should succeed");
    assert!(accepted, "recording poster reports acceptance");

    let calls = poster.calls();
    assert_eq!(calls.len(), 1, "exactly one /register posted");
    let (url, req) = &calls[0];
    assert_eq!(url, GATEWAY);
    assert_eq!(req.iss, ISS);
    assert_eq!(req.env, "sandbox");
    // The Rust-side path names no topic yet, so the gateway uses its default (#372), and the body
    // leaves the field out rather than sending null.
    assert_eq!(req.topic, None);
    let body = serde_json::to_value(req).expect("serialise the request");
    assert!(
        body.get("topic").is_none(),
        "an absent topic must not be serialised"
    );
    assert_eq!(
        req.token, "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        "token must be the lowercase-hex of the raw bytes"
    );

    // The posted signature is a valid register envelope for the recorded token/env/nonce/exp.
    let expected = sign_register_envelope(
        &api.get_algo_ops().expect("ops"),
        &req.token,
        &req.env,
        None,
        &req.nonce,
        req.exp,
    )
    .expect("re-sign")
    .sig;
    assert_eq!(
        req.sig, expected,
        "posted signature must be a valid register envelope"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn register_uses_configured_env() {
    let (api, poster) = register_api(Some(GATEWAY), "production");
    api.register_apns_token(ascending_token())
        .expect("register should succeed");
    assert_eq!(poster.calls()[0].1.env, "production");
}

#[test]
#[cfg(not(target_os = "ios"))]
fn register_accepts_over_long_token() {
    // A token longer than the legacy 32 bytes is valid now and must be posted, not rejected.
    let (api, poster) = register_api(Some(GATEWAY), "sandbox");
    api.register_apns_token(vec![0xabu8; 80])
        .expect("an over-long token must be accepted");
    let calls = poster.calls();
    assert_eq!(calls.len(), 1, "the over-long token is posted");
    assert_eq!(
        calls[0].1.token,
        "ab".repeat(80),
        "hex of the 80-byte token"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn register_rejects_empty_token_without_posting() {
    let (api, poster) = register_api(Some(GATEWAY), "sandbox");
    let err = api.register_apns_token(Vec::new());
    assert!(err.is_err(), "an empty token must be rejected");
    assert!(
        poster.calls().is_empty(),
        "nothing is posted for an empty token"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn register_without_gateway_url_errors() {
    let (api, poster) = register_api(None, "sandbox");
    let err = api.register_apns_token(ascending_token());
    assert!(err.is_err(), "no gateway URL must error");
    assert!(
        poster.calls().is_empty(),
        "nothing posted without a gateway"
    );
}

const TOPIC: &str = "com.creatotronik.bingler";

/// The fresh builder sets `exp` from the moment it signs, inside the gateway's window (#392).
#[test]
#[cfg(not(target_os = "ios"))]
fn fresh_register_request_expires_within_the_gateway_window() {
    let (api, _poster) = register_api(Some(GATEWAY), "production");
    let ops = api.get_algo_ops().expect("ops");
    let before = now_secs();
    let req = build_fresh_register_request(&ops, "abcd", "production", Some(TOPIC)).expect("build");
    let after = now_secs();
    assert!(
        req.exp > after && req.exp <= before + 60,
        "exp {} must be ahead of now and at most 60 s ahead",
        req.exp
    );
    assert_eq!(req.iss, ISS);
    assert_eq!(req.token, "abcd");
    assert_eq!(req.env, "production");
    assert_eq!(req.topic.as_deref(), Some(TOPIC));
}

/// Each fresh request carries its own nonce, so the gateway's replay guard never sees a repeat.
#[test]
#[cfg(not(target_os = "ios"))]
fn fresh_register_requests_have_distinct_nonces() {
    let (api, _poster) = register_api(Some(GATEWAY), "production");
    let ops = api.get_algo_ops().expect("ops");
    let first = build_fresh_register_request(&ops, "abcd", "production", None).expect("first");
    let second = build_fresh_register_request(&ops, "abcd", "production", None).expect("second");
    assert_ne!(first.nonce, second.nonce);
    assert!(!first.nonce.is_empty());
}

/// The signature is the register envelope over the request's own fields, topic included.
#[test]
#[cfg(not(target_os = "ios"))]
fn fresh_register_request_signature_covers_its_fields() {
    let (api, _poster) = register_api(Some(GATEWAY), "production");
    let ops = api.get_algo_ops().expect("ops");
    let req = build_fresh_register_request(&ops, "abcd", "production", Some(TOPIC)).expect("build");
    let expected = sign_register_envelope(
        &ops,
        &req.token,
        &req.env,
        req.topic.as_deref(),
        &req.nonce,
        req.exp,
    )
    .expect("re-sign");
    assert_eq!(req.sig, expected.sig);
    assert_eq!(req.iss, expected.iss);
    assert_eq!(req.v, 2);
}

/// Byte-for-byte the v2 parity vector (#590). The expected signatures were computed independently,
/// with `algosdk.signBytes`.
#[test]
#[cfg(not(target_os = "ios"))]
fn register_envelope_matches_cross_impl_vector() {
    let (api, _poster) = register_api(Some(GATEWAY), "sandbox");
    let ops = api.get_algo_ops().expect("ops");
    let sign = |topic| {
        sign_register_envelope(
            &ops,
            "device-token-abc",
            "sandbox",
            topic,
            "BBBBBBBBBBBBBBBBBBBBBB",
            1893456000,
        )
        .expect("sign")
        .sig
    };
    assert_eq!(
        sign(None),
        "dqsdhHG0TM+wDzwvhVB0er+i+62LpWN2Y8IAWkhu2SMN5N+aT1WaAF1jozKqC7ckgc5fJfOyjwfo61kWYDxlDg=="
    );
    assert_eq!(
        sign(Some("com.example.app")),
        "GKogw4TQlaoa0Gd13PZ30oda0/l0XlNecznAZUIJYkzNZwJi65A44kaPCIdNnLc3hNlgRHw1ICbh0e1NHwYUBQ=="
    );
    // An empty topic still appends the delimiter, so it differs from no topic.
    assert_eq!(
        sign(Some("")),
        "GIir+xQJ+YsGeaCSTcUqCkYcLz3+7HlXHe+j6AG/ZNedCLJw0IoItm222oNjS8ITHitlYo70eH6GKhUxJVRcDw=="
    );
}

/// No handle reaches the gateway (#590), but a registration still waits for one.
#[test]
#[cfg(not(target_os = "ios"))]
fn the_registration_names_no_handle() {
    let (api, poster) = register_api(Some(GATEWAY), "sandbox");
    api.register_apns_token(ascending_token())
        .expect("register");
    let body = serde_json::to_value(&poster.calls()[0].1).expect("serialize");
    assert_eq!(body["v"], 2);
    assert!(!body.to_string().contains(OWN_HANDLE), "{body}");
}

/// The gateway refuses an account without a handle, so nothing is posted until there is one (#590).
#[test]
#[cfg(not(target_os = "ios"))]
fn register_without_a_handle_posts_nothing() {
    let (api, poster) = register_api(Some(GATEWAY), "sandbox");
    // Importing clears the memoized handle, and the default config has no app to read one from.
    api.clone()
        .import_keypair(TEST_MNEMONIC.to_string())
        .expect("import again");
    assert!(api.register_apns_token(ascending_token()).is_err());
    assert!(poster.calls().is_empty());
}
