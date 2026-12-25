use std::collections::{HashMap, HashSet};

use algo_ops::AlgoOps;
use bingle_core::api::bingle_api::{BingleError, SendFailureKind};
use bingle_local::api::{
    BingleLocalApi, Contact, ContactSource, Keypair, KeypairStatus, MailboxPoll,
    MailboxPollObserver, Message, MessagingSettings, StateFileStatus,
};

#[derive(Default)]
struct DummyLocal {
    keypair: Option<Keypair>,
    contacts: Vec<Contact>,
    blocked: HashSet<String>,
    messages: Vec<Message>,
}

impl BingleLocalApi for DummyLocal {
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
            passphrase: "TEST_PASSPHRASE".into(),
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

    fn ensure_local_migrated(&self) -> Result<Option<String>, BingleError> {
        Ok(None)
    }

    fn get_algo_ops(&self) -> Result<AlgoOps, BingleError> {
        let pass = self
            .keypair
            .as_ref()
            .map(|k| k.passphrase.clone())
            .ok_or_else(|| BingleError::Other("no keypair".to_string()))?;
        Ok(AlgoOps::new_for_algorand(Some(pass), None, None))
    }

    fn add_contact(
        &mut self,
        handle: String,
        id: String,
        _source: ContactSource,
    ) -> Result<(), BingleError> {
        let c = Contact {
            handle,
            id,
            fields: HashMap::new(),
        };
        self.contacts.push(c);
        Ok(())
    }

    fn block_contact(&mut self, id: String) -> Result<(), BingleError> {
        self.blocked.insert(id);
        Ok(())
    }

    fn unblock_contact(&mut self, id: String) -> Result<(), BingleError> {
        self.blocked.remove(&id);
        Ok(())
    }

    fn remove_contact(&mut self, id: String) -> Result<(), BingleError> {
        self.contacts.retain(|c| c.id != id);
        Ok(())
    }

    fn is_blocked(&self, id: &str) -> Result<bool, BingleError> {
        Ok(self.blocked.contains(id))
    }

    fn get_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        let v = self
            .contacts
            .iter()
            .filter(|c| !self.blocked.contains(&c.id))
            .cloned()
            .collect();
        Ok(v)
    }

    fn get_blocked_contacts(&self) -> Result<Vec<Contact>, BingleError> {
        let v = self
            .contacts
            .iter()
            .filter(|c| self.blocked.contains(&c.id))
            .cloned()
            .collect();
        Ok(v)
    }

    fn add_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        text: String,
        cipher_suite: Option<String>,
    ) -> Result<(), BingleError> {
        self.messages.push(Message {
            id: format!("dummy-{}", self.messages.len()),
            sender_handle,
            recipient_handles,
            timestamp,
            text,
            cipher_suite,
            protocol_version: None,
            key_exchange_group: None,
            progress: Some(1.0),
            failure_reason: None,
            failure_kind: None,
            sent_time: None,
            delivered_time: None,
            signature: None,
            delivery_route: None,
            store_and_forward_failure: None,
        });
        Ok(())
    }

    fn add_received_message(
        &mut self,
        sender_handle: String,
        recipient_handles: Vec<String>,
        timestamp: i64,
        message: &serde_json::Value,
    ) -> Result<bool, BingleError> {
        let text = message
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        self.add_message(sender_handle, recipient_handles, timestamp, text, None)
            .map(|()| true)
    }

    fn queue_message(
        &mut self,
        recipient_handles: Vec<String>,
        text: String,
    ) -> Result<(), BingleError> {
        let sender_handle = self.keypair_status()?.handle.unwrap_or_default();
        self.messages.push(Message {
            id: format!("dummy-{}", self.messages.len()),
            sender_handle,
            recipient_handles,
            timestamp: 999,
            text,
            cipher_suite: None,
            protocol_version: None,
            key_exchange_group: None,
            progress: Some(0.0),
            failure_reason: None,
            failure_kind: None,
            sent_time: None,
            delivered_time: None,
            signature: None,
            delivery_route: None,
            store_and_forward_failure: None,
        });
        Ok(())
    }

    fn update_message_status(
        &mut self,
        id: &str,
        progress: f32,
        failure_reason: Option<String>,
        failure_kind: Option<SendFailureKind>,
    ) -> Result<(), BingleError> {
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            m.progress = Some(progress);
            m.failure_reason = failure_reason;
            m.failure_kind = failure_kind;
        }
        Ok(())
    }

    fn get_pending_messages(&self) -> Result<Vec<Message>, BingleError> {
        Ok(self
            .messages
            .iter()
            .filter(|m| m.progress.is_some_and(|p| p < 1.0))
            .cloned()
            .collect())
    }

    fn get_messages(&self) -> Result<Vec<Message>, BingleError> {
        Ok(self.messages.clone())
    }

    fn poll_mailbox(&self) -> Result<Vec<Message>, BingleError> {
        // This dummy does no store-and-forward reading.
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
        // This dummy does no store-and-forward posting.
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
        match &self.keypair {
            Some(kp) => Ok(KeypairStatus {
                status: "ACTIVE".to_string(),
                id: Some(kp.id.clone()),
                handle: Some("test_handle".to_string()),
                required_algo: None,
                stale: false,
            }),
            None => Ok(KeypairStatus {
                status: "None".to_string(),
                id: None,
                handle: None,
                required_algo: None,
                stale: false,
            }),
        }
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
fn test_bingle_local_api_smoke() {
    let mut api = DummyLocal::default();

    // generate keypair
    let kp = api.generate_keypair().expect("keypair");
    assert_eq!(kp.id, "TEST_ID");

    // contacts
    api.add_contact("alice".into(), "ID_ALICE".into(), ContactSource::Manual)
        .unwrap();
    api.add_contact("bob".into(), "ID_BOB".into(), ContactSource::Received)
        .unwrap();
    api.block_contact("ID_BOB".into()).unwrap();

    let contacts = api.get_contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].handle, "alice");
    assert!(!api.is_blocked("ID_ALICE").unwrap());
    assert!(api.is_blocked("ID_BOB").unwrap());

    // messages
    api.add_message(
        "alice".into(),
        vec!["bob".into()],
        1_725_000_000_000,
        "hi".into(),
        None,
    )
    .unwrap();
    let msgs = api.get_messages().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "hi");

    // algo ops
    let ops = api.get_algo_ops().expect("ops");
    // We don't assume address presence; just ensure the struct exists
    let _ = ops; // suppress unused warning
}
