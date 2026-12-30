//! Mailbox envelopes this build can't read are kept, not lost (issue #750): a read removes a
//! message from the node, so an envelope in a newer version is kept in the state file and opened
//! after an update. Junk can be posted with any version byte, so what is kept is limited: a version
//! within reach, a size, a count, and an age.

use std::path::PathBuf;

use bingle_core::crypto::sealed_envelope::{self, EnvelopeOpenError, seal_from_private_key};
use bingle_core::util::deprecation::now_secs;
use bingle_local::api::{
    BingleApiLocalImpl, BingleLocalApi, HELD_ENVELOPE_DAYS, LocalApiConfig,
    MAX_HELD_ENVELOPE_BYTES, MAX_HELD_ENVELOPE_VERSION, MAX_HELD_ENVELOPES, MailboxConfig,
    worth_keeping,
};
use bingle_test::temp_file_helpers::project_tmp_dir_path;

const TEST_MNEMONIC: &str = "square flat curtain negative three april hobby culture unit fit drip bronze cactus stage vault pluck captain nation pond pizza grief domain coin abstract path";
const SENDER_KEY: [u8; 32] = [7; 32];
const DAY: u64 = 86_400;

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

/// An envelope in `version`, which this build doesn't read, as a newer sender would write.
fn in_version(recipient: [u8; 32], version: u8) -> Vec<u8> {
    let mut bytes = readable(recipient, "from a newer app");
    bytes[0] = version;
    bytes
}

/// A state directory, removed afterwards.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        Self(project_tmp_dir_path(name))
    }

    fn path(&self) -> String {
        self.0
            .join("state.json")
            .to_str()
            .expect("utf-8")
            .to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_kept_envelope_this_build_reads_is_opened_at_the_next_poll() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&readable(public, "kept for an update"), now_secs());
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
fn a_kept_version_2_envelope_opens_after_the_update() {
    // A reader from #750 kept a version 2 envelope it couldn't read; this build reads it.
    let (api, public) = receiver();
    let v2 = sealed_envelope::seal_v2_from_private_key(
        SENDER_KEY,
        public,
        1_700_000_000_000,
        "sent in version 2",
    )
    .expect("seal v2");
    api.hold_envelope_for_tests(&v2, now_secs());

    let poll = api.poll_mailbox_outcome().expect("poll");
    assert_eq!(poll.messages.len(), 1);
    assert_eq!(poll.messages[0].text, "sent in version 2");
    assert_eq!(api.held_envelope_count(), 0);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn an_envelope_in_a_newer_version_stays_kept() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&in_version(public, 3), now_secs());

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
fn only_a_newer_version_within_reach_and_size_is_worth_keeping() {
    let small = vec![0u8; 100];
    let large = vec![0u8; MAX_HELD_ENVELOPE_BYTES + 1];
    let unknown = EnvelopeOpenError::UnknownVersion;
    assert!(worth_keeping(&unknown(3), &small));
    assert!(worth_keeping(&unknown(MAX_HELD_ENVELOPE_VERSION), &small));
    // Too far ahead, or not ahead at all: junk. This build reads version 2.
    assert!(!worth_keeping(
        &unknown(MAX_HELD_ENVELOPE_VERSION + 1),
        &small
    ));
    assert!(!worth_keeping(&unknown(0), &small));
    assert!(!worth_keeping(&unknown(2), &small));
    // Too large.
    assert!(!worth_keeping(&unknown(3), &large));
    // Version 1 carries only suite 0x0001, so an unknown suite in it is junk.
    assert!(!worth_keeping(
        &EnvelopeOpenError::UnknownSuite(0x0003),
        &small
    ));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn junk_with_a_far_version_is_dropped_at_the_next_poll() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&in_version(public, 0xff), now_secs());
    let poll = api.poll_mailbox_outcome().expect("poll");
    assert!(poll.messages.is_empty());
    assert_eq!(api.held_envelope_count(), 0);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_kept_envelope_expires_and_a_retry_keeps_its_age() {
    let dir = Dir::new("held-envelopes-expiry");
    let (api, public) = receiver();
    let now = now_secs();
    // Kept long ago: dropped at the next poll.
    api.hold_envelope_for_tests(&in_version(public, 3), now - HELD_ENVELOPE_DAYS * DAY);
    // Kept almost as long ago: kept, with its original time.
    let nearly = now - HELD_ENVELOPE_DAYS * DAY + DAY;
    api.hold_envelope_for_tests(&in_version(public, 4), nearly);

    api.poll_mailbox_outcome().expect("poll");
    assert_eq!(api.held_envelope_count(), 1);
    api.save(&dir.path()).expect("save");
    let saved = std::fs::read_to_string(dir.path()).expect("read state file");
    assert!(
        saved.contains(&format!("\"kept_at\": {nearly}")),
        "the retry kept the first time it was kept"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
fn kept_envelopes_survive_save_and_load() {
    let dir = Dir::new("held-envelopes");
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&in_version(public, 3), now_secs());
    api.save(&dir.path()).expect("save");

    let (mut fresh, _) = receiver();
    fresh.load(&dir.path()).expect("load");
    assert_eq!(fresh.held_envelope_count(), 1);

    // An empty list is left out of the file.
    let (empty, _) = receiver();
    empty.save(&dir.path()).expect("save");
    let saved = std::fs::read_to_string(dir.path()).expect("read state file");
    assert!(!saved.contains("held_envelopes"));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn at_most_the_cap_is_kept_dropping_the_oldest() {
    let (api, public) = receiver();
    api.hold_envelope_for_tests(&readable(public, "the oldest"), now_secs());
    for _ in 0..MAX_HELD_ENVELOPES {
        api.hold_envelope_for_tests(&in_version(public, 3), now_secs());
    }
    assert_eq!(api.held_envelope_count(), MAX_HELD_ENVELOPES);
    // The oldest, the only one this build reads, was dropped.
    let poll = api.poll_mailbox_outcome().expect("poll");
    assert!(poll.messages.is_empty());
}
