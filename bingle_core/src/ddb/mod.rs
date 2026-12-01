use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub mod advert_date;
pub mod advert_record;
pub mod client;

pub use advert_date::{
    ADVERT_CLOCK_SKEW, AdvertDateSource, DdbWallClock, LEGACY_ADVERT_DATE, RecordDate,
    UPSERT_REJECTED_PREFIX, advert_date, advert_date_now, static_record_usable,
};
pub use advert_record::{
    AdvertRecord, InetSocketAddress, canonical_ip, is_advertisable_ipv6, is_emittable_endpoint6,
};
pub use client::{DdbClient, DdbClientImpl, NullDdbClient};

/// DDB backend trait: minimal CRUD required by issue
#[allow(
    clippy::len_without_is_empty,
    reason = "public trait; adding a required is_empty() would break implementors (#16)"
)]
pub trait DdbBackend {
    /// Insert or update an AdvertRecord, using its id as the key, unless the rules on its signed
    /// date (issue #434) refuse it. Only a [`UpsertOutcome::Stored`] record is rippled on.
    fn upsert(&mut self, record: AdvertRecord) -> UpsertOutcome;
    /// Delete a record by id (no-op if missing). Used for local removals, such as evicting a relay
    /// no longer permitted on chain; it leaves no tombstone, so the record can be added back.
    fn delete(&mut self, id: &str);
    /// Delete a record by id at a node's request (a delete or signoff message), and keep a
    /// tombstone for one time to live so an older upsert that arrives afterwards doesn't bring the
    /// record back (issue #434).
    fn delete_with_tombstone(&mut self, id: &str);
    /// Lookup and return a copy of the record, if it exists
    fn lookup(&self, id: &str) -> Option<AdvertRecord>;

    /// Construct relayIds and relayEndpoints for the current epoch snapshot.
    /// Returns (relay_ids, relay_endpoints) where relay_endpoints is None when no endpoints are known.
    fn make_epoch_info(&self) -> (Vec<String>, Option<Vec<InetSocketAddress>>);

    /// Handle InitResolve: take a snapshot and send InitResponse and DumpResolve messages to the requester.
    ///
    /// Implementations should not block extensively; they should iterate over a consistent snapshot of the DB.
    /// The sender callback will be used to send messages to the new peer (identified by `nsk` and `user_id`).
    fn handle_init(
        &self,
        nsk: &crate::api::bingle_api::NetworkEndpoint,
        user_id: &str,
        response_tag: Option<String>,
        sender: &dyn Fn(&crate::api::bingle_api::NetworkEndpoint, &str, serde_json::Value) -> bool,
    );

    /// Get current number of live (unexpired) records in the backend.
    fn len(&self) -> usize;

    /// Delete records whose advert has expired (issue #280) and return their ids.
    fn sweep_expired(&mut self) -> Vec<String>;
}

/// Choose which relays in an epoch snapshot to evict because they are no longer permitted to relay
/// on chain (issue #120).
///
/// `permission` reports a relay's on-chain `allow_relay` state: `Some(true)` permitted,
/// `Some(false)` not permitted (flag cleared, or not opted in to the app), `None` unknown (the
/// chain could not be read). Only a definite `Some(false)` evicts, so a chain outage never empties
/// the relay set. `my_id` is never evicted: a relay's own permission is checked when it starts.
pub fn relays_to_evict(
    relay_ids: &[String],
    my_id: &str,
    mut permission: impl FnMut(&str) -> Option<bool>,
) -> Vec<String> {
    relay_ids
        .iter()
        .filter(|id| id.as_str() != my_id)
        .filter(|id| permission(id) == Some(false))
        .cloned()
        .collect()
}

/// Remove relays that are no longer permitted to relay from `backend`, so they leave the relay set
/// that [`DdbBackend::make_epoch_info`] builds for ripple and getRelaysStatus (issue #120).
///
/// The backend lock is held only to snapshot the relay ids and to delete; `permission` (which may
/// query the chain) runs without it. See [`relays_to_evict`] for which relays are removed. Returns
/// the evicted ids.
pub fn evict_disallowed_relays<B: DdbBackend + ?Sized>(
    backend: &std::sync::Mutex<B>,
    my_id: &str,
    permission: impl FnMut(&str) -> Option<bool>,
) -> Vec<String> {
    let relay_ids = match backend.lock() {
        Ok(b) => b.make_epoch_info().0,
        Err(_) => {
            tracing::error!("[ddb::evict_disallowed_relays] DDB backend lock poisoned");
            return Vec::new();
        }
    };
    let evict = relays_to_evict(&relay_ids, my_id, permission);
    if evict.is_empty() {
        return evict;
    }
    match backend.lock() {
        Ok(mut b) => {
            for id in &evict {
                tracing::info!(
                    "[ddb::evict_disallowed_relays] removing relay id={id}: allow_relay is no longer set on chain"
                );
                b.delete(id);
            }
        }
        Err(_) => {
            tracing::error!("[ddb::evict_disallowed_relays] DDB backend lock poisoned");
            return Vec::new();
        }
    }
    evict
}

/// Put back relays that are permitted on chain but missing from `backend`, so a relay removed
/// from the relay set returns to it without a restart (issue #516).
///
/// `candidates` are the relays found by discovery. A candidate is added only when it is not
/// `my_id`, has an endpoint, has no record in `backend`, and `permission` reports `Some(true)`;
/// an unknown permission adds nothing. As in [`evict_disallowed_relays`], the backend lock is not
/// held while `permission` runs. Returns the added ids.
pub fn restore_missing_relays<B: DdbBackend + ?Sized>(
    backend: &std::sync::Mutex<B>,
    candidates: &[crate::relay::relay_finder::RelayInfo],
    my_id: &str,
    mut permission: impl FnMut(&str) -> Option<bool>,
) -> Vec<String> {
    let missing: Vec<&crate::relay::relay_finder::RelayInfo> = match backend.lock() {
        Ok(b) => candidates
            .iter()
            .filter(|r| r.id() != my_id)
            .filter(|r| r.advert_record.endpoint.is_some())
            .filter(|r| b.lookup(r.id()).is_none())
            .collect(),
        Err(_) => {
            tracing::error!("[ddb::restore_missing_relays] DDB backend lock poisoned");
            return Vec::new();
        }
    };
    let restore: Vec<&crate::relay::relay_finder::RelayInfo> = missing
        .into_iter()
        .filter(|r| permission(r.id()) == Some(true))
        .collect();
    if restore.is_empty() {
        return Vec::new();
    }
    match backend.lock() {
        Ok(mut b) => {
            let mut added = Vec::new();
            for r in restore {
                // Another path may have added it while the lock was released.
                if b.lookup(r.id()).is_some() {
                    continue;
                }
                // As initialize_relay seeds the relay set from the discovered roots. A relay that
                // signed off recently is held off by its tombstone until it advertises again (#434).
                if !b.upsert(r.advert_record.clone()).is_stored() {
                    continue;
                }
                tracing::info!(
                    "[ddb::restore_missing_relays] added relay id={} back to the relay set: allowed on chain but missing",
                    r.id()
                );
                added.push(r.id().to_string());
            }
            added
        }
        Err(_) => {
            tracing::error!("[ddb::restore_missing_relays] DDB backend lock poisoned");
            Vec::new()
        }
    }
}

/// Default time to live of a client advert held by a relay (issue #280). A client refreshes its
/// advert every third of this, so a live client's advert never lapses; a client that stops without
/// signing off (crash, lost network) is gone within this time.
///
/// Refresh load: each refresh is one upsert sent to one relay, which ripples it to every other
/// relay, so every relay handles `3 * N / ttl` upserts per second for `N` live clients. At the
/// default of 600 s that is one upsert every 200 s per client, about 15 per second per relay for
/// 1000 clients.
pub const DEFAULT_ADVERT_TTL: Duration = Duration::from_secs(600);

/// Clock used to time adverts. Injectable so tests can move time forward (issue #280).
pub type DdbClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The time to live configured by `requested` (from `StartOptions::advert_ttl`): the default when
/// unset, and `None` (adverts never expire, and are not refreshed) when set to zero.
pub fn effective_advert_ttl(requested: Option<Duration>) -> Option<Duration> {
    match requested {
        None => Some(DEFAULT_ADVERT_TTL),
        Some(ttl) if ttl.is_zero() => None,
        Some(ttl) => Some(ttl),
    }
}

/// The advert registration a node last made, kept so it can be repeated to refresh the advert
/// before relays expire it (issue #280).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvertRegistration {
    /// A directly reachable endpoint, as made by [`DdbClient::register_ip`].
    Ip {
        endpoint: std::net::SocketAddr,
        am_relay: bool,
    },
    /// A relayed client's home relay, as made by [`DdbClient::register_relay`].
    Relay {
        relay_id: String,
        relay_sig: Option<String>,
    },
}

impl AdvertRegistration {
    /// True when this registers a relay, whose advert relays never expire.
    pub fn is_relay(&self) -> bool {
        matches!(self, AdvertRegistration::Ip { am_relay: true, .. })
    }

    /// Repeat this registration through `client`, signing `endpoint6` into the advert (issue
    /// #499). A relay's own advert never carries one from here: relays publish their IPv6 endpoint
    /// on chain (#500).
    pub fn register(
        &self,
        client: &dyn DdbClient,
        endpoint6: Option<std::net::SocketAddr>,
    ) -> Result<(), crate::api::bingle_api::BingleError> {
        let endpoint6 = if self.is_relay() { None } else { endpoint6 };
        match self {
            AdvertRegistration::Ip { endpoint, am_relay } => {
                client.register_ip(*endpoint, *am_relay, endpoint6)
            }
            AdvertRegistration::Relay {
                relay_id,
                relay_sig,
            } => client.register_relay(relay_id.clone(), relay_sig.clone(), endpoint6),
        }
    }
}

/// The result of [`DdbBackend::upsert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    /// The record was stored (new, newer, or a legacy-dated record).
    Stored,
    /// The record is the one already stored, with the same date: nothing changed, and it is not
    /// rippled again.
    Unchanged,
    /// The record was refused.
    Rejected(UpsertRejection),
}

impl UpsertOutcome {
    /// True when the record was stored, so it should be rippled on.
    pub fn is_stored(&self) -> bool {
        matches!(self, UpsertOutcome::Stored)
    }
}

/// Why [`DdbBackend::upsert`] refused a record (issue #434).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertRejection {
    /// The date isn't RFC 3339.
    InvalidDate,
    /// Dated more than the clock skew ahead of this relay's clock.
    FutureDated,
    /// A client advert dated longer ago than its time to live plus the clock skew.
    Expired,
    /// Dated earlier than the record already stored for the id.
    OutOfOrder,
    /// Dated before the id was deleted.
    Deleted,
    /// Carries the legacy date, and this relay no longer accepts legacy records.
    Legacy,
}

impl std::fmt::Display for UpsertRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            UpsertRejection::InvalidDate => "date is not RFC 3339",
            UpsertRejection::FutureDated => "dated in the future",
            UpsertRejection::Expired => "dated longer ago than the advert time to live",
            UpsertRejection::OutOfOrder => "older than the stored record",
            UpsertRejection::Deleted => "dated before the record was deleted",
            UpsertRejection::Legacy => "legacy date no longer accepted",
        };
        f.write_str(text)
    }
}

/// A record held by [`InMemoryDdbBackend`] with the local time it was last written.
struct StoredRecord {
    record: AdvertRecord,
    received: Instant,
    date: RecordDate,
}

/// What a delete left behind: when it happened, and the date of the record it removed.
struct Tombstone {
    deleted: Instant,
    deleted_wall: chrono::DateTime<chrono::Utc>,
    record_date: Option<chrono::DateTime<chrono::Utc>>,
}

/// Simple in-memory DDB backend backed by a HashMap.
///
/// With a time to live set, a client advert is treated as absent, and removed by
/// [`DdbBackend::sweep_expired`], once either limit passes (issue #280, #434):
/// - the time to live since this node received the record;
/// - the time to live plus [`ADVERT_CLOCK_SKEW`] since the record's signed `date`.
///
/// A record carrying the legacy date ([`LEGACY_ADVERT_DATE`]) expires by receipt time only. Relay
/// adverts and this node's own advert never expire: the relay set is kept in step with the chain
/// by the permission refresh (issue #120), and a relay dropped from its peers' sets because one
/// refresh was late would split the ripple set.
///
/// Upserts are checked against the signed date (issue #434): see [`UpsertRejection`].
pub struct InMemoryDdbBackend {
    map: HashMap<String, StoredRecord>,
    tombstones: HashMap<String, Tombstone>,
    advert_ttl: Option<Duration>,
    clock: DdbClock,
    wall_clock: DdbWallClock,
    clock_skew: Duration,
    reject_legacy_dates: bool,
    own_id: Option<String>,
}

impl Default for InMemoryDdbBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryDdbBackend {
    /// A backend whose records never expire.
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            tombstones: HashMap::new(),
            advert_ttl: None,
            clock: Arc::new(Instant::now),
            wall_clock: Arc::new(chrono::Utc::now),
            clock_skew: ADVERT_CLOCK_SKEW,
            reject_legacy_dates: false,
            own_id: None,
        }
    }

    /// A backend whose client adverts expire after `advert_ttl` (`None`: never).
    pub fn with_advert_ttl(advert_ttl: Option<Duration>) -> Self {
        Self {
            advert_ttl,
            ..Self::new()
        }
    }

    /// Replace the clock used to time adverts (for tests).
    pub fn with_clock(mut self, clock: DdbClock) -> Self {
        self.clock = clock;
        self
    }

    /// Replace the wall clock used to judge advert dates (for tests).
    pub fn with_wall_clock(mut self, wall_clock: DdbWallClock) -> Self {
        self.wall_clock = wall_clock;
        self
    }

    /// Refuse records carrying the legacy date (issue #434), once every supported client dates
    /// its adverts. Off by default: legacy records are accepted, logged, and expire by receipt
    /// time only.
    pub fn with_reject_legacy_dates(mut self, reject: bool) -> Self {
        self.reject_legacy_dates = reject;
        self
    }

    /// The configured time to live of client adverts, if any.
    pub fn advert_ttl(&self) -> Option<Duration> {
        self.advert_ttl
    }

    /// Set this node's own id, whose advert never expires.
    pub fn set_own_id(&mut self, own_id: &str) {
        self.own_id = Some(own_id.to_string());
    }

    /// True when the record's advert may expire: a client advert, not this node's own.
    fn can_expire(&self, record: &AdvertRecord) -> bool {
        !(record.am_relay.unwrap_or(false) || self.own_id.as_deref() == Some(record.id.as_str()))
    }

    fn is_expired(
        &self,
        stored: &StoredRecord,
        now: Instant,
        wall_now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        let Some(ttl) = self.advert_ttl else {
            return false;
        };
        if !self.can_expire(&stored.record) {
            return false;
        }
        if now.saturating_duration_since(stored.received) >= ttl {
            return true;
        }
        match stored.date {
            RecordDate::Dated(date) => {
                advert_date::is_past_ttl(date, wall_now, ttl, self.clock_skew)
            }
            RecordDate::Legacy | RecordDate::Invalid => false,
        }
    }

    fn live_records(&self) -> impl Iterator<Item = &AdvertRecord> {
        let now = (self.clock)();
        let wall_now = (self.wall_clock)();
        self.map
            .values()
            .filter(move |s| !self.is_expired(s, now, wall_now))
            .map(|s| &s.record)
    }

    /// How long a tombstone is kept: one time to live, or the default when adverts don't expire.
    fn tombstone_ttl(&self) -> Duration {
        self.advert_ttl.unwrap_or(DEFAULT_ADVERT_TTL)
    }

    /// Check a dated record against the date rules (issue #434), or say why it is refused.
    fn check_dated(
        &self,
        record: &AdvertRecord,
        date: chrono::DateTime<chrono::Utc>,
        now: Instant,
        wall_now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), UpsertRejection> {
        if advert_date::is_future_dated(date, wall_now, self.clock_skew) {
            return Err(UpsertRejection::FutureDated);
        }
        if let Some(ttl) = self.advert_ttl
            && self.can_expire(record)
            && advert_date::is_past_ttl(date, wall_now, ttl, self.clock_skew)
        {
            return Err(UpsertRejection::Expired);
        }
        if let Some(stored) = self.map.get(&record.id)
            && let RecordDate::Dated(stored_date) = stored.date
            && date < stored_date
            && !self.is_expired(stored, now, wall_now)
        {
            return Err(UpsertRejection::OutOfOrder);
        }
        if let Some(tomb) = self.tombstones.get(&record.id)
            && now.saturating_duration_since(tomb.deleted) < self.tombstone_ttl()
        {
            let before_delete = match tomb.record_date {
                // Both dates come from the same node's clock, so compare them exactly.
                Some(deleted_date) => date <= deleted_date,
                // No dated record was removed: compare with this relay's clock, allowing for skew.
                None => match chrono::Duration::from_std(self.clock_skew) {
                    Ok(skew) => date < tomb.deleted_wall - skew,
                    Err(_) => false,
                },
            };
            if before_delete {
                return Err(UpsertRejection::Deleted);
            }
        }
        Ok(())
    }
}

impl DdbBackend for InMemoryDdbBackend {
    fn upsert(&mut self, record: AdvertRecord) -> UpsertOutcome {
        let now = (self.clock)();
        let wall_now = (self.wall_clock)();
        let date = RecordDate::of(&record);
        let checked = match date {
            RecordDate::Invalid => Err(UpsertRejection::InvalidDate),
            RecordDate::Legacy if self.reject_legacy_dates => Err(UpsertRejection::Legacy),
            RecordDate::Legacy => {
                tracing::info!(
                    "[InMemoryDdbBackend::upsert] accepting legacy advert date for id={}",
                    record.id
                );
                Ok(())
            }
            RecordDate::Dated(d) => self.check_dated(&record, d, now, wall_now),
        };
        if let Err(reason) = checked {
            tracing::warn!(
                "[InMemoryDdbBackend::upsert] rejecting advert id={} date={}: {}",
                record.id,
                record.date,
                reason
            );
            return UpsertOutcome::Rejected(reason);
        }
        if let RecordDate::Dated(_) = date
            && let Some(stored) = self.map.get(&record.id)
            && stored.record == record
            && !self.is_expired(stored, now, wall_now)
        {
            return UpsertOutcome::Unchanged;
        }
        self.tombstones.remove(&record.id);
        self.map.insert(
            record.id.clone(),
            StoredRecord {
                record,
                received: now,
                date,
            },
        );
        UpsertOutcome::Stored
    }

    fn delete(&mut self, id: &str) {
        let _ = self.map.remove(id);
    }

    fn delete_with_tombstone(&mut self, id: &str) {
        let removed = self.map.remove(id);
        let record_date = match removed.map(|s| s.date) {
            Some(RecordDate::Dated(date)) => Some(date),
            _ => None,
        };
        self.tombstones.insert(
            id.to_string(),
            Tombstone {
                deleted: (self.clock)(),
                deleted_wall: (self.wall_clock)(),
                record_date,
            },
        );
    }

    fn lookup(&self, id: &str) -> Option<AdvertRecord> {
        let now = (self.clock)();
        let wall_now = (self.wall_clock)();
        self.map
            .get(id)
            .filter(|s| !self.is_expired(s, now, wall_now))
            .map(|s| s.record.clone())
    }

    fn make_epoch_info(&self) -> (Vec<String>, Option<Vec<InetSocketAddress>>) {
        // Collect relay records preserving association between id and endpoint
        let mut rels: Vec<(String, Option<InetSocketAddress>)> = self
            .live_records()
            .filter(|rec| rec.am_relay.unwrap_or(false))
            .map(|rec| (rec.id.clone(), rec.endpoint.clone()))
            .collect();
        // Deterministic ordering by id
        rels.sort_by(|a, b| a.0.cmp(&b.0));
        let ids: Vec<String> = rels.iter().map(|(id, _)| id.clone()).collect();
        // Only include endpoints when all relays have one; keep order aligned with ids
        if rels.iter().all(|(_, ep)| ep.is_some()) {
            let endpoints: Vec<InetSocketAddress> = rels
                .into_iter()
                .map(|(_, ep)| ep.expect("checked"))
                .collect();
            (ids, Some(endpoints))
        } else {
            (ids, None)
        }
    }

    fn handle_init(
        &self,
        nsk: &crate::api::bingle_api::NetworkEndpoint,
        user_id: &str,
        response_tag: Option<String>,
        sender: &dyn Fn(&crate::api::bingle_api::NetworkEndpoint, &str, serde_json::Value) -> bool,
    ) {
        tracing::info!(
            "[InMemoryDdbBackend::handle_init] nsk={} user_id={} response_tag={:?} db_size={}",
            nsk,
            user_id,
            response_tag,
            self.map.len()
        );
        // Snapshot the live records to avoid holding the map across sends
        let mut records: Vec<AdvertRecord> = self.live_records().cloned().collect();
        // Deterministic ordering for tests
        records.sort_by(|a, b| a.id.cmp(&b.id));
        let db_count = records.len() as i64;

        // Send InitResponse with dbCount
        let init_resp =
            crate::messages::types::Message::Ddb(crate::messages::types::DdbMessage::InitResponse(
                crate::messages::types::DdbInitResponse {
                    app: "ddb".to_string(),
                    db_count,
                    response_tag: response_tag.clone(),
                    text: None,
                    data: None,
                },
            ));
        let init_json = crate::messages::marshal::to_json_value(&init_resp);
        tracing::info!(
            "[InMemoryDdbBackend::handle_init] sending InitResponse: {}",
            init_json
        );
        let _ = sender(nsk, user_id, init_json);

        // Send one DumpResolve per record
        for rec in records.into_iter() {
            let dump = crate::messages::types::Message::Ddb(
                crate::messages::types::DdbMessage::DumpResolve(
                    crate::messages::types::DdbDumpResolve {
                        app: "ddb".into(),
                        record: rec,
                        tag: None,
                        response_tag: None,
                        text: None,
                        data: None,
                    },
                ),
            );
            let dump_json = crate::messages::marshal::to_json_value(&dump);
            tracing::info!(
                "[InMemoryDdbBackend::handle_init] sending DumpResolve: {}",
                dump_json
            );
            let _ = sender(nsk, user_id, dump_json);
        }
        tracing::info!(
            "[InMemoryDdbBackend::handle_init] done, sent {} DumpResolve messages",
            db_count
        );
    }

    fn len(&self) -> usize {
        self.live_records().count()
    }

    fn sweep_expired(&mut self) -> Vec<String> {
        let now = (self.clock)();
        let wall_now = (self.wall_clock)();
        let expired: Vec<String> = self
            .map
            .values()
            .filter(|s| self.is_expired(s, now, wall_now))
            .map(|s| s.record.id.clone())
            .collect();
        for id in &expired {
            self.map.remove(id);
        }
        let tombstone_ttl = self.tombstone_ttl();
        self.tombstones
            .retain(|_, t| now.saturating_duration_since(t.deleted) < tombstone_ttl);
        expired
    }
}
