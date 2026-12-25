//! Mailbox envelopes this build can't read are kept, not lost (issue #750): a read removes a
//! message from the node, so an envelope in a newer version or suite is kept in the state file and
//! opened after an update.

use std::path::PathBuf;

use bingle_core::crypto::sealed_envelope::seal_from_private_key;
use bingle_local::api::{
    BingleApiLocalImpl, BingleLocalApi, LocalApiConfig, MAX_HELD_ENVELOPES, MailboxConfig,
};
use bingle_test::temp_file_helpers::project_tmp_dir_path;

const TEST_MNEMONIC: &str = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";
const SENDER_KEY: [u8; 32] = [7; 32];

/// A local API with the test keypair, the receive gate on, and a node configured that nothing
/// answers for, so a poll reads nothing from a node.
fn receiver() -> (BingleApiLocalImpl, [u8; 32]) {
    let config = LocalApiConfig {
        sidewinder: Some(MailboxConfig::discovered(1)),
        store_and_forward_receive: true,
        ..LocalApiConfig::default()
    };
    let mut api = BingleApiLocalImpl::new(config);
    let kp = api
        .import_keypair(TEST_MNEMONIC.to_string())
        .expect("import test keypair");
    let public = algo_ops::address_to_byte_key(&kp.id).expect("public key");
    (api, public)
}

/// An envelope this build reads, sealed to `recipient`.
fn readable(recipient: [u8; 32], text: &str) -> Vec<u8> {
    seal_from_private_key(SENDER_KEY, recipient, 1_700_000_000_000, text).expect("seal")
}

/// An envelope in a version this build doesn't read, as a newer sender would write.
fn newer_version(recipient: [u8; 32]) -> Vec<u8> {
    let mut bytes = readable(recipient, "from a newer app");
    bytes[0] = 0x02;
    bytes
}

/// A state directory, removed afterwards.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_kept_envelope_this_build_reads_is_opened_at_the_next_poll() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&readable(public, "kept for an update"));
    assert_eq!(api.held_envelope_count(), 1);

    // No node answers, but kept envelopes need none.
    let poll = api.poll_mailbox_outcome().expect("poll");
    assert_eq!(poll.messages.len(), 1);
    assert_eq!(poll.messages[0].text, "kept for an update");
    assert_eq!(poll.held, 0);
    assert_eq!(api.held_envelope_count(), 0);
    assert_eq!(
        api.get_messages().expect("messages").len(),
        1,
        "it is stored"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn an_envelope_this_build_cant_read_stays_kept() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&newer_version(public));

    let poll = api.poll_mailbox_outcome().expect("poll");
    assert!(poll.messages.is_empty());
    assert_eq!(
        api.held_envelope_count(),
        1,
        "it is kept again, not dropped"
    );
    assert!(api.get_messages().expect("messages").is_empty());
}

#[test]
#[cfg(not(target_os = "ios"))]
fn kept_envelopes_survive_save_and_load() {
    let dir = Dir(project_tmp_dir_path("held-envelopes"));
    let path = dir
        .0
        .join("state.json")
        .to_str()
        .expect("utf-8")
        .to_string();
    let (api, public) = receiver();
    let newer = newer_version(public);
    api.hold_envelope_for_tests(&newer);
    api.save(&path).expect("save");

    let (mut fresh, _) = receiver();
    fresh.load(&path).expect("load");
    assert_eq!(fresh.held_envelope_count(), 1);

    // An empty list is left out of the file.
    let (empty, _) = receiver();
    empty.save(&path).expect("save");
    let saved = std::fs::read_to_string(&path).expect("read state file");
    assert!(!saved.contains("held_envelopes"));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn at_most_the_cap_is_kept_dropping_the_oldest() {
    let (api, public) = receiver();
    let first = readable(public, "the oldest");
    api.hold_envelope_for_tests(&first);
    for _ in 0..MAX_HELD_ENVELOPES {
        api.hold_envelope_for_tests(&newer_version(public));
    }
    assert_eq!(api.held_envelope_count(), MAX_HELD_ENVELOPES);
    // The oldest, the only one this build reads, was dropped.
    let poll = api.poll_mailbox_outcome().expect("poll");
    assert!(poll.messages.is_empty());
}
