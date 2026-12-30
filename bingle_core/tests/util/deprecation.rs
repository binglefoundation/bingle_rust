// The deprecation policy in code (issue #753): format replacements and their cut-offs, and new
// formats' start dates (issue #751).

use bingle_core::util::deprecation::{
    FormatId, FormatStanding, REPLACEMENTS, Replacement, START_INITIATING_DAYS, STARTS,
    STOP_ACCEPTING_DAYS, STOP_INITIATING_DAYS, Start, format_standing, format_standing_in,
    may_start, may_start_in, now_secs,
};

const DAY: u64 = 86_400;
const LIVE: u64 = 1_800_000_000;

fn envelope() -> Replacement {
    Replacement {
        format: FormatId::EnvelopeV1,
        live_since: LIVE,
        issue: 1,
    }
}

#[test]
fn the_cut_offs_count_from_the_replacement() {
    let r = envelope();
    assert!(r.stop_initiating_at() < r.stop_accepting_at());
    assert_eq!(r.stop_initiating_at(), LIVE + STOP_INITIATING_DAYS * DAY);
    assert_eq!(r.stop_accepting_at(), LIVE + STOP_ACCEPTING_DAYS * DAY);
}

#[test]
fn a_replaced_format_is_retired_in_steps() {
    let r = envelope();
    let at = |now| format_standing_in(&[r], FormatId::EnvelopeV1, now);
    let replaced = FormatStanding::Replaced {
        stop_initiating_at: r.stop_initiating_at(),
        stop_accepting_at: r.stop_accepting_at(),
    };
    assert_eq!(at(LIVE), replaced);
    assert_eq!(at(r.stop_initiating_at() - 1), replaced);
    assert_eq!(
        at(r.stop_initiating_at()),
        FormatStanding::AcceptOnly {
            stop_accepting_at: r.stop_accepting_at()
        }
    );
    assert_eq!(at(r.stop_accepting_at()), FormatStanding::Retired);
}

#[test]
fn the_standing_says_what_a_node_may_do() {
    let r = envelope();
    let replaced = r.standing(LIVE);
    let accept_only = r.standing(r.stop_initiating_at());
    let retired = r.standing(r.stop_accepting_at());
    assert!(FormatStanding::InUse.may_initiate() && FormatStanding::InUse.may_accept());
    assert!(replaced.may_initiate() && replaced.may_accept());
    assert!(!accept_only.may_initiate() && accept_only.may_accept());
    assert!(!retired.may_initiate() && !retired.may_accept());
}

#[test]
fn a_format_without_a_replacement_is_in_use() {
    assert_eq!(
        format_standing_in(&[envelope()], FormatId::UntypedSignature, u64::MAX),
        FormatStanding::InUse
    );
}

#[test]
fn format_ids_are_the_registered_ones() {
    for f in FormatId::ALL {
        assert_eq!(FormatId::from_id(f.id()), Some(f));
    }
    assert_eq!(FormatId::EnvelopeV1.id(), 0x0001);
    assert_eq!(FormatId::UntypedSignature.id(), 0x0002);
    assert_eq!(FormatId::SidewinderUntypedTransaction.id(), 0x0003);
    assert_eq!(FormatId::EnvelopeV2.id(), 0x0004);
    assert_eq!(FormatId::from_id(0x0005), None);
}

#[test]
fn a_new_format_starts_after_the_app_that_reads_it_is_live() {
    let start = Start {
        format: FormatId::EnvelopeV2,
        readable_since: LIVE,
        issue: 1,
    };
    assert_eq!(
        start.start_initiating_at(),
        LIVE + START_INITIATING_DAYS * DAY
    );
    // As long as an old format is still initiated once replaced.
    assert_eq!(START_INITIATING_DAYS, STOP_INITIATING_DAYS);
    let at = |now| may_start_in(&[start], FormatId::EnvelopeV2, now);
    assert!(!at(LIVE));
    assert!(!at(start.start_initiating_at() - 1));
    assert!(at(start.start_initiating_at()));
    // A format with no start date is never started.
    assert!(!may_start_in(&[], FormatId::EnvelopeV2, u64::MAX));
}

#[test]
fn the_start_dates_in_force_are_well_formed() {
    for (i, s) in STARTS.iter().enumerate() {
        assert_ne!(s.issue, 0, "{s:?} has no tracking issue");
        assert!(
            STARTS[..i].iter().all(|o| o.format != s.format),
            "{s:?} twice"
        );
        assert_eq!(
            may_start(s.format, now_secs()),
            now_secs() >= s.start_initiating_at()
        );
    }
}

#[test]
fn the_replacements_in_force_are_well_formed() {
    for (i, r) in REPLACEMENTS.iter().enumerate() {
        // Each entry has an issue that tracks its dates (see the policy).
        assert_ne!(r.issue, 0, "{r:?} has no tracking issue");
        assert!(
            REPLACEMENTS[..i].iter().all(|o| o.format != r.format),
            "{r:?} twice"
        );
        // The table and the standing agree.
        assert_eq!(
            format_standing(r.format, now_secs()),
            r.standing(now_secs())
        );
    }
}
