//! Choosing the format to send a recipient, with no silent downgrade (issue #750).
//!
//! A store-and-forward envelope is sealed while the recipient is offline, so there is no handshake
//! to agree a format. What the recipient can read follows from the keys it has published: suite
//! `0x0001` uses a key derived from its address, which every recipient has, and a suite whose key
//! can't be derived (the post-quantum suite, #793) can be sealed only to a recipient that has
//! published a key for it. So a published key is the recipient's capability, and no separate
//! record is kept.
//!
//! The choice is a pure function of:
//! - the suites the recipient has published keys for (`None` when that can't be read right now);
//! - the sender's own preference order, best first;
//! - the highest format this sender has used with this recipient (its rank, pinned and never
//!   lowered);
//! - the deprecation policy (#753): a format a node may no longer initiate with is never chosen,
//!   and nor is a new format before its start date (#751).

use crate::util::deprecation::{
    FormatId, REPLACEMENTS, Replacement, STARTS, Start, format_standing_in, may_start_in,
};

/// A format a sender can choose.
pub trait SendFormat: Copy + Eq {
    /// The format's rank: a newer format ranks higher. The highest rank used with a recipient is
    /// pinned, and the sender never goes below it.
    fn rank(self) -> u32;
    /// The suite whose published key the format seals to, or `None` when it needs no published key
    /// (the key is derived from the recipient's address).
    fn needs_published_key(self) -> Option<u16>;
    /// The format the deprecation policy retires it as, if it can be retired.
    fn retires_as(self) -> Option<FormatId>;
    /// The format whose start date gates it, if an older reader can't read it: it is initiated only
    /// once that date has passed.
    fn starts_as(self) -> Option<FormatId>;
}

/// The outcome of a format choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice<F> {
    /// Send with this format.
    Use(F),
    /// What the recipient has published can't be read now, and the pinned format can't be used
    /// without it: keep the message and try again later.
    Wait,
    /// Nothing the recipient can read may be sent: it needs to update its app.
    NeedsUpdate,
}

/// The dates a choice is made under: the replacements and start dates in force.
#[derive(Debug, Clone, Copy)]
pub struct FormatDates<'a> {
    /// The replacements, whose cut-offs retire old formats.
    pub replacements: &'a [Replacement],
    /// The start dates of new formats.
    pub starts: &'a [Start],
}

impl FormatDates<'static> {
    /// The dates in force in this build.
    pub const IN_FORCE: FormatDates<'static> = FormatDates {
        replacements: REPLACEMENTS,
        starts: STARTS,
    };
}

/// Choose a format from `preference` (best first) for a recipient that has published keys for
/// `published_suites` (`None`: they can't be read now), never ranking below `pinned`, under
/// `dates` at `now` (Unix seconds).
pub fn choose<F: SendFormat>(
    preference: &[F],
    published_suites: Option<&[u16]>,
    pinned: Option<u32>,
    dates: FormatDates<'_>,
    now: u64,
) -> Choice<F> {
    let may_initiate = |f: F| {
        f.retires_as()
            .is_none_or(|id| format_standing_in(dates.replacements, id, now).may_initiate())
            && f.starts_as()
                .is_none_or(|id| may_start_in(dates.starts, id, now))
    };
    let floor = pinned.unwrap_or(0);
    let found = match published_suites {
        // Without what the recipient published, only the pinned format may be used, and only if
        // it needs no published key: sending anything else could be a downgrade.
        None => preference.iter().copied().find(|&f| {
            Some(f.rank()) == pinned && f.needs_published_key().is_none() && may_initiate(f)
        }),
        Some(suites) => preference.iter().copied().find(|&f| {
            f.rank() >= floor
                && f.needs_published_key().is_none_or(|s| suites.contains(&s))
                && may_initiate(f)
        }),
    };
    match (found, published_suites) {
        (Some(f), _) => Choice::Use(f),
        (None, None) => Choice::Wait,
        (None, Some(_)) => Choice::NeedsUpdate,
    }
}

/// A store-and-forward envelope format: its version and suite. Exhaustive on purpose: a new format
/// must be handled wherever a sender seals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvelopeFormat {
    /// Envelope version 1 with suite `0x0001` (HPKE with X25519, ChaCha20-Poly1305), sealed to
    /// the key derived from the recipient's address.
    V1X25519,
    /// Envelope version 2 (#751) with suite `0x0001`, sealed to the same key. Readers from before
    /// version 2 can't read it, so it waits for its start date.
    V2X25519,
}

impl SendFormat for EnvelopeFormat {
    fn rank(self) -> u32 {
        match self {
            EnvelopeFormat::V1X25519 => 1,
            EnvelopeFormat::V2X25519 => 2,
        }
    }

    fn needs_published_key(self) -> Option<u16> {
        match self {
            EnvelopeFormat::V1X25519 | EnvelopeFormat::V2X25519 => None,
        }
    }

    fn retires_as(self) -> Option<FormatId> {
        match self {
            EnvelopeFormat::V1X25519 => Some(FormatId::EnvelopeV1),
            EnvelopeFormat::V2X25519 => None,
        }
    }

    fn starts_as(self) -> Option<FormatId> {
        match self {
            EnvelopeFormat::V1X25519 => None,
            EnvelopeFormat::V2X25519 => Some(FormatId::EnvelopeV2),
        }
    }
}

/// The envelope formats this build sends, best first.
pub const ENVELOPE_PREFERENCE: &[EnvelopeFormat] =
    &[EnvelopeFormat::V2X25519, EnvelopeFormat::V1X25519];

/// The suites a recipient has published keys for. None can be published yet: the first is the
/// post-quantum suite's, read from the Sidewinder key directory (#793).
pub const NO_PUBLISHED_SUITES: &[u16] = &[];

/// Choose the envelope format for a recipient, under the dates in force.
pub fn choose_envelope(
    published_suites: Option<&[u16]>,
    pinned: Option<u32>,
    now: u64,
) -> Choice<EnvelopeFormat> {
    choose(
        ENVELOPE_PREFERENCE,
        published_suites,
        pinned,
        FormatDates::IN_FORCE,
        now,
    )
}
