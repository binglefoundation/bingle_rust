// The format choice: no silent downgrade (issue #750).

use bingle_core::crypto::format_choice::{
    Choice, ENVELOPE_PREFERENCE, EnvelopeFormat, NO_PUBLISHED_SUITES, SendFormat, choose,
    choose_envelope,
};
use bingle_core::util::deprecation::{
    FormatId, Replacement, STOP_ACCEPTING_DAYS, STOP_INITIATING_DAYS,
};

const DAY: u64 = 86_400;
const NOW: u64 = 1_800_000_000;
/// The post-quantum suite, X-Wing.
const PQ: u16 = 0x0003;

/// Two envelope formats, as after #751: version 2 sealed to a published X-Wing key, and version 1
/// sealed to the key derived from the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Env {
    V1,
    V2Pq,
}

impl SendFormat for Env {
    fn rank(self) -> u32 {
        match self {
            Env::V1 => 1,
            Env::V2Pq => 2,
        }
    }

    fn needs_published_key(self) -> Option<u16> {
        match self {
            Env::V1 => None,
            Env::V2Pq => Some(PQ),
        }
    }

    fn retires_as(self) -> Option<FormatId> {
        match self {
            Env::V1 => Some(FormatId::EnvelopeV1),
            Env::V2Pq => None,
        }
    }
}

const PREFERENCE: &[Env] = &[Env::V2Pq, Env::V1];
const NONE: Option<&[u16]> = Some(&[]);
const WITH_PQ: Option<&[u16]> = Some(&[PQ]);

/// Version 1 was replaced `days_ago` days before NOW.
fn v1_replaced(days_ago: u64) -> [Replacement; 1] {
    [Replacement {
        format: FormatId::EnvelopeV1,
        live_since: NOW - days_ago * DAY,
        issue: 1,
    }]
}

#[test]
fn a_recipient_with_no_published_key_gets_the_derived_key_format() {
    assert_eq!(
        choose(PREFERENCE, NONE, None, &[], NOW),
        Choice::Use(Env::V1)
    );
}

#[test]
fn a_recipient_with_a_published_key_gets_its_format() {
    assert_eq!(
        choose(PREFERENCE, WITH_PQ, None, &[], NOW),
        Choice::Use(Env::V2Pq)
    );
    // A key for a suite we don't send changes nothing.
    assert_eq!(
        choose(PREFERENCE, Some(&[0x0002]), None, &[], NOW),
        Choice::Use(Env::V1)
    );
}

#[test]
fn a_pinned_format_is_never_lowered() {
    // The recipient was sent version 2 before, and its key now can't be found.
    let pinned = Some(Env::V2Pq.rank());
    assert_eq!(
        choose(PREFERENCE, NONE, pinned, &[], NOW),
        Choice::NeedsUpdate
    );
    assert_eq!(
        choose(PREFERENCE, WITH_PQ, pinned, &[], NOW),
        Choice::Use(Env::V2Pq)
    );
}

#[test]
fn unreadable_keys_use_only_a_pinned_format_that_needs_none() {
    // Pinned to version 1: it needs no published key, so it is used.
    assert_eq!(
        choose(PREFERENCE, None, Some(Env::V1.rank()), &[], NOW),
        Choice::Use(Env::V1)
    );
    // Pinned to version 2: its key is needed, so the message waits.
    assert_eq!(
        choose(PREFERENCE, None, Some(Env::V2Pq.rank()), &[], NOW),
        Choice::Wait
    );
    // Nothing pinned: wait rather than guess, which could be a downgrade.
    assert_eq!(choose(PREFERENCE, None, None, &[], NOW), Choice::Wait);
}

#[test]
fn a_format_that_may_no_longer_be_initiated_is_never_chosen() {
    // Replaced, before the first cut-off: still sent to a recipient with no published key.
    let early = v1_replaced(STOP_INITIATING_DAYS - 1);
    assert_eq!(
        choose(PREFERENCE, NONE, None, &early, NOW),
        Choice::Use(Env::V1)
    );
    for days in [STOP_INITIATING_DAYS, STOP_ACCEPTING_DAYS] {
        let late = v1_replaced(days);
        // Past the first cut-off: a recipient with no published key needs to update.
        assert_eq!(
            choose(PREFERENCE, NONE, None, &late, NOW),
            Choice::NeedsUpdate
        );
        // Pinned to it with the keys unreadable: wait.
        assert_eq!(
            choose(PREFERENCE, None, Some(Env::V1.rank()), &late, NOW),
            Choice::Wait
        );
        // The replacement is still used.
        assert_eq!(
            choose(PREFERENCE, WITH_PQ, None, &late, NOW),
            Choice::Use(Env::V2Pq)
        );
    }
}

#[test]
fn this_build_sends_envelope_version_1() {
    assert_eq!(ENVELOPE_PREFERENCE, &[EnvelopeFormat::V1X25519]);
    let v1 = Choice::Use(EnvelopeFormat::V1X25519);
    assert_eq!(choose_envelope(Some(NO_PUBLISHED_SUITES), None, NOW), v1);
    assert_eq!(choose_envelope(None, None, NOW), Choice::Wait);
    let pinned = Some(EnvelopeFormat::V1X25519.rank());
    assert_eq!(choose_envelope(None, pinned, NOW), v1);
}
