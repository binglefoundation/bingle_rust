//! Tests for the shared background sender of pending outbound messages (issue #283):
//! bingle_local::api::pending_sender. Uses the real local store and a scripted delivery mock, so no
//! engine or network is needed.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use bingle_core::api::bingle_api::{
    BingleError, ProgressCallback, SendFailureKind, SessionSecurity,
};
use bingle_core::crypto::sealed_envelope::{SEAL_SUITE_ID, suite_name};
use bingle_local::api::Message;
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::pending_sender::{
    LocalOutboundStore, MessageDelivery, NOT_CONNECTED, NotSentReason, PendingSender,
    PendingSenderOptions, SendOutcome, SendReport, ShutdownEntry,
};
use bingle_local::api::{BingleApiLocalImpl, DeliveryRoute, LocalApiConfig, MailboxConfig};
use serde_json::Value as JsonValue;

const REPORT_TIMEOUT: Duration = Duration::from_secs(5);

/// A scripted result for one delivery. `BingleError` is not `Clone`, so results are built per call.
#[derive(Clone)]
enum Scripted {
    Delivered,
    Transient,
    Permanent,
    Panic,
    /// Block until the test sets the flag, then deliver.
    BlockUntil(Arc<AtomicBool>),
}

/// Delivery mock: per-recipient scripts (falling back to `Delivered`), with a call log.
struct MockDelivery {
    scripts: Mutex<HashMap<String, VecDeque<Scripted>>>,
    calls: Mutex<Vec<String>>,
    payloads: Mutex<Vec<JsonValue>>,
    /// The session each recipient's delivery reports (issue #295); none when absent.
    sessions: Mutex<HashMap<String, SessionSecurity>>,
}

impl MockDelivery {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
            payloads: Mutex::new(Vec::new()),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    fn session(&self, recipient: &str, session: SessionSecurity) {
        self.sessions
            .lock()
            .expect("sessions")
            .insert(recipient.to_string(), session);
    }

    fn script(&self, recipient: &str, results: Vec<Scripted>) {
        self.scripts
            .lock()
            .expect("scripts")
            .insert(recipient.to_string(), results.into());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn payloads(&self) -> Vec<JsonValue> {
        self.payloads.lock().expect("payloads").clone()
    }
}

impl MessageDelivery for MockDelivery {
    fn deliver(
        &self,
        recipient: &str,
        message: JsonValue,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.calls
            .lock()
            .expect("calls")
            .push(recipient.to_string());
        self.payloads.lock().expect("payloads").push(message);
        let next = self
            .scripts
            .lock()
            .expect("scripts")
            .get_mut(recipient)
            .and_then(|q| q.pop_front())
            .unwrap_or(Scripted::Delivered);
        match next {
            Scripted::Delivered => Ok(true),
            Scripted::Transient => Err(BingleError::Send {
                kind: SendFailureKind::PeerUnreachable,
                detail: "offline".to_string(),
            }),
            Scripted::Permanent => Err(BingleError::Send {
                kind: SendFailureKind::HandleNotFound,
                detail: "no such handle".to_string(),
            }),
            Scripted::Panic => panic!("scripted panic in delivery"),
            Scripted::BlockUntil(flag) => {
                while !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(true)
            }
        }
    }

    fn sent_session(&self, recipient: &str) -> Option<SessionSecurity> {
        self.sessions
            .lock()
            .expect("sessions")
            .get(recipient)
            .cloned()
    }
}

/// A local store with `alice` as the sender.
fn local_store(config: LocalApiConfig) -> BingleApiLocalImpl {
    let mut local = BingleApiLocalImpl::new(config);
    local.generate_keypair().expect("keypair");
    local.seed_own_handle_for_tests("alice".to_string());
    local
}

/// Persist a pending outbound message and return its timestamp.
fn queue(local: &BingleApiLocalImpl, timestamp: i64, recipients: &[&str], text: &str) -> i64 {
    local
        .add_message_shared(
            "alice".to_string(),
            recipients.iter().map(|r| r.to_string()).collect(),
            timestamp,
            text.to_string(),
            None,
        )
        .expect("add");
    local
        .update_message_status_shared(&local.id_of_timestamp_for_tests(timestamp), 0.0, None, None)
        .expect("pending");
    timestamp
}

fn progress_of(local: &BingleApiLocalImpl, timestamp: i64) -> Option<f32> {
    local
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.timestamp == timestamp)
        .and_then(|m| m.progress)
}

fn route_of(local: &BingleApiLocalImpl, timestamp: i64) -> Option<DeliveryRoute> {
    local
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.timestamp == timestamp)
        .and_then(|m| m.delivery_route)
}

fn fast_options() -> PendingSenderOptions {
    PendingSenderOptions {
        tick: Duration::from_millis(20),
        ..PendingSenderOptions::new()
    }
}

/// Start a sender over `local`, returning it with a receiver of its reports.
fn start(
    local: &BingleApiLocalImpl,
    delivery: Arc<MockDelivery>,
    options: PendingSenderOptions,
    ready: Arc<AtomicBool>,
) -> (PendingSender, mpsc::Receiver<SendReport>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let sender = PendingSender::start(
        Arc::new(LocalOutboundStore::new(local.clone(), None)),
        delivery,
        options,
        Arc::new(move || ready.load(Ordering::SeqCst)),
        Arc::new(move |report| {
            let _ = tx.lock().expect("report tx").send(report);
        }),
    );
    (sender, rx)
}

fn ready() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(true))
}

#[test]
fn delivers_a_pending_message_when_woken() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let (sender, rx) = start(&local, MockDelivery::new(), fast_options(), ready());
    sender.wake();

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(report.id, local.id_of_timestamp_for_tests(ts));
    assert_eq!(report.outcome, SendOutcome::Delivered);
    assert_eq!(report.recipients, vec!["bob".to_string()]);
    assert!(!report.previously_failed);
    assert_eq!(progress_of(&local, ts), Some(1.0));
    assert_eq!(route_of(&local, ts), Some(DeliveryRoute::Direct));
    assert!(local.get_pending_messages().expect("pending").is_empty());
}

#[test]
fn the_queued_timestamp_is_sent_as_the_sent_time() {
    // The engine signs over this sent_time (issue #94), so it must be the queued timestamp that a
    // Mailbox fallback also seals.
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1_700_000_000_123, &["bob"], "hi");
    let delivery = MockDelivery::new();
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), ready());
    sender.wake();

    rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    let payloads = delivery.payloads();
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["text"], "hi");
    assert_eq!(payloads[0]["sent_time"], ts);
}

#[test]
fn transient_failure_stays_pending_and_backs_off() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery.clone(), fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(
        matches!(report.outcome, SendOutcome::Retrying(_)),
        "{report:?}"
    );
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
    assert!(progress_of(&local, ts).unwrap_or(1.0) < 1.0);

    // Backed off: not re-attempted within the next many ticks.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(delivery.calls().len(), 1);
}

#[test]
fn permanent_failure_is_terminal() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Permanent]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(
        matches!(report.outcome, SendOutcome::Failed(_)),
        "{report:?}"
    );
    assert_eq!(progress_of(&local, ts), Some(1.0));
    assert_eq!(route_of(&local, ts), None, "a failed send has no route");
    assert!(local.get_pending_messages().expect("pending").is_empty());
}

#[test]
fn retries_disabled_makes_a_transient_failure_terminal() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let options = PendingSenderOptions {
        retries_enabled: false,
        ..fast_options()
    };
    let (_sender, rx) = start(&local, delivery, options, ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(
        matches!(report.outcome, SendOutcome::Failed(_)),
        "{report:?}"
    );
    assert!(local.get_pending_messages().expect("pending").is_empty());
}

#[test]
fn a_permanent_failure_moves_on_to_the_next_recipient() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob", "carol"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Permanent]);
    let (_sender, rx) = start(&local, delivery.clone(), fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(
        delivery.calls(),
        vec!["bob".to_string(), "carol".to_string()]
    );
    assert!(
        matches!(report.outcome, SendOutcome::Failed(_)),
        "{report:?}"
    );
}

#[test]
fn a_transient_failure_stops_the_remaining_recipients() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob", "carol"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery.clone(), fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(delivery.calls(), vec!["bob".to_string()]);
    assert!(
        matches!(report.outcome, SendOutcome::Retrying(_)),
        "{report:?}"
    );
}

#[test]
fn nothing_is_sent_until_ready() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    let is_ready = Arc::new(AtomicBool::new(false));
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), is_ready.clone());
    sender.wake();

    // Reported as queued (issue #400), but nothing is attempted.
    let queued = rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    assert!(
        matches!(queued.outcome, SendOutcome::Queued(_)),
        "{queued:?}"
    );
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(delivery.calls().is_empty());

    is_ready.store(true, Ordering::SeqCst);
    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report once ready");
    assert_eq!(report.outcome, SendOutcome::Delivered);
}

#[test]
fn wake_attempts_a_new_message_before_the_next_tick() {
    let local = local_store(LocalApiConfig::default());
    let options = PendingSenderOptions {
        tick: Duration::from_secs(30),
        ..PendingSenderOptions::new()
    };
    let (sender, rx) = start(&local, MockDelivery::new(), options, ready());
    // Let the scheduler settle into its (long) wait, then queue and wake.
    std::thread::sleep(Duration::from_millis(50));
    queue(&local, 1, &["bob"], "hi");
    sender.wake();

    let report = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("attempted on wake, not after the 30s tick");
    assert_eq!(report.outcome, SendOutcome::Delivered);
}

#[test]
fn a_panicking_send_does_not_kill_the_worker() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "first");
    queue(&local, 2, &["carol"], "second");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Panic]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let first = rx.recv_timeout(REPORT_TIMEOUT).expect("first report");
    assert_eq!(first.id, local.id_of_timestamp_for_tests(1));
    assert!(
        matches!(first.outcome, SendOutcome::Retrying(_)),
        "{first:?}"
    );
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(second.id, local.id_of_timestamp_for_tests(2));
    assert_eq!(second.outcome, SendOutcome::Delivered);
}

#[test]
fn a_failing_recipient_does_not_starve_newer_messages() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "to an offline peer");
    queue(&local, 2, &["carol"], "to an online peer");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient, Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let first = rx.recv_timeout(REPORT_TIMEOUT).expect("first");
    assert_eq!(first.id, local.id_of_timestamp_for_tests(1));
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second");
    assert_eq!(second.id, local.id_of_timestamp_for_tests(2));
    assert_eq!(second.outcome, SendOutcome::Delivered);
}

#[test]
fn previously_failed_is_reported_on_a_later_success() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    local
        .update_message_status_shared(
            &local.id_of_timestamp_for_tests(ts),
            0.0,
            Some("Recipient unreachable".to_string()),
            Some(SendFailureKind::PeerUnreachable),
        )
        .expect("mark failed");
    let (_sender, rx) = start(&local, MockDelivery::new(), fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(report.outcome, SendOutcome::Delivered);
    assert!(report.previously_failed);
}

#[test]
fn a_handed_off_failure_is_reported_forwarded() {
    // Send gate on and the recipient already posted (test seam), so the forward completes offline.
    let local = local_store(LocalApiConfig {
        sidewinder: Some(MailboxConfig::discovered(1)),
        store_and_forward_send: true,
        ..LocalApiConfig::default()
    });
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(
        matches!(report.outcome, SendOutcome::Forwarded(_)),
        "{report:?}"
    );
    assert!(local.get_pending_messages().expect("pending").is_empty());
    assert_eq!(route_of(&local, ts), Some(DeliveryRoute::StoreAndForward));
}

#[test]
fn a_retrying_report_says_why_the_mailbox_post_failed() {
    // Issue #349: the post was refused (test seam), so the retrying line carries the reason too.
    let local = local_store(LocalApiConfig {
        sidewinder: Some(MailboxConfig::discovered(1)),
        store_and_forward_send: true,
        ..LocalApiConfig::default()
    });
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forward_refused_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    match report.outcome {
        SendOutcome::Retrying(reason) => assert!(
            reason.contains("(store-and-forward failed: ") && reason.contains("'bob'"),
            "{reason}"
        ),
        other => panic!("expected Retrying, got {other:?}"),
    }
}

#[test]
fn sends_and_status_updates_do_not_need_the_callers_lock() {
    // A client keeps its store behind its own mutex (as bingle_jsi does). Holding that lock must not
    // stop the sender from sending and recording the outcome through its own handle.
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let client_lock: Mutex<Box<dyn BingleLocalApi>> = Mutex::new(Box::new(local.clone()));
    let _held = client_lock.lock().expect("client lock");

    let (_sender, rx) = start(&local, MockDelivery::new(), fast_options(), ready());
    let report = rx
        .recv_timeout(REPORT_TIMEOUT)
        .expect("report while the lock is held");
    assert_eq!(report.outcome, SendOutcome::Delivered);
    assert_eq!(progress_of(&local, ts), Some(1.0));
}

#[test]
fn stop_does_not_wait_for_a_slow_send() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let release = Arc::new(AtomicBool::new(false));
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::BlockUntil(release.clone())]);
    let (sender, _rx) = start(&local, delivery.clone(), fast_options(), ready());

    // Wait until the send is in flight.
    for _ in 0..200 {
        if !delivery.calls().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(delivery.calls().len(), 1, "send in flight");

    let started = std::time::Instant::now();
    sender.stop();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "stop returned promptly"
    );
    release.store(true, Ordering::SeqCst);
}

// ── Recipient-offline window (issue #278) ─────────────────────────────────────────────────────

/// A local store with the store-and-forward send gate on and, optionally, a Mailbox configured.
fn gated_store(sidewinder: Option<MailboxConfig>) -> BingleApiLocalImpl {
    local_store(LocalApiConfig {
        sidewinder,
        store_and_forward_send: true,
        ..LocalApiConfig::default()
    })
}

#[test]
fn a_peer_unreachable_failure_opens_the_offline_window() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (sender, rx) = start(&local, delivery, fast_options(), ready());

    rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(sender.is_offline("bob"));
}

#[test]
fn a_permanent_failure_does_not_open_the_offline_window() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Permanent]);
    let (sender, rx) = start(&local, delivery, fast_options(), ready());

    rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(!sender.is_offline("bob"));
}

#[test]
fn with_the_send_gate_on_an_offline_recipient_gets_no_direct_attempt() {
    // No Mailbox configured, so the post cannot complete and the message falls back to retry; the
    // point is that no direct send is attempted inside the window.
    let local = gated_store(None);
    queue(&local, 1, &["bob"], "first");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), ready());
    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");
    assert_eq!(delivery.calls().len(), 1);

    queue(&local, 2, &["bob"], "second");
    sender.wake();
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(second.id, local.id_of_timestamp_for_tests(2));
    assert!(
        matches!(second.outcome, SendOutcome::Retrying(_)),
        "{second:?}"
    );
    assert_eq!(
        delivery.calls().len(),
        1,
        "no direct attempt inside the offline window"
    );
}

#[test]
fn with_the_send_gate_on_an_offline_recipient_is_forwarded_to_their_mailbox() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "first");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), ready());
    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");

    // Pre-mark the second message posted (test seam), so the forward completes without a node.
    queue(&local, 2, &["bob"], "second");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(2), "bob");
    sender.wake();
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(second.id, local.id_of_timestamp_for_tests(2));
    assert!(
        matches!(second.outcome, SendOutcome::Forwarded(_)),
        "{second:?}"
    );
    assert_eq!(
        delivery.calls().len(),
        1,
        "no direct attempt inside the offline window"
    );
}

#[test]
fn with_the_send_gate_off_an_offline_recipient_is_still_sent_direct() {
    // Without store-and-forward there is no other route, so the direct attempt is still made.
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "first");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient, Scripted::Transient]);
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), ready());
    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");

    queue(&local, 2, &["bob"], "second");
    sender.wake();
    rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(delivery.calls().len(), 2);
}

#[test]
fn peer_seen_ends_the_offline_window() {
    let local = gated_store(None);
    queue(&local, 1, &["bob"], "first");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (sender, rx) = start(&local, delivery.clone(), fast_options(), ready());
    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");

    sender.peer_seen("bob");
    assert!(!sender.is_offline("bob"));
    queue(&local, 2, &["bob"], "second");
    sender.wake();
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(second.id, local.id_of_timestamp_for_tests(2));
    assert_eq!(second.outcome, SendOutcome::Delivered);
    assert_eq!(delivery.calls().len(), 2);
}

#[test]
fn the_offline_window_lapses_and_direct_is_tried_again() {
    let local = gated_store(None);
    queue(&local, 1, &["bob"], "first");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let options = PendingSenderOptions {
        offline_window: Duration::from_millis(50),
        ..fast_options()
    };
    let (sender, rx) = start(&local, delivery.clone(), options, ready());
    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");

    std::thread::sleep(Duration::from_millis(100));
    assert!(!sender.is_offline("bob"));
    queue(&local, 2, &["bob"], "second");
    sender.wake();
    let second = rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(second.outcome, SendOutcome::Delivered);
    assert_eq!(delivery.calls().len(), 2);
}

// ── Shutdown flush (issue #282) ───────────────────────────────────────────────────────────────

fn entry(local: &BingleApiLocalImpl, timestamp: i64, recipient: &str) -> ShutdownEntry {
    ShutdownEntry {
        id: local.id_of_timestamp_for_tests(timestamp),
        recipients: vec![recipient.to_string()],
    }
}

#[test]
fn shutdown_forwards_pending_messages_to_the_mailbox() {
    // Not ready, so nothing is sent before shutdown; pre-marked posted (test seam) so the forward
    // completes without a node.
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "queued just before exit");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(1), "bob");
    let delivery = MockDelivery::new();
    let (sender, _rx) = start(
        &local,
        delivery.clone(),
        fast_options(),
        Arc::new(AtomicBool::new(false)),
    );

    let report = sender.shutdown(Duration::from_secs(5));
    assert_eq!(report.forwarded, vec![entry(&local, 1, "bob")]);
    assert!(report.not_sent.is_empty());
    assert!(
        delivery.calls().is_empty(),
        "no direct attempt during the flush"
    );
    assert!(local.get_pending_messages().expect("pending").is_empty());
}

#[test]
fn shutdown_reports_a_failed_post_and_leaves_the_message_pending() {
    // Send gate on but no Mailbox configured: the post cannot complete.
    let local = gated_store(None);
    queue(&local, 1, &["bob"], "queued just before exit");
    let (sender, _rx) = start(
        &local,
        MockDelivery::new(),
        fast_options(),
        Arc::new(AtomicBool::new(false)),
    );

    let report = sender.shutdown(Duration::from_secs(5));
    assert!(report.forwarded.is_empty());
    assert_eq!(
        report.not_sent,
        vec![(entry(&local, 1, "bob"), NotSentReason::PostFailed)]
    );
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

#[test]
fn shutdown_with_the_send_gate_off_leaves_messages_pending() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "queued just before exit");
    let (sender, _rx) = start(
        &local,
        MockDelivery::new(),
        fast_options(),
        Arc::new(AtomicBool::new(false)),
    );

    let report = sender.shutdown(Duration::from_secs(5));
    assert!(report.forwarded.is_empty());
    assert_eq!(
        report.not_sent,
        vec![(entry(&local, 1, "bob"), NotSentReason::StoreForwardOff)]
    );
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

#[test]
fn shutdown_waits_for_an_in_flight_send_before_flushing() {
    // The first message's direct send is in flight when shutdown starts; it completes (delivered),
    // so it is neither flushed nor delivered twice. The second, never attempted, is forwarded.
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "in flight");
    let release = Arc::new(AtomicBool::new(false));
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::BlockUntil(release.clone())]);
    let (sender, _rx) = start(&local, delivery.clone(), fast_options(), ready());
    for _ in 0..200 {
        if !delivery.calls().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(delivery.calls().len(), 1, "first send in flight");
    queue(&local, 2, &["carol"], "never attempted");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(2), "carol");

    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        release.store(true, Ordering::SeqCst);
    });
    let report = sender.shutdown(Duration::from_secs(5));
    releaser.join().expect("releaser");

    assert_eq!(
        progress_of(&local, 1),
        Some(1.0),
        "the in-flight send completed"
    );
    assert_eq!(report.forwarded, vec![entry(&local, 2, "carol")]);
    assert!(report.not_sent.is_empty());
    assert_eq!(
        delivery.calls().len(),
        1,
        "no second attempt at the in-flight message"
    );
}

#[test]
fn shutdown_leaves_a_send_still_in_flight_at_the_deadline_alone() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "slow");
    let release = Arc::new(AtomicBool::new(false));
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::BlockUntil(release.clone())]);
    let (sender, _rx) = start(&local, delivery.clone(), fast_options(), ready());
    for _ in 0..200 {
        if !delivery.calls().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let started = std::time::Instant::now();
    let report = sender.shutdown(Duration::from_millis(300));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the deadline is respected"
    );
    assert_eq!(
        report.not_sent,
        vec![(entry(&local, 1, "bob"), NotSentReason::InFlight)]
    );
    release.store(true, Ordering::SeqCst);
}

#[test]
fn shutdown_stops_handing_off_at_the_deadline() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "queued");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(1), "bob");
    let (sender, _rx) = start(
        &local,
        MockDelivery::new(),
        fast_options(),
        Arc::new(AtomicBool::new(false)),
    );

    let report = sender.shutdown(Duration::ZERO);
    assert_eq!(
        report.not_sent,
        vec![(entry(&local, 1, "bob"), NotSentReason::DeadlineReached)]
    );
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

// ── Not ready: queued report and Mailbox hand-off (issue #400) ────────────────────────────────

/// Fast options with a short not-ready timeout.
fn not_ready_options(timeout: Duration) -> PendingSenderOptions {
    PendingSenderOptions {
        not_ready_timeout: timeout,
        ..fast_options()
    }
}

fn not_ready() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn a_message_queued_while_not_ready_is_reported_queued_once() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let (sender, rx) = start(&local, MockDelivery::new(), fast_options(), not_ready());
    sender.wake();

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    assert_eq!(report.id, local.id_of_timestamp_for_tests(ts));
    assert_eq!(
        report.outcome,
        SendOutcome::Queued(NOT_CONNECTED.to_string())
    );
    assert_eq!(report.recipients, vec!["bob".to_string()]);
    // Not repeated on later ticks.
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn with_the_send_gate_on_a_message_waiting_while_not_ready_is_forwarded() {
    // Pre-marked posted (test seam), so the forward completes without a node.
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let delivery = MockDelivery::new();
    let (_sender, rx) = start(
        &local,
        delivery.clone(),
        not_ready_options(Duration::from_millis(100)),
        not_ready(),
    );

    let queued = rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    assert!(
        matches!(queued.outcome, SendOutcome::Queued(_)),
        "{queued:?}"
    );
    let forwarded = rx.recv_timeout(REPORT_TIMEOUT).expect("forwarded report");
    assert_eq!(forwarded.id, local.id_of_timestamp_for_tests(ts));
    assert_eq!(
        forwarded.outcome,
        SendOutcome::Forwarded(NOT_CONNECTED.to_string())
    );
    assert!(
        delivery.calls().is_empty(),
        "no direct attempt while not ready"
    );
    assert!(local.get_pending_messages().expect("pending").is_empty());
}

#[test]
fn a_waiting_message_is_not_forwarded_before_the_timeout() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let (_sender, rx) = start(
        &local,
        MockDelivery::new(),
        not_ready_options(Duration::from_secs(60)),
        not_ready(),
    );

    rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

#[test]
fn with_the_send_gate_off_a_message_waiting_while_not_ready_stays_queued() {
    let local = local_store(LocalApiConfig::default());
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    let (_sender, rx) = start(
        &local,
        delivery.clone(),
        not_ready_options(Duration::from_millis(50)),
        not_ready(),
    );

    let queued = rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    assert!(
        matches!(queued.outcome, SendOutcome::Queued(_)),
        "{queued:?}"
    );
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    assert!(delivery.calls().is_empty());
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

#[test]
fn a_failed_hand_off_while_not_ready_stays_pending_and_says_why() {
    // Send gate on but no Mailbox configured: the post cannot complete.
    let local = gated_store(None);
    queue(&local, 1, &["bob"], "hi");
    let (_sender, rx) = start(
        &local,
        MockDelivery::new(),
        not_ready_options(Duration::from_millis(50)),
        not_ready(),
    );

    rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");
    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("hand-off report");
    assert!(
        matches!(report.outcome, SendOutcome::Retrying(_)),
        "{report:?}"
    );
    assert_eq!(local.get_pending_messages().expect("pending").len(), 1);
}

#[test]
fn becoming_ready_before_the_timeout_sends_direct() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    let is_ready = not_ready();
    let (sender, rx) = start(
        &local,
        delivery.clone(),
        not_ready_options(Duration::from_secs(60)),
        is_ready.clone(),
    );
    rx.recv_timeout(REPORT_TIMEOUT).expect("queued report");

    is_ready.store(true, Ordering::SeqCst);
    sender.wake();
    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("delivered report");
    assert_eq!(report.outcome, SendOutcome::Delivered);
    assert_eq!(delivery.calls(), vec!["bob".to_string()]);
}

// The sender's copy of a sent message reports what protected it (issue #295).

fn session(version: &str, group: &str) -> SessionSecurity {
    SessionSecurity {
        cipher_suite: Some("TLS_AES_256_GCM_SHA384".to_string()),
        protocol_version: Some(version.to_string()),
        key_exchange_group: Some(group.to_string()),
    }
}

fn message_at(local: &BingleApiLocalImpl, timestamp: i64) -> Message {
    local
        .get_messages()
        .expect("messages")
        .into_iter()
        .find(|m| m.timestamp == timestamp)
        .expect("stored")
}

fn session_of(local: &BingleApiLocalImpl, timestamp: i64) -> SessionSecurity {
    let m = message_at(local, timestamp);
    SessionSecurity {
        cipher_suite: m.cipher_suite,
        protocol_version: m.protocol_version,
        key_exchange_group: m.key_exchange_group,
    }
}

#[test]
fn a_direct_send_records_the_session_that_delivered_it() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let delivery = MockDelivery::new();
    delivery.session("bob", session("DTLSv1.3", "X25519MLKEM768"));
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(report.outcome, SendOutcome::Delivered);
    assert_eq!(
        session_of(&local, ts),
        session("DTLSv1.3", "X25519MLKEM768")
    );
}

#[test]
fn a_send_to_several_recipients_records_only_what_their_sessions_agree_on() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob", "carol"], "hi");
    let delivery = MockDelivery::new();
    delivery.session("bob", session("DTLSv1.3", "X25519MLKEM768"));
    delivery.session("carol", session("DTLSv1.2", "X25519"));
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(report.outcome, SendOutcome::Delivered);
    let recorded = session_of(&local, ts);
    assert_eq!(
        recorded.cipher_suite.as_deref(),
        Some("TLS_AES_256_GCM_SHA384")
    );
    assert_eq!(
        recorded.protocol_version, None,
        "the sessions' versions differ"
    );
    assert_eq!(
        recorded.key_exchange_group, None,
        "the sessions' groups differ"
    );
}

#[test]
fn a_forwarded_send_records_the_envelope_suite() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    let report = rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert!(
        matches!(report.outcome, SendOutcome::Forwarded(_)),
        "{report:?}"
    );
    let recorded = session_of(&local, ts);
    assert_eq!(
        recorded.cipher_suite.as_deref(),
        suite_name(SEAL_SUITE_ID),
        "the envelope's suite"
    );
    assert!(suite_name(SEAL_SUITE_ID).is_some());
    assert_eq!(recorded.protocol_version, None);
    assert_eq!(recorded.key_exchange_group, None);
}

#[test]
fn a_direct_send_after_a_mailbox_post_keeps_the_envelope_suite() {
    let local = gated_store(Some(MailboxConfig::discovered(1)));
    let ts = queue(&local, 1, &["bob"], "hi");
    local.mark_forwarded_for_tests(&local.id_of_timestamp_for_tests(ts), "bob");
    let delivery = MockDelivery::new();
    delivery.session("bob", session("DTLSv1.3", "X25519MLKEM768"));
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    rx.recv_timeout(REPORT_TIMEOUT).expect("report");
    assert_eq!(route_of(&local, ts), Some(DeliveryRoute::StoreAndForward));
    let recorded = session_of(&local, ts);
    assert_eq!(recorded.cipher_suite.as_deref(), suite_name(SEAL_SUITE_ID));
    assert_eq!(recorded.protocol_version, None);
    assert_eq!(recorded.key_exchange_group, None);
}

#[test]
fn a_pending_or_failed_send_records_no_session() {
    let local = local_store(LocalApiConfig::default());
    let pending = queue(&local, 1, &["bob"], "pending");
    let failed = queue(&local, 2, &["carol"], "failed");
    let delivery = MockDelivery::new();
    delivery.script("bob", vec![Scripted::Transient]);
    delivery.script("carol", vec![Scripted::Permanent]);
    delivery.session("bob", session("DTLSv1.3", "X25519MLKEM768"));
    delivery.session("carol", session("DTLSv1.3", "X25519MLKEM768"));
    let (_sender, rx) = start(&local, delivery, fast_options(), ready());

    rx.recv_timeout(REPORT_TIMEOUT).expect("first report");
    rx.recv_timeout(REPORT_TIMEOUT).expect("second report");
    assert_eq!(session_of(&local, pending), SessionSecurity::default());
    assert_eq!(session_of(&local, failed), SessionSecurity::default());
}

#[test]
fn a_message_going_back_to_pending_loses_its_recorded_session() {
    let local = local_store(LocalApiConfig::default());
    let ts = queue(&local, 1, &["bob"], "hi");
    let id = local.id_of_timestamp_for_tests(ts);
    local
        .update_message_status_shared(&id, 1.0, None, None)
        .expect("delivered");
    local
        .record_sent_session_shared(&id, session("DTLSv1.3", "X25519MLKEM768"))
        .expect("record");
    assert_eq!(
        session_of(&local, ts),
        session("DTLSv1.3", "X25519MLKEM768")
    );

    local
        .update_message_status_shared(&id, 0.0, Some("retrying".to_string()), None)
        .expect("pending");
    assert_eq!(session_of(&local, ts), SessionSecurity::default());
}
