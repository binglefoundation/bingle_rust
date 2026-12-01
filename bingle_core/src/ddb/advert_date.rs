//! Rules for the signed `date` of an advert record (issue #434).
//!
//! A node signs the current UTC time into each advert it makes. Relays use that date to reject
//! adverts dated in the future or already expired, to keep the newest record for an id, and to
//! expire a client advert counted from when it was made rather than when it arrived.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};

use super::AdvertRecord;

/// How far a node's clock may differ from a relay's. A record dated further ahead than this is
/// rejected, and a client advert is kept this long past its time to live.
pub const ADVERT_CLOCK_SKEW: Duration = Duration::from_secs(300);

/// The date every advert carried before issue #434. A relay that accepts legacy records treats a
/// record with this date as undated: it expires by receipt time only and is not ordered.
pub const LEGACY_ADVERT_DATE: &str = "1970-01-01T00:00:00Z";

/// Start of the `text` of an update response when a relay refused the upsert (issue #434). The
/// reason follows it.
pub const UPSERT_REJECTED_PREFIX: &str = "rejected: ";

/// Wall clock used to judge advert dates. Injectable so tests can fix the time.
pub type DdbWallClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// The date to sign into an advert made at `now`: RFC 3339, UTC, to the millisecond. Second
/// precision isn't enough: a node that re-advertises within the second of its previous advert, for
/// example after a quick restart, would be refused by the delete check (issue #434).
pub fn advert_date(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The date to sign into an advert made now. A node signs its own adverts through an
/// [`AdvertDateSource`] instead, so their dates are strictly increasing (issue #583).
pub fn advert_date_now() -> String {
    advert_date(Utc::now())
}

/// The dates a node signs into its own adverts (issue #583).
///
/// A relay refuses an advert dated before the stored record for its id, or before the record was
/// deleted (issue #434), and compares those dates exactly. A clock that steps backwards, for
/// example when NTP corrects a clock that ran fast, would date the next advert before the previous
/// one, and relays would refuse the node's adverts until the clock caught up. So each date is the
/// later of the wall clock and the last date this source gave plus 1 millisecond: strictly
/// increasing, even for two adverts made in the same millisecond.
///
/// One source is shared by every place a node signs an advert (the DDB client's `register_ip` and
/// `register_relay`, and a relay's self-advert after a DDB load). The last date is kept in memory
/// only: a restarted node starts again from its clock.
pub struct AdvertDateSource {
    wall_clock: DdbWallClock,
    last_signed: Mutex<Option<DateTime<Utc>>>,
}

impl std::fmt::Debug for AdvertDateSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdvertDateSource")
            .field("last_signed", &self.last_signed)
            .finish_non_exhaustive()
    }
}

impl Default for AdvertDateSource {
    fn default() -> Self {
        Self::new()
    }
}

impl AdvertDateSource {
    /// A source reading the system clock.
    pub fn new() -> Self {
        Self::with_wall_clock(Arc::new(Utc::now))
    }

    /// A source reading `wall_clock` (tests use it to step the clock).
    pub fn with_wall_clock(wall_clock: DdbWallClock) -> Self {
        Self {
            wall_clock,
            last_signed: Mutex::new(None),
        }
    }

    /// The date to sign into the next advert, as [`advert_date`] formats it: the wall clock, or
    /// 1 millisecond after the last date given when the clock is not past it. A clock behind the
    /// last date is logged at info, with by how much, so a clock step shows in the log.
    pub fn next_date(&self) -> String {
        let now = truncate_to_millis((self.wall_clock)());
        let mut last = match self.last_signed.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                tracing::error!("[AdvertDateSource] lock poisoned; continuing with its last date");
                poisoned.into_inner()
            }
        };
        let date = match *last {
            Some(prev) if now <= prev => {
                if now < prev {
                    tracing::info!(
                        "[AdvertDateSource] clock is {} ms behind the last advert date {}; dating this advert 1 ms after it",
                        (prev - now).num_milliseconds(),
                        advert_date(prev)
                    );
                }
                prev + chrono::Duration::milliseconds(1)
            }
            _ => now,
        };
        *last = Some(date);
        advert_date(date)
    }
}

/// `t` without its sub-millisecond part, so 1 millisecond later formats as a later date.
fn truncate_to_millis(t: DateTime<Utc>) -> DateTime<Utc> {
    match DateTime::from_timestamp_millis(t.timestamp_millis()) {
        Some(truncated) => truncated,
        None => {
            tracing::warn!("[AdvertDateSource] clock reading {t} out of range; using it as is");
            t
        }
    }
}

/// The signed date of a record, as the backend reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordDate {
    /// The pre-#434 placeholder date ([`LEGACY_ADVERT_DATE`]).
    Legacy,
    /// A real date.
    Dated(DateTime<Utc>),
    /// A date that isn't RFC 3339.
    Invalid,
}

impl RecordDate {
    pub fn of(record: &AdvertRecord) -> Self {
        match DateTime::parse_from_rfc3339(&record.date) {
            Ok(date) => {
                let date = date.with_timezone(&Utc);
                if date.timestamp() == 0 {
                    RecordDate::Legacy
                } else {
                    RecordDate::Dated(date)
                }
            }
            Err(_) => RecordDate::Invalid,
        }
    }
}

/// True when `date` is more than `skew` ahead of `now`.
pub fn is_future_dated(date: DateTime<Utc>, now: DateTime<Utc>, skew: Duration) -> bool {
    match chrono::Duration::from_std(skew) {
        Ok(skew) => date > now + skew,
        Err(_) => false,
    }
}

/// True when a client advert dated `date` has passed `ttl` plus `skew` at `now`.
pub fn is_past_ttl(date: DateTime<Utc>, now: DateTime<Utc>, ttl: Duration, skew: Duration) -> bool {
    match chrono::Duration::from_std(ttl + skew) {
        Ok(lifetime) => date + lifetime <= now,
        Err(_) => false,
    }
}

/// True when a relay's static endpoint record, read from the chain, may be used: its signature
/// verifies and its date is RFC 3339 (issue #434). A static record never expires, so its age
/// doesn't matter, and a legacy date is accepted.
///
/// A record dated more than `skew` ahead of `now` is logged but still used. Reading it is the
/// only way a node finds the root relays, so a node whose own clock is behind (a phone set to the
/// wrong time) would otherwise find no relay at all, while a relay refuses such a record when it is
/// upserted.
pub fn static_record_usable(record: &AdvertRecord, now: DateTime<Utc>, skew: Duration) -> bool {
    if !record.verify() {
        tracing::warn!(
            "[ddb::static_record_usable] dropping static endpoint record id={}: signature does not verify",
            record.id
        );
        return false;
    }
    match RecordDate::of(record) {
        RecordDate::Invalid => {
            tracing::warn!(
                "[ddb::static_record_usable] dropping static endpoint record id={}: date {:?} is not RFC 3339",
                record.id,
                record.date
            );
            false
        }
        RecordDate::Dated(date) => {
            if is_future_dated(date, now, skew) {
                tracing::warn!(
                    "[ddb::static_record_usable] static endpoint record id={} is dated {}, ahead of this node's clock ({}); using it anyway",
                    record.id,
                    record.date,
                    advert_date(now)
                );
            }
            true
        }
        RecordDate::Legacy => true,
    }
}
