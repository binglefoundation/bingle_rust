use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::bingle_api::{BingleApiBothType, BingleError, NetworkEndpoint, SendFailureKind};
use crate::ddb::AdvertRecord;
use crate::engine::RelayState;
use crate::messages::marshal::{from_json_value, to_json_value};
use crate::messages::types::{
    DdbGetRelaysStatus, DdbMessage, DdbRelaysStatusResponse, Message, RelayReportFailed,
    ReportFailMessage,
};
use crate::relay::relay_finder::{AddrFamily, RelayFinderTrait, RelayInfo, relay_family_of};
use crate::relay::relay_info_cache::RelayInfoCache;
use crate::relay::relay_probe_failures::RelayProbeFailures;

const LONG_TTL_SECS: u64 = 30_000;
const MEDIUM_TTL_SECS: u64 = 300;
const SHORT_TTL_SECS: u64 = 30;

/// A relay-status check is a local health probe that answers in well under a
/// second when the relay is reachable. Bound it tightly (instead of the ~90s
/// default response timeout) so that when the transport is down the probe fails
/// fast: this keeps the synchronous pending-message drain loop from being wedged
/// for the full default timeout while offline, so it can retry each tick and
/// deliver once connectivity returns (bingle_rust #31/#43).
const RELAY_STATUS_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest a relay selection waits for its probes (issue #122), however many candidates are
/// dead. It is above the 10s DTLS connect deadline, so a pass whose first-ranked candidate is dead
/// gives up only after that connect has finished. A connect left running could collide with the
/// peer's own connect if it came up meanwhile, failing both handshakes and putting the peer into
/// the engine's send backoff.
pub const RELAY_SELECTION_BUDGET: Duration = Duration::from_secs(12);

/// How long selection waits for a candidate's connection before also probing the next-ranked one
/// (issue #122). Probing one candidate at a time matters: a client's triangle test needs a corner
/// relay it has not sent to, so selection must not contact more relays than it needs (#711).
///
/// A first probe includes a DTLS handshake, several round trips, before the request is even
/// delivered: about a second at a 200 ms round trip. So the grace allows for the connection, and a
/// candidate whose connection is up by then isn't raced at all: it's alive, and its answer is on
/// the way, bounded by the status response timeout. Only a candidate still unconnected after the
/// grace, normally a dead one, costs this much before the next is tried, rather than a connect
/// timeout.
pub const RELAY_PREFERENCE_GRACE: Duration = Duration::from_millis(3000);

/// Whether this node has a working connection to an address: a send to it has succeeded, which for
/// a first contact means the DTLS handshake is done and the request delivered. Selection doesn't
/// race a candidate for which this holds (#711).
pub type ConnectionCheck = Arc<dyn Fn(&std::net::SocketAddr) -> bool + Send + Sync>;

/// The engine's view of `api`'s connections ([`crate::engine::Engine::has_connection`]).
fn engine_connection_check(api: BingleApiBothType) -> ConnectionCheck {
    Arc::new(move |addr| {
        let Some(api) = api.upgrade() else {
            return false;
        };
        let endpoint = NetworkEndpoint::new_direct(*addr);
        let mut connected = false;
        api.with_engine(&mut |engine| connected = engine.has_connection(&endpoint));
        connected
    })
}

/// Why a candidate was not selected, which sets the `fail_type` of the failure report sent to
/// the selected relay (#554).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailure {
    /// The request was sent, but the relay didn't answer in time.
    Timeout,
    /// The send to the relay failed, for example because the connection couldn't be made.
    SendFailed,
    /// The relay answered, but not as Available.
    NotAvailable,
    /// The relay answered with a status that couldn't be used.
    BadStatus,
    /// The engine's send backoff refused the probe here, so the relay was never tried.
    LocalBackoff,
    /// The probe couldn't start here (no API, or no probe thread, or no local route to the relay's
    /// address: issue #659), so the relay was never tried.
    NotAttempted,
}

impl ProbeFailure {
    /// The `fail_type` to report, or `None` when the relay was never tried and so isn't reported.
    pub fn report_fail_type(self) -> Option<&'static str> {
        match self {
            ProbeFailure::Timeout => Some("timeout"),
            ProbeFailure::SendFailed => Some("send_failed"),
            ProbeFailure::NotAvailable => Some("not_available"),
            ProbeFailure::BadStatus => Some("bad_status"),
            ProbeFailure::LocalBackoff | ProbeFailure::NotAttempted => None,
        }
    }

    /// Classify an error from the status request.
    pub fn from_send_error(err: &BingleError) -> Self {
        match err {
            BingleError::Send {
                kind: SendFailureKind::NoResponse,
                ..
            } => ProbeFailure::Timeout,
            BingleError::Send {
                kind: SendFailureKind::SendBackoff,
                ..
            } => ProbeFailure::LocalBackoff,
            // This device couldn't send at all (no local route to the relay): not the relay's fault.
            BingleError::Send {
                kind: SendFailureKind::NotReady,
                ..
            } => ProbeFailure::NotAttempted,
            _ => ProbeFailure::SendFailed,
        }
    }
}

/// A failed probe: why, and the detail for the log.
type ProbeError = (ProbeFailure, String);

/// Result of one candidate's status probe, sent back from its probe thread.
type ProbeResult = (usize, Result<DdbRelaysStatusResponse, ProbeError>);

pub struct RelayUpdater {
    my_id: String,
    api: Option<BingleApiBothType>,
    relay_info_cache: Arc<RelayInfoCache>,
    discover_roots: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync>,
    probe_failures: Arc<RelayProbeFailures>,
    selection_budget: Duration,
    preference_grace: Duration,
    connection_check: ConnectionCheck,
    /// When [`fill_missing_endpoint6`](Self::fill_missing_endpoint6) last ran discovery (#723).
    endpoint6_filled_at: std::sync::Mutex<Option<Instant>>,
}

/// The least time between two discovery runs by
/// [`RelayUpdater::fill_missing_endpoint6`] (issue #723), so a relay that has no IPv6 endpoint on
/// chain doesn't cost a discovery on every lookup of it.
pub const ENDPOINT6_FILL_INTERVAL: Duration = Duration::from_secs(30);

impl RelayUpdater {
    pub fn new(
        my_id: String,
        discover_roots: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync>,
    ) -> Self {
        Self {
            my_id,
            api: None,
            relay_info_cache: Arc::new(RelayInfoCache::new(Vec::new())),
            discover_roots,
            probe_failures: Arc::new(RelayProbeFailures::new()),
            selection_budget: RELAY_SELECTION_BUDGET,
            preference_grace: RELAY_PREFERENCE_GRACE,
            connection_check: Arc::new(|_| false),
            endpoint6_filled_at: std::sync::Mutex::new(None),
        }
    }

    pub fn new_with_api(
        my_id: String,
        api: BingleApiBothType,
        discover_roots: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync>,
    ) -> Self {
        Self {
            my_id,
            api: Some(api.clone()),
            relay_info_cache: Arc::new(RelayInfoCache::new(Vec::new())),
            discover_roots,
            probe_failures: Arc::new(RelayProbeFailures::new()),
            selection_budget: RELAY_SELECTION_BUDGET,
            preference_grace: RELAY_PREFERENCE_GRACE,
            connection_check: engine_connection_check(api),
            endpoint6_filled_at: std::sync::Mutex::new(None),
        }
    }

    /// Replace how selection tells that a candidate's connection is up (tests; #711).
    pub fn with_connection_check(mut self, connection_check: ConnectionCheck) -> Self {
        self.connection_check = connection_check;
        self
    }

    /// Share a negative cache of unreachable relays with other updaters (issue #122).
    pub fn with_probe_failures(mut self, probe_failures: Arc<RelayProbeFailures>) -> Self {
        self.probe_failures = probe_failures;
        self
    }

    /// Override the selection budget and preference grace (tests).
    pub fn with_selection_timing(mut self, budget: Duration, preference_grace: Duration) -> Self {
        self.selection_budget = budget;
        self.preference_grace = preference_grace;
        self
    }

    pub fn relay_info_cache(&self) -> Arc<RelayInfoCache> {
        self.relay_info_cache.clone()
    }

    /// Give each cached relay without an IPv6 endpoint the one discovery now finds for it, keeping
    /// its state, and return whether any changed (issue #723). Runs discovery at most once every
    /// [`ENDPOINT6_FILL_INTERVAL`]; returns `false` without running it sooner.
    ///
    /// A status refresh rebuilds the cache from the responding relay's rows, which carry only IPv4
    /// endpoints, keeping each relay's IPv6 endpoint from its cached entry (issue #500). A relay
    /// first cached from a status row has none, and the refresh keeps its entry from expiring, so
    /// discovery never fills it in: over IPv6, every send through that relay failed with "has no
    /// IPv6 endpoint" until the cache was rebuilt.
    pub fn fill_missing_endpoint6(&self) -> bool {
        match self.endpoint6_filled_at.lock() {
            Ok(mut at) => {
                if at.is_some_and(|at| at.elapsed() < ENDPOINT6_FILL_INTERVAL) {
                    return false;
                }
                *at = Some(Instant::now());
            }
            Err(e) => {
                tracing::error!("[RelayUpdater] endpoint6 fill lock poisoned: {e}");
                return false;
            }
        }
        let discovered: std::collections::HashMap<String, std::net::SocketAddr> =
            (self.discover_roots)()
                .into_iter()
                .filter_map(|relay| Some((relay.id().to_string(), relay.endpoint6?)))
                .collect();
        let my_id_norm = self.my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        let mut relays = self.relay_info_cache.list_all_relays(my_id_norm, true);
        let mut filled = Vec::new();
        for relay in relays.iter_mut().filter(|r| r.endpoint6.is_none()) {
            if let Some(endpoint6) = discovered.get(relay.id()) {
                relay.endpoint6 = Some(*endpoint6);
                filled.push(relay.id().to_string());
            }
        }
        if filled.is_empty() {
            return false;
        }
        tracing::info!(
            "[RelayUpdater] filled the IPv6 endpoint of relay(s) {:?} from discovery",
            filled
        );
        self.relay_info_cache.replace_relays(relays);
        true
    }

    pub fn init_from_blockchain(&self) {
        let my_id_norm = self.my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        let mut relays = (self.discover_roots)();
        relays.sort_by(|left, right| left.id().cmp(right.id()));

        // `discover_roots` returns an empty list when the indexer is unreachable
        // (see indexer_discover_closure — it swallows the error to avoid killing
        // the drain thread). Do NOT wipe the existing relay cache in that case:
        // keeping known relays lets a queued message still deliver over a
        // recovered UDP transport without first waiting for the indexer to come
        // back, decoupling reconnect delivery from indexer availability
        // (bingle_rust #31/#43). A genuine "no relays on chain" is treated the
        // same — an acceptable trade vs. re-wedging delivery on every indexer blip.
        if relays.is_empty() {
            tracing::warn!(
                "[RelayUpdater] discovery returned no relays (indexer unreachable?); keeping existing cache"
            );
            return;
        }

        let updated_relays: Vec<RelayInfo> = relays
            .into_iter()
            .map(|mut relay| {
                let is_own = relay.id() == my_id_norm;
                relay.state = Some(if is_own {
                    RelayState::Own
                } else {
                    RelayState::Unknown
                });
                relay.ttl = Some(if is_own {
                    LONG_TTL_SECS
                } else {
                    SHORT_TTL_SECS
                });
                relay.is_root = true;
                relay
            })
            .collect();

        self.relay_info_cache.replace_relays(updated_relays);
    }

    /// Update stale entries. If no entries are past their expiry (last_updated + ttl), returns
    /// immediately. If any root relay entries are expired, refreshes all roots from the blockchain
    /// via `init_from_blockchain`. Otherwise (only non-root entries expired), queries the
    /// selected relay via `relay_select_and_query` to update non-root state.
    pub fn update_when_expired(&self) {
        let my_id_norm = self.my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        let now = Instant::now();

        let is_expired = |relay: &RelayInfo| {
            let ttl = Duration::from_secs(relay.ttl.unwrap_or(SHORT_TTL_SECS));
            relay.last_updated + ttl < now
        };

        let all_relays = self.relay_info_cache.list_all_relays(my_id_norm, true);

        let root_expired = all_relays
            .iter()
            .filter(|relay| relay.is_root)
            .any(&is_expired);
        let non_root_expired = all_relays
            .iter()
            .filter(|relay| !relay.is_root)
            .any(is_expired);

        if !root_expired && !non_root_expired {
            return;
        }

        if root_expired {
            self.init_from_blockchain();
        } else {
            self.relay_select_and_query(&[]);
        }
    }

    /// Select a relay to use (issue #122): probe the candidates in rank order and return the
    /// first that answers Available.
    ///
    /// Candidates are ranked by this node's id (preferred, then alternate, then the rest), so
    /// load spreads across relays. The next-ranked candidate is probed as soon as the latest one
    /// fails, or once it has neither answered nor got its connection up within `preference_grace`,
    /// so a dead relay costs at most the grace rather than a connect timeout. A candidate whose
    /// connection is up is alive and isn't raced: probing another relay would spend it as the
    /// triangle test's corner for nothing (#711). A candidate that recently could not be reached is
    /// skipped for a cooldown, unless every candidate is cooling down. Selection gives up after
    /// `selection_budget`.
    pub fn relay_select_and_query(&self, exclude_ids: &[String]) -> Option<RelayInfo> {
        let my_id_norm = self.my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        // Over IPv6, only a relay with a usable IPv6 endpoint can be reached (issue #551).
        let family = relay_family_of(self.api.as_ref());
        let mut candidates = self.relay_info_cache.list_all_relays(my_id_norm, true);
        candidates.retain(|relay| {
            relay.state != Some(RelayState::Own)
                && relay.id() != my_id_norm
                && !exclude_ids.contains(&relay.id().to_string())
                && relay.address_for(family).is_some()
        });
        candidates.sort_by(|left, right| left.id().cmp(right.id()));
        // A relay listed twice must not be probed twice.
        candidates.dedup_by(|left, right| left.id() == right.id());

        if candidates.is_empty() {
            return None;
        }

        let ranked: Vec<RelayInfo> = self
            .selection_order(&candidates, my_id_norm)
            .into_iter()
            .filter_map(|index| candidates.get(index).cloned())
            .collect();
        let mut probed: Vec<RelayInfo> = ranked
            .iter()
            .filter(|relay| !self.probe_failures.is_cooling_down(relay.id()))
            .cloned()
            .collect();
        if probed.is_empty() {
            // Every candidate failed recently. Probe them anyway rather than strand the node.
            tracing::info!(
                "[RelayUpdater::relay_select_and_query] all {} candidate(s) recently unreachable; probing anyway",
                ranked.len()
            );
            probed = ranked;
        }

        let (sender, receiver) = std::sync::mpsc::channel::<ProbeResult>();
        let deadline = Instant::now() + self.selection_budget;
        let mut started = 0usize;
        let mut resolved = 0usize;
        let mut next_start_at = Instant::now();
        let mut failed_relays: Vec<(String, ProbeFailure)> = Vec::new();
        let mut pending = vec![false; probed.len()];

        loop {
            let now = Instant::now();
            // Start the next candidate when every started one has failed, or the latest has
            // neither answered nor connected within the grace.
            if started < probed.len() && (resolved == started || now >= next_start_at) {
                let latest = started.checked_sub(1);
                let latest_connected = resolved < started
                    && latest.is_some_and(|rank| {
                        pending[rank]
                            && probed[rank]
                                .address_for(family)
                                .is_some_and(|addr| (self.connection_check)(&addr))
                    });
                if latest_connected {
                    // Its request is delivered and its answer is on the way, bounded by the status
                    // response timeout; a failure starts the next candidate then.
                    tracing::info!(
                        "[RelayUpdater::relay_select_and_query] relay {} is connected but hasn't answered within {:?}; waiting for it rather than probing another",
                        probed[started - 1].id(),
                        self.preference_grace
                    );
                    next_start_at = deadline;
                } else {
                    self.spawn_probe(started, &probed[started], family, &sender);
                    pending[started] = true;
                    started += 1;
                    next_start_at = now + self.preference_grace;
                }
            }
            if resolved == started {
                // Every candidate has been probed and none answered Available.
                return None;
            }
            if now >= deadline {
                tracing::info!(
                    "[RelayUpdater::relay_select_and_query] no relay answered Available within {:?}",
                    self.selection_budget
                );
                return None;
            }

            let mut wake = deadline;
            if started < probed.len() {
                wake = wake.min(next_start_at);
            }
            let (rank, result) =
                match receiver.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                    Ok(received) => received,
                    Err(_) => continue,
                };
            resolved += 1;
            if let Some(flag) = pending.get_mut(rank) {
                *flag = false;
            }
            let candidate = &probed[rank];
            match result {
                Ok(status) if status.responder_state == RelayState::Available => {
                    self.update_cached_relay_state(candidate.id(), status.responder_state);
                    if let Some(relay) = self.accept_available(candidate, &status, my_id_norm) {
                        self.report_failed_relays(&relay, &failed_relays, family);
                        return Some(relay);
                    }
                    failed_relays.push((candidate.id().to_string(), ProbeFailure::BadStatus));
                }
                Ok(status) => {
                    self.update_cached_relay_state(candidate.id(), status.responder_state);
                    failed_relays.push((candidate.id().to_string(), ProbeFailure::NotAvailable));
                }
                Err((failure, detail)) => {
                    tracing::info!(
                        "[RelayUpdater::relay_select_and_query] relay {} unreachable ({:?}): {}",
                        candidate.id(),
                        failure,
                        detail
                    );
                    self.update_cached_relay_state(candidate.id(), RelayState::Off);
                    failed_relays.push((candidate.id().to_string(), failure));
                }
            }
        }
    }

    /// Probe one relay's status on its own thread, reporting `(rank, result)` on `sender`. A probe
    /// that fails to reach its relay records it in the negative cache, even if selection has
    /// already finished by then.
    fn spawn_probe(
        &self,
        rank: usize,
        relay: &RelayInfo,
        family: AddrFamily,
        sender: &std::sync::mpsc::Sender<ProbeResult>,
    ) {
        let probe_sender = sender.clone();
        let api = self.api.clone();
        let probe_relay = relay.clone();
        let failures = self.probe_failures.clone();
        let spawned = std::thread::Builder::new()
            .name("relay-probe".to_string())
            .spawn(move || {
                let result = Self::query_relay_status(api.as_ref(), &probe_relay, family);
                match &result {
                    Ok(_) => failures.record_success(probe_relay.id()),
                    Err(_) => failures.record_failure(probe_relay.id()),
                }
                let _ = probe_sender.send((rank, result));
            });
        if let Err(err) = spawned {
            tracing::error!(
                "[RelayUpdater::spawn_probe] could not spawn probe for {}: {}",
                relay.id(),
                err
            );
            let _ = sender.send((
                rank,
                Err((
                    ProbeFailure::NotAttempted,
                    format!("probe not started: {err}"),
                )),
            ));
        }
    }

    /// Take an Available candidate: refresh the relay cache from its status and return the relay,
    /// or `None` (marking it Off) when its status cannot be used.
    fn accept_available(
        &self,
        candidate: &RelayInfo,
        status_response: &DdbRelaysStatusResponse,
        my_id_norm: &str,
    ) -> Option<RelayInfo> {
        if !self.update_cache_from_status(status_response, my_id_norm) {
            self.update_cached_relay_state(candidate.id(), RelayState::Off);
            return None;
        }

        let selected = self
            .relay_info_cache
            .list_all_relays(my_id_norm, true)
            .into_iter()
            .find(|relay| relay.id() == candidate.id());
        if let Some(relay) = selected {
            return Some(relay);
        }

        let mut relay = candidate.clone();
        relay.is_root = true;
        relay.state = Some(RelayState::Available);
        relay.ttl = Some(MEDIUM_TTL_SECS);
        Some(relay)
    }

    /// Report each failed candidate to the selected relay, with why it failed. A candidate that was
    /// never tried, because the probe was refused or couldn't start here, isn't reported: the
    /// fault may be this client's, not the relay's (#554).
    fn report_failed_relays(
        &self,
        selected_relay: &RelayInfo,
        failed_relays: &[(String, ProbeFailure)],
        family: AddrFamily,
    ) {
        if failed_relays.is_empty() {
            return;
        }
        let Some(api) = &self.api else {
            return;
        };
        let Some(addr) = selected_relay.address_for(family) else {
            tracing::warn!(
                "[report_failed_relays] relay {} has no {:?} address; failures not reported",
                selected_relay.id(),
                family
            );
            return;
        };
        let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let nsk = NetworkEndpoint::new_direct(addr);
        for (failed_id, failure) in failed_relays {
            let Some(fail_type) = failure.report_fail_type() else {
                tracing::info!(
                    "[report_failed_relays] not reporting relay {}: it was never tried ({:?})",
                    failed_id,
                    failure
                );
                continue;
            };
            tracing::info!(
                "[report_failed_relays] reporting relay {} to {} as {}",
                failed_id,
                selected_relay.id(),
                fail_type
            );
            let report =
                Message::ReportFail(ReportFailMessage::RelayReportFailed(RelayReportFailed {
                    app: "reportFail".to_string(),
                    tag: None,
                    response_tag: None,
                    failed_relay_id: failed_id.clone(),
                    fail_type: fail_type.to_string(),
                    timestamp: timestamp.clone(),
                }));
            if let Some(api_ref) = api.upgrade() {
                let _ = api_ref.send_message_to_network(
                    &nsk,
                    &selected_relay.id().to_string(),
                    to_json_value(&report),
                    None,
                );
            } else {
                tracing::error!("[report_failed_relays] could not upgrade api to send message");
            }
        }
    }

    /// Rank every candidate: the preferred relay for this node's id, then the alternate, then
    /// the rest in order after them, so load spreads across relays.
    fn selection_order(&self, relays: &[RelayInfo], my_id: &str) -> Vec<usize> {
        let n = relays.len();
        if n == 0 {
            return Vec::new();
        }
        let (preferred, _alternate) = self.select_indices_internal(relays, my_id);
        (0..n).map(|offset| (preferred + offset) % n).collect()
    }

    fn select_indices_internal(&self, relays: &[RelayInfo], my_id: &str) -> (usize, usize) {
        let n = relays.len();
        if n == 1 {
            return (0usize, 0usize);
        }

        let bucket = self.id_bucket_u32(my_id);
        let span = u64::from(u32::MAX) + 1;
        let partition_size = span / (n as u64);
        let index = ((bucket as u64) / partition_size) as usize % n;
        let alternate = (index + 1) % n;
        (index, alternate)
    }

    fn id_bucket_u32(&self, id: &str) -> u32 {
        if let Ok(bytes) = algo_ops::address_to_byte_key(id) {
            return u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }

        use sha2::{Digest, Sha512_256};
        let mut hasher = Sha512_256::new();
        hasher.update(id.as_bytes());
        let digest: [u8; 32] = hasher.finalize().into();
        u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
    }

    fn query_relay_status(
        api: Option<&BingleApiBothType>,
        relay: &RelayInfo,
        family: AddrFamily,
    ) -> Result<DdbRelaysStatusResponse, ProbeError> {
        let Some(api) = api else {
            return Err((ProbeFailure::NotAttempted, "api unavailable".to_string()));
        };
        let Some(addr) = relay.address_for(family) else {
            return Err((
                ProbeFailure::NotAttempted,
                format!("relay has no {:?} address", family),
            ));
        };

        let request = Message::Ddb(DdbMessage::GetRelaysStatus(DdbGetRelaysStatus {
            app: "ddb".to_string(),
            epoch_id: 0,
            tag: None,
            text: None,
            data: None,
        }));

        let nsk = NetworkEndpoint::new_direct(addr);
        let api_ref = api.upgrade().ok_or_else(|| {
            let err = "api dropped".to_string();
            tracing::error!("[RelayUpdater::query_relay_status] {}", err);
            (ProbeFailure::NotAttempted, err)
        })?;
        let response = api_ref
            .send_message_to_network_with_response_timeout(
                &nsk,
                &relay.id().to_string(),
                to_json_value(&request),
                None,
                RELAY_STATUS_RESPONSE_TIMEOUT,
            )
            .map_err(|err| (ProbeFailure::from_send_error(&err), err.to_string()))?;

        let parsed = from_json_value(response)
            .map_err(|err| (ProbeFailure::BadStatus, format!("{err:?}")))?;
        match parsed {
            Message::Ddb(DdbMessage::RelaysStatusResponse(status_response)) => Ok(status_response),
            _ => Err((
                ProbeFailure::BadStatus,
                "unexpected response type".to_string(),
            )),
        }
    }

    fn update_cache_from_status(&self, status: &DdbRelaysStatusResponse, my_id_norm: &str) -> bool {
        let Some(endpoints) = &status.relay_endpoints else {
            return false;
        };

        if status.relay_ids.len() != status.relay_states.len()
            || status.relay_ids.len() != endpoints.len()
        {
            return false;
        }

        // A status row carries only the IPv4 endpoint. Keep each relay's IPv6 endpoint from its
        // on-chain record (issue #500), which the cache got from discovery.
        let known_endpoint6: std::collections::HashMap<String, std::net::SocketAddr> = self
            .relay_info_cache
            .list_all_relays(my_id_norm, true)
            .into_iter()
            .filter_map(|relay| Some((relay.id().to_string(), relay.endpoint6?)))
            .collect();
        let mut updated = Vec::with_capacity(status.relay_ids.len());
        // the three vecs are the same length (checked above).
        let rows = status
            .relay_ids
            .iter()
            .zip(endpoints.iter())
            .zip(&status.relay_states);
        for ((id, endpoint), relay_state) in rows {
            let id = id.clone();
            let Ok(_address) = std::net::SocketAddr::try_from(endpoint.clone()) else {
                return false;
            };

            let state = if id == my_id_norm {
                RelayState::Own
            } else {
                *relay_state
            };

            let record = AdvertRecord::new_unsigned(
                id,
                Some(endpoint.clone()),
                Some(true),
                None,
                None,
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            );
            let endpoint6 = known_endpoint6.get(record.id.as_str()).copied();
            updated.push(
                RelayInfo::root_with(record, Some(state), Some(Self::ttl_for_state(state)))
                    .with_endpoint6(endpoint6),
            );
        }

        self.relay_info_cache.replace_relays(updated);
        true
    }

    fn update_cached_relay_state(&self, relay_id: &str, state: RelayState) {
        let my_id_norm = self.my_id.trim_end_matches(crate::protocol::ISSUER_SUFFIX);
        let mut relays = self.relay_info_cache.list_all_relays(my_id_norm, true);
        if let Some(relay) = relays.iter_mut().find(|relay| relay.id() == relay_id) {
            relay.state = Some(state);
            relay.ttl = Some(Self::ttl_for_state(state));
            self.relay_info_cache.replace_relays(relays);
        }
    }

    fn ttl_for_state(state: RelayState) -> u64 {
        match state {
            RelayState::Own => LONG_TTL_SECS,
            RelayState::Available => MEDIUM_TTL_SECS,
            _ => SHORT_TTL_SECS,
        }
    }
}
