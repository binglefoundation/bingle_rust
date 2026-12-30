// The format choice: no silent downgrade (issue #750), and new formats only from their start date
// (issue #751).

use bingle_core::crypto::format_choice::{
    Choice, ENVELOPE_PREFERENCE, EnvelopeFormat, FormatDates, NO_PUBLISHED_SUITES, SendFormat,
    choose, choose_envelope,
};
use bingle_core::util::deprecation::{
    FormatId, Replacement, START_INITIATING_DAYS, STOP_ACCEPTING_DAYS, STOP_INITIATING_DAYS, Start,
};

const DAY: u64 = 86_400;
const NOW: u64 = 1_800_000_000;
/// The post-quantum suite, X-Wing.
const PQ: u16 = 0x0003;

/// Three envelope formats, as after #793: version 2 sealed to a published X-Wing key, version 2
/// sealed to the key derived from the address (gated by a start date), and version 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Env {
    V1,
    V2,
    V2Pq,
}

impl SendFormat for Env {
    fn rank(self) -> u32 {
        match self {
            Env::V1 => 1,
            Env::V2 => 2,
            Env::V2Pq => 3,
        }
    }

    fn needs_published_key(self) -> Option<u16> {
        match self {
            Env::V1 | Env::V2 => None,
            Env::V2Pq => Some(PQ),
        }
    }

    fn retires_as(self) -> Option<FormatId> {
        match self {
            Env::V1 => Some(FormatId::EnvelopeV1),
            Env::V2 | Env::V2Pq => None,
        }
    }

    fn starts_as(self) -> Option<FormatId> {
        match self {
            Env::V1 | Env::V2Pq => None,
            Env::V2 => Some(FormatId::EnvelopeV2),
        }
    }
}

const PREFERENCE: &[Env] = &[Env::V2Pq, Env::V2, Env::V1];
const NONE: Option<&[u16]> = Some(&[]);
const WITH_PQ: Option<&[u16]> = Some(&[PQ]);
/// No replacements or start dates.
const NO_DATES: FormatDates<'static> = FormatDates {
    replacements: &[],
    starts: &[],
};

/// Version 1 was replaced `days_ago` days before NOW.
fn v1_replaced(days_ago: u64) -> [Replacement; 1] {
    [Replacement {
        format: FormatId::EnvelopeV1,
        live_since: NOW - days_ago * DAY,
        issue: 1,
    }]
}

/// The app reading version 2 went live `days_ago` days before NOW.
fn v2_readable(days_ago: u64) -> [Start; 1] {
    [Start {
        format: FormatId::EnvelopeV2,
        readable_since: NOW - days_ago * DAY,
        issue: 1,
    }]
}

fn starts(starts: &[Start]) -> FormatDates<'_> {
    FormatDates {
        replacements: &[],
        starts,
    }
}

fn replacements(replacements: &[Replacement]) -> FormatDates<'_> {
    FormatDates {
        replacements,
        starts: &[],
    }
}

#[test]
fn a_recipient_with_no_published_key_gets_the_derived_key_format() {
    assert_eq!(
        choose(PREFERENCE, NONE, None, NO_DATES, NOW),
        Choice::Use(Env::V1)
    );
}

#[test]
fn a_recipient_with_a_published_key_gets_its_format() {
    assert_eq!(
        choose(PREFERENCE, WITH_PQ, None, NO_DATES, NOW),
        Choice::Use(Env::V2Pq)
    );
    // A key for a suite we don't send changes nothing.
    assert_eq!(
        choose(PREFERENCE, Some(&[0x0002]), None, NO_DATES, NOW),
        Choice::Use(Env::V1)
    );
}

#[test]
fn a_pinned_format_is_never_lowered() {
    // The recipient was sent the X-Wing format before, and its key now can't be found.
    let pinned = Some(Env::V2Pq.rank());
    assert_eq!(
        choose(PREFERENCE, NONE, pinned, NO_DATES, NOW),
        Choice::NeedsUpdate
    );
    assert_eq!(
        choose(PREFERENCE, WITH_PQ, pinned, NO_DATES, NOW),
        Choice::Use(Env::V2Pq)
    );
}

#[test]
fn unreadable_keys_use_only_a_pinned_format_that_needs_none() {
    // Pinned to version 1: it needs no published key, so it is used.
    assert_eq!(
        choose(PREFERENCE, None, Some(Env::V1.rank()), NO_DATES, NOW),
        Choice::Use(Env::V1)
    );
    // Pinned to the X-Wing format: its key is needed, so the message waits.
    assert_eq!(
        choose(PREFERENCE, None, Some(Env::V2Pq.rank()), NO_DATES, NOW),
        Choice::Wait
    );
    // Nothing pinned: wait rather than guess, which could be a downgrade.
    assert_eq!(choose(PREFERENCE, None, None, NO_DATES, NOW), Choice::Wait);
}

#[test]
fn a_format_that_may_no_longer_be_initiated_is_never_chosen() {
    // Replaced, before the first cut-off: still sent to a recipient with no published key.
    let early = v1_replaced(STOP_INITIATING_DAYS - 1);
    assert_eq!(
        choose(PREFERENCE, NONE, None, replacements(&early), NOW),
        Choice::Use(Env::V1)
    );
    for days in [STOP_INITIATING_DAYS, STOP_ACCEPTING_DAYS] {
        let late = v1_replaced(days);
        // Past the first cut-off: a recipient with no published key needs to update.
        assert_eq!(
            choose(PREFERENCE, NONE, None, replacements(&late), NOW),
            Choice::NeedsUpdate
        );
        // Pinned to it with the keys unreadable: wait.
        assert_eq!(
            choose(
                PREFERENCE,
                None,
                Some(Env::V1.rank()),
                replacements(&late),
                NOW
            ),
            Choice::Wait
        );
        // The replacement is still used.
        assert_eq!(
            choose(PREFERENCE, WITH_PQ, None, replacements(&late), NOW),
            Choice::Use(Env::V2Pq)
        );
    }
}

#[test]
fn a_new_format_is_not_initiated_before_its_start_date() {
    // No start date set: never initiated.
    assert_eq!(
        choose(PREFERENCE, NONE, None, NO_DATES, NOW),
        Choice::Use(Env::V1)
    );
    // The day before it starts: still version 1.
    let before = v2_readable(START_INITIATING_DAYS - 1);
    assert_eq!(
        choose(PREFERENCE, NONE, None, starts(&before), NOW),
        Choice::Use(Env::V1)
    );
    // On the day it starts, and after: version 2.
    for days in [START_INITIATING_DAYS, START_INITIATING_DAYS + 100] {
        let after = v2_readable(days);
        assert_eq!(
            choose(PREFERENCE, NONE, None, starts(&after), NOW),
            Choice::Use(Env::V2)
        );
        // A published X-Wing key still wins.
        assert_eq!(
            choose(PREFERENCE, WITH_PQ, None, starts(&after), NOW),
            Choice::Use(Env::V2Pq)
        );
    }
}

#[test]
fn a_pin_to_a_started_format_is_never_lowered() {
    let after = v2_readable(START_INITIATING_DAYS);
    let pinned = Some(Env::V2.rank());
    assert_eq!(
        choose(PREFERENCE, NONE, pinned, starts(&after), NOW),
        Choice::Use(Env::V2)
    );
    // Keys unreadable: version 2 needs none, so it is used.
    assert_eq!(
        choose(PREFERENCE, None, pinned, starts(&after), NOW),
        Choice::Use(Env::V2)
    );
}

#[test]
fn this_build_prefers_version_2_from_its_start_date() {
    assert_eq!(
        ENVELOPE_PREFERENCE,
        &[EnvelopeFormat::V2X25519, EnvelopeFormat::V1X25519]
    );
    assert_eq!(
        EnvelopeFormat::V2X25519.starts_as(),
        Some(FormatId::EnvelopeV2)
    );
    assert_eq!(EnvelopeFormat::V2X25519.needs_published_key(), None);
    let after = v2_readable(START_INITIATING_DAYS);
    assert_eq!(
        choose(ENVELOPE_PREFERENCE, NONE, None, starts(&after), NOW),
        Choice::Use(EnvelopeFormat::V2X25519)
    );
}

#[test]
fn this_build_sends_envelope_version_1_until_a_start_date_is_set() {
    let v1 = Choice::Use(EnvelopeFormat::V1X25519);
    assert_eq!(choose_envelope(Some(NO_PUBLISHED_SUITES), None, NOW), v1);
    assert_eq!(choose_envelope(None, None, NOW), Choice::Wait);
    let pinned = Some(EnvelopeFormat::V1X25519.rank());
    assert_eq!(choose_envelope(None, pinned, NOW), v1);
}
