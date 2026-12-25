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
    SendOutcome, SendReport,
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
    fn sent_session(
        &self,
        _recipient: &str,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        None
    }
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

/// Delivery that reports its steps as the core send path does when the recipient isn't found:
/// progress steps, then 100 as the lookup ends in failure ("DDB lookup failed"), then the error.
struct HundredThenOffline;

impl MessageDelivery for HundredThenOffline {
    fn sent_session(
        &self,
        _recipient: &str,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        None
    }
    fn deliver(
        &self,
        _recipient: &str,
        _message: JsonValue,
        progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        if let Some(progress) = progress {
            for percent in [10u8, 30, 60] {
                progress(percent, "sending".to_string());
            }
            progress(100, "DDB lookup failed: recipient not found".to_string());
        }
        Err(BingleError::Send {
            kind: SendFailureKind::RecipientNotAdvertised,
            detail: "recipient not found in DDB".to_string(),
        })
    }
}

/// An [`OutboundStore`] over a [`LocalOutboundStore`] that records every status update it passes on.
struct RecordingStore {
    inner: LocalOutboundStore,
    updates: Mutex<Vec<(f32, Option<String>)>>,
}

impl OutboundStore for RecordingStore {
    fn pending_messages(&self) -> Result<Vec<Message>, BingleError> {
        self.inner.pending_messages()
    }
    fn update_message_status(
        &self,
        id: &str,
        progress: f32,
        failure_reason: Option<String>,
        failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError> {
        self.updates
            .lock()
            .expect("updates")
            .push((progress, failure_reason.clone()));
        self.inner
            .update_message_status(id, progress, failure_reason, failure_kind)
    }
    fn store_and_forward_send(&self) -> bool {
        self.inner.store_and_forward_send()
    }
    fn is_handed_off(&self, id: &str) -> bool {
        self.inner.is_handed_off(id)
    }
    fn display_failure_reason(&self, id: &str) -> Option<String> {
        self.inner.display_failure_reason(id)
    }
    fn record_sent_session(
        &self,
        id: &str,
        session: bingle_core::api::bingle_api::SessionSecurity,
    ) -> Result<(), BingleError> {
        self.inner.record_sent_session(id, session)
    }
}

/// Captures what is logged at info and above while its subscriber is the default.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogCapture {
    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
        let writer = self.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish()
    }

    /// The captured lines that contain every one of `parts`.
    fn lines_with(&self, parts: &[&str]) -> usize {
        let bytes = self.0.lock().expect("log buffer").clone();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| parts.iter().all(|part| line.contains(part)))
            .count()
    }
}

/// Start a sender over `store` with `delivery`, logging to `logs`, with a receiver of its reports.
fn start_sender(
    store: &LocalOutboundStore,
    delivery: Arc<dyn MessageDelivery>,
    logs: &LogCapture,
) -> (PendingSender, mpsc::Receiver<SendReport>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let ready = Arc::new(AtomicBool::new(true));
    // The sender's threads log to the subscriber in effect where it is started.
    let sender = tracing::subscriber::with_default(logs.subscriber(), || {
        PendingSender::start(
            Arc::new(store.clone()),
            delivery,
            PendingSenderOptions {
                tick: Duration::from_millis(20),
                ..PendingSenderOptions::new()
            },
            Arc::new(move || ready.load(std::sync::atomic::Ordering::SeqCst)),
            Arc::new(move |report| {
                let _ = tx.lock().expect("report tx").send(report);
            }),
        )
    });
    (sender, rx)
}

#[test]
fn a_failed_send_with_progress_steps_saves_once() {
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-sender");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));
    let logs = LogCapture::default();
    let (sender, rx) = start_sender(&store, Arc::new(ProgressThenOffline), &logs);
    sender.wake();

    let report = rx.recv_timeout(Duration::from_secs(5)).expect("report");
    sender.stop();
    assert_eq!(report.id, id);
    assert!(matches!(report.outcome, SendOutcome::Retrying(_)));
    assert_eq!(store.state_saves(), 1);
    let path = path.to_string_lossy();
    assert_eq!(logs.lines_with(&["Saving state to", &path]), 1);
    assert_eq!(logs.lines_with(&["bob is unreachable"]), 1);
}

#[test]
fn five_retries_failing_for_the_same_reason_log_one_save() {
    // The sender waits a fixed 10 s (`RETRY_BACKOFF`) before retrying a message, which its options
    // can't shorten, so the retries of one message are the store calls the sender makes for each.
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-log");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));
    let logs = LogCapture::default();
    tracing::subscriber::with_default(logs.subscriber(), || {
        for _ in 0..5 {
            failing_attempt(&store, &id);
        }
    });
    let path = path.to_string_lossy();
    assert_eq!(logs.lines_with(&["Saving state to", &path]), 1);
}

#[test]
fn five_failed_sends_to_one_recipient_log_unreachable_once_at_info() {
    // Five messages to the same offline recipient, each sent once through the sender: the
    // recipient goes unreachable once, so "is unreachable" is logged at info once (issue #677).
    let (local, _) = store_with_pending_message();
    for n in 1..5 {
        local
            .add_message_shared(
                "alice".to_string(),
                vec!["bob".to_string()],
                1_700_000_000_000 + n,
                format!("hi {n}"),
                None,
            )
            .expect("add");
        local
            .update_message_status_shared(
                &local.id_of_timestamp_for_tests(1_700_000_000_000 + n),
                0.0,
                None,
                None,
            )
            .expect("pending");
    }
    let path = state_file("pending-saves-unreachable");
    let store = LocalOutboundStore::new(local.clone(), Some(path.clone()));
    let logs = LogCapture::default();
    let (sender, rx) = start_sender(&store, Arc::new(ProgressThenOffline), &logs);
    sender.wake();

    for _ in 0..5 {
        let report = rx.recv_timeout(Duration::from_secs(5)).expect("report");
        assert!(matches!(report.outcome, SendOutcome::Retrying(_)));
    }
    sender.stop();
    assert_eq!(logs.lines_with(&["bob is unreachable", " INFO "]), 1);
    assert_eq!(
        logs.lines_with(&["bob is unreachable"]),
        1,
        "repeats are debug"
    );
    // One save for each message's first failure.
    let path = path.to_string_lossy();
    assert_eq!(logs.lines_with(&["Saving state to", &path]), 5);
}

#[test]
fn a_step_reporting_100_on_failure_is_not_a_delivery_and_retries_save_once() {
    // The 0.4.3 device run (d9): the core send path reports 100 when the recipient's lookup fails,
    // which was recorded as delivered and saved, then the failure was saved, on every retry.
    let (local, id) = store_with_pending_message();
    let path = state_file("pending-saves-hundred");
    let store = Arc::new(RecordingStore {
        inner: LocalOutboundStore::new(local.clone(), Some(path.clone())),
        updates: Mutex::new(Vec::new()),
    });
    let logs = LogCapture::default();

    // Each attempt runs through a fresh sender: a running sender waits a fixed 10 s before it
    // retries a message, and a new one sends it at once.
    for attempt in 0..3 {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sender = tracing::subscriber::with_default(logs.subscriber(), || {
            PendingSender::start(
                store.clone(),
                Arc::new(HundredThenOffline),
                PendingSenderOptions {
                    tick: Duration::from_millis(20),
                    ..PendingSenderOptions::new()
                },
                Arc::new(|| true),
                Arc::new(move |report| {
                    let _ = tx.lock().expect("report tx").send(report);
                }),
            )
        });
        sender.wake();
        let report = rx.recv_timeout(Duration::from_secs(5)).expect("report");
        sender.stop();
        assert_eq!(report.id, id);
        assert!(
            matches!(report.outcome, SendOutcome::Retrying(_)),
            "attempt {attempt}: {:?}",
            report.outcome
        );
    }

    let updates = store.updates.lock().expect("updates").clone();
    assert!(
        updates
            .iter()
            .all(|(progress, reason)| *progress < 1.0 || reason.is_some()),
        "no update reads as a delivery: {updates:?}"
    );
    assert_eq!(store.inner.state_saves(), 1, "only the first failure saves");
    let path_text = path.to_string_lossy();
    assert_eq!(logs.lines_with(&["Saving state to", &path_text]), 1);
    let saved = saved_message(&path, &id);
    assert_eq!(saved.progress, Some(0.0));
    assert!(saved.failure_reason.is_some());
}
