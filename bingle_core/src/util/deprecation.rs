//! The deprecation policy in code (issue #753): when a format is replaced, a node that has the
//! replacement stops initiating with the old format [`STOP_INITIATING_DAYS`] after the replacement
//! went live, and stops accepting it [`STOP_ACCEPTING_DAYS`] after. An old client then finds newer
//! peers stop talking to it, and upgrading always fixes that. Nothing is read from the chain and
//! nothing expires by itself. The policy is `spec/deprecation_policy.md`.
//!
//! Senders and readers apply [`format_standing`] through the format choice (#750).

/// Seconds in a day.
const DAY_SECS: u64 = 86_400;

/// Days after its replacement went live from which a node no longer initiates with a format (N).
pub const STOP_INITIATING_DAYS: u64 = 30;
/// Days after its replacement went live from which a node no longer accepts a format (M).
pub const STOP_ACCEPTING_DAYS: u64 = 60;
// A node stops initiating with a format before it stops accepting it.
const _: () = assert!(STOP_INITIATING_DAYS < STOP_ACCEPTING_DAYS);

/// A format that can be retired. The identifiers are listed in `spec/deprecation_policy.md`; an id
/// is never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum FormatId {
    /// The store-and-forward envelope version 1, replaced by version 2 (#751).
    EnvelopeV1 = 0x0001,
    /// Signatures that name no scheme, read as Ed25519: the live message signature, DDB
    /// (distributed database) advert and relay signatures, the relay IPv6 endpoint record version
    /// `0x81` and the notify envelope. Replaced by typed signatures (#752).
    UntypedSignature = 0x0002,
    /// Sidewinder's original signed-transaction form, whose 32-byte sender is taken as an Ed25519
    /// key. Replaced by the typed form tracked in the Sidewinder repository.
    SidewinderUntypedTransaction = 0x0003,
}

impl FormatId {
    /// Every format the code knows.
    pub const ALL: [FormatId; 3] = [
        FormatId::EnvelopeV1,
        FormatId::UntypedSignature,
        FormatId::SidewinderUntypedTransaction,
    ];

    /// The 16-bit identifier.
    pub const fn id(self) -> u16 {
        self as u16
    }

    /// The format with identifier `id`, if the code knows it.
    pub fn from_id(id: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    /// A short name, for logs and the sunset check.
    pub const fn name(self) -> &'static str {
        match self {
            FormatId::EnvelopeV1 => "envelope-v1",
            FormatId::UntypedSignature => "untyped-signature",
            FormatId::SidewinderUntypedTransaction => "sidewinder-untyped-transaction",
        }
    }
}

/// A format's replacement: the date the app that writes the replacement went live in both the App
/// Store and Google Play. The cut-offs count from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replacement {
    /// The format being retired.
    pub format: FormatId,
    /// When the app with the replacement was live in both stores (Unix seconds, UTC).
    pub live_since: u64,
    /// The issue that tracks this entry's dates (see the policy): opened when the entry is added,
    /// so the dates are checked before the cut-off arrives.
    pub issue: u32,
}

impl Replacement {
    /// From this time a node no longer initiates with the old format.
    pub fn stop_initiating_at(&self) -> u64 {
        self.live_since
            .saturating_add(STOP_INITIATING_DAYS * DAY_SECS)
    }

    /// From this time a node no longer accepts the old format.
    pub fn stop_accepting_at(&self) -> u64 {
        self.live_since
            .saturating_add(STOP_ACCEPTING_DAYS * DAY_SECS)
    }

    /// The old format's standing at `now` (Unix seconds).
    pub fn standing(&self, now: u64) -> FormatStanding {
        if now >= self.stop_accepting_at() {
            FormatStanding::Retired
        } else if now >= self.stop_initiating_at() {
            FormatStanding::AcceptOnly {
                stop_accepting_at: self.stop_accepting_at(),
            }
        } else {
            FormatStanding::Replaced {
                stop_initiating_at: self.stop_initiating_at(),
                stop_accepting_at: self.stop_accepting_at(),
            }
        }
    }
}

/// The replacements in force, each added by a release after its replacement went live in both
/// stores (see the policy). None yet: no replacement has shipped.
pub const REPLACEMENTS: &[Replacement] = &[];

/// What a node may do with a format at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatStanding {
    /// Not replaced: initiate with it and accept it.
    InUse,
    /// Replaced, before its cut-offs: still initiate with it (to peers that can't read the
    /// replacement) and accept it.
    Replaced {
        /// When initiating with it stops.
        stop_initiating_at: u64,
        /// When accepting it stops.
        stop_accepting_at: u64,
    },
    /// Past the first cut-off: don't initiate with it, still accept it.
    AcceptOnly {
        /// When accepting it stops.
        stop_accepting_at: u64,
    },
    /// Past the second cut-off: refuse it.
    Retired,
}

impl FormatStanding {
    /// Whether a node may still initiate with the format.
    pub fn may_initiate(&self) -> bool {
        matches!(self, Self::InUse | Self::Replaced { .. })
    }

    /// Whether a node may still accept the format.
    pub fn may_accept(&self) -> bool {
        !matches!(self, Self::Retired)
    }
}

/// The standing of `format` at `now` under `replacements`.
pub fn format_standing_in(
    replacements: &[Replacement],
    format: FormatId,
    now: u64,
) -> FormatStanding {
    replacements
        .iter()
        .find(|r| r.format == format)
        .map_or(FormatStanding::InUse, |r| r.standing(now))
}

/// The standing of `format` at `now` under the replacements in force ([`REPLACEMENTS`]).
pub fn format_standing(format: FormatId, now: u64) -> FormatStanding {
    format_standing_in(REPLACEMENTS, format, now)
}

/// The current time as Unix seconds, from this device's clock.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
