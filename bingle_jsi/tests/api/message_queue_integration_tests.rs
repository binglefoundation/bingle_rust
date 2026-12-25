use bingle_core::api::bingle_api::{
    BingleApi, BingleApiInternal, BingleError, Handle, OnConnectHandler, OnListeningHandler,
    OnMessageHandler, ProgressCallback, StartOptions, UserId,
};
use bingle_core::api::network_endpoint::NetworkEndpoint;
use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
use bingle_jsi::api::bingle_jsi_api_impl::BingleJsiApiImpl;
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::bingle_local_api_impl::{BingleApiLocalImpl, LocalApiConfig};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) struct MockBingleApi {
    pub progress_steps: Vec<u8>,
    pub on_listening: Mutex<Option<Arc<OnListeningHandler>>>,
    // Number of initial send_message_to_handle calls to fail with a transient error before
    // succeeding. 0 (default) = always succeed. Used to drive the drain-loop failure_reason path.
    pub send_fail_count: Arc<std::sync::atomic::AtomicUsize>,
    // Every payload passed to send_message_to_handle, in order.
    pub payloads: Mutex<Vec<serde_json::Value>>,
    // While true, send_message_to_handle does not return: a send stays in flight, as one does
    // during a slow lookup or handshake (#352).
    pub hold_sends: Arc<std::sync::atomic::AtomicBool>,
    // How many times `network_change` was called (issue #526).
    pub network_changes: Arc<std::sync::atomic::AtomicUsize>,
}

impl BingleApiInternal for MockBingleApi {
    fn get_relay_state(&self) -> String {
        "off".to_string()
    }
    fn notify_listening(&self, listening: bool, nat_type: bingle_core::engine::NatType) {
        self.notify_listening_both(listening, nat_type, bingle_core::engine::NatTypeV6::Unknown);
    }
}

impl MockBingleApi {
    /// Report listening with both the IPv4 and the IPv6 state, as the engine does (issue #498).
    /// The family in use is the one a real registration would have: IPv4 when IPv4 has a NAT
    /// type, otherwise IPv6 when IPv6 has a route (#551), plus each open family (issue #601).
    pub fn notify_listening_both(
        &self,
        listening: bool,
        nat_type: bingle_core::engine::NatType,
        nat_type_v6: bingle_core::engine::NatTypeV6,
    ) {
        use bingle_core::engine::{NatType, NatTypeV6};
        use bingle_core::stun::AddrFamily;
        let relay = if !matches!(nat_type, NatType::Unknown | NatType::NoConnection) {
            Some(AddrFamily::V4)
        } else if matches!(nat_type_v6, NatTypeV6::OpenFirewalled | NatTypeV6::Open) {
            Some(AddrFamily::V6)
        } else {
            None
        };
        self.notify_listening_report(&bingle_core::api::bingle_api::ListeningReport {
            listening,
            nat_type,
            nat_type_v6,
            ip_family_in_use: bingle_core::engine::family_in_use::family_in_use(
                listening,
                relay,
                nat_type,
                nat_type_v6,
            ),
            ipv4_via_nat64: false,
        });
    }

    /// Pass `report` to the listening handler, as the engine would.
    pub fn notify_listening_report(&self, report: &bingle_core::api::bingle_api::ListeningReport) {
        if let Ok(guard) = self.on_listening.lock()
            && let Some(handler) = guard.as_ref()
        {
            handler(report);
        }
    }
}

impl BingleApi for MockBingleApi {
    /// Every send goes out over a DTLS 1.3 session (issue #295).
    fn sent_session_security(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        Some(dtls13_session())
    }
    fn debug_print_options(&self) {}
    fn get_my_id(&self) -> Option<String> {
        Some("test-id".to_string())
    }
    fn get_user_id(&self) -> Option<String> {
        Some("test-id".to_string())
    }
    fn get_handle(&self) -> Option<String> {
        Some("testuser".to_string())
    }
    fn get_app_id(&self) -> Option<u64> {
        None
    }
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        None
    }
    fn start(&self, _: &StartOptions) -> Result<(), BingleError> {
        Ok(())
    }
    fn stop(&self) {}
    fn network_change(&self) {
        self.network_changes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn list_all_relays(&self, _: bool) -> Vec<bingle_core::relay::relay_finder::RelayInfo> {
        vec![]
    }
    fn handle_lookup(&self, _: &Handle) -> Result<Option<UserId>, BingleError> {
        Ok(Some("test-id".to_string()))
    }
    fn handle_lookup_partial(&self, _: &Handle) -> Result<Option<(UserId, Handle)>, BingleError> {
        Ok(Some(("test-id".to_string(), "Test_User".to_string())))
    }
    fn handle_lookup_by_id(&self, _: &UserId) -> Option<Handle> {
        Some("testuser".to_string())
    }

    fn send_message_to_handle(
        &self,
        _handle: &Handle,
        payload: serde_json::Value,
        progress_callback: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        use std::sync::atomic::Ordering;
        if let Ok(mut payloads) = self.payloads.lock() {
            payloads.push(payload);
        }
        while self.hold_sends.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Simulate an unreachable peer for the first `send_fail_count` attempts (transient), then
        // deliver. Lets a test observe the failure_reason being set and later cleared (#43).
        if self.send_fail_count.load(Ordering::SeqCst) > 0 {
            self.send_fail_count.fetch_sub(1, Ordering::SeqCst);
            return Err(BingleError::Retryable(
                "no ACK_COMPLETE received after 3 retries".to_string(),
            ));
        }
        if let Some(cb) = progress_callback {
            for &step in &self.progress_steps {
                cb(step, format!("Step {}%", step));
            }
        }
        Ok(true)
    }

    fn send_message_to_id(
        &self,
        _: &UserId,
        _: serde_json::Value,
        _: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        Ok(true)
    }
    fn send_message_to_network(
        &self,
        _: &NetworkEndpoint,
        _: &UserId,
        _: serde_json::Value,
        _: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        Ok(true)
    }

    fn send_message_to_id_with_response(
        &self,
        _: &UserId,
        _: serde_json::Value,
        _: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Ok(serde_json::json!({}))
    }
    fn send_message_to_handle_with_response(
        &self,
        _: &Handle,
        _: serde_json::Value,
        _: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Ok(serde_json::json!({}))
    }
    fn send_message_to_network_with_response(
        &self,
        _: &NetworkEndpoint,
        _: &UserId,
        _: serde_json::Value,
        _: Option<Arc<ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Ok(serde_json::json!({}))
    }

    fn set_on_message(&self, _: Option<Arc<OnMessageHandler>>) {}
    fn set_on_connect(&self, _: Option<Arc<OnConnectHandler>>) {}
    fn set_on_listening(&self, handler: Option<Arc<OnListeningHandler>>) {
        if let Ok(mut guard) = self.on_listening.lock() {
            *guard = handler;
        }
    }
}

#[test]
fn test_handle_lookup_partial_maps_canonical_handle() {
    // Verifies the JSI layer forwards a partial lookup to the backing BingleApi and maps
    // the (id, canonical_handle) tuple into a HandleLookupPartialResult record.
    let mock_api = Arc::new(MockBingleApi {
        progress_steps: vec![],
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });

    let jsi = BingleJsiApiImpl::init_for_tests(mock_api, None);

    let result = jsi
        .handle_lookup_partial("test".to_string())
        .expect("partial lookup should succeed");

    assert_eq!(result.id, "test-id");
    assert_eq!(result.canonical_handle, "Test_User");
}

#[test]
fn test_message_queue_with_mock_progress() {
    let mock_api = Arc::new(MockBingleApi {
        progress_steps: vec![10, 50, 90],
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });

    let local_api: Arc<Mutex<Box<dyn BingleLocalApi>>> = Arc::new(Mutex::new(Box::new(
        BingleApiLocalImpl::new(LocalApiConfig::default()),
    )));

    let jsi = BingleJsiApiImpl::init_for_tests(mock_api.clone(), Some(local_api.clone()));

    // 1. Manually add a message and make it pending
    let timestamp = 999i64;
    {
        let mut guard = local_api.lock().unwrap();
        guard
            .add_message(
                "testuser".to_string(),
                vec!["recipient".to_string()],
                timestamp,
                "Hello".to_string(),
                None,
            )
            .unwrap();
        let id = guard
            .get_messages()
            .unwrap()
            .into_iter()
            .find(|m| m.timestamp == timestamp)
            .unwrap()
            .id;
        guard.update_message_status(&id, 0.0, None, None).unwrap();
    }

    // 2. Start the JSI (starts background loop)
    jsi.start().unwrap();

    // 3. Simulate listening state
    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);

    // 4. Wait for processing loop. It sleeps for 5s, so we need some time.
    // We expect progress to go through 0.1, 0.5, 0.9 and finally 1.0.

    let mut reached_0_5 = false;
    let mut reached_1_0 = false;

    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(1000));
        let msgs = jsi.get_messages().unwrap();
        if let Some(msg) = msgs.iter().find(|m| m.timestamp == timestamp) {
            if msg.progress.is_some_and(|p| p >= 0.5) {
                reached_0_5 = true;
            }
            if msg.progress == Some(1.0) {
                reached_1_0 = true;
                break;
            }
        }
    }

    assert!(reached_0_5, "Message never reached 50% progress");
    assert!(reached_1_0, "Message never reached 100% progress");

    // The sender's copy records the session that delivered it (issue #295).
    let sent = jsi
        .get_messages()
        .unwrap()
        .into_iter()
        .find(|m| m.timestamp == timestamp)
        .expect("stored");
    assert_eq!(sent.cipher_suite.as_deref(), Some("TLS_AES_256_GCM_SHA384"));
    assert_eq!(sent.protocol_version.as_deref(), Some("DTLSv1.3"));
    assert_eq!(sent.key_exchange_group.as_deref(), Some("X25519MLKEM768"));

    // The legacy loop sends the queued timestamp as the signed send time (issue #94).
    let payloads = mock_api.payloads.lock().unwrap().clone();
    assert!(!payloads.is_empty(), "the message was sent");
    assert_eq!(payloads[0]["text"], "Hello");
    assert_eq!(payloads[0]["sent_time"], timestamp);

    jsi.stop().unwrap();
}

// #43: a queued message whose delivery attempt fails (unreachable peer) must stay pending AND
// gain a concise, human-readable failure_reason, which then clears once delivery succeeds.
#[test]
fn queued_message_gains_failure_reason_then_clears_on_success() {
    use std::sync::atomic::AtomicUsize;

    // Fail the first delivery attempt (transient), then succeed on the retry.
    let mock_api = Arc::new(MockBingleApi {
        progress_steps: vec![],
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(AtomicUsize::new(1)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });

    let local_api: Arc<Mutex<Box<dyn BingleLocalApi>>> = Arc::new(Mutex::new(Box::new(
        BingleApiLocalImpl::new(LocalApiConfig::default()),
    )));
    let jsi = BingleJsiApiImpl::init_for_tests(mock_api, Some(local_api.clone()));

    let timestamp = 424343i64;
    {
        let mut guard = local_api.lock().unwrap();
        guard
            .add_message(
                "testuser".to_string(),
                vec!["recipient".to_string()],
                timestamp,
                "Hello".to_string(),
                None,
            )
            .unwrap();
        let id = guard
            .get_messages()
            .unwrap()
            .into_iter()
            .find(|m| m.timestamp == timestamp)
            .unwrap()
            .id;
        guard.update_message_status(&id, 0.0, None, None).unwrap();
    }

    jsi.start().unwrap();
    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);

    // Phase 1: the first attempt fails transiently -> message stays pending and gains the
    // human-readable failure_reason (not the raw internal error).
    let mut saw_failure_reason = false;
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(500));
        let msgs = jsi.get_messages().unwrap();
        if let Some(m) = msgs.iter().find(|m| m.timestamp == timestamp)
            && let Some(reason) = &m.failure_reason
        {
            assert!(
                m.progress.is_none_or(|p| p < 1.0),
                "message must stay pending while it is still being retried"
            );
            assert_eq!(reason, "Recipient unreachable — will keep retrying");
            // The typed failure cause is surfaced alongside the reason (issue #99): a transient
            // connectivity failure maps to PeerUnreachable, and its retryability is derived via the
            // helper rather than stored per message.
            assert_eq!(
                m.failure_kind,
                Some(bingle_jsi::api::types::FailureKind::PeerUnreachable),
                "transient send failure should surface a PeerUnreachable kind"
            );
            assert!(
                bingle_jsi::api::types::failure_kind_is_retryable(
                    bingle_jsi::api::types::FailureKind::PeerUnreachable
                ),
                "a transient failure must be derivable as retryable"
            );
            saw_failure_reason = true;
            break;
        }
    }
    assert!(
        saw_failure_reason,
        "a queued message should gain a failure_reason after a failed delivery attempt"
    );

    // Phase 2: a later retry succeeds -> delivered (progress 1.0) and failure_reason cleared.
    let mut cleared = false;
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(500));
        let msgs = jsi.get_messages().unwrap();
        if let Some(m) = msgs.iter().find(|m| m.timestamp == timestamp)
            && m.progress == Some(1.0)
        {
            assert!(
                m.failure_reason.is_none(),
                "failure_reason must clear once delivery succeeds"
            );
            assert!(
                m.failure_kind.is_none(),
                "the typed failure cause must clear once delivery succeeds"
            );
            cleared = true;
            break;
        }
    }
    assert!(
        cleared,
        "message should eventually deliver and clear its failure_reason"
    );

    jsi.stop().unwrap();
}

// ── Shared pending-message sender (issue #283): `send_pending_messages` on ─────────────────────

/// The session the mock reports every send went out on.
fn dtls13_session() -> bingle_core::api::bingle_api::SessionSecurity {
    bingle_core::api::bingle_api::SessionSecurity {
        cipher_suite: Some("TLS_AES_256_GCM_SHA384".to_string()),
        protocol_version: Some("DTLSv1.3".to_string()),
        key_exchange_group: Some("X25519MLKEM768".to_string()),
    }
}

pub(crate) fn mock_api(progress_steps: Vec<u8>, fail_first: usize) -> Arc<MockBingleApi> {
    Arc::new(MockBingleApi {
        progress_steps,
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(std::sync::atomic::AtomicUsize::new(fail_first)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    })
}

/// Persist a pending outbound message on `local` (a clone shares the JSI's store).
fn queue_pending(local: &BingleApiLocalImpl, timestamp: i64) {
    local
        .add_message_shared(
            "testuser".to_string(),
            vec!["recipient".to_string()],
            timestamp,
            "Hello".to_string(),
            None,
        )
        .unwrap();
    local
        .update_message_status_shared(&local.id_of_timestamp_for_tests(timestamp), 0.0, None, None)
        .unwrap();
}

/// Poll `local` (not through the JSI, so no JSI lock is taken) until the message satisfies `done`.
fn wait_for(
    local: &BingleApiLocalImpl,
    timestamp: i64,
    timeout: Duration,
    done: impl Fn(&bingle_local::api::bingle_local_api::Message) -> bool,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if let Some(m) = local
            .get_messages()
            .unwrap()
            .into_iter()
            .find(|m| m.timestamp == timestamp)
            && done(&m)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn shared_sender_delivers_a_pending_message_with_progress() {
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let jsi = BingleJsiApiImpl::init_for_tests_with_pending_sender(
        mock_api(vec![10, 50, 90], 0),
        local.clone(),
    );
    let timestamp = 7001i64;
    queue_pending(&local, timestamp);

    jsi.start().unwrap();
    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);

    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| m.progress
            == Some(1.0)),
        "the shared sender should deliver the pending message"
    );
    // The sender's copy records the session that delivered it (issue #295).
    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| {
            m.protocol_version.as_deref() == Some("DTLSv1.3")
                && m.key_exchange_group.as_deref() == Some("X25519MLKEM768")
                && m.cipher_suite.as_deref() == Some("TLS_AES_256_GCM_SHA384")
        }),
        "the shared sender should record the session on the delivered message"
    );
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_waits_until_listening() {
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let jsi =
        BingleJsiApiImpl::init_for_tests_with_pending_sender(mock_api(vec![], 0), local.clone());
    let timestamp = 7002i64;
    queue_pending(&local, timestamp);

    jsi.start().unwrap();
    assert!(
        !wait_for(&local, timestamp, Duration::from_millis(600), |m| m
            .progress
            == Some(1.0)),
        "nothing is sent before the node is listening"
    );

    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);
    assert!(wait_for(&local, timestamp, Duration::from_secs(5), |m| m
        .progress
        == Some(1.0)));
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_delivers_while_registered_over_ipv6_only() {
    // Issue #656: registered through a relay over IPv6, the engine reports the IPv4 NAT type as
    // NoConnection on purpose. The sender and network_available() must still see a route.
    use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let api = mock_api(vec![], 0);
    let jsi = BingleJsiApiImpl::init_for_tests_with_pending_sender(api.clone(), local.clone());
    let timestamp = 7005i64;
    queue_pending(&local, timestamp);

    jsi.start().unwrap();
    assert!(!jsi.network_available(false).unwrap(), "not listening yet");
    api.notify_listening_both(
        true,
        bingle_core::engine::NatType::NoConnection,
        bingle_core::engine::NatTypeV6::OpenFirewalled,
    );

    assert!(
        jsi.network_available(false).unwrap(),
        "an IPv6 registration is a route"
    );
    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| m.progress
            == Some(1.0)),
        "the shared sender delivers over the IPv6 registration"
    );
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_waits_while_neither_family_has_a_route() {
    use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let api = mock_api(vec![], 0);
    let jsi = BingleJsiApiImpl::init_for_tests_with_pending_sender(api.clone(), local.clone());
    let timestamp = 7006i64;
    queue_pending(&local, timestamp);

    jsi.start().unwrap();
    api.notify_listening_both(
        true,
        bingle_core::engine::NatType::NoConnection,
        bingle_core::engine::NatTypeV6::NoConnection,
    );
    assert!(!jsi.network_available(false).unwrap());
    assert!(
        !wait_for(&local, timestamp, Duration::from_millis(600), |m| m
            .progress
            == Some(1.0)),
        "nothing is sent without a route"
    );
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_waits_while_the_home_relay_is_not_answering() {
    // Issue #601: listening, and STUN still says Restricted, but the last exchange with the home
    // relay failed, so no family is in use. The sender waits, then delivers once it answers.
    use bingle_core::api::bingle_api::ListeningReport;
    use bingle_core::engine::{IpFamilyInUse, NatType, NatTypeV6};
    use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let api = mock_api(vec![], 0);
    let jsi = BingleJsiApiImpl::init_for_tests_with_pending_sender(api.clone(), local.clone());
    let timestamp = 7007i64;
    queue_pending(&local, timestamp);
    let report = |ip_family_in_use| ListeningReport {
        listening: true,
        nat_type: NatType::Restricted,
        nat_type_v6: NatTypeV6::OpenFirewalled,
        ip_family_in_use,
        ipv4_via_nat64: false,
    };

    jsi.start().unwrap();
    api.notify_listening_report(&report(IpFamilyInUse::None));
    assert!(!jsi.network_available(false).unwrap());
    assert!(
        !wait_for(&local, timestamp, Duration::from_millis(600), |m| m
            .progress
            == Some(1.0)),
        "nothing is sent while the home relay isn't answering"
    );

    api.notify_listening_report(&report(IpFamilyInUse::V4));
    assert!(jsi.network_available(false).unwrap());
    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| m.progress
            == Some(1.0)),
        "delivered once the home relay answers"
    );
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_keeps_a_failed_message_pending_then_delivers_it() {
    // First attempt fails transiently: pending with the human-readable reason and typed kind; the
    // retry after RETRY_BACKOFF delivers it and clears both (parity with the legacy loop, #43/#99).
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let jsi =
        BingleJsiApiImpl::init_for_tests_with_pending_sender(mock_api(vec![], 1), local.clone());
    let timestamp = 7003i64;
    queue_pending(&local, timestamp);

    jsi.start().unwrap();
    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);

    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| {
            m.progress.is_some_and(|p| p < 1.0)
                && m.failure_reason.as_deref() == Some("Recipient unreachable — will keep retrying")
                && m.failure_kind
                    == Some(bingle_core::api::bingle_api::SendFailureKind::PeerUnreachable)
        }),
        "a transient failure keeps the message pending with a typed reason"
    );
    assert!(
        wait_for(&local, timestamp, Duration::from_secs(15), |m| {
            m.progress == Some(1.0) && m.failure_reason.is_none() && m.failure_kind.is_none()
        }),
        "the retry delivers the message and clears the failure"
    );
    jsi.stop().unwrap();
}

#[test]
fn shared_sender_does_not_need_the_local_api_lock() {
    // The legacy loop records outcomes under the JSI's local_api mutex; the shared sender uses its
    // own handle, so a send completes and is recorded while that mutex is held elsewhere.
    let local = BingleApiLocalImpl::new(LocalApiConfig::default());
    let jsi =
        BingleJsiApiImpl::init_for_tests_with_pending_sender(mock_api(vec![], 0), local.clone());
    let timestamp = 7004i64;
    queue_pending(&local, timestamp);
    jsi.start().unwrap();

    let local_api = jsi.local_api_for_tests().expect("local api");
    let held = local_api.lock().unwrap();
    jsi.api_for_tests()
        .notify_listening(true, bingle_core::engine::NatType::Restricted);
    assert!(
        wait_for(&local, timestamp, Duration::from_secs(5), |m| m.progress
            == Some(1.0)),
        "delivered while the local_api lock is held"
    );
    drop(held);
    jsi.stop().unwrap();
}

/// Records every listening event the host receives.
struct RecordingListening {
    events: Arc<Mutex<Vec<(bool, String, String)>>>,
    // The (family in use, IPv4 via NAT64) of each event (issue #601).
    families: Arc<Mutex<Vec<(String, bool)>>>,
}

impl bingle_jsi::api::callback::ListeningCallback for RecordingListening {
    fn on_listening(
        &self,
        listening: bool,
        nat_type: String,
        nat_type_v6: String,
        ip_family_in_use: String,
        ipv4_via_nat64: bool,
    ) {
        self.events
            .lock()
            .expect("events")
            .push((listening, nat_type, nat_type_v6));
        self.families
            .lock()
            .expect("families")
            .push((ip_family_in_use, ipv4_via_nat64));
    }
}

/// Issue #498: `onListening` and `getNatType()` carry the IPv6 state beside the unchanged IPv4
/// state, and an IPv6 value never leaks into `nat_type`.
#[test]
fn listening_reports_ipv4_and_ipv6_states_separately() {
    use bingle_core::engine::{NatType as CoreNat, NatTypeV6 as CoreV6};
    use bingle_jsi::api::types::{NatType, NatTypeV6};

    let mock_api = Arc::new(MockBingleApi {
        progress_steps: vec![],
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let jsi = BingleJsiApiImpl::init_for_tests(mock_api.clone(), None);
    let events = Arc::new(Mutex::new(Vec::new()));
    jsi.set_listening_callback(Box::new(RecordingListening {
        events: events.clone(),
        families: Arc::new(Mutex::new(Vec::new())),
    }));

    mock_api.notify_listening_both(true, CoreNat::Restricted, CoreV6::Open);
    let nat = jsi.get_nat_type().expect("get_nat_type");
    assert_eq!(nat.nat_type, NatType::Restricted);
    assert_eq!(nat.nat_type_v6, NatTypeV6::Open);

    mock_api.notify_listening_both(true, CoreNat::FullCone, CoreV6::OpenFirewalled);
    let nat = jsi.get_nat_type().expect("get_nat_type");
    assert_eq!(nat.nat_type, NatType::FullCone);
    assert_eq!(nat.nat_type_v6, NatTypeV6::OpenFirewalled);

    // Not listening: both read Unknown (#498), since IPv6 can't be final without a relay.
    mock_api.notify_listening_both(false, CoreNat::NoConnection, CoreV6::None);
    let nat = jsi.get_nat_type().expect("get_nat_type");
    assert_eq!(nat.nat_type, NatType::Unknown);
    assert_eq!(nat.nat_type_v6, NatTypeV6::Unknown);

    let got = events.lock().expect("events").clone();
    assert_eq!(
        got,
        vec![
            (true, "Restricted".to_string(), "Open".to_string()),
            (true, "FullCone".to_string(), "OpenFirewalled".to_string()),
            (false, "Unknown".to_string(), "Unknown".to_string()),
        ]
    );
}

/// Issue #601: `onListening` and `getNatType()` carry the family in use and whether IPv4 goes
/// through NAT64, and a change of either alone is reported with `listening` unchanged.
#[test]
fn listening_reports_the_family_in_use() {
    use bingle_core::api::bingle_api::ListeningReport;
    use bingle_core::engine::{
        IpFamilyInUse as CoreFamily, NatType as CoreNat, NatTypeV6 as CoreV6,
    };
    use bingle_jsi::api::types::IpFamilyInUse;

    let mock_api = mock_api(vec![], 0);
    let jsi = BingleJsiApiImpl::init_for_tests(mock_api.clone(), None);
    let families = Arc::new(Mutex::new(Vec::new()));
    jsi.set_listening_callback(Box::new(RecordingListening {
        events: Arc::new(Mutex::new(Vec::new())),
        families: families.clone(),
    }));
    let report = |nat_type, nat_type_v6, ip_family_in_use, ipv4_via_nat64| ListeningReport {
        listening: true,
        nat_type,
        nat_type_v6,
        ip_family_in_use,
        ipv4_via_nat64,
    };

    mock_api.notify_listening_report(&report(
        CoreNat::Symmetric,
        CoreV6::OpenFirewalled,
        CoreFamily::V4,
        true,
    ));
    let nat = jsi.get_nat_type().expect("get_nat_type");
    assert_eq!(nat.ip_family_in_use, IpFamilyInUse::V4);
    assert!(nat.ipv4_via_nat64);

    // Only the family changes: registered over IPv6 now (#551).
    mock_api.notify_listening_report(&report(
        CoreNat::Symmetric,
        CoreV6::OpenFirewalled,
        CoreFamily::V6,
        false,
    ));
    let nat = jsi.get_nat_type().expect("get_nat_type");
    assert_eq!(nat.ip_family_in_use, IpFamilyInUse::V6);
    assert!(!nat.ipv4_via_nat64);

    mock_api.notify_listening_report(&report(
        CoreNat::FullCone,
        CoreV6::Open,
        CoreFamily::Both,
        false,
    ));
    assert_eq!(
        jsi.get_nat_type().expect("get_nat_type").ip_family_in_use,
        IpFamilyInUse::Both
    );

    assert_eq!(
        families.lock().expect("families").clone(),
        vec![
            ("V4".to_string(), true),
            ("V6".to_string(), false),
            ("Both".to_string(), false),
        ]
    );
}

#[test]
fn listening_tells_the_host_only_when_what_it_sees_changes() {
    use bingle_core::engine::{NatType as CoreNat, NatTypeV6 as CoreV6};

    let mock_api = Arc::new(MockBingleApi {
        progress_steps: vec![],
        on_listening: Mutex::new(None),
        send_fail_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        payloads: Mutex::new(Vec::new()),
        hold_sends: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        network_changes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let jsi = BingleJsiApiImpl::init_for_tests(mock_api.clone(), None);
    let events = Arc::new(Mutex::new(Vec::new()));
    jsi.set_listening_callback(Box::new(RecordingListening {
        events: events.clone(),
        families: Arc::new(Mutex::new(Vec::new())),
    }));

    // Before the first registration, IPv6 changes are masked, so only the first event is raised.
    mock_api.notify_listening_both(false, CoreNat::Unknown, CoreV6::Unknown);
    mock_api.notify_listening_both(false, CoreNat::Unknown, CoreV6::OpenFirewalled);
    mock_api.notify_listening_both(false, CoreNat::NoConnection, CoreV6::None);
    // Listening: a repeat is suppressed; an IPv6-only change is reported.
    mock_api.notify_listening_both(true, CoreNat::Restricted, CoreV6::OpenFirewalled);
    mock_api.notify_listening_both(true, CoreNat::Restricted, CoreV6::OpenFirewalled);
    mock_api.notify_listening_both(true, CoreNat::Restricted, CoreV6::Open);
    mock_api.notify_listening_both(true, CoreNat::Restricted, CoreV6::Open);

    let got = events.lock().expect("events").clone();
    assert_eq!(
        got,
        vec![
            (false, "Unknown".to_string(), "Unknown".to_string()),
            (true, "Restricted".to_string(), "OpenFirewalled".to_string()),
            (true, "Restricted".to_string(), "Open".to_string()),
        ]
    );
}
