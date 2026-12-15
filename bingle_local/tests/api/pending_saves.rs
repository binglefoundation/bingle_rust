//! Tests for when the pending-message sender's store saves the state file (issue #677):
//! bingle_local::api::pending_sender::LocalOutboundStore. Send progress stays in memory; the file is
//! saved only when a message's outcome changes.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use bingle_core::api::bingle_api::{BingleError, ProgressCallback, SendFailureKind};
use bingle_local::api::pending_sender::{
    LocalOutboundStore, MessageDelivery, OutboundStore, PendingSender, PendingSenderOptions,
    SendOutcome,
};
use bingle_local::api::{BingleApiLocalImpl, BingleLocalApi, LocalApiConfig, Message};
use bingle_test::temp_file_helpers::project_tmp_file_path;
use serde_json::Value as JsonValue;

const OFFLINE: &str = "peer unreachable: offline";

/// A local store with `alice` as the sender and one pending message to `bob`; returns the store and
/// the message's id.
fn store_with_pending_message() -> (BingleApiLocalImpl, String) {
    let mut local = BingleApiLocalImpl::new(LocalApiConfig::default());
    local.generate_keypair().expect("keypair");
    local.seed_own_handle_for_tests("alice".to_string());
    local
        .add_message_shared(
            "alice".to_string(),
            vec!["bob".to_string()],
            1_700_000_000_000,
            "hi".to_string(),
            None,
        )
        .expect("add");
    let id = local.id_of_timestamp_for_tests(1_700_000_000_000);
    local
        .update_message_status_shared(&id, 0.0, None, None)
        .expect("pending");
    (local, id)
}

fn state_file(name: &str) -> PathBuf {
    project_tmp_file_path(name, ".json")
}

fn message(local: &BingleApiLocalImpl, id: &str) -> Message {
    local
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.id == id)
        .expect("message")
}

/// The message as the state file at `path` holds it.
fn saved_message(path: &Path, id: &str) -> Message {
    let mut loaded = BingleApiLocalImpl::new(LocalApiConfig::default());
    loaded
        .load(path.to_str().expect("utf-8 path"))
        .expect("load");
    message(&loaded, id)
}

/// The progress steps a send reports, then a failure for the same reason as every other attempt.
fn failing_attempt(store: &LocalOutboundStore, id: &str) {
    for step in [0.0, 0.1, 0.4, 0.8] {
        store
            .update_message_status(id, step, None, None)
            .expect("progress");
    }
    store
        .update_message_status(
            id,
            0.0,
            Some(OFFLINE.to_string()),
            Some(SendFailureKind::PeerUnreachable),
        )
        .expect("failure");
}

#[test]
fn retries_failing_for_the_same_reason_save_once() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-same-reason");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));

    failing_attempt(&store, &id);
    assert_eq!(store.state_saves(), 1, "the first failure is saved");
    for _ in 0..4 {
        failing_attempt(&store, &id);
    }
    assert_eq!(
        store.state_saves(),
        1,
        "the same failure again is not saved"
    );

    let saved = saved_message(&path, &id);
    assert_eq!(saved.failure_reason.as_deref(), Some(OFFLINE));
    assert_eq!(saved.progress, Some(0.0));
}

#[test]
fn delivery_after_failures_saves_once_more_with_progress_one() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-delivered");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));

    for _ in 0..5 {
        failing_attempt(&store, &id);
    }
    for step in [0.1, 0.4, 0.8] {
        store
            .update_message_status(&id, step, None, None)
            .expect("progress");
    }
    store
        .update_message_status(&id, 1.0, None, None)
        .expect("delivered");
    assert_eq!(store.state_saves(), 2);

    let saved = saved_message(&path, &id);
    assert_eq!(saved.progress, Some(1.0));
    assert_eq!(saved.failure_reason, None);

    // Recording the delivery again changes nothing in the file, so it is not saved again.
    store
        .update_message_status(&id, 1.0, None, None)
        .expect("delivered again");
    assert_eq!(store.state_saves(), 2);
}

#[test]
fn intermediate_progress_is_readable_between_saves() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-progress");
    let store = LocalOutboundStore::new(local.clone(), Some(path));

    for step in [0.1, 0.4, 0.8] {
        store
            .update_message_status(&id, step, None, None)
            .expect("progress");
        assert_eq!(message(&local, &id).progress, Some(step));
        assert_eq!(store.state_saves(), 0);
    }
    failing_attempt(&store, &id);
    store
        .update_message_status(&id, 0.4, None, None)
        .expect("progress after a failure");
    assert_eq!(message(&local, &id).progress, Some(0.4));
    assert_eq!(store.state_saves(), 1);
}

#[test]
fn a_new_failure_reason_is_saved() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-new-reason");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));

    failing_attempt(&store, &id);
    store
        .update_message_status(
            &id,
            0.0,
            Some("not ready: no relay".to_string()),
            Some(SendFailureKind::NotReady),
        )
        .expect("new failure");
    assert_eq!(store.state_saves(), 2);
    assert_eq!(
        saved_message(&path, &id).failure_reason.as_deref(),
        Some("not ready: no relay")
    );
}

#[test]
fn a_store_with_no_state_file_never_saves() {
    let (local, id) = store_with_pending_message();
    let store = LocalOutboundStore::new(local, None);
    failing_attempt(&store, &id);
    store
        .update_message_status(&id, 1.0, None, None)
        .expect("delivered");
    assert_eq!(store.state_saves(), 0);
}

/// Delivery that reports progress steps through the send path's callback, then fails as offline.
struct ProgressThenOffline;

impl MessageDelivery for ProgressThenOffline {
    fn deliver(
        &self,
        _recipient: &str,
        _message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        if let Some(progress) = progress {
            for percent in [10u8, 30, 60, 90] {
                progress(percent, "sending".to_string());
            }
        }
        Err(BingleError::Send {
            kind: SendFailureKind::PeerUnreachable,
            detail: "offline".to_string(),
        })
    }
}

#[test]
fn a_failed_send_with_progress_steps_saves_once() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-sender");
    let store = LocalOutboundStore::new(local.clone(), Some(path));
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let ready = Arc::new(AtomicBool::new(true));
    let sender = PendingSender::start(
        Arc::new(store.clone()),
        Arc::new(ProgressThenOffline),
        PendingSenderOptions {
            tick: Duration::from_millis(20),
            ..PendingSenderOptions::new()
        },
        Arc::new(move || ready.load(std::sync::atomic::Ordering::SeqCst)),
        Arc::new(move |report| {
            let _ = tx.lock().expect("report tx").send(report);
        }),
    );
    sender.wake();

    let report = rx.recv_timeout(Duration::from_secs(5)).expect("report");
    sender.stop();
    assert_eq!(report.id, id);
    assert!(matches!(report.outcome, SendOutcome::Retrying(_)));
    assert_eq!(store.state_saves(), 1);
}
