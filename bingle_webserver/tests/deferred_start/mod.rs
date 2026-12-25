use std::sync::{Arc, Mutex};

use crate::common::{CapturingMockBingleApi, TrackingMockBingleApi};
use algo_ops::AlgoOps;
use bingle_core::api::bingle_api::{BingleError, SendFailureKind, StartOptions};
use bingle_local::api::StateFileStatus;
use bingle_local::api::bingle_local_api::{
    BingleLocalApi, Contact, ContactSource, Keypair, KeypairStatus, MailboxPoll,
    MailboxPollObserver, Message, MessagingSettings,
};
use bingle_webserver::{AppState, try_start_api};

/// A test-only BingleLocalApi that lets us control keypair_status results.
struct ControllableLocalApi {
    keypair: Option<Keypair>,
    status_override: String,
}

impl ControllableLocalApi {
    fn new(status: &str) -> Self {
        Self {
            keypair: None,
            status_override: status.to_string(),
        }
    }
}

impl BingleLocalApi for ControllableLocalApi {
    fn record_sent_session(
        &mut self,
        _id: &str,
        _session: bingle_core::api::bingle_api::SessionSecurity,
    ) -> Result<(), bingle_core::api::bingle_api::BingleError> {
        Ok(())
    }
    fn generate_keypair(&mut self) -> Result<Keypair, BingleError> {
        let kp = Keypair {
            id: "TEST_ID".into(),
            passphrase: "TEST_PASS".into(),
        };
        self.keypair = Some(kp.clone());
        Ok(kp)
    }

    fn generate_keypair_replacing(
        &mut self,
        _replace_synced_key: bool,
    ) -> Result<Keypair, BingleError> {
        self.generate_keypair()
    }

    fn import_keypair_replacing(
        &mut self,
        passphrase: String,
        _replace_synced_key: bool,
    ) -> Result<Keypair, BingleError> {
        self.import_keypair(passphrase)
    }

    fn import_keypair(&mut self, passphrase: String) -> Result<Keypair, BingleError> {
        let kp = Keypair {
            id: "TEST_ID".into(),
            passphrase,
        };
        self.keypair = Some(kp.clone());
        Ok(kp)
    }

    fn register_keypair(&self, _handle: String) -> Result<bool, BingleError> {
        Ok(true)
    }

    fn register_apns_token(&self, _token: Vec<u8>) -> Result<bool, BingleError> {
        Ok(true)
    }

    fn get_algo_ops(&self) -> Result<AlgoOps, BingleError> {
        Err(BingleError::Other("not configured".to_string()))
    }

    fn add_contact(
        &mut self,
        _handle: String,
        _id: String,
        _source: ContactSource,
    ) -> Result<(), BingleError> {
        Ok(())
    }
    fn block_contact(&mut self, _id: String) -> Result<(), BingleError> {
        Ok(())
    }
    fn unblock_contact(&mut self, _id: String) -> Result<(), BingleError> {
        Ok(())
    }
    fn remove_contact(&mut self, _id: String) -> Result<(), BingleError> {
        Ok(())
    }
    fn is_blocked(&self, _id: &str) -> Result<bool, BingleError> {
        Ok(false)
    }
    fn get_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        Ok(Vec::new())
    }
    fn get_blocked_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        Ok(Vec::new())
    }

    fn add_message(
        &mut self,
        _sender_handle: String,
        _recipient_handles: Vec<String>,
        _timestamp: i64,
        _text: String,
        _cipher_suite: Option<String>,
    ) -> Result<(), BingleError> {
        Ok(())
    }

    fn add_received_message(
        &mut self,
        _sender_handle: String,
        _recipient_handles: Vec<String>,
        _timestamp: i64,
        _message: &serde_json::Value,
    ) -> Result<bool, BingleError> {
        Ok(true)
    }
    fn queue_message(
        &mut self,
        _recipient_handles: Vec<String>,
        _text: String,
    ) -> Result<(), BingleError> {
        Ok(())
    }
    fn update_message_status(
        &mut self,
        _id: &str,
        _progress: f32,
        _failure_reason: Option<String>,
        _failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError> {
        Ok(())
    }
    fn get_pending_messages(&self) -> Result<Vec<Message>, BingleError> {
        Ok(Vec::new())
    }
    fn get_messages(&self) -> Result<Vec<Message>, BingleError> {
        Ok(Vec::new())
    }
    fn poll_mailbox(&self) -> Result<Vec<Message>, BingleError> {
        Ok(Vec::new())
    }
    fn poll_mailbox_outcome(&self) -> Result<MailboxPoll, BingleError> {
        Ok(MailboxPoll::skipped())
    }
    fn poll_mailbox_observed(
        &self,
        observer: &dyn MailboxPollObserver,
    ) -> Result<MailboxPoll, BingleError> {
        let _ = observer;
        Ok(MailboxPoll::skipped())
    }
    fn forward_pending_to_mailbox(&self) -> Result<usize, BingleError> {
        Ok(0)
    }
    fn set_store_and_forward(&mut self, _send: bool, _receive: bool) {}
    fn set_notify(&mut self, _enabled: bool, _gateway_url: Option<String>) {}
    fn messaging_settings(&self) -> MessagingSettings {
        MessagingSettings {
            store_and_forward_send: false,
            store_and_forward_receive: false,
            notify_on_giveup: false,
            notify_gateway_url: None,
        }
    }
    fn save(&self, _path: &str) -> Result<(), BingleError> {
        Ok(())
    }
    fn load(&mut self, _path: &str) -> Result<(), BingleError> {
        Ok(())
    }
    fn ensure_local_migrated(&self) -> Result<Option<String>, BingleError> {
        Ok(None)
    }

    fn network_available(&self, _force_recheck: bool) -> Result<bool, BingleError> {
        Ok(true)
    }

    fn inspect_passphrase(&self, _passphrase: String) -> Result<KeypairStatus, BingleError> {
        Ok(KeypairStatus {
            status: "UNFUNDED".to_string(),
            id: Some("INSPECTED_ID".to_string()),
            handle: None,
            required_algo: None,
            stale: false,
        })
    }

    fn keypair_status(&self) -> Result<KeypairStatus, BingleError> {
        Ok(KeypairStatus {
            status: self.status_override.clone(),
            id: self.keypair.as_ref().map(|k| k.id.clone()),
            handle: if self.status_override == "ACTIVE" {
                Some("test_handle".to_string())
            } else {
                None
            },
            required_algo: None,
            stale: false,
        })
    }

    fn get_keypair(&self) -> Result<Option<Keypair>, BingleError> {
        Ok(self.keypair.clone())
    }

    fn begin_recovery_keypair(&mut self) -> Result<Keypair, BingleError> {
        Err(BingleError::Other("begin_recovery_keypair".to_string()))
    }

    fn get_recovery_keypair(&self) -> Result<Option<Keypair>, BingleError> {
        Ok(None)
    }

    fn complete_recovery_keypair(&mut self) -> Result<Keypair, BingleError> {
        Err(BingleError::Other("complete_recovery_keypair".to_string()))
    }

    fn key_storage_status(&self) -> Result<bingle_local::api::KeyStorageStatus, BingleError> {
        Err(BingleError::Other("key_storage_status".to_string()))
    }

    fn set_device_only(&self, _enabled: bool) -> Result<(), BingleError> {
        Err(BingleError::Other("set_device_only".to_string()))
    }

    fn mark_phrase_backed_up(&self) -> Result<(), BingleError> {
        Err(BingleError::Other("mark_phrase_backed_up".to_string()))
    }

    fn restore_stored_key(&mut self) -> Result<Keypair, BingleError> {
        Err(BingleError::Other("restore_stored_key".to_string()))
    }

    fn remove_key_from_device(&mut self) -> Result<(), BingleError> {
        Err(BingleError::Other("remove_key_from_device".to_string()))
    }

    fn delete_account(&mut self) -> Result<(), BingleError> {
        Err(BingleError::Other("delete_account".to_string()))
    }

    fn state_file_status(&self) -> StateFileStatus {
        StateFileStatus::NotLoaded
    }

    fn open_state_with_recovery_phrase(
        &mut self,
        _path: &str,
        _phrase: String,
    ) -> Result<Keypair, BingleError> {
        Err(BingleError::Other(
            "open_state_with_recovery_phrase".to_string(),
        ))
    }

    fn forget_state_key(&self) {}

    fn app_record(&self, _name: &str) -> Result<Option<String>, BingleError> {
        Ok(None)
    }

    fn set_app_record(&mut self, _name: &str, _json: String) -> Result<(), BingleError> {
        Ok(())
    }

    fn remove_app_record(&mut self, _name: &str) -> Result<(), BingleError> {
        Ok(())
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[test]
fn test_try_start_api_does_not_start_when_no_start_opts() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("ACTIVE");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: None, // no deferred start configured
        api_started: Arc::new(Mutex::new(true)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);
    // Should not attempt start since start_opts is None (already started)
    assert!(!*started_flag.lock().unwrap());
}

#[test]
fn test_try_start_api_does_not_start_when_keypair_not_active() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("None");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(StartOptions::new("".into())),
        api_started: Arc::new(Mutex::new(false)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);
    // Should not start because keypair status is "None"
    assert!(!*started_flag.lock().unwrap());
    assert!(!*state.api_started.lock().unwrap());
}

#[test]
fn test_try_start_api_does_not_start_when_keypair_unfunded() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("UNFUNDED");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(StartOptions::new("".into())),
        api_started: Arc::new(Mutex::new(false)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);
    assert!(!*started_flag.lock().unwrap());
    assert!(!*state.api_started.lock().unwrap());
}

#[test]
fn test_try_start_api_does_not_start_when_keypair_funded() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("FUNDED");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(StartOptions::new("".into())),
        api_started: Arc::new(Mutex::new(false)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);
    assert!(!*started_flag.lock().unwrap());
    assert!(!*state.api_started.lock().unwrap());
}

#[test]
fn test_try_start_api_starts_when_keypair_active() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("ACTIVE");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(StartOptions::new("".into())),
        api_started: Arc::new(Mutex::new(false)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);
    // Should have started because keypair is ACTIVE
    assert!(*started_flag.lock().unwrap());
    assert!(*state.api_started.lock().unwrap());
}

#[test]
fn test_try_start_api_does_not_start_twice() {
    let started_flag = Arc::new(Mutex::new(false));
    let api = TrackingMockBingleApi::new(started_flag.clone());
    let local_api = ControllableLocalApi::new("ACTIVE");

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(StartOptions::new("".into())),
        api_started: Arc::new(Mutex::new(true)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())), // already started
    };

    try_start_api(&state);
    // Should not call start() again since api_started is already true
    assert!(!*started_flag.lock().unwrap());
}

#[test]
fn test_try_start_api_sets_handle_and_passphrase_from_local_api() {
    let started_flag = Arc::new(Mutex::new(false));
    let captured_opts: Arc<Mutex<Option<StartOptions>>> = Arc::new(Mutex::new(None));
    let api = CapturingMockBingleApi::new(started_flag.clone(), captured_opts.clone());

    // Create a local API with a keypair already generated and status ACTIVE
    let mut local_api = ControllableLocalApi::new("ACTIVE");
    local_api.keypair = Some(Keypair {
        id: "ALGO_ADDRESS_123".to_string(),
        passphrase: "secret mnemonic phrase".to_string(),
    });

    // start_opts has empty handle and no passphrase (as parsed from CLI with --local)
    let base_opts = StartOptions::new("".into()); // handle is "", algo_passphrase is None

    let state = AppState {
        api: Arc::new(api),
        messages: Arc::new(Mutex::new(Vec::new())),
        local_api: Some(Arc::new(Mutex::new(
            Box::new(local_api) as Box<dyn BingleLocalApi>
        ))),
        local_file: None,
        start_opts: Some(base_opts),
        api_started: Arc::new(Mutex::new(false)),
        nat_type: Arc::new(Mutex::new("Unknown".to_string())),
    };

    try_start_api(&state);

    // API should have started
    assert!(*started_flag.lock().unwrap());

    // Verify the captured StartOptions have handle and passphrase from local API
    let opts = captured_opts.lock().unwrap();
    let opts = opts
        .as_ref()
        .expect("start() should have been called with options");
    assert_eq!(opts.handle, "test_handle");
    assert_eq!(
        opts.algo_passphrase,
        Some("secret mnemonic phrase".to_string())
    );
}
