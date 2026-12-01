//! Tests for the store-and-retry give-up -> `/alert` nudge (bingle_notify #11).

use std::sync::{Arc, Mutex};

use algo_ops::{AlgoChainConfig, AlgoOps};
use bingle_core::api::bingle_api::BingleError;
use bingle_core::blockchain::algo_bingle::AlgoBingle;
use bingle_local::api::notify::{
    AlertPoster, AlertRequest, AlertRunner, RecipientLookup, alert_status_accepted,
    build_alert_request, now_secs,
};
use bingle_local::api::{BingleApiLocalImpl, BingleLocalApi, LocalApiConfig};

// Committed cross-impl parity vector's `alert` case (source of truth:
// bingle_notify/test/fixtures/verify-vector.json). Ed25519 is deterministic, so a correct signer
// reproduces this signature byte-for-byte — exactly what the gateway's algosdk.verifyBytes accepts.
const TEST_MNEMONIC: &str = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";
const OWN_HANDLE: &str = "alice";
const RECIPIENT: &str = "bob";
const ALERT_ISS: &str = "JH2CPATVR25EJ4B2CQD7P5436MHXJOU2MZGIWPFPAB3JBNVX3CGQDLDENU";
const ALERT_AUDIENCE: &str = "ERZEFYRWRF7VRTOMO3TZGU4MBSKCHKA4FE4EZD7OPDTO2UIZV4YQVF4F2U";
const CAROL_ADDRESS: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ";
const ALERT_NONCE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
const ALERT_EXP: i64 = 1893456000;
const ALERT_SIG: &str =
    "og3eBad6mwPAnTWhP7mVtZ+SSCz1uXAV+mPFCR8KCrw43d9+xotyTODpAEB5ojZw51aC7svVbVrVKsBqnz0kCQ==";

/// Test poster: records every `/alert` it is handed instead of hitting a live gateway.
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

fn address_for(handle: &str) -> String {
    match handle {
        "carol" => CAROL_ADDRESS,
        _ => ALERT_AUDIENCE,
    }
    .to_string()
}

/// Finds an address without a chain. `nobody` has no account, `offline` can't be looked up and `broken` gives an
/// invalid address.
struct FakeLookup;

impl RecipientLookup for FakeLookup {
    fn address_of(&self, bgl: &AlgoBingle, handle: &str) -> Result<Option<String>, BingleError> {
        let _ = bgl;
        match handle {
            "nobody" => Ok(None),
            "offline" => Err(BingleError::Other("unreachable".to_string())),
            "broken" => Ok(Some("not an address".to_string())),
            _ => Ok(Some(address_for(handle))),
        }
    }
}

/// Runs the nudge at once, so a test sees it.
struct InlineRunner;

impl AlertRunner for InlineRunner {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        job();
    }
}

fn test_ops() -> AlgoOps {
    AlgoOps::new_for_algorand(
        Some(TEST_MNEMONIC.to_string()),
        None,
        Some(AlgoChainConfig::default()),
    )
}

/// Build a give-up-ready API: the test keypair imported, the local handle seeded (no network), a
/// recording poster injected, and the nudge gated on with a gateway URL.
fn giveup_api(
    gateway_url: Option<&str>,
    notify_on_giveup: bool,
) -> (BingleApiLocalImpl, Arc<RecordingPoster>) {
    let config = LocalApiConfig {
        notify_on_giveup,
        notify_gateway_url: gateway_url.map(|s| s.to_string()),
        ..LocalApiConfig::default()
    };
    let mut api = BingleApiLocalImpl::new(config);
    let poster = Arc::new(RecordingPoster::default());
    api.set_alert_poster(poster.clone());
    api.import_keypair(TEST_MNEMONIC.to_string())
        .expect("import test keypair");
    api.set_alert_seams_for_tests(Arc::new(FakeLookup), Arc::new(InlineRunner));
    // Seed the local handle messages are sent as (import clears it).
    api.seed_own_handle_for_tests(OWN_HANDLE.to_string());
    (api, poster)
}

/// `LocalApiConfig::default()` keeps the feature on but sends nothing until a URL is set.
#[test]
fn default_config_gates_on_but_has_no_url() {
    let config = LocalApiConfig::default();
    assert!(config.notify_on_giveup, "feature defaults on (#11)");
    assert!(
        config.notify_gateway_url.is_none(),
        "gateway URL defaults to None so a defaulted config makes no call"
    );
}

/// `with_notify` is the shared mapping used by the JSI and webserver callers (#17): the gateway URL
/// passes through and `notify_on_giveup` defaults to `true` when the caller leaves it unset.
#[test]
fn with_notify_maps_gateway_url_and_defaults_flag_on() {
    let default_algo = algo_ops::AlgoChainConfig::default();

    // Caller supplies a URL and leaves the flag unset ⇒ URL reaches the config, flag defaults on.
    let cfg = LocalApiConfig::with_notify(
        default_algo.clone(),
        111,
        222,
        None,
        Some("https://gw.example".to_string()),
    );
    assert_eq!(cfg.app_id, 111);
    assert_eq!(cfg.asset_id, 222);
    assert_eq!(
        cfg.notify_gateway_url.as_deref(),
        Some("https://gw.example")
    );
    assert!(cfg.notify_on_giveup, "unset flag defaults on");

    // Caller can disable the nudge even with a URL configured.
    let disabled = LocalApiConfig::with_notify(
        default_algo.clone(),
        0,
        0,
        Some(false),
        Some("https://gw.example".to_string()),
    );
    assert!(
        !disabled.notify_on_giveup,
        "explicit false disables the nudge"
    );

    // No URL ⇒ dormant regardless of the flag.
    let dormant = LocalApiConfig::with_notify(default_algo, 0, 0, Some(true), None);
    assert!(dormant.notify_gateway_url.is_none());
}

/// The signed content-free alert envelope is byte-for-byte identical to the committed cross-impl
/// vector's alert case (`bodyHash = sha256("")`).
#[test]
#[cfg(not(target_os = "ios"))]
fn alert_envelope_matches_cross_impl_vector() {
    let req = build_alert_request(&test_ops(), ALERT_AUDIENCE, ALERT_NONCE, ALERT_EXP)
        .expect("alert envelope should sign");
    assert_eq!(req.sig, ALERT_SIG, "alert signature must match the vector");
    // Content-free: the request carries only the envelope, no sender/preview/ciphertext.
    assert_eq!(req.iss, ALERT_ISS);
    assert_eq!(req.audience, ALERT_AUDIENCE);
    assert_eq!(req.nonce, ALERT_NONCE);
    assert_eq!(req.exp, ALERT_EXP);
}

/// A serialized alert body carries exactly the envelope fields — no content.
#[test]
#[cfg(not(target_os = "ios"))]
fn alert_request_serializes_content_free() {
    let req =
        build_alert_request(&test_ops(), ALERT_AUDIENCE, ALERT_NONCE, ALERT_EXP).expect("sign");
    let value: serde_json::Value = serde_json::to_value(&req).expect("serialize");
    let obj = value.as_object().expect("object");
    let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(obj["v"], 2);
    assert_eq!(keys, vec!["audience", "exp", "iss", "nonce", "sig", "v"]);
}

/// With the flag off, give-up sends no `/alert` even when a URL is configured.
#[test]
#[cfg(not(target_os = "ios"))]
fn giveup_with_flag_off_sends_nothing() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), false);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        42,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(
        &api.id_of_timestamp_for_tests(42),
        1.0,
        Some("permanent".into()),
        None,
    )
    .expect("update");
    assert!(poster.calls().is_empty(), "flag off must send no alert");
}

/// With no gateway URL, give-up sends no `/alert` even though the flag defaults on.
#[test]
#[cfg(not(target_os = "ios"))]
fn giveup_with_no_url_sends_nothing() {
    let (mut api, poster) = giveup_api(None, true);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        42,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(
        &api.id_of_timestamp_for_tests(42),
        1.0,
        Some("permanent".into()),
        None,
    )
    .expect("update");
    assert!(poster.calls().is_empty(), "no URL must send no alert");
}

/// The nudge fires on the first unreachable/failed report — waking the offline recipient while the
/// message is still retrying — and then never again for that message: not on later retries, not on a
/// subsequent give-up. It posts a valid signed envelope to `{url}/alert` for the recipient.
#[test]
#[cfg(not(target_os = "ios"))]
fn nudge_fires_once_on_first_unreachable_not_per_retry() {
    let (mut api, poster) = giveup_api(Some("https://gw.example/"), true);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        7,
        "hi".into(),
        None,
    )
    .expect("add message");

    // First unreachable report (transient, still retrying, progress < 1.0) fires exactly one nudge —
    // this is the case give-up-only nudging never reached, since an unreachable message retries
    // forever and never gives up.
    api.update_message_status(
        &api.id_of_timestamp_for_tests(7),
        0.0,
        Some("Recipient unreachable — will keep retrying".into()),
        None,
    )
    .expect("first transient update");
    let calls = poster.calls();
    assert_eq!(
        calls.len(),
        1,
        "the first unreachable report fires one alert"
    );
    let (url, req) = &calls[0];
    assert_eq!(url, "https://gw.example/");
    assert_eq!(req.iss, ALERT_ISS);
    assert_eq!(req.audience, ALERT_AUDIENCE);

    // A later retry of the same message must not re-nudge.
    api.update_message_status(
        &api.id_of_timestamp_for_tests(7),
        0.0,
        Some("Recipient unreachable — will keep retrying".into()),
        None,
    )
    .expect("second transient update");
    assert_eq!(
        poster.calls().len(),
        1,
        "a later retry of the same message must not re-nudge"
    );

    // A subsequent give-up must not re-nudge either — the message was already nudged once.
    api.update_message_status(
        &api.id_of_timestamp_for_tests(7),
        1.0,
        Some("permanent".into()),
        None,
    )
    .expect("terminal update");
    assert_eq!(
        poster.calls().len(),
        1,
        "give-up after an unreachable nudge must not re-nudge"
    );

    // The posted signature is a valid alert envelope for the recorded nonce/exp.
    let expected = build_alert_request(
        &api.get_algo_ops().expect("ops"),
        ALERT_AUDIENCE,
        &req.nonce,
        req.exp,
    )
    .expect("re-sign")
    .sig;
    assert_eq!(
        req.sig, expected,
        "posted signature must be a valid alert envelope"
    );
}

/// The notify gate applies to the unreachable path too: with the flag off, an unreachable retry
/// sends no `/alert` even though a URL is configured.
#[test]
#[cfg(not(target_os = "ios"))]
fn unreachable_with_flag_off_sends_nothing() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), false);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        11,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(
        &api.id_of_timestamp_for_tests(11),
        0.0,
        Some("Recipient unreachable — will keep retrying".into()),
        None,
    )
    .expect("transient update");
    assert!(
        poster.calls().is_empty(),
        "flag off must send no alert on an unreachable retry"
    );
}

/// Give-up fires one alert per recipient of the message.
#[test]
#[cfg(not(target_os = "ios"))]
fn giveup_fires_once_per_recipient() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    api.add_message(
        OWN_HANDLE.into(),
        vec!["bob".into(), "carol".into()],
        9,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(
        &api.id_of_timestamp_for_tests(9),
        1.0,
        Some("permanent".into()),
        None,
    )
    .expect("terminal update");
    let audiences: Vec<String> = poster
        .calls()
        .into_iter()
        .map(|(_, r)| r.audience)
        .collect();
    assert_eq!(audiences.len(), 2);
    assert!(audiences.contains(&ALERT_AUDIENCE.to_string()));
    assert!(audiences.contains(&CAROL_ADDRESS.to_string()));
}

/// A successful send (progress 1.0, no failure_reason) is not a give-up and fires no nudge.
#[test]
#[cfg(not(target_os = "ios"))]
fn successful_send_does_not_nudge() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        3,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(&api.id_of_timestamp_for_tests(3), 1.0, None, None)
        .expect("update");
    assert!(
        poster.calls().is_empty(),
        "a delivered message must not nudge"
    );
}

/// The nudge is best-effort: it never fails, blocks, or retries delivery. Even when the poster is
/// exercised, `update_message_status` returns Ok and the message's terminal-failure state is
/// unchanged by the nudge.
#[test]
#[cfg(not(target_os = "ios"))]
fn giveup_nudge_does_not_affect_delivery_outcome() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    api.add_message(
        OWN_HANDLE.into(),
        vec![RECIPIENT.into()],
        5,
        "hi".into(),
        None,
    )
    .expect("add message");
    let result = api.update_message_status(
        &api.id_of_timestamp_for_tests(5),
        1.0,
        Some("permanent".into()),
        None,
    );
    assert!(result.is_ok(), "the nudge must never fail delivery");
    assert_eq!(poster.calls().len(), 1, "the nudge was exercised");

    // Delivery outcome is untouched by the nudge: still terminally failed with its reason.
    let msg = api
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.timestamp == 5)
        .expect("message present");
    assert_eq!(msg.progress, Some(1.0));
    assert_eq!(msg.failure_reason.as_deref(), Some("permanent"));
}

/// Best-effort status handling: 2xx and the coalescing 429 are accepted; other statuses (and, by
/// the same contract, transport errors) are ignored — logged, never retried.
#[test]
fn alert_status_classification() {
    assert!(alert_status_accepted(200));
    assert!(alert_status_accepted(202));
    assert!(alert_status_accepted(429));
    assert!(!alert_status_accepted(400));
    assert!(!alert_status_accepted(500));
    assert!(!alert_status_accepted(0));
}

/// Give up on a message to `recipients`.
#[cfg(not(target_os = "ios"))]
fn give_up_on(api: &mut BingleApiLocalImpl, recipients: &[&str]) {
    api.add_message(
        OWN_HANDLE.into(),
        recipients.iter().map(|r| r.to_string()).collect(),
        21,
        "hi".into(),
        None,
    )
    .expect("add message");
    api.update_message_status(
        &api.id_of_timestamp_for_tests(21),
        1.0,
        Some("permanent".into()),
        None,
    )
    .expect("update");
}

/// A recipient that has no account, can't be looked up or has a bad address is skipped (#590). The
/// others are still alerted, and delivery isn't affected.
#[test]
#[cfg(not(target_os = "ios"))]
fn a_failed_lookup_skips_only_that_recipient() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    give_up_on(
        &mut api,
        &["nobody", "carol", "offline", "broken", RECIPIENT],
    );
    let audiences: Vec<String> = poster
        .calls()
        .into_iter()
        .map(|(_, r)| r.audience)
        .collect();
    assert_eq!(audiences, vec![CAROL_ADDRESS, ALERT_AUDIENCE]);
}

/// No handle reaches the gateway (#590).
#[test]
#[cfg(not(target_os = "ios"))]
fn the_alert_names_no_handle() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    give_up_on(&mut api, &[RECIPIENT]);
    let calls = poster.calls();
    assert_eq!(calls.len(), 1);
    let body = serde_json::to_string(&calls[0].1).expect("serialize");
    assert!(!body.contains(OWN_HANDLE), "{body}");
    assert!(!body.contains(RECIPIENT), "{body}");
}

/// The alert needs the keypair only, not the local handle (#590).
#[test]
#[cfg(not(target_os = "ios"))]
fn an_alert_needs_no_local_handle() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    // Importing clears the memoized handle.
    api.import_keypair(TEST_MNEMONIC.to_string())
        .expect("import again");
    assert_eq!(api.own_handle(), None);
    give_up_on(&mut api, &[RECIPIENT]);
    assert_eq!(poster.calls().len(), 1);
}

/// Keeps the job instead of running it.
#[derive(Default)]
struct HeldRunner(Mutex<Vec<Box<dyn FnOnce() + Send>>>);

impl AlertRunner for HeldRunner {
    fn run(&self, job: Box<dyn FnOnce() + Send>) {
        self.0.lock().expect("jobs lock").push(job);
    }
}

/// Records when it was asked, and takes a while to answer.
struct SlowLookup(Mutex<Option<i64>>);

impl RecipientLookup for SlowLookup {
    fn address_of(&self, bgl: &AlgoBingle, handle: &str) -> Result<Option<String>, BingleError> {
        let _ = bgl;
        std::thread::sleep(std::time::Duration::from_millis(1100));
        *self.0.lock().expect("time lock") = Some(now_secs());
        Ok(Some(address_for(handle)))
    }
}

/// The lookup isn't on the delivery path, and the expiry counts from after it (#590).
#[test]
#[cfg(not(target_os = "ios"))]
fn the_lookup_runs_off_the_delivery_path_and_before_signing() {
    let (mut api, poster) = giveup_api(Some("https://gw.example"), true);
    let lookup = Arc::new(SlowLookup(Mutex::new(None)));
    let runner = Arc::new(HeldRunner::default());
    api.set_alert_seams_for_tests(lookup.clone(), runner.clone());

    give_up_on(&mut api, &[RECIPIENT]);
    assert!(
        lookup.0.lock().expect("time lock").is_none(),
        "nothing is looked up while the message's status is updated"
    );
    let jobs: Vec<_> = runner.0.lock().expect("jobs lock").drain(..).collect();
    assert_eq!(jobs.len(), 1);
    for job in jobs {
        job();
    }

    let looked_up = lookup.0.lock().expect("time lock").expect("the lookup ran");
    let calls = poster.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].1.exp >= looked_up + 45,
        "exp {} must count from the lookup at {looked_up}",
        calls[0].1.exp
    );
}

/// The default runner doesn't make the caller wait.
#[test]
fn the_default_runner_runs_the_job_on_another_thread() {
    let (done, finished) = std::sync::mpsc::channel();
    let caller = std::thread::current().id();
    bingle_local::api::notify::ThreadRunner.run(Box::new(move || {
        done.send(std::thread::current().id()).expect("send");
    }));
    let ran_on = finished
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the job runs");
    assert_ne!(ran_on, caller);
}

/// An alert is only built for an address.
#[test]
#[cfg(not(target_os = "ios"))]
fn an_alert_for_something_else_is_refused() {
    for audience in [
        "",
        "bob",
        "JH2CPATVR25EJ4B2CQD7P5436MHXJOU2MZGIWPFPAB3JBNVX3CGQDLDENA",
    ] {
        assert!(
            build_alert_request(&test_ops(), audience, ALERT_NONCE, ALERT_EXP).is_err(),
            "{audience:?}"
        );
    }
}
