// Tests for the strictly increasing dates a node signs into its adverts (issue #583).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bingle_core::ddb::{
    AdvertDateSource, AdvertRecord, DdbBackend, DdbWallClock, InMemoryDdbBackend,
    InetSocketAddress, advert_date,
};
use chrono::{DateTime, TimeZone, Utc};
use ed25519_dalek::SigningKey;

/// A wall clock that only moves when the test sets it.
#[derive(Clone)]
struct SteppedClock(Arc<Mutex<DateTime<Utc>>>);

impl SteppedClock {
    fn at(t: DateTime<Utc>) -> Self {
        Self(Arc::new(Mutex::new(t)))
    }
    fn set(&self, t: DateTime<Utc>) {
        *self.0.lock().unwrap() = t;
    }
    fn wall_clock(&self) -> DdbWallClock {
        let now = self.0.clone();
        Arc::new(move || *now.lock().unwrap())
    }
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What `f` logs at info and above.
fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
    let logs = LogCapture::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let bytes = logs.0.lock().unwrap().clone();
    (out, String::from_utf8_lossy(&bytes).into_owned())
}

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
}

fn parse(date: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(date)
        .unwrap()
        .with_timezone(&Utc)
}

fn signed_advert(key: &SigningKey, id: &str, port: u16, date: String) -> AdvertRecord {
    AdvertRecord::new(
        id.to_string(),
        Some(InetSocketAddress {
            host: "10.0.0.1".to_string(),
            port,
        }),
        Some(false),
        None,
        None,
        date,
        key,
    )
}

#[test]
pub fn a_date_is_the_wall_clock_when_it_is_past_the_last_one() {
    let clock = SteppedClock::at(noon());
    let dates = AdvertDateSource::with_wall_clock(clock.wall_clock());
    assert_eq!(dates.next_date(), advert_date(noon()));
    let later = noon() + chrono::Duration::seconds(200);
    clock.set(later);
    assert_eq!(dates.next_date(), advert_date(later));
}

#[test]
pub fn adverts_made_in_the_same_millisecond_get_different_increasing_dates() {
    // Sub-millisecond time on the clock, which the date leaves out.
    let t = noon() + chrono::Duration::microseconds(250_400);
    let clock = SteppedClock::at(t);
    let dates = AdvertDateSource::with_wall_clock(clock.wall_clock());
    let ((first, second, third), logs) =
        logged(|| (dates.next_date(), dates.next_date(), dates.next_date()));
    assert_eq!(first, "2026-12-01T12:00:00.250Z");
    assert_eq!(second, "2026-12-01T12:00:00.251Z");
    assert_eq!(third, "2026-12-01T12:00:00.252Z");
    assert!(first < second && second < third);
    // The clock didn't step back on the first repeat (it is in the same millisecond), so only the
    // third, made while the last date is ahead of the clock, is logged.
    assert_eq!(
        logs.matches("behind the last advert date").count(),
        1,
        "{logs}"
    );

    // The real clock: a burst of adverts still increases strictly.
    let real = AdvertDateSource::new();
    let burst: Vec<String> = (0..50).map(|_| real.next_date()).collect();
    for pair in burst.windows(2) {
        assert!(pair[1] > pair[0], "{} then {}", pair[0], pair[1]);
    }
}

#[test]
pub fn after_the_clock_steps_back_the_next_advert_is_dated_1_ms_after_the_previous_one_and_stored()
{
    let key = SigningKey::from_bytes(&[23u8; 32]);
    let id = algo_ops::byte_key_to_address(&key.verifying_key().to_bytes()).unwrap();
    // The relay's clock is right; the node's ran 2 minutes fast and NTP steps it back.
    let relay_now = noon();
    let mut relay = InMemoryDdbBackend::with_advert_ttl(Some(Duration::from_secs(600)))
        .with_wall_clock(Arc::new(move || relay_now));
    let node_clock = SteppedClock::at(noon() + chrono::Duration::seconds(120));
    let dates = AdvertDateSource::with_wall_clock(node_clock.wall_clock());

    let first = signed_advert(&key, &id, 4000, dates.next_date());
    assert!(relay.upsert(first.clone()).is_stored());

    node_clock.set(noon());
    let (date, logs) = logged(|| dates.next_date());
    assert_eq!(
        parse(&date),
        parse(&first.date) + chrono::Duration::milliseconds(1),
        "dated 1 ms after the previous advert"
    );
    assert!(
        logs.contains("clock is 120000 ms behind the last advert date"),
        "the step back is logged with by how much: {logs}"
    );

    let second = signed_advert(&key, &id, 4001, date);
    let outcome = relay.upsert(second.clone());
    assert!(outcome.is_stored(), "{outcome:?}");
    assert_eq!(relay.lookup(&id), Some(second));

    // Once the clock passes the last date again, adverts carry the clock's time.
    let caught_up = noon() + chrono::Duration::seconds(121);
    node_clock.set(caught_up);
    assert_eq!(dates.next_date(), advert_date(caught_up));
}

#[test]
pub fn an_advert_after_a_delete_is_dated_after_the_deleted_one_even_when_the_clock_stepped_back() {
    let key = SigningKey::from_bytes(&[29u8; 32]);
    let id = algo_ops::byte_key_to_address(&key.verifying_key().to_bytes()).unwrap();
    let relay_now = noon();
    let mut relay = InMemoryDdbBackend::with_advert_ttl(Some(Duration::from_secs(600)))
        .with_wall_clock(Arc::new(move || relay_now));
    let node_clock = SteppedClock::at(noon() + chrono::Duration::seconds(60));
    let dates = AdvertDateSource::with_wall_clock(node_clock.wall_clock());

    assert!(
        relay
            .upsert(signed_advert(&key, &id, 4000, dates.next_date()))
            .is_stored()
    );
    relay.delete_with_tombstone(&id);
    node_clock.set(noon());
    let readvert = signed_advert(&key, &id, 4001, dates.next_date());
    let outcome = relay.upsert(readvert);
    assert!(outcome.is_stored(), "{outcome:?}");
}
