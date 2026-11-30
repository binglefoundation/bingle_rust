// The upsert handler applies the backend's date rules: only a stored record is rippled, and a
// direct upsert the backend refuses is answered with the reason (issue #434).

use crate::util::reusable_mock_api::{
    InnerBingleApi, InnerBingleApiInternal, MockApiBoth, to_weak_api_both,
};
use crate::util::test_util::init_test_logging;
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::ddb::{
    AdvertRecord, DdbBackend, InMemoryDdbBackend, InetSocketAddress, UPSERT_REJECTED_PREFIX,
    advert_date,
};
use bingle_core::messages::handlers::{DefaultPrintingHandler, FromStruct, MessageHandler};
use bingle_core::messages::router::Router;
use bingle_core::messages::types::DdbUpsertResolve;
use chrono::{DateTime, Utc};
use ed25519_dalek::SigningKey;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

struct RippleCaptureApi {
    ripple_count: Arc<AtomicU32>,
}

impl InnerBingleApi for RippleCaptureApi {}
impl InnerBingleApiInternal for RippleCaptureApi {
    fn ripple_message(
        &self,
        _message: serde_json::Value,
        _originator_id: String,
        _ddb_backend: &dyn DdbBackend,
    ) {
        self.ripple_count.fetch_add(1, Ordering::SeqCst);
    }
}

fn signed(key: &SigningKey, id: &str, port: u16, date: DateTime<Utc>) -> AdvertRecord {
    AdvertRecord::new(
        id.to_string(),
        Some(InetSocketAddress {
            host: "198.51.100.20".to_string(),
            port,
        }),
        Some(false),
        None,
        None,
        advert_date(date),
        key,
    )
}

fn upsert(record: AdvertRecord, rippled: bool) -> DdbUpsertResolve {
    DdbUpsertResolve {
        app: "ddb".to_string(),
        start_id: record.id.clone(),
        epoch: 1,
        original_signature: record.sig.clone().unwrap_or_default(),
        record,
        rippled,
        tag: Some("tag".to_string()),
        response_tag: None,
        text: None,
        data: None,
    }
}

/// The `text` of the single update response pushed for a direct upsert.
fn response_text(from: &FromStruct) -> Option<String> {
    let responses = from.take_responses();
    assert_eq!(responses.len(), 1, "one update response: {responses:?}");
    assert_eq!(
        responses[0].get("type").and_then(|v| v.as_str()),
        Some("updateResponse")
    );
    responses[0]
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

#[test]
#[cfg(not(target_os = "ios"))]
fn only_a_stored_upsert_is_rippled_and_a_refusal_says_why() {
    init_test_logging();

    let key = SigningKey::from_bytes(&[11; 32]);
    let id = algo_ops::byte_key_to_address(key.verifying_key().as_bytes()).expect("address");
    let backend = Arc::new(Mutex::new(InMemoryDdbBackend::new()));

    let ripple_count = Arc::new(AtomicU32::new(0));
    let inner_api = Arc::new(RippleCaptureApi {
        ripple_count: ripple_count.clone(),
    });
    let mock_api = MockApiBoth::new_with_both_overrides(inner_api.clone(), inner_api.clone());
    let api_weak = to_weak_api_both(mock_api);
    let api = api_weak.upgrade().expect("MockApiBoth upgrade failed");
    let router = Arc::new(Router::new(api_weak.clone()));
    router.set_am_relay(true);
    router.set_ddb_backend(Some(backend.clone()));
    let handler = DefaultPrintingHandler;
    let endpoint = NetworkEndpoint::new_direct("127.0.0.1:1234".parse().unwrap());
    let from = || FromStruct::new(format!("{id}."), endpoint.clone(), router.clone());

    let now = Utc::now();
    let newer = signed(&key, &id, 2, now);
    let older = signed(&key, &id, 1, now - chrono::Duration::seconds(60));

    // A new record: stored, answered, rippled.
    let f = from();
    handler.on_ddb_upsert_resolve(api.clone(), &f, &upsert(newer.clone(), false));
    assert_eq!(response_text(&f), None);
    assert_eq!(ripple_count.load(Ordering::SeqCst), 1);

    // The same record again: answered, not rippled again.
    let f = from();
    handler.on_ddb_upsert_resolve(api.clone(), &f, &upsert(newer.clone(), false));
    assert_eq!(response_text(&f), None);
    assert_eq!(ripple_count.load(Ordering::SeqCst), 1);

    // An older record: refused with the reason, not rippled, and the newer one is kept.
    let f = from();
    handler.on_ddb_upsert_resolve(api.clone(), &f, &upsert(older.clone(), false));
    let text = response_text(&f).expect("a refusal has text");
    assert!(
        text.starts_with(UPSERT_REJECTED_PREFIX),
        "refusal text: {text}"
    );
    assert_eq!(ripple_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.lock().unwrap().lookup(&id).map(|r| r.date),
        Some(newer.date.clone())
    );

    // The older record rippled from another relay: no answer, no ripple, not stored.
    let f = from();
    handler.on_ddb_upsert_resolve(api.clone(), &f, &upsert(older, true));
    assert!(f.take_responses().is_empty());
    assert_eq!(ripple_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.lock().unwrap().lookup(&id).map(|r| r.date),
        Some(newer.date)
    );
}
