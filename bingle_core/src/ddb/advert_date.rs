//! Rules for the signed `date` of an advert record (issue #434).
//!
//! A node signs the current UTC time into each advert it makes. Relays use that date to reject
//! adverts dated in the future or already expired, to keep the newest record for an id, and to
//! expire a client advert counted from when it was made rather than when it arrived.

use std::sync::Arc;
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

/// The date to sign into an advert made now.
pub fn advert_date_now() -> String {
    advert_date(Utc::now())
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
