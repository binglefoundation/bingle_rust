// Tests for the rules on an advert's signed date in the in-memory DDB backend (issue #434).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bingle_core::ddb::{
    ADVERT_CLOCK_SKEW, AdvertRecord, DdbBackend, DdbClock, DdbWallClock, InMemoryDdbBackend,
    InetSocketAddress, LEGACY_ADVERT_DATE, UpsertOutcome, UpsertRejection, advert_date,
    static_record_usable,
};
use chrono::{DateTime, TimeZone, Utc};
use ed25519_dalek::SigningKey;

const TTL: Duration = Duration::from_secs(600);

/// A monotonic clock and a wall clock that only move when the test advances them, together.
#[derive(Clone)]
struct TestClocks {
    instant: Arc<Mutex<Instant>>,
    wall: Arc<Mutex<DateTime<Utc>>>,
}

impl TestClocks {
    fn new() -> Self {
        Self {
            instant: Arc::new(Mutex::new(Instant::now())),
            wall: Arc::new(Mutex::new(
                Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap(),
            )),
        }
    }
    fn advance(&self, by: Duration) {
        *self.instant.lock().unwrap() += by;
        *self.wall.lock().unwrap() += chrono::Duration::from_std(by).unwrap();
    }
    fn now(&self) -> DateTime<Utc> {
        *self.wall.lock().unwrap()
    }
    /// The wall time `by` from now, positive or negative, in seconds.
    fn at(&self, by_secs: i64) -> DateTime<Utc> {
        self.now() + chrono::Duration::seconds(by_secs)
    }
    fn clock(&self) -> DdbClock {
        let now = self.instant.clone();
        Arc::new(move || *now.lock().unwrap())
    }
    fn wall_clock(&self) -> DdbWallClock {
        let now = self.wall.clone();
        Arc::new(move || *now.lock().unwrap())
    }
}

fn record_dated(id: &str, am_relay: bool, port: u16, date: &str) -> AdvertRecord {
    AdvertRecord::new_unsigned(
        id.to_string(),
        Some(InetSocketAddress {
            host: "10.0.0.1".to_string(),
            port,
        }),
        Some(am_relay),
        None,
        None,
        date.to_string(),
    )
}

fn record(id: &str, am_relay: bool, port: u16, date: DateTime<Utc>) -> AdvertRecord {
    record_dated(id, am_relay, port, &advert_date(date))
}

fn backend(clocks: &TestClocks) -> InMemoryDdbBackend {
    InMemoryDdbBackend::with_advert_ttl(Some(TTL))
        .with_clock(clocks.clock())
        .with_wall_clock(clocks.wall_clock())
}

fn port_of(db: &InMemoryDdbBackend, id: &str) -> Option<u16> {
    db.lookup(id).and_then(|r| r.endpoint).map(|e| e.port)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn advert_date_is_rfc3339_utc_to_the_millisecond() {
    let date = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
        + chrono::Duration::microseconds(750_250);
    assert_eq!(advert_date(date), "2026-12-01T12:00:00.750Z");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_record_dated_now_is_stored() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.now())),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(1));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_record_dated_beyond_the_skew_ahead_is_rejected() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let skew = ADVERT_CLOCK_SKEW.as_secs() as i64;
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(skew + 1))),
        UpsertOutcome::Rejected(UpsertRejection::FutureDated)
    );
    assert!(db.lookup("CLIENT").is_none());
    // Within the skew is accepted.
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(skew))),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relay_record_dated_ahead_is_rejected_too() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    assert_eq!(
        db.upsert(record("RELAY", true, 1, clocks.at(3600))),
        UpsertOutcome::Rejected(UpsertRejection::FutureDated)
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_client_advert_older_than_ttl_plus_skew_is_rejected() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let lifetime = (TTL + ADVERT_CLOCK_SKEW).as_secs() as i64;
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(-lifetime))),
        UpsertOutcome::Rejected(UpsertRejection::Expired)
    );
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(-lifetime + 1))),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_old_relay_record_is_accepted_since_relay_adverts_do_not_expire() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    // A root relay's static record is dated when it was registered, possibly months ago.
    assert_eq!(
        db.upsert(record("RELAY", true, 1, clocks.at(-90 * 24 * 3600))),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_older_record_does_not_replace_a_newer_one() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    db.upsert(record("CLIENT", false, 2, clocks.now()));
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(-60))),
        UpsertOutcome::Rejected(UpsertRejection::OutOfOrder)
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(2), "the newer record is kept");
    assert_eq!(
        db.upsert(record("CLIENT", false, 3, clocks.at(1))),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(3));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ordering_applies_to_relay_records() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    db.upsert(record("RELAY", true, 2, clocks.now()));
    assert_eq!(
        db.upsert(record("RELAY", true, 1, clocks.at(-60))),
        UpsertOutcome::Rejected(UpsertRejection::OutOfOrder)
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_same_record_again_is_unchanged_and_a_different_one_with_the_same_date_is_stored() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let date = clocks.now();
    db.upsert(record("CLIENT", false, 1, date));
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, date)),
        UpsertOutcome::Unchanged
    );
    assert_eq!(
        db.upsert(record("CLIENT", false, 2, date)),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(2));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_client_advert_expires_from_its_date_even_if_received_recently() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    // Made 10 minutes ago (a rippled or re-sent copy), received just now.
    db.upsert(record(
        "CLIENT",
        false,
        1,
        clocks.at(-(TTL.as_secs() as i64)),
    ));
    assert!(db.lookup("CLIENT").is_some());

    clocks.advance(ADVERT_CLOCK_SKEW - Duration::from_secs(1));
    assert!(
        db.lookup("CLIENT").is_some(),
        "live until date + ttl + skew"
    );

    clocks.advance(Duration::from_secs(1));
    assert!(db.lookup("CLIENT").is_none(), "gone at date + ttl + skew");
    assert_eq!(db.len(), 0);
    assert_eq!(db.sweep_expired(), vec!["CLIENT".to_string()]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_client_advert_still_expires_by_receipt_time() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    // Dated ahead by the full skew: its date-based expiry is later than the receipt-based one.
    let skew = ADVERT_CLOCK_SKEW.as_secs() as i64;
    db.upsert(record("CLIENT", false, 1, clocks.at(skew)));
    clocks.advance(TTL);
    assert!(db.lookup("CLIENT").is_none());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn relay_and_own_adverts_never_expire_by_date() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    db.set_own_id("ME");
    db.upsert(record("RELAY", true, 1, clocks.now()));
    db.upsert(record("ME", false, 1, clocks.now()));
    clocks.advance(TTL * 10);
    assert!(db.lookup("RELAY").is_some());
    assert!(db.lookup("ME").is_some());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_upsert_dated_before_a_delete_does_not_bring_the_record_back() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let made = clocks.now();
    db.upsert(record("CLIENT", false, 1, made));
    clocks.advance(Duration::from_secs(30));
    db.delete_with_tombstone("CLIENT");

    // A copy of the deleted record, or an older one, arriving late.
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, made)),
        UpsertOutcome::Rejected(UpsertRejection::Deleted)
    );
    assert!(db.lookup("CLIENT").is_none());

    // A new advert, made after the record that was deleted, is stored.
    assert_eq!(
        db.upsert(record(
            "CLIENT",
            false,
            2,
            made + chrono::Duration::seconds(1)
        )),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(2));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_new_advert_within_the_second_of_a_deleted_one_is_stored() {
    // A node that advertises, is deleted and advertises again from a new port within the same
    // second, as a quick restart does (seen in the localnet chat test).
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let made = clocks.now() + chrono::Duration::milliseconds(300);
    db.upsert(record("CLIENT", false, 1, made));
    clocks.advance(Duration::from_millis(400));
    db.delete_with_tombstone("CLIENT");
    clocks.advance(Duration::from_millis(200));

    assert_eq!(
        db.upsert(record(
            "CLIENT",
            false,
            2,
            made + chrono::Duration::milliseconds(600)
        )),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(2));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_tombstone_with_no_record_uses_the_delete_time_less_the_skew() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    // The delete arrives before the upsert it should cancel.
    db.delete_with_tombstone("CLIENT");
    let skew = ADVERT_CLOCK_SKEW.as_secs() as i64;
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(-skew - 1))),
        UpsertOutcome::Rejected(UpsertRejection::Deleted)
    );
    // A node whose clock is behind by less than the skew can register again straight away.
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.at(-skew))),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_tombstone_lasts_one_ttl() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    // A relay record, so the date itself never makes it too old.
    let made = clocks.now();
    db.upsert(record("RELAY", true, 1, made));
    db.delete_with_tombstone("RELAY");
    clocks.advance(TTL);
    db.sweep_expired();
    assert_eq!(
        db.upsert(record("RELAY", true, 1, made)),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_plain_delete_leaves_no_tombstone() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    let made = clocks.now();
    db.upsert(record("RELAY", true, 1, made));
    // As when a relay is evicted and then restored from its static record (#120, #516).
    db.delete("RELAY");
    assert_eq!(
        db.upsert(record("RELAY", true, 1, made)),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn legacy_records_are_accepted_by_default_with_receipt_expiry_only() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    db.upsert(record("CLIENT", false, 2, clocks.now()));
    // Legacy records aren't ordered, and a delete doesn't hold them off: as before #434.
    assert_eq!(
        db.upsert(record_dated("CLIENT", false, 1, LEGACY_ADVERT_DATE)),
        UpsertOutcome::Stored
    );
    assert_eq!(port_of(&db, "CLIENT"), Some(1));
    db.delete_with_tombstone("CLIENT");
    assert_eq!(
        db.upsert(record_dated("CLIENT", false, 1, LEGACY_ADVERT_DATE)),
        UpsertOutcome::Stored
    );
    // The same legacy record again is stored again, so a refresh restarts its time to live.
    clocks.advance(TTL - Duration::from_secs(1));
    assert_eq!(
        db.upsert(record_dated("CLIENT", false, 1, LEGACY_ADVERT_DATE)),
        UpsertOutcome::Stored
    );
    clocks.advance(TTL - Duration::from_secs(1));
    assert!(db.lookup("CLIENT").is_some());
    clocks.advance(Duration::from_secs(1));
    assert!(db.lookup("CLIENT").is_none());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn legacy_records_are_rejected_when_switched_off() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks).with_reject_legacy_dates(true);
    assert_eq!(
        db.upsert(record_dated("CLIENT", false, 1, LEGACY_ADVERT_DATE)),
        UpsertOutcome::Rejected(UpsertRejection::Legacy)
    );
    assert_eq!(
        db.upsert(record("CLIENT", false, 1, clocks.now())),
        UpsertOutcome::Stored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_date_that_is_not_rfc3339_is_rejected() {
    let clocks = TestClocks::new();
    let mut db = backend(&clocks);
    assert_eq!(
        db.upsert(record_dated("CLIENT", false, 1, "yesterday")),
        UpsertOutcome::Rejected(UpsertRejection::InvalidDate)
    );
}

fn signed_relay_record(date: &str) -> AdvertRecord {
    let key = SigningKey::from_bytes(&[9; 32]);
    let id = algo_ops::byte_key_to_address(key.verifying_key().as_bytes())
        .expect("address from public key");
    AdvertRecord::new(
        id,
        Some(InetSocketAddress {
            host: "203.0.113.7".to_string(),
            port: 12121,
        }),
        Some(true),
        None,
        None,
        date.to_string(),
        &key,
    )
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_static_record_must_verify_and_may_be_dated_ahead() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
    let old = signed_relay_record("2026-06-01T00:00:00Z");
    assert!(static_record_usable(&old, now, ADVERT_CLOCK_SKEW));
    assert!(static_record_usable(
        &signed_relay_record(LEGACY_ADVERT_DATE),
        now,
        ADVERT_CLOCK_SKEW
    ));

    // Kept, so a node whose clock is behind still finds the root relays; only logged.
    let ahead = signed_relay_record(&advert_date(now + chrono::Duration::hours(1)));
    assert!(static_record_usable(&ahead, now, ADVERT_CLOCK_SKEW));
    assert!(!static_record_usable(
        &signed_relay_record("yesterday"),
        now,
        ADVERT_CLOCK_SKEW
    ));

    let mut tampered = old.clone();
    tampered.endpoint = Some(InetSocketAddress {
        host: "198.51.100.1".to_string(),
        port: 12121,
    });
    assert!(!static_record_usable(&tampered, now, ADVERT_CLOCK_SKEW));
}
