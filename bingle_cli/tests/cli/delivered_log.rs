// Unit tests for the record of messages `logclient` has handed on (bingle_cli::delivered_log,
// issue #724).
use bingle_cli::delivered_log::{DELIVERED_EXPIRY_MILLIS, DeliveredLog, copy_key};
use bingle_local::api::bingle_local_api::Message;

const SENT: i64 = 1_700_000_000_123;
const NOW: i64 = 1_800_000_000_000;

fn message(id: &str, sender: &str, text: &str, sent_time: Option<i64>) -> Message {
    Message {
        id: id.to_string(),
        sender_handle: sender.to_string(),
        recipient_handles: vec!["support-desk".to_string()],
        timestamp: SENT + 1_000,
        text: text.to_string(),
        cipher_suite: None,
        protocol_version: None,
        key_exchange_group: None,
        progress: Some(1.0),
        failure_reason: None,
        failure_kind: None,
        sent_time,
        delivered_time: None,
        signature: Some("c2lnbmF0dXJl".to_string()),
        delivery_route: None,
        store_and_forward_failure: None,
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn two_copies_share_a_copy_key() {
    let live = message("live-id", "bob", "hello", Some(SENT));
    let mailbox = message("mailbox-id", "bob", "hello", Some(SENT));
    let key = copy_key(&live.sender_handle, live.sent_time, &live.text).expect("key");
    assert_eq!(
        Some(key.clone()),
        copy_key(&mailbox.sender_handle, mailbox.sent_time, &mailbox.text)
    );
    assert_eq!(key.len(), 64);
    assert!(!key.contains("hello") && !key.contains("bob"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_copy_key_changes_with_sender_time_and_text() {
    let key = copy_key("bob", Some(SENT), "hello");
    assert_ne!(key, copy_key("carol", Some(SENT), "hello"));
    assert_ne!(key, copy_key("bob", Some(SENT + 1), "hello"));
    assert_ne!(key, copy_key("bob", Some(SENT), "hello!"));
    // The separators keep the fields apart.
    assert_ne!(
        copy_key("bob1", Some(23), "x"),
        copy_key("bob", Some(123), "x")
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_message_without_a_send_time_has_no_copy_key() {
    assert_eq!(copy_key("bob", None, "hello"), None);

    let mut log = DeliveredLog::new();
    let unsigned = message("old-client", "bob", "hello", None);
    log.add(&unsigned, NOW);
    assert_eq!(log.entries()[0].key, None);
    assert!(!log.holds_copy_of(&unsigned, NOW));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_copy_is_held_until_the_entry_expires() {
    let mut log = DeliveredLog::new();
    log.add(&message("live-id", "bob", "hello", Some(SENT)), NOW);
    let copy = message("mailbox-id", "bob", "hello", Some(SENT));

    assert!(log.holds_copy_of(&copy, NOW));
    assert!(log.holds_copy_of(&copy, NOW + DELIVERED_EXPIRY_MILLIS - 1));
    assert!(!log.holds_copy_of(&copy, NOW + DELIVERED_EXPIRY_MILLIS));
    assert!(!log.holds_copy_of(&message("x", "bob", "other", Some(SENT)), NOW));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn expire_drops_only_old_entries() {
    let mut log = DeliveredLog::new();
    log.add(&message("old", "bob", "a", Some(SENT)), NOW);
    log.add(&message("new", "bob", "b", Some(SENT)), NOW + 1_000);

    assert_eq!(log.expire(NOW + DELIVERED_EXPIRY_MILLIS), 1);
    let ids: Vec<&str> = log.entries().iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec!["new"]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_record_keeps_only_ids_keys_and_times() {
    let mut log = DeliveredLog::new();
    log.add(
        &message("live-id", "bob", "a secret report", Some(SENT)),
        NOW,
    );
    log.add(&message("old-client", "carol", "no time", None), NOW + 1);

    let record = log.record();
    for absent in [
        "a secret report",
        "bob",
        "carol",
        "c2lnbmF0dXJl",
        "support-desk",
    ] {
        assert!(!record.contains(absent), "{absent} in {record}");
    }

    let restored = DeliveredLog::restore(&record).expect("restore");
    assert_eq!(restored.entries(), log.entries());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_unreadable_record_is_an_error() {
    for bad in [
        "not json",
        "{}",
        r#"{"entries":[{"time":1}]}"#,
        r#"{"entries":[{"id":"x"}]}"#,
    ] {
        assert!(DeliveredLog::restore(bad).is_err(), "{bad}");
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn trim_to_drops_the_oldest_entries_until_the_record_fits() {
    let mut log = DeliveredLog::new();
    for i in 0..100 {
        log.add(
            &message(&format!("id-{i:03}"), "bob", "x", Some(SENT + i)),
            NOW + i,
        );
    }
    let full = log.record().len();
    assert_eq!(log.trim_to(full), 0);

    let dropped = log.trim_to(full / 2);

    assert!(log.record().len() <= full / 2);
    assert!((50..100).contains(&dropped), "{dropped}");
    assert_eq!(log.entries().last().map(|e| e.id.as_str()), Some("id-099"));
    assert_eq!(log.entries()[0].id, format!("id-{dropped:03}"));
    assert_eq!(log.trim_to(0), 100 - dropped);
}
