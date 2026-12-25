use std::sync::{Arc, Mutex};

use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
use bingle_jsi::api::bingle_jsi_api_impl::{
    BingleJsiApiImpl, is_sender_blocked, is_sender_globally_blocked,
};
use bingle_jsi::api::callback::{ListeningCallback, MessageCallback};
use bingle_jsi::api::error::BingleJsiError;
use bingle_jsi::api::types::{
    BingleJsiConfig, BingleMessage, ContactSource, KeypairStatus, NatType, NatTypeV6,
};
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::bingle_local_api_impl::BingleApiLocalImpl;
use bingle_local::api::notify::{
    AlertPoster, AlertRequest, AlertRunner, RecipientLookup, sign_register_envelope,
};
use bingle_test::temp_file_helpers::project_tmp_file_path;

/// Throwaway test account (the committed cross-impl vector's key) used to give the give-up nudge a
/// signing identity without a live blockchain read.
const TEST_MNEMONIC: &str = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";

/// Test poster: records every `/alert` handed to it instead of hitting a live gateway.
#[derive(Default)]
struct RecordingPoster {
    calls: Mutex<Vec<(String, AlertRequest)>>,
}

impl RecordingPoster {
    fn calls(&self) -> Vec<(String, AlertRequest)> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl AlertPoster for RecordingPoster {
    fn post_alert(&self, gateway_url: &str, body: AlertRequest) {
        self.calls
            .lock()
            .expect("calls lock")
            .push((gateway_url.to_string(), body));
    }
}

/// The address of the parity vector's account, and one for `bob`.
const VECTOR_ADDRESS: &str = "JH2CPATVR25EJ4B2CQD7P5436MHXJOU2MZGIWPFPAB3JBNVX3CGQDLDENU";
const BOB_ADDRESS: &str = "ERZEFYRWRF7VRTOMO3TZGU4MBSKCHKA4FE4EZD7OPDTO2UIZV4YQVF4F2U";

struct FakeLookup;

impl RecipientLookup for FakeLookup {
    fn address_of(
        &self,
        bgl: &bingle_core::blockchain::algo_bingle::AlgoBingle,
        handle: &str,
    ) -> Result<Option<String>, bingle_core::api::bingle_api::BingleError> {
        let _ = bgl;
        Ok((handle == "bob").then(|| BOB_ADDRESS.to_string()))
    }
}

/// Runs the nudge at once, so a test sees it.
struct InlineRunner;

impl AlertRunner for InlineRunner {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        job();
    }
}

/// Helper: build a minimal config with only `handle` set.
fn config_with_handle(handle: &str) -> BingleJsiConfig {
    BingleJsiConfig {
        handle: Some(handle.to_string()),
        passphrase: None,
        relay: false,
        static_ip: None,
        stun_servers: None,
        stun_servers_file: None,
        node_file: None,
        log_level: None,
        app_id: None,
        asset_id: None,
        handle_cache_expiry_secs: None,
        debug: false,
        local: None,
        notify_gateway_url: None,
        notify_on_giveup: None,
        notify_env: None,
        store_and_forward_send: None,
        store_and_forward_receive: None,
        store_and_forward_poll_interval_secs: None,
        send_pending_messages: None,
        key_storage: None,
        encrypt_state: None,
        enable_global_block: None,
        ip_family: None,
        ipv6_triangle_test: None,
        best_ip_family: None,
        dtls13_accept: None,
        dtls13_originate: None,
    }
}

/// Helper: build a config with only `local` set (no handle).
fn config_with_local(path: &str) -> BingleJsiConfig {
    BingleJsiConfig {
        handle: None,
        passphrase: None,
        relay: false,
        static_ip: None,
        stun_servers: None,
        stun_servers_file: None,
        node_file: None,
        log_level: None,
        app_id: None,
        asset_id: None,
        handle_cache_expiry_secs: None,
        debug: false,
        local: Some(path.to_string()),
        notify_gateway_url: None,
        notify_on_giveup: None,
        notify_env: None,
        store_and_forward_send: None,
        store_and_forward_receive: None,
        store_and_forward_poll_interval_secs: None,
        send_pending_messages: None,
        key_storage: None,
        encrypt_state: None,
        enable_global_block: None,
        ip_family: None,
        ipv6_triangle_test: None,
        best_ip_family: None,
        dtls13_accept: None,
        dtls13_originate: None,
    }
}

/// Helper: build an empty config (no handle, no local).
fn empty_config() -> BingleJsiConfig {
    BingleJsiConfig {
        handle: None,
        passphrase: None,
        relay: false,
        static_ip: None,
        stun_servers: None,
        stun_servers_file: None,
        node_file: None,
        log_level: None,
        app_id: None,
        asset_id: None,
        handle_cache_expiry_secs: None,
        debug: false,
        local: None,
        notify_gateway_url: None,
        notify_on_giveup: None,
        notify_env: None,
        store_and_forward_send: None,
        store_and_forward_receive: None,
        store_and_forward_poll_interval_secs: None,
        send_pending_messages: None,
        key_storage: None,
        encrypt_state: None,
        enable_global_block: None,
        ip_family: None,
        ipv6_triangle_test: None,
        best_ip_family: None,
        dtls13_accept: None,
        dtls13_originate: None,
    }
}

// ── init tests ───────────────────────────────────────────────────────

#[test]
fn init_with_handle_succeeds() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser"));
    assert!(
        api.is_ok(),
        "init should succeed with handle: {:?}",
        api.err()
    );
}

#[test]
fn create_bingle_api_returns_trait_object() {
    let api = bingle_jsi::create_bingle_api(config_with_handle("testuser"));
    assert!(
        api.is_ok(),
        "create_bingle_api should succeed: {:?}",
        api.err()
    );
    let api = api.unwrap();
    let info = api
        .version()
        .expect("version should succeed on trait object");
    assert!(!info.version.is_empty());
}

#[test]
fn init_with_local_and_no_handle_succeeds() {
    let tmp = project_tmp_file_path("bingle-jsi-test-init-local", ".json");
    let api = BingleJsiApiImpl::init(config_with_local(&tmp.to_string_lossy()));
    assert!(
        api.is_ok(),
        "init with local and no handle should succeed: {:?}",
        api.err()
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn init_with_local_and_notify_gateway_succeeds() {
    // The notify config surface (bingle_notify #17) is accepted end-to-end through init and
    // threaded into the local API's LocalApiConfig via LocalApiConfig::with_notify.
    let tmp = project_tmp_file_path("bingle-jsi-test-init-notify", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.notify_gateway_url = Some("https://gw.example".to_string());
    config.notify_on_giveup = Some(true);
    let api = BingleJsiApiImpl::init(config);
    assert!(
        api.is_ok(),
        "init with a notify gateway url should succeed: {:?}",
        api.err()
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn init_with_notify_disabled_succeeds() {
    // An explicit notify_on_giveup=false is accepted even with a gateway URL set.
    let tmp = project_tmp_file_path("bingle-jsi-test-init-notify-off", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.notify_gateway_url = Some("https://gw.example".to_string());
    config.notify_on_giveup = Some(false);
    let api = BingleJsiApiImpl::init(config);
    assert!(
        api.is_ok(),
        "init with the nudge disabled should succeed: {:?}",
        api.err()
    );
    let _ = std::fs::remove_file(&tmp);
}

/// End-to-end: a `notify_gateway_url` supplied through `BingleJsiConfig` reaches the local API that
/// `init` builds, so a message give-up driven through the JSI trait fires exactly one signed
/// `/alert` to that gateway (bingle_notify #17). A recording poster is injected into the
/// JSI-created local API via the `as_any_mut` downcast seam to observe the nudge deterministically.
#[test]
#[cfg(not(target_os = "ios"))]
fn end_to_end_giveup_via_jsi_fires_alert_to_configured_gateway() {
    let tmp = project_tmp_file_path("bingle-jsi-test-e2e-notify", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.notify_gateway_url = Some("https://gw.example".to_string());
    config.notify_on_giveup = Some(true);
    let api = BingleJsiApiImpl::init(config).expect("init should succeed");

    // Reach the concrete local API that init wired the notify config into, inject a recording
    // poster, and give it a signing identity (keypair + local handle) with no blockchain read.
    let recording = Arc::new(RecordingPoster::default());
    {
        let local = api.local_api_for_tests().expect("local api present");
        let mut guard = local.lock().expect("local api lock");
        let concrete = guard
            .as_any_mut()
            .downcast_mut::<BingleApiLocalImpl>()
            .expect("local api is BingleApiLocalImpl");
        concrete.set_alert_poster(recording.clone());
        concrete.set_alert_seams_for_tests(Arc::new(FakeLookup), Arc::new(InlineRunner));
        concrete
            .import_keypair(TEST_MNEMONIC.to_string())
            .expect("import test keypair");
        concrete.seed_own_handle_for_tests("alice".to_string());
        concrete
            .add_message("alice".into(), vec!["bob".into()], 7, "hi".into(), None)
            .expect("add message");
    }

    // Drive a give-up through the real JSI call site the app uses.
    api.update_message_status(7, 1.0, Some("permanent".to_string()))
        .expect("update_message_status");

    let calls = recording.calls();
    assert_eq!(
        calls.len(),
        1,
        "a give-up via JSI must fire exactly one alert to the configured gateway"
    );
    let (gateway_url, req) = &calls[0];
    assert_eq!(gateway_url, "https://gw.example");
    assert_eq!(req.iss, VECTOR_ADDRESS);
    assert_eq!(req.audience, BOB_ADDRESS);
    assert!(!req.sig.is_empty(), "the alert must carry a signature");

    let _ = std::fs::remove_file(&tmp);
}

/// End-to-end: with `notify_on_giveup: false`, a give-up driven through the JSI trait fires no
/// alert even though a gateway URL is configured.
#[test]
#[cfg(not(target_os = "ios"))]
fn end_to_end_giveup_via_jsi_is_silent_when_disabled() {
    let tmp = project_tmp_file_path("bingle-jsi-test-e2e-notify-off", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.notify_gateway_url = Some("https://gw.example".to_string());
    config.notify_on_giveup = Some(false);
    let api = BingleJsiApiImpl::init(config).expect("init should succeed");

    let recording = Arc::new(RecordingPoster::default());
    {
        let local = api.local_api_for_tests().expect("local api present");
        let mut guard = local.lock().expect("local api lock");
        let concrete = guard
            .as_any_mut()
            .downcast_mut::<BingleApiLocalImpl>()
            .expect("local api is BingleApiLocalImpl");
        concrete.set_alert_poster(recording.clone());
        concrete.set_alert_seams_for_tests(Arc::new(FakeLookup), Arc::new(InlineRunner));
        concrete
            .import_keypair(TEST_MNEMONIC.to_string())
            .expect("import test keypair");
        concrete.seed_own_handle_for_tests("alice".to_string());
        concrete
            .add_message("alice".into(), vec!["bob".into()], 7, "hi".into(), None)
            .expect("add message");
    }

    api.update_message_status(7, 1.0, Some("permanent".to_string()))
        .expect("update_message_status");

    assert!(
        recording.calls().is_empty(),
        "the nudge must stay silent when disabled"
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn init_with_no_handle_and_no_local_fails() {
    let result = BingleJsiApiImpl::init(empty_config());
    assert!(result.is_err());
    match result {
        Err(BingleJsiError::InvalidRequest { .. }) => {}
        other => panic!("Expected InvalidRequest, got {:?}", other.err()),
    }
}

// The engine's public address is IPv4 (`last_public_addr4`, bingle_rust #600).
#[test]
fn init_rejects_an_ipv6_static_ip() {
    let mut config = config_with_handle("alice");
    config.static_ip = Some("[2001:db8::1]:12121".to_string());
    match BingleJsiApiImpl::init(config) {
        Err(BingleJsiError::InvalidRequest { reason }) => {
            assert!(reason.contains("must be IPv4"), "{reason}")
        }
        other => panic!("Expected InvalidRequest, got {:?}", other.err()),
    }
}

#[test]
fn init_rejects_an_invalid_ip_family() {
    let mut config = config_with_handle("alice");
    config.ip_family = Some("both".to_string());
    match BingleJsiApiImpl::init(config) {
        Err(BingleJsiError::InvalidRequest { reason }) => {
            assert!(reason.contains("IP family"), "{reason}")
        }
        other => panic!("Expected InvalidRequest, got {:?}", other.err()),
    }
}

#[test]
fn ipv6_triangle_test_is_on_unless_the_config_turns_it_off() {
    let api = BingleJsiApiImpl::init(config_with_handle("alice")).expect("init");
    assert!(
        api.start_options_for_tests().ipv6_triangle_test,
        "null leaves the IPv6 triangle test on"
    );

    let mut config = config_with_handle("alice");
    config.ipv6_triangle_test = Some(true);
    let api = BingleJsiApiImpl::init(config).expect("init");
    assert!(api.start_options_for_tests().ipv6_triangle_test);

    let mut config = config_with_handle("alice");
    config.ipv6_triangle_test = Some(false);
    let api = BingleJsiApiImpl::init(config).expect("init");
    assert!(
        !api.start_options_for_tests().ipv6_triangle_test,
        "the config key turns the test off"
    );
}

/// Issue #601: ranking the IP families is on unless the config turns it off.
#[test]
fn best_ip_family_is_on_unless_the_config_turns_it_off() {
    let api = BingleJsiApiImpl::init(config_with_handle("alice")).expect("init");
    assert!(
        api.start_options_for_tests().best_ip_family,
        "null leaves ranking on"
    );

    let mut config = config_with_handle("alice");
    config.best_ip_family = Some(true);
    let api = BingleJsiApiImpl::init(config).expect("init");
    assert!(api.start_options_for_tests().best_ip_family);

    let mut config = config_with_handle("alice");
    config.best_ip_family = Some(false);
    let api = BingleJsiApiImpl::init(config).expect("init");
    assert!(
        !api.start_options_for_tests().best_ip_family,
        "the config key turns ranking off"
    );
}

// ── version test ─────────────────────────────────────────────────────

#[test]
fn version_returns_valid_info() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    let info = api.version().expect("version should succeed");
    assert!(!info.version.is_empty());
    assert!(!info.build_timestamp.is_empty());
    assert!(!info.build_number.is_empty());
}

// ── queued test ──────────────────────────────────────────────────────

#[test]
fn queued_returns_empty_initially() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    let messages = api.queued().expect("queued should succeed");
    assert!(messages.is_empty());
}

// ── NAT type test ────────────────────────────────────────────────────

#[test]
fn get_nat_type_returns_unknown_initially() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    let nat = api.get_nat_type().expect("get_nat_type should succeed");
    assert_eq!(nat.nat_type, NatType::Unknown);
    assert_eq!(nat.nat_type_v6, NatTypeV6::Unknown);
}

// ── local API guard tests (no local) ─────────────────────────────────

#[test]
fn local_methods_fail_without_local_flag() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");

    let result = api.generate_keypair();
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        BingleJsiError::InvalidRequest { .. }
    ));

    let result = api.get_contacts();
    assert!(result.is_err());

    let result = api.get_messages();
    assert!(result.is_err());

    let result = api.keypair_status();
    assert!(result.is_err());

    let result = api.is_blocked("someid".to_string());
    assert!(result.is_err());
}

// ── local API tests (with local) ─────────────────────────────────────

fn init_with_local_helper() -> std::sync::Arc<BingleJsiApiImpl> {
    let tmp = project_tmp_file_path("bingle-jsi-test", ".json");
    BingleJsiApiImpl::init(config_with_local(&tmp.to_string_lossy()))
        .expect("init with local should succeed")
}

#[test]
fn keypair_status_returns_none_initially() {
    let api = init_with_local_helper();
    let status = api.keypair_status().expect("keypair_status should succeed");
    assert_eq!(status.status, KeypairStatus::None);
    assert!(status.id.is_none());
    assert!(status.handle.is_none());
}

#[test]
fn generate_keypair_succeeds() {
    let api = init_with_local_helper();
    let kp = api
        .generate_keypair()
        .expect("generate_keypair should succeed");
    assert!(!kp.id.is_empty());
    assert!(!kp.passphrase.is_empty());
}

#[test]
fn import_keypair_adopts_account() {
    let api = init_with_local_helper();
    // Generate to obtain a valid mnemonic, then import it and confirm the same account is adopted.
    let generated = api
        .generate_keypair()
        .expect("generate_keypair should succeed");
    let imported = api
        .import_keypair(generated.passphrase.clone())
        .expect("import_keypair should succeed for a valid mnemonic");
    assert_eq!(imported.id, generated.id);
    assert_eq!(imported.passphrase, generated.passphrase);
}

#[test]
fn import_keypair_rejects_invalid_passphrase() {
    let api = init_with_local_helper();
    let result = api.import_keypair("not a valid mnemonic".to_string());
    assert!(result.is_err(), "invalid mnemonic must not import");
}

#[test]
fn inspect_passphrase_rejects_invalid_passphrase() {
    let api = init_with_local_helper();
    let result = api.inspect_passphrase("not a valid mnemonic".to_string());
    assert!(result.is_err(), "an invalid mnemonic must be rejected");
}

/// Inspecting a phrase (issue #388) never adopts it: the stored keypair is the one generated before,
/// whether or not the chain read succeeds (there is no Algorand node in unit tests).
#[test]
fn inspect_passphrase_leaves_stored_keypair_unchanged() {
    let api = init_with_local_helper();
    let kp = api
        .generate_keypair()
        .expect("generate_keypair should succeed");
    let other = init_with_local_helper()
        .generate_keypair()
        .expect("generate_keypair should succeed");

    if let Ok(status) = api.inspect_passphrase(other.passphrase) {
        assert_eq!(status.id.as_deref(), Some(other.id.as_str()));
    }

    let local = api.local_api_for_tests().expect("local api present");
    let guard = local.lock().expect("local lock");
    let stored = guard
        .get_keypair()
        .expect("get_keypair")
        .expect("keypair present after generate");
    assert_eq!(
        stored.id, kp.id,
        "inspect must not replace the stored keypair"
    );
}

#[test]
fn runtime_messaging_settings_toggle_preserves_session() {
    // Story #242: the Settings screen changes store-and-forward + notify on a running session via the
    // JSI runtime-update API, and the change takes effect without dropping the session.
    let api = init_with_local_helper();

    // A generated keypair stands in for live session state that a re-init would tear down.
    let kp = api.generate_keypair().expect("generate keypair");

    // config_with_local leaves both gates unset -> off.
    let before = api.messaging_settings().expect("messaging_settings");
    assert!(!before.store_and_forward_send, "send gate defaults off");
    assert!(
        !before.store_and_forward_receive,
        "receive gate defaults off"
    );

    // Flip the gates (send on, receive off — a split a single flag could not express) and notify.
    api.set_store_and_forward(true, false)
        .expect("set store-and-forward");
    api.set_notify(true, Some("https://notify.example".to_string()))
        .expect("set notify");

    // The JSI getter reflects the new effective settings.
    let after = api.messaging_settings().expect("messaging_settings");
    assert!(after.store_and_forward_send, "send gate now on");
    assert!(!after.store_and_forward_receive, "receive gate still off");
    assert!(after.notify_on_giveup, "notify enabled");
    assert_eq!(
        after.notify_gateway_url.as_deref(),
        Some("https://notify.example")
    );

    // The change was applied in place: the keypair (session state) survived — no re-init/teardown.
    // Read it straight from the local store (no chain round-trip, so this stays deterministic with no
    // Algorand node — unlike keypair_status, which probes the chain for balance/asset).
    let local = api.local_api_for_tests().expect("local api present");
    let guard = local.lock().expect("local lock");
    let stored = guard
        .get_keypair()
        .expect("get_keypair")
        .expect("keypair present after generate");
    assert_eq!(
        stored.id, kp.id,
        "keypair preserved across the settings change"
    );

    // And the live local store — what the post-on-fail / poll paths (#214/#215) read per-operation —
    // holds the new gates, confirming the setter reached it (not just a JSI-side copy).
    let live = guard.messaging_settings();
    assert!(live.store_and_forward_send);
    assert!(!live.store_and_forward_receive);
    assert_eq!(
        live.notify_gateway_url.as_deref(),
        Some("https://notify.example")
    );
}

// Issue #531: any `enable_global_block` setting builds the blocklist, switched on or off, so
// `set_global_block` can change it; none builds no blocklist.
fn init_with_global_block(enable_global_block: Option<bool>) -> std::sync::Arc<BingleJsiApiImpl> {
    let tmp = project_tmp_file_path("bingle-jsi-test", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.enable_global_block = enable_global_block;
    BingleJsiApiImpl::init(config).expect("init with local should succeed")
}

#[test]
fn init_with_global_block_false_builds_it_switched_off() {
    let api = init_with_global_block(Some(false));
    let settings = api.messaging_settings().expect("messaging_settings");
    assert_eq!(settings.global_block, Some(false));

    api.set_global_block(true).expect("set_global_block");
    let settings = api.messaging_settings().expect("messaging_settings");
    assert_eq!(settings.global_block, Some(true));
}

#[test]
fn init_with_global_block_true_builds_it_switched_on() {
    let api = init_with_global_block(Some(true));
    let settings = api.messaging_settings().expect("messaging_settings");
    assert_eq!(settings.global_block, Some(true));
}

#[test]
fn init_without_global_block_builds_none() {
    let api = init_with_global_block(None);
    let settings = api.messaging_settings().expect("messaging_settings");
    assert_eq!(settings.global_block, None);
    let result = api.set_global_block(true);
    assert!(
        matches!(result, Err(BingleJsiError::InvalidRequest { .. })),
        "got {result:?}"
    );
}

/// The committed parity vector's account (bingle_notify/test/fixtures/verify-vector.json), imported
/// so the JSI primitive signs with its key.
fn api_with_vector_keypair() -> std::sync::Arc<BingleJsiApiImpl> {
    let api = init_with_local_helper();
    let mnemonic = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";
    let imported = api
        .import_keypair(mnemonic.to_string())
        .expect("import_keypair should succeed for the vector mnemonic");
    assert_eq!(imported.id, VECTOR_ADDRESS);
    api
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs() as i64
}

#[test]
fn build_notify_register_request_signs_its_own_fields() {
    // The body's signature must be the register envelope over its own nonce and exp, topic
    // included, so the gateway accepts it as sent (#392).
    let api = api_with_vector_keypair();
    let req = api
        .build_notify_register_request(
            "device-token-abc".to_string(),
            "production".to_string(),
            Some("com.creatotronik.bingler".to_string()),
        )
        .expect("build with an imported keypair");
    assert_eq!(req.v, 2);
    assert_eq!(req.iss, VECTOR_ADDRESS);
    assert_eq!(req.token, "device-token-abc");
    assert_eq!(req.env, "production");
    assert_eq!(req.topic.as_deref(), Some("com.creatotronik.bingler"));
    let local = api.local_api_for_tests().expect("local api present");
    let ops = local
        .lock()
        .expect("local api lock")
        .get_algo_ops()
        .expect("ops");
    let expected = sign_register_envelope(
        &ops,
        &req.token,
        &req.env,
        req.topic.as_deref(),
        &req.nonce,
        req.exp,
    )
    .expect("re-sign the same fields");
    assert_eq!(req.sig, expected.sig);
}

#[test]
fn build_notify_register_request_sets_a_fresh_exp_and_nonce() {
    let api = api_with_vector_keypair();
    let build = || {
        api.build_notify_register_request(
            "device-token-abc".to_string(),
            "sandbox".to_string(),
            None,
        )
        .expect("build")
    };
    let before = unix_now();
    let first = build();
    let second = build();
    let after = unix_now();
    // Counted from when it signs: ahead of now, and within the gateway's 60 s limit.
    assert!(
        first.exp > after && first.exp <= before + 60,
        "exp {}",
        first.exp
    );
    assert_eq!(first.topic, None);
    assert_ne!(first.nonce, second.nonce, "each request gets its own nonce");
}

#[test]
fn build_notify_register_request_fails_without_a_keypair() {
    let api = init_with_local_helper();
    let result = api.build_notify_register_request(
        "device-token-abc".to_string(),
        "sandbox".to_string(),
        None,
    );
    assert!(result.is_err(), "building without a keypair must fail");
}

#[test]
#[ignore] // needs localnet
fn generate_keypair_changes_status_to_unfunded() {
    let api = init_with_local_helper();
    let _kp = api
        .generate_keypair()
        .expect("generate_keypair should succeed");
    let status = api.keypair_status().expect("keypair_status should succeed");
    assert_eq!(status.status, KeypairStatus::Unfunded);
    assert!(status.id.is_some());
}

#[test]
fn add_and_get_contacts() {
    let api = init_with_local_helper();
    api.add_contact(
        "alice".to_string(),
        "ALICE_ID".to_string(),
        ContactSource::Manual,
    )
    .expect("add_contact should succeed");

    let contacts = api.get_contacts().expect("get_contacts should succeed");
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].handle, "alice");
    assert_eq!(contacts[0].id, "ALICE_ID");
}

#[test]
fn block_contact_hides_from_contacts() {
    let api = init_with_local_helper();
    api.add_contact(
        "bob".to_string(),
        "BOB_ID".to_string(),
        ContactSource::Manual,
    )
    .expect("add_contact should succeed");

    api.block_contact("BOB_ID".to_string())
        .expect("block_contact should succeed");

    let blocked = api
        .is_blocked("BOB_ID".to_string())
        .expect("is_blocked should succeed");
    assert!(blocked);

    let contacts = api.get_contacts().expect("get_contacts should succeed");
    assert!(contacts.is_empty());
}

#[test]
fn unblock_contact_restores_and_lists_blocked() {
    let api = init_with_local_helper();
    api.add_contact(
        "bob".to_string(),
        "BOB_ID".to_string(),
        ContactSource::Manual,
    )
    .expect("add_contact should succeed");
    api.block_contact("BOB_ID".to_string())
        .expect("block_contact should succeed");

    let blocked = api
        .get_blocked_contacts()
        .expect("get_blocked_contacts should succeed");
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].id, "BOB_ID");

    api.unblock_contact("BOB_ID".to_string())
        .expect("unblock_contact should succeed");

    assert!(!api.is_blocked("BOB_ID".to_string()).unwrap());
    assert!(api.get_blocked_contacts().unwrap().is_empty());
    assert_eq!(api.get_contacts().unwrap().len(), 1);
}

#[test]
fn live_handler_drops_only_blocked_senders() {
    let mut local = BingleApiLocalImpl::new(Default::default());
    local
        .add_contact(
            "bob".to_string(),
            "BOB_ID".to_string(),
            bingle_local::api::bingle_local_api::ContactSource::Manual,
        )
        .expect("add bob");
    local
        .add_contact(
            "carol".to_string(),
            "CAROL_ID".to_string(),
            bingle_local::api::bingle_local_api::ContactSource::Manual,
        )
        .expect("add carol");
    local
        .block_contact("BOB_ID".to_string())
        .expect("block bob");
    let store: Option<Arc<Mutex<Box<dyn BingleLocalApi>>>> =
        Some(Arc::new(Mutex::new(Box::new(local))));

    assert!(is_sender_blocked(&store, "BOB_ID"));
    assert!(!is_sender_blocked(&store, "CAROL_ID"));
    assert!(!is_sender_blocked(&store, "STRANGER_ID"));
    // Without a local store nothing is blocked.
    assert!(!is_sender_blocked(&None, "BOB_ID"));
}

#[test]
fn remove_contact_removes_without_blocking() {
    let api = init_with_local_helper();
    api.add_contact(
        "carol".to_string(),
        "CAROL_ID".to_string(),
        ContactSource::Received,
    )
    .expect("add_contact should succeed");

    api.remove_contact("CAROL_ID".to_string())
        .expect("remove_contact should succeed");

    let contacts = api.get_contacts().expect("get_contacts should succeed");
    assert!(contacts.is_empty());

    let blocked = api
        .is_blocked("CAROL_ID".to_string())
        .expect("is_blocked should succeed");
    assert!(!blocked);
}

#[test]
fn update_message_status_by_id_and_the_deprecated_timestamp_form_both_work() {
    // Issue #209: messages are updated by id; the timestamp form is kept for apps that have not
    // migrated.
    let api = init_with_local_helper();
    api.add_message(
        "alice".to_string(),
        vec!["bob".to_string()],
        1000,
        "by id".to_string(),
        None,
    )
    .expect("add");
    api.add_message(
        "alice".to_string(),
        vec!["bob".to_string()],
        2000,
        "by timestamp".to_string(),
        None,
    )
    .expect("add");
    let by_id = api
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.text == "by id")
        .expect("stored");
    assert!(!by_id.id.is_empty(), "getMessages carries the id");

    api.update_message_status_by_id(by_id.id.clone(), 0.5, Some("retrying".to_string()))
        .expect("update by id");
    api.update_message_status(2000, 0.25, None)
        .expect("update by timestamp");

    let messages = api.get_messages().expect("messages");
    let find = |text: &str| messages.iter().find(|m| m.text == text).expect("stored");
    assert_eq!(find("by id").progress, Some(0.5));
    assert_eq!(find("by id").failure_reason.as_deref(), Some("retrying"));
    assert_eq!(find("by timestamp").progress, Some(0.25));
    assert!(
        api.update_message_status_by_id("no-such-id".to_string(), 1.0, None)
            .is_err()
    );
}

#[test]
fn add_and_get_messages() {
    let api = init_with_local_helper();
    api.add_message(
        "alice".to_string(),
        vec!["bob".to_string()],
        1000,
        "Hello Bob".to_string(),
        Some("TLS_AES_256_GCM_SHA384".to_string()),
    )
    .expect("add_message should succeed");

    let messages = api.get_messages().expect("get_messages should succeed");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].sender_handle, "alice");
    assert_eq!(messages[0].recipient_handles, vec!["bob".to_string()]);
    assert_eq!(messages[0].timestamp, 1000);
    assert_eq!(messages[0].text, "Hello Bob");
    let cs = messages[0]
        .cipher_suite
        .as_ref()
        .expect("cipher_suite should be Some");
    assert_eq!(cs, "TLS_AES_256_GCM_SHA384");
}

#[test]
fn save_and_load_round_trip() {
    let tmp_save = project_tmp_file_path("bingle-jsi-save-test", ".json");
    let api = init_with_local_helper();
    api.add_contact(
        "dave".to_string(),
        "DAVE_ID".to_string(),
        ContactSource::Manual,
    )
    .expect("add_contact should succeed");

    api.save(tmp_save.to_string_lossy().to_string())
        .expect("save should succeed");

    // Load into a new instance
    let api2 = init_with_local_helper();
    api2.load(tmp_save.to_string_lossy().to_string())
        .expect("load should succeed");

    let contacts = api2.get_contacts().expect("get_contacts should succeed");
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].handle, "dave");
    assert_eq!(contacts[0].id, "DAVE_ID");

    let _ = std::fs::remove_file(&tmp_save);
}

#[test]
fn init_with_optional_fields() {
    let config = BingleJsiConfig {
        handle: Some("testuser".to_string()),
        passphrase: None,
        relay: false,
        static_ip: None,
        stun_servers: None,
        stun_servers_file: None,
        node_file: None,
        log_level: Some("debug".to_string()),
        app_id: Some(12345),
        asset_id: Some(67890),
        handle_cache_expiry_secs: Some(300),
        debug: true,
        local: None,
        notify_gateway_url: None,
        notify_on_giveup: None,
        notify_env: None,
        store_and_forward_send: None,
        store_and_forward_receive: None,
        store_and_forward_poll_interval_secs: None,
        send_pending_messages: None,
        key_storage: None,
        encrypt_state: None,
        enable_global_block: None,
        ip_family: None,
        ipv6_triangle_test: None,
        best_ip_family: None,
        dtls13_accept: None,
        dtls13_originate: None,
    };
    let api = BingleJsiApiImpl::init(config);
    assert!(
        api.is_ok(),
        "init with optional fields should succeed: {:?}",
        api.err()
    );
}

// ── start / is_started tests ─────────────────────────────────────────

#[test]
fn is_started_true_after_init_without_local() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    assert!(
        api.is_started(),
        "engine should be started when no local mode"
    );
}

#[test]
fn is_started_false_after_init_with_local() {
    let api = init_with_local_helper();
    assert!(
        !api.is_started(),
        "engine should not be started in local mode without funded keypair"
    );
}

#[test]
fn start_fails_without_local_api() {
    let api = init_with_local_helper(); // not started
    let result = api.start();
    assert!(
        result.is_err(),
        "start should fail when already started or no local API"
    );
}

#[test]
fn start_fails_when_keypair_none() {
    let api = init_with_local_helper();
    let result = api.start();
    assert!(result.is_err());
    match result {
        Err(BingleJsiError::InvalidRequest { reason }) => {
            assert!(
                reason.contains("FUNDED"),
                "error should mention FUNDED: {}",
                reason
            );
        }
        other => panic!("Expected InvalidRequest, got {:?}", other),
    }
}

#[test]
#[ignore] // Need localnet
fn start_fails_when_keypair_unfunded() {
    let api = init_with_local_helper();
    let _kp = api
        .generate_keypair()
        .expect("generate_keypair should succeed");
    let status = api.keypair_status().expect("keypair_status should succeed");
    assert_eq!(status.status, KeypairStatus::Unfunded);

    let result = api.start();
    assert!(result.is_err());
    match result {
        Err(BingleJsiError::InvalidRequest { reason }) => {
            assert!(
                reason.contains("FUNDED"),
                "error should mention FUNDED: {}",
                reason
            );
        }
        other => panic!("Expected InvalidRequest, got {:?}", other),
    }
    assert!(!api.is_started());
}

#[test]
fn start_ok_when_already_started() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    assert!(api.is_started());
    let result = api.start();
    assert!(result.is_ok());
}

// ── set_message_callback tests ───────────────────────────────────────

/// Test callback implementation that records received messages.
struct RecordingCallback {
    received: Arc<Mutex<Vec<(String, String, BingleMessage)>>>,
}

impl MessageCallback for RecordingCallback {
    fn on_message(&self, sender_id: String, sender_handle: String, message: BingleMessage) {
        let mut guard = self.received.lock().unwrap();
        guard.push((sender_id, sender_handle, message));
    }
}

#[test]
fn set_message_callback_succeeds() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    let received: Arc<Mutex<Vec<(String, String, BingleMessage)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let cb = RecordingCallback {
        received: received.clone(),
    };
    // Should not panic
    api.set_message_callback(Box::new(cb));
}

#[test]
fn set_message_callback_replaces_previous() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");

    let received1: Arc<Mutex<Vec<(String, String, BingleMessage)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let cb1 = RecordingCallback {
        received: received1.clone(),
    };
    api.set_message_callback(Box::new(cb1));

    let received2: Arc<Mutex<Vec<(String, String, BingleMessage)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let cb2 = RecordingCallback {
        received: received2.clone(),
    };
    // Replacing should not panic
    api.set_message_callback(Box::new(cb2));
}

// ── set_listening_callback tests ─────────────────────────────────────

/// Test callback implementation that records listening state changes.
struct RecordingListeningCallback {
    events: Arc<Mutex<Vec<(bool, String, String)>>>,
}

impl ListeningCallback for RecordingListeningCallback {
    fn on_listening(
        &self,
        listening: bool,
        nat_type: String,
        nat_type_v6: String,
        _ip_family_in_use: String,
        _ipv4_via_nat64: bool,
    ) {
        let mut guard = self.events.lock().unwrap();
        guard.push((listening, nat_type, nat_type_v6));
    }
}

#[test]
fn set_listening_callback_succeeds() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");
    let events: Arc<Mutex<Vec<(bool, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cb = RecordingListeningCallback {
        events: events.clone(),
    };
    // Should not panic
    api.set_listening_callback(Box::new(cb));
}

#[test]
fn set_listening_callback_replaces_previous() {
    let api = BingleJsiApiImpl::init(config_with_handle("testuser")).expect("init should succeed");

    let events1: Arc<Mutex<Vec<(bool, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cb1 = RecordingListeningCallback {
        events: events1.clone(),
    };
    api.set_listening_callback(Box::new(cb1));

    let events2: Arc<Mutex<Vec<(bool, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cb2 = RecordingListeningCallback {
        events: events2.clone(),
    };
    // Replacing should not panic
    api.set_listening_callback(Box::new(cb2));
}

#[test]
fn transient_send_failures_keep_messages_pending() {
    use bingle_jsi::api::bingle_jsi_api_impl::is_transient_send_failure;
    // Connectivity-related failures are transient -> keep the message pending for retry (#31).
    assert!(is_transient_send_failure("Retryable: relay timed out"));
    assert!(is_transient_send_failure("Send returned false"));
    assert!(is_transient_send_failure("no available relay"));
    assert!(is_transient_send_failure("Other: no relay for id"));
    assert!(is_transient_send_failure("host unreachable"));
    assert!(is_transient_send_failure("NoConnection"));
    // A genuine permanent failure is not transient -> may be marked terminally failed.
    assert!(!is_transient_send_failure("recipient handle is invalid"));
    assert!(!is_transient_send_failure("account not opted in"));
}

#[test]
fn pending_failure_reason_is_human_readable() {
    use bingle_jsi::api::bingle_jsi_api_impl::pending_failure_reason;
    // A transient (connectivity) failure yields a concise, retry-aware message that does not
    // leak the raw internal error (issue #43).
    let transient =
        pending_failure_reason("Retryable: no ACK_COMPLETE received after 3 retries", true);
    assert_eq!(transient, "Recipient unreachable — will keep retrying");
    assert!(
        !transient.contains("ACK_COMPLETE"),
        "must not leak the raw error"
    );
    // A permanent failure surfaces the underlying error so it is actionable.
    let permanent = pending_failure_reason("recipient handle is invalid", false);
    assert!(permanent.contains("recipient handle is invalid"));
}

/// Issue #349: the bridge folds the store-and-forward failure into `failure_reason`, so the app's
/// existing info panel shows why the message was not handed off to the Mailbox.
#[test]
fn bridge_appends_the_store_and_forward_failure_to_the_reason() {
    use bingle_jsi::api::bingle_jsi_api_impl::local_message_to_jsi;
    use bingle_local::api::Message as LocalMessage;

    let local = LocalMessage {
        id: "0a0a".to_string(),
        sender_handle: "alice".to_string(),
        recipient_handles: vec!["bob".to_string()],
        timestamp: 1,
        text: "hi".to_string(),
        cipher_suite: None,
        protocol_version: None,
        key_exchange_group: None,
        progress: Some(0.0),
        failure_reason: Some("Recipient unreachable — will keep retrying".to_string()),
        failure_kind: None,
        sent_time: None,
        delivered_time: None,
        signature: None,
        delivery_route: None,
        store_and_forward_failure: Some("no account for 'bob'".to_string()),
    };

    let jsi = local_message_to_jsi(local.clone());
    assert_eq!(
        jsi.failure_reason.as_deref(),
        Some(
            "Recipient unreachable — will keep retrying (store-and-forward failed: no account for 'bob')"
        )
    );

    let plain = local_message_to_jsi(LocalMessage {
        store_and_forward_failure: None,
        ..local
    });
    assert_eq!(
        plain.failure_reason.as_deref(),
        Some("Recipient unreachable — will keep retrying"),
        "no suffix without a store-and-forward failure"
    );
}

/// The FFI bridge must carry every stored-message field to JS, including the store-and-forward
/// fields added in issue #204 (`sent_time`, `delivered_time`, `signature`) and the delivery route
/// added in issue #291. This test fails if a future change adds a field to the local message but
/// forgets to map it in the bridge.
#[test]
fn bridge_carries_store_and_forward_fields_to_jsi() {
    use bingle_jsi::api::bingle_jsi_api_impl::local_message_to_jsi;
    use bingle_jsi::api::types::DeliveryRoute;
    use bingle_local::api::{DeliveryRoute as LocalRoute, Message as LocalMessage};

    let local = LocalMessage {
        id: "0909".to_string(),
        sender_handle: "alice".to_string(),
        recipient_handles: vec!["bob".to_string()],
        timestamp: 1_700_000_050_000,
        text: "hi from the mailbox".to_string(),
        cipher_suite: None,
        protocol_version: Some("DTLSv1.3".to_string()),
        key_exchange_group: Some("X25519MLKEM768".to_string()),
        progress: Some(1.0),
        failure_reason: None,
        failure_kind: None,
        sent_time: Some(1_700_000_000_123),
        delivered_time: Some(1_700_000_050_000),
        signature: Some("AwMDAw==".to_string()),
        delivery_route: Some(LocalRoute::StoreAndForward),
        store_and_forward_failure: None,
    };

    let jsi = local_message_to_jsi(local.clone());

    // The message id (issue #209) and the store-and-forward fields survive the bridge to JS.
    assert_eq!(jsi.id, "0909");
    assert_eq!(jsi.sent_time, Some(1_700_000_000_123));
    assert_eq!(jsi.delivered_time, Some(1_700_000_050_000));
    assert_eq!(jsi.signature, Some("AwMDAw==".to_string()));
    // So do the session's DTLS version and key exchange group (issue #773).
    assert_eq!(jsi.protocol_version.as_deref(), Some("DTLSv1.3"));
    assert_eq!(jsi.key_exchange_group.as_deref(), Some("X25519MLKEM768"));
    // The pre-existing fields are unaffected.
    assert_eq!(jsi.sender_handle, "alice");
    assert_eq!(jsi.recipient_handles, vec!["bob".to_string()]);
    assert_eq!(jsi.timestamp, 1_700_000_050_000);
    assert_eq!(jsi.text, "hi from the mailbox");

    // The delivery route (issue #291) survives the bridge in each of its states.
    assert_eq!(jsi.delivery_route, Some(DeliveryRoute::StoreAndForward));
    let direct = local_message_to_jsi(LocalMessage {
        delivery_route: Some(LocalRoute::Direct),
        ..local.clone()
    });
    assert_eq!(direct.delivery_route, Some(DeliveryRoute::Direct));
    let pending = local_message_to_jsi(LocalMessage {
        delivery_route: None,
        ..local
    });
    assert_eq!(pending.delivery_route, None);
}

// ── store-and-forward backstop poller (issue #215) ──────────────────

/// The backstop-poll period comes from the JSI config, defaulting to 2 minutes.
#[test]
fn backstop_poll_interval_defaults_and_overrides() {
    let tmp = project_tmp_file_path("bingle-jsi-poll-interval-default", ".json");
    let api = BingleJsiApiImpl::init(config_with_local(&tmp.to_string_lossy()))
        .expect("init should succeed");
    assert_eq!(
        api.mailbox_poll_interval_secs_for_tests(),
        120,
        "unset interval defaults to 2 minutes"
    );
    let _ = std::fs::remove_file(&tmp);

    let tmp2 = project_tmp_file_path("bingle-jsi-poll-interval-override", ".json");
    let mut cfg = config_with_local(&tmp2.to_string_lossy());
    cfg.store_and_forward_poll_interval_secs = Some(600);
    let api2 = BingleJsiApiImpl::init(cfg).expect("init should succeed");
    assert_eq!(
        api2.mailbox_poll_interval_secs_for_tests(),
        600,
        "a configured interval is used"
    );
    let _ = std::fs::remove_file(&tmp2);
}

/// Foregrounding starts the backstop poller; backgrounding stops it; foregrounding is idempotent.
#[test]
fn foregrounding_starts_and_backgrounding_stops_the_backstop_poller() {
    let tmp = project_tmp_file_path("bingle-jsi-poller-lifecycle", ".json");
    let api = BingleJsiApiImpl::init(config_with_local(&tmp.to_string_lossy()))
        .expect("init should succeed");

    assert!(
        !api.mailbox_poller_running_for_tests(),
        "no poller runs before foregrounding"
    );
    api.foregrounding();
    assert!(
        api.mailbox_poller_running_for_tests(),
        "foregrounding starts the backstop poller"
    );
    // Idempotent: a second foregrounding does not start a second poller.
    api.foregrounding();
    assert!(api.mailbox_poller_running_for_tests());

    api.backgrounding();
    assert!(
        !api.mailbox_poller_running_for_tests(),
        "backgrounding stops the poller"
    );

    let _ = std::fs::remove_file(&tmp);
}

/// Stop also stops the backstop poller, whether or not the engine started: the bridge stops an
/// instance React Native has discarded, and its poller must not keep taking Mailbox messages
/// (issue #455).
#[test]
fn stop_stops_the_backstop_poller() {
    let tmp = project_tmp_file_path("bingle-jsi-poller-stop", ".json");
    let api = BingleJsiApiImpl::init(config_with_local(&tmp.to_string_lossy()))
        .expect("init should succeed");

    api.foregrounding();
    assert!(api.mailbox_poller_running_for_tests());

    api.stop().expect("stop should succeed");
    assert!(
        !api.mailbox_poller_running_for_tests(),
        "stop stops the poller"
    );

    let _ = std::fs::remove_file(&tmp);
}

// ── Sidewinder discovery/mTLS selection at init (story #252) ──────────────────
//
// `init` threads the config's existing Bingle `app_id` into `MailboxConfig::from_app_id`, so a JSI
// caller gets discovery + mutual TLS by app id, and no app id leaves store-and-forward unconfigured.
// There is no other way to reach a node (#246). The rule itself is unit-tested in bingle_local;
// these lock in the JSI `init` wiring end to end.

/// The Bingle app id `init` configured the Sidewinder Mailbox from, or `None` when
/// store-and-forward was left unconfigured.
fn resolved_sidewinder(api: &Arc<BingleJsiApiImpl>) -> Option<u64> {
    let local = api.local_api_for_tests().expect("local api present");
    let mut guard = local.lock().expect("local api lock");
    let concrete = guard
        .as_any_mut()
        .downcast_mut::<BingleApiLocalImpl>()
        .expect("local api is BingleApiLocalImpl");
    concrete.sidewinder_config_for_tests().map(|cfg| cfg.app_id)
}

#[test]
fn init_selects_discovery_from_app_id() {
    // Bingle app id present (needs asset id too for resolution) -> discovery + mTLS.
    let tmp = project_tmp_file_path("bingle-jsi-sf-discovery", ".json");
    let mut config = config_with_local(&tmp.to_string_lossy());
    config.app_id = Some(555);
    config.asset_id = Some(999);
    let api = BingleJsiApiImpl::init(config).expect("init with local should succeed");
    assert_eq!(
        resolved_sidewinder(&api),
        Some(555),
        "app id -> on-chain discovery + mutual TLS"
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn init_leaves_store_and_forward_unconfigured_without_app_id() {
    // No app id (config_with_local leaves app/asset unset) -> unconfigured.
    let tmp = project_tmp_file_path("bingle-jsi-sf-none", ".json");
    let config = config_with_local(&tmp.to_string_lossy());
    let api = BingleJsiApiImpl::init(config).expect("init with local should succeed");
    assert_eq!(
        resolved_sidewinder(&api),
        None,
        "no app id -> store-and-forward unconfigured"
    );
    let _ = std::fs::remove_file(&tmp);
}

// Issue #95: a live message is dropped when a moderator has blocked its sender, only with the
// global blocklist on.
#[test]
fn a_sender_a_moderator_blocked_is_dropped_only_with_the_blocklist_on() {
    use bingle_local::api::GlobalBlocklist;
    let never = |_: &str| -> Result<Option<bool>, String> { panic!("no lookup expected") };

    // Off: nothing is blocked and the chain is never read.
    assert!(!is_sender_globally_blocked(None, "MALLORY_ID", never));

    let blocklist = GlobalBlocklist::new(std::time::Duration::from_secs(600));
    assert!(is_sender_globally_blocked(
        Some(&blocklist),
        "MALLORY_ID",
        |_| Ok(Some(true))
    ));
    // Now cached: no second read.
    assert!(is_sender_globally_blocked(
        Some(&blocklist),
        "MALLORY_ID",
        never
    ));
    assert!(!is_sender_globally_blocked(
        Some(&blocklist),
        "ALICE_ID",
        |_| Ok(Some(false))
    ));
    // A failed read lets the message through.
    assert!(!is_sender_globally_blocked(
        Some(&blocklist),
        "BOB_ID",
        |_| Err("node unreachable".to_string())
    ));
}
