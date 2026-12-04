use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value as JsonValue;

use crate::api::bingle_api::{BingleError, NetworkEndpoint, SendFailureKind};
use crate::messages::types::*;
use crate::messages::{Message, to_json_value};
use crate::relay::relay_finder::{RelayFinderTrait, RelayInfo};

/// DDB control-plane requests (lookup / register / init) are relay round-trips that
/// answer in well under a second when the relay is reachable. Bound them tightly
/// (rather than the ~90s default response timeout) so they fail fast when the
/// transport is down: these run synchronously on the pending-message drain loop
/// (via send_message_to_id → ddb.lookup), and an unbounded wait would wedge the
/// loop for the full default timeout, blocking all later retries (bingle_rust #31/#43).
const DDB_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Most relays a lookup asks before it reports the recipient as not advertised (issue #516).
const MAX_LOOKUP_RELAYS: usize = 3;

/// Public DDB client interface used by higher layers.
/// Provides register_ip and lookup helpers that send DDB messages over the network
/// and validate typed responses.
pub trait DdbClient: Send + Sync {
    /// Register/update our endpoint IP:port in the DDB via a relay. `endpoint6` is the IPv6
    /// endpoint to sign into the advert (issue #499), or `None` for an advert without one; an
    /// address that may not be advertised (see [`crate::ddb::is_emittable_endpoint6`]) is left out.
    fn register_ip(
        &self,
        endpoint: SocketAddr,
        am_relay: bool,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError>;
    /// Alias with camelCase to match external nomenclature. Registers no IPv6 endpoint.
    #[allow(non_snake_case)]
    fn registerIP(&self, endpoint: SocketAddr, am_relay: bool) -> Result<(), BingleError> {
        self.register_ip(endpoint, am_relay, None)
    }

    /// Register/update our chosen relay association in the DDB via a relay.
    /// relay_id must be a valid Algorand base32 address (36-byte decoded). `endpoint6` is as for
    /// [`DdbClient::register_ip`].
    fn register_relay(
        &self,
        relay_id: String,
        relay_sig: Option<String>,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError>;

    /// Lookup an id in the DDB and build a NetworkSourceKey from its AdvertRecord.
    fn lookup(&self, id: &str) -> Result<NetworkEndpoint, BingleError>;

    /// Like [`DdbClient::lookup`], but every way to reach the peer, best first (issue #501): its
    /// direct IPv6 endpoint when it advertises one and this node can send over IPv6, then what
    /// `lookup` returns. Never empty on success.
    fn lookup_candidates(&self, id: &str) -> Result<Vec<NetworkEndpoint>, BingleError>;

    /// Tell a relay we are shutting down so it removes our DDB entry.
    /// Best-effort, fire-and-forget: relies on the transport ACK, no reply is awaited.
    fn signoff(&self) -> Result<(), BingleError>;

    /// Start loading the DDB from a peer relay by sending DdbInitResolve.
    /// Returns the number of records reported by DdbInitResponse (dbCount) on success.
    fn start_load_from_peer(&self, peer_id: &str) -> Result<usize, BingleError>;
}

pub struct DdbClientImpl {
    api: crate::api::bingle_api::BingleApiBothType,
    discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync>,
    // Dates every advert this client signs (issue #583); the engine shares it with its relay
    // self-advert.
    advert_dates: Arc<crate::ddb::AdvertDateSource>,
}

/// Log a relay's refusal of an advert (issue #434), from the `text` of its update response.
///
/// Not an error: the node stays up, so it can still send, and its next refresh tries again. A
/// refusal usually means the node's clock is wrong, which the warning shows.
fn warn_if_refused(resp: &JsonValue, context: &str) {
    if let Some(text) = resp.get("text").and_then(|v| v.as_str())
        && let Some(reason) = text.strip_prefix(crate::ddb::UPSERT_REJECTED_PREFIX)
    {
        tracing::warn!(
            "[DdbClientImpl::{context}] relay refused the advert: {reason}; check this device's clock"
        );
    }
}

/// The `endpoint6` to sign into an advert (issue #499): `endpoint6` when it may be advertised,
/// else `None`, logged, so a non-global address never leaves the node. Loopback is signed only
/// when `allow_loopback` (the loopback test topologies, issue #501).
fn emitted_endpoint6(
    endpoint6: Option<SocketAddr>,
    allow_loopback: bool,
    context: &str,
) -> Option<InetSocketAddress> {
    let addr = endpoint6?;
    if crate::ddb::is_emittable_endpoint6(&addr)
        || (allow_loopback && addr.is_ipv6() && addr.ip().is_loopback())
    {
        Some(InetSocketAddress::from(addr))
    } else {
        tracing::warn!(
            "[DdbClientImpl::{context}] not advertising endpoint6 {addr}: not a global unicast IPv6 address"
        );
        None
    }
}

impl DdbClientImpl {
    /// Create a DdbClientImpl using indexer-based discovery (requires app_id configured on API or via env BINGLE_APP_ID).
    pub fn new(
        api: crate::api::bingle_api::BingleApiBothType,
        app_id: u64,
        cfg: Option<algo_ops::AlgoChainConfig>,
    ) -> Self {
        let cache = api.upgrade().and_then(|a| a.get_accounts_cache());
        let discover = crate::relay::discovery::indexer_discover_closure(app_id, cfg, cache);
        Self::with_discovery(api, discover)
    }

    fn api(&self) -> Result<Arc<dyn crate::api::bingle_api::BingleApiBoth>, BingleError> {
        self.api.upgrade().ok_or_else(|| {
            let err = "BingleApi dropped".to_string();
            tracing::error!("[DdbClientImpl::api] {}", err);
            BingleError::Other(err)
        })
    }

    /// Constructor that accepts a custom discovery closure (used by tests to avoid external dependencies).
    pub fn with_discovery(
        api: crate::api::bingle_api::BingleApiBothType,
        discover: Arc<dyn Fn() -> Vec<RelayInfo> + Send + Sync>,
    ) -> Self {
        Self {
            api,
            discover,
            advert_dates: Arc::new(crate::ddb::AdvertDateSource::new()),
        }
    }

    /// Date this client's adverts from `advert_dates`, shared with the node's other signing sites,
    /// so all its adverts carry strictly increasing dates (issue #583).
    pub fn with_advert_dates(mut self, advert_dates: Arc<crate::ddb::AdvertDateSource>) -> Self {
        self.advert_dates = advert_dates;
        self
    }

    fn find_relay(&self) -> Result<RelayInfo, BingleError> {
        tracing::debug!("[DdbClientImpl::find_relay] create RelayFinder");
        let finder =
            crate::relay::relay_finder::RelayFinder::new(self.api.clone(), self.discover.clone());
        tracing::trace!("[DdbClientImpl::find_relay] get_my_id");
        let my_id = self
            .api()?
            .get_my_id()
            .ok_or_else(|| BingleError::Other("get_my_id returned None".to_string()))?;
        tracing::trace!("[DdbClientImpl::find_relay] RelayFinder::find_relay");
        finder.find_relay(&my_id).map_err(BingleError::Retryable)
    }

    /// Send a `QueryResolve` for `id` to `relay` and return its `queryResponse`. A response
    /// without the record is `RecipientNotAdvertised`.
    fn query_relay(&self, relay: &RelayInfo, id: &str) -> Result<JsonValue, BingleError> {
        let relay_user_b64 = match Self::relay_user_id(relay.id()) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("[DdbClientImpl::lookup] relay_user_id failed: {}", e);
                return Err(e);
            }
        };
        let nsk = NetworkEndpoint::new_direct(self.relay_addr(relay)?);

        let q = Message::Ddb(DdbMessage::QueryResolve(DdbQueryResolve {
            app: "ddb".to_string(),
            id: id.to_string(),
            tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&q);

        let resp = match self.api()?.send_message_to_network_with_response_timeout(
            &nsk,
            &relay_user_b64,
            json,
            None,
            DDB_RESPONSE_TIMEOUT,
        ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::lookup] send_message_to_network_with_response failed: {}",
                    e
                );
                // We found a relay but could not complete the DDB query through it (no response /
                // relay unreachable): a transient, retryable cause (issue #99).
                return Err(BingleError::Send {
                    kind: SendFailureKind::NoRelayAvailable,
                    detail: format!("recipient lookup via relay failed: {}", e),
                });
            }
        };

        let is_ddb = resp.get("app").and_then(|v| v.as_str()) == Some("ddb");
        let ty = resp.get("type").and_then(|v| v.as_str());
        if !is_ddb || ty != Some("queryResponse") {
            return Err(BingleError::Send {
                kind: SendFailureKind::ProtocolError,
                detail: "unexpected response (expected DdbQueryResponse)".to_string(),
            });
        }
        let found = resp.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
        if !found {
            // The recipient has no AdvertRecord in the DDB: they are not currently connected /
            // advertising. Transient — they may reconnect (issue #99).
            return Err(BingleError::Send {
                kind: SendFailureKind::RecipientNotAdvertised,
                detail: format!("recipient {} not found in DDB", id),
            });
        }
        Ok(resp)
    }

    /// After `first` had no record for `id`, query up to [`MAX_LOOKUP_RELAYS`] relays in all,
    /// each chosen by relay selection with the relays already asked excluded, and return the
    /// first response that has the record (issue #516). `None` when no other relay has it or
    /// none can be reached.
    fn query_other_relays(&self, first: &RelayInfo, id: &str) -> Option<JsonValue> {
        let my_id = self.api().ok()?.get_my_id()?;
        let finder =
            crate::relay::relay_finder::RelayFinder::new(self.api.clone(), self.discover.clone());
        let family = crate::relay::relay_finder::relay_family_of(Some(&self.api));
        let mut asked: Vec<SocketAddr> = first.address_for(family).into_iter().collect();
        let mut tried = 1;
        while tried < MAX_LOOKUP_RELAYS {
            let relay = match finder.find_relay_excluding(&my_id, &asked) {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!(
                        "[DdbClientImpl::lookup] no further relay to ask for {}: {}",
                        id,
                        e
                    );
                    return None;
                }
            };
            let Some(addr) = relay.address_for(family) else {
                tracing::debug!(
                    "[DdbClientImpl::lookup] relay {} has no {:?} address",
                    relay.id(),
                    family
                );
                return None;
            };
            asked.push(addr);
            tried += 1;
            match self.query_relay(&relay, id) {
                Ok(resp) => {
                    tracing::warn!(
                        "[DdbClientImpl::lookup] relay {} had no record for {}, but relay {} did: relays may not be replicating",
                        first.id(),
                        id,
                        relay.id()
                    );
                    return Some(resp);
                }
                Err(e) => tracing::info!(
                    "[DdbClientImpl::lookup] relay {} has no usable record for {}: {}",
                    relay.id(),
                    id,
                    e
                ),
            }
        }
        None
    }

    /// The address to reach `relay` at over the node's relay family (issue #551), or an error
    /// when the relay has none in that family.
    fn relay_addr(&self, relay: &RelayInfo) -> Result<SocketAddr, BingleError> {
        let family = crate::relay::relay_finder::relay_family_of(Some(&self.api));
        relay.address_for(family).ok_or_else(|| {
            let err = format!("relay {} has no {:?} address", relay.id(), family);
            tracing::warn!("[DdbClientImpl::relay_addr] {}", err);
            BingleError::Retryable(err)
        })
    }

    fn relay_user_id(relay_id: &str) -> Result<String, BingleError> {
        // Validate Algorand base32 address by decoding to 36 bytes
        match data_encoding::BASE32_NOPAD.decode(relay_id.as_bytes()) {
            Ok(bytes) if bytes.len() == 36 => Ok(relay_id.to_string()),
            Ok(bytes) => Err(BingleError::Other(format!(
                "invalid relay id: base32 decoded length {} != 36",
                bytes.len()
            ))),
            Err(e) => Err(BingleError::Other(format!("invalid relay id: {}", e))),
        }
    }

    /// Send a single getRelaysStatus request to the specified relay and parse the relay list.
    /// This avoids probing multiple roots and is used by RelayFinder::list_all_relays.
    pub fn get_relays_from(
        &self,
        relay: &RelayInfo,
    ) -> Result<Vec<(String, SocketAddr)>, BingleError> {
        tracing::debug!("[DddClientImpl::get_relays_from] relay: {:?}", relay);
        let nsk = NetworkEndpoint::new_direct(self.relay_addr(relay)?);
        let relay_user = match Self::relay_user_id(relay.id()) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::get_relays_from] relay_user_id failed: {}",
                    e
                );
                return Err(e);
            }
        };
        let req = Message::Ddb(DdbMessage::GetRelaysStatus(DdbGetRelaysStatus {
            app: "ddb".into(),
            epoch_id: -1,
            tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&req);
        let resp = match self.api()?.send_message_to_network_with_response_timeout(
            &nsk,
            &relay_user,
            json,
            None,
            DDB_RESPONSE_TIMEOUT,
        ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::get_relays_from] send_message_to_network_with_response failed: {}",
                    e
                );
                return Err(e);
            }
        };
        let app_ok = resp.get("app").and_then(|v| v.as_str()) == Some("ddb");
        let ty_ok = resp.get("type").and_then(|v| v.as_str()) == Some("relaysStatusResponse");
        if !app_ok || !ty_ok {
            return Err(BingleError::Other(
                "unexpected response to getRelaysStatus".to_string(),
            ));
        }
        let ids_arr = match resp.get("relayIds").and_then(|v| v.as_array()) {
            Some(a) => a,
            None => {
                let err = "missing relayIds".to_string();
                tracing::error!("[DdbClientImpl::get_relays_from] {}", err);
                return Err(BingleError::Other(err));
            }
        };
        let ids: Vec<String> = ids_arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        let eps_opt = resp.get("relayEndpoints").and_then(|v| v.as_array());
        if let Some(eps) = eps_opt
            && eps.len() == ids.len()
        {
            let mut out: Vec<(String, SocketAddr)> = Vec::new();
            for (i, id) in ids.iter().enumerate() {
                let ep = &eps[i];
                let host = match ep.get("host").and_then(|v| v.as_str()) {
                    Some(h) => h,
                    None => {
                        let err = "endpoint missing host".to_string();
                        tracing::error!("[DdbClientImpl::get_relays_from] {}", err);
                        return Err(BingleError::Other(err));
                    }
                };
                let port = match ep.get("port").and_then(|v| v.as_u64()) {
                    Some(p) => p as u16,
                    None => {
                        let err = "endpoint missing port".to_string();
                        tracing::error!("[DdbClientImpl::get_relays_from] {}", err);
                        return Err(BingleError::Other(err));
                    }
                };
                if let Ok(ip) = host.parse::<IpAddr>() {
                    out.push((id.clone(), SocketAddr::new(ip, port)));
                }
            }
            return Ok(out);
        }
        // If endpoints are absent or misaligned, return empty to allow caller fallback
        Ok(Vec::new())
    }
}

pub struct NullDdbClient;

impl Default for NullDdbClient {
    fn default() -> Self {
        Self::new()
    }
}

impl NullDdbClient {
    pub fn new() -> Self {
        Self
    }
}

impl DdbClient for NullDdbClient {
    fn register_ip(
        &self,
        _endpoint: SocketAddr,
        _am_relay: bool,
        _endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        Err(BingleError::Other(
            "DDB client not configured (missing app_id or unsupported platform)".to_string(),
        ))
    }
    fn register_relay(
        &self,
        _relay_id: String,
        _relay_sig: Option<String>,
        _endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        Err(BingleError::Other(
            "DDB client not configured (missing app_id or unsupported platform)".to_string(),
        ))
    }
    fn lookup(&self, _id: &str) -> Result<NetworkEndpoint, BingleError> {
        Err(BingleError::Other(
            "DDB client not configured (missing app_id or unsupported platform)".to_string(),
        ))
    }
    fn lookup_candidates(&self, id: &str) -> Result<Vec<NetworkEndpoint>, BingleError> {
        self.lookup(id).map(|endpoint| vec![endpoint])
    }
    fn start_load_from_peer(&self, _peer_id: &str) -> Result<usize, BingleError> {
        Err(BingleError::Other(
            "DDB client not configured (missing app_id or unsupported platform)".to_string(),
        ))
    }
    fn signoff(&self) -> Result<(), BingleError> {
        Err(BingleError::Other(
            "DDB client not configured (missing app_id or unsupported platform)".to_string(),
        ))
    }
}

impl DdbClient for DdbClientImpl {
    fn start_load_from_peer(&self, peer_id: &str) -> Result<usize, BingleError> {
        tracing::debug!(
            "[DdbClientImpl::start_load_from_peer][enter] peer_id={}",
            peer_id
        );
        // Resolve the peer relay's direct endpoint using RelayFinder first, then fall back to DDB lookup
        let finder =
            crate::relay::relay_finder::RelayFinder::new(self.api.clone(), self.discover.clone());
        let mut nsk_opt = finder.lookup_root_id(peer_id);
        if nsk_opt.is_none() {
            // Fallback to DDB lookup which may return a direct endpoint
            match self.lookup(peer_id) {
                Ok(nsk) => nsk_opt = Some(nsk),
                Err(e) => {
                    let err = format!(
                        "failed to resolve peer '{}' via roots or DDB: {}",
                        peer_id, e
                    );
                    tracing::warn!("[DdbClientImpl::start_load_from_peer] {}", err);
                    return Err(e);
                }
            }
        }
        let nsk = nsk_opt.expect("nsk set above");

        let addr = match nsk.inet_socket_address() {
            Some(a) => a,
            None => {
                let err = "peer NetworkEndpoint is not a direct address".to_string();
                tracing::error!("[DdbClientImpl::start_load_from_peer] {}", err);
                return Err(BingleError::Other(err));
            }
        };

        let relay_user = match Self::relay_user_id(peer_id) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("[DdbClientImpl::start_load_from_peer] {}", e);
                return Err(e);
            }
        };

        // Compose InitResolve
        let init = Message::Ddb(DdbMessage::InitResolve(DdbInitResolve {
            app: "ddb".into(),
            tag: None,
            response_tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&init);

        // Send and await InitResponse
        let nsk_direct = NetworkEndpoint::new_direct(addr);
        let resp: serde_json::Value = match self
            .api()?
            .send_message_to_network_with_response_timeout(
                &nsk_direct,
                &relay_user,
                json,
                None,
                DDB_RESPONSE_TIMEOUT,
            ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::start_load_from_peer] send_message_to_network_with_response failed: {}",
                    e
                );
                return Err(e);
            }
        };

        let app_ok = resp.get("app").and_then(|v| v.as_str()) == Some("ddb");
        let ty_ok = resp.get("type").and_then(|v| v.as_str()) == Some("initResponse");
        if !app_ok || !ty_ok {
            return Err(BingleError::Other(
                "unexpected response (expected DdbInitResponse)".to_string(),
            ));
        }

        let cnt = match resp.get("dbCount").and_then(|v| v.as_i64()) {
            Some(c) => c,
            None => {
                let err = "missing dbCount".to_string();
                tracing::error!("[DdbClientImpl::start_load_from_peer] {}", err);
                return Err(BingleError::Other(err));
            }
        };

        let out = match usize::try_from(cnt) {
            Ok(u) => u,
            Err(_) => {
                let err = "dbCount out of range".to_string();
                tracing::error!("[DdbClientImpl::start_load_from_peer] {}", err);
                return Err(BingleError::Other(err));
            }
        };

        tracing::debug!("[DdbClientImpl::start_load_from_peer][exit] Ok({})", out);
        Ok(out)
    }

    fn register_ip(
        &self,
        endpoint: SocketAddr,
        am_relay: bool,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        // 1) Find relay to talk to
        let relay = match self.find_relay() {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[DdbClientImpl::register_ip] find_relay failed: {}", e);
                return Err(e);
            }
        };
        let relay_user_b64 = match Self::relay_user_id(relay.id()) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("[DdbClientImpl::register_ip] relay_user_id failed: {}", e);
                return Err(e);
            }
        };
        let nsk = NetworkEndpoint::new_direct(self.relay_addr(&relay)?);

        // 2) Build UpsertResolve using our id as startId and record.id
        let my_id = match self.api()?.get_my_id() {
            Some(id) => id,
            None => {
                let err = "get_my_id returned None".to_string();
                tracing::error!("[DdbClientImpl::register_ip] {}", err);
                return Err(BingleError::Other(err));
            }
        };
        let date = self.advert_dates.next_date();
        let record = AdvertRecord::new_unsigned(
            my_id.clone(),
            Some(InetSocketAddress::from(endpoint)),
            Some(am_relay),
            None,
            None,
            date,
        )
        .with_endpoint6(emitted_endpoint6(
            endpoint6,
            allows_loopback_endpoint6(Some(&self.api)),
            "register_ip",
        ));
        let record = match self.api()?.get_signing_key() {
            Some(sk) => record.signed(&sk),
            None => record,
        };
        let original_signature = record.sig.clone().unwrap_or_else(|| "SIG".to_string());
        let up = Message::Ddb(DdbMessage::UpsertResolve(DdbUpsertResolve {
            app: "ddb".to_string(),
            start_id: my_id,
            epoch: 1,
            record,
            original_signature,
            rippled: false,
            tag: None,
            response_tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&up);

        // 3) Send and wait for response; validate UpdateResponse
        tracing::debug!(
            "[DdbClientImpl::register_ip] sending DdbUpsertResolve: {:?}",
            crate::messages::LogMessage(&json)
        );
        let resp = match self.api()?.send_message_to_network_with_response_timeout(
            &nsk,
            &relay_user_b64,
            json,
            None,
            DDB_RESPONSE_TIMEOUT,
        ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::register_ip] send_message_to_network_with_response failed: {}",
                    e
                );
                return Err(e);
            }
        };
        tracing::debug!(
            "[DdbClientImpl::register_ip] received DdbUpdateResponse: {:?}",
            crate::messages::LogMessage(&resp)
        );
        warn_if_refused(&resp, "register_ip");

        let app_ok = resp.get("app").and_then(|v| v.as_str()) == Some("ddb");
        let ty_ok = resp.get("type").and_then(|v| v.as_str()) == Some("updateResponse");
        if app_ok && ty_ok {
            Ok(())
        } else {
            Err(BingleError::Other(
                "unexpected response (expected DdbUpdateResponse)".to_string(),
            ))
        }
    }

    fn signoff(&self) -> Result<(), BingleError> {
        // 1) Find a relay to notify
        let relay = match self.find_relay() {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[DdbClientImpl::signoff] find_relay failed: {}", e);
                return Err(e);
            }
        };
        let relay_user_b64 = match Self::relay_user_id(relay.id()) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!("[DdbClientImpl::signoff] relay_user_id failed: {}", e);
                return Err(e);
            }
        };
        let nsk = NetworkEndpoint::new_direct(self.relay_addr(&relay)?);

        // 2) Build Signoff using our id as startId
        let my_id = match self.api()?.get_my_id() {
            Some(id) => id,
            None => {
                let err = "get_my_id returned None".to_string();
                tracing::error!("[DdbClientImpl::signoff] {}", err);
                return Err(BingleError::Other(err));
            }
        };
        let msg = Message::Ddb(DdbMessage::Signoff(DdbSignoff {
            app: "ddb".to_string(),
            start_id: my_id,
            rippled: false,
            tag: None,
            response_tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&msg);

        // 3) Fire-and-forget: the transport ACK confirms delivery, no reply is awaited.
        tracing::debug!(
            "[DdbClientImpl::signoff] sending DdbSignoff: {:?}",
            crate::messages::LogMessage(&json)
        );
        match self
            .api()?
            .send_message_to_network(&nsk, &relay_user_b64, json, None)
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(BingleError::Other(
                "signoff send returned false".to_string(),
            )),
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::signoff] send_message_to_network failed: {}",
                    e
                );
                Err(e)
            }
        }
    }

    fn register_relay(
        &self,
        relay_id: String,
        relay_sig: Option<String>,
        endpoint6: Option<SocketAddr>,
    ) -> Result<(), BingleError> {
        // 1) Find relay to talk to (we also accept the relay_id parameter for the record)
        let relay = match self.find_relay() {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[DdbClientImpl::register_relay] find_relay failed: {}", e);
                return Err(e);
            }
        };
        let relay_user_b64 = match Self::relay_user_id(relay.id()) {
            Ok(u) => u,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::register_relay] relay_user_id (root) failed: {}",
                    e
                );
                return Err(e);
            }
        };
        // validate provided relay_id shape
        if let Err(e) = Self::relay_user_id(&relay_id) {
            tracing::error!(
                "[DdbClientImpl::register_relay] relay_user_id (param) failed: {}",
                e
            );
            return Err(e);
        }
        let nsk = NetworkEndpoint::new_direct(self.relay_addr(&relay)?);

        // 2) Build UpsertResolve using our id as startId and record.id
        let my_id = match self.api()?.get_my_id() {
            Some(id) => id,
            None => {
                let err = "get_my_id returned None".to_string();
                tracing::error!("[DdbClientImpl::register_relay] {}", err);
                return Err(BingleError::Other(err));
            }
        };
        let date = self.advert_dates.next_date();
        let am_relay = self.api()?.is_relay();
        let record = AdvertRecord::new_unsigned(
            my_id.clone(),
            None,
            Some(am_relay),
            Some(relay_id),
            relay_sig,
            date,
        )
        .with_endpoint6(emitted_endpoint6(
            endpoint6,
            allows_loopback_endpoint6(Some(&self.api)),
            "register_relay",
        ));
        let record = match self.api()?.get_signing_key() {
            Some(sk) => record.signed(&sk),
            None => record,
        };
        let original_signature = record.sig.clone().unwrap_or_else(|| "SIG".to_string());
        let up = Message::Ddb(DdbMessage::UpsertResolve(DdbUpsertResolve {
            app: "ddb".to_string(),
            start_id: my_id,
            epoch: 1,
            record,
            original_signature,
            rippled: false,
            tag: None,
            response_tag: None,
            text: None,
            data: None,
        }));
        let json: JsonValue = to_json_value(&up);

        // 3) Send and wait for response; validate UpdateResponse
        tracing::debug!(
            "[DdbClientImpl::register_relay] sending DdbUpsertResolve: {:?}",
            crate::messages::LogMessage(&json)
        );
        let resp = match self.api()?.send_message_to_network_with_response_timeout(
            &nsk,
            &relay_user_b64,
            json,
            None,
            DDB_RESPONSE_TIMEOUT,
        ) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(
                    "[DdbClientImpl::register_relay] send_message_to_network_with_response failed: {}",
                    e
                );
                return Err(e);
            }
        };
        tracing::debug!(
            "[DdbClientImpl::register_relay] received DdbUpdateResponse: {:?}",
            crate::messages::LogMessage(&resp)
        );
        warn_if_refused(&resp, "register_relay");

        let app_ok = resp
            .get("app")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s == "ddb")
            || resp.get("app").is_none();
        let ty_ok = resp.get("type").and_then(|v| v.as_str()) == Some("updateResponse");
        if app_ok && ty_ok {
            Ok(())
        } else {
            Err(BingleError::Other(
                "unexpected response (expected DdbUpdateResponse)".to_string(),
            ))
        }
    }

    fn lookup(&self, id: &str) -> Result<NetworkEndpoint, BingleError> {
        let (advert, _record) = self.fetch_advert(id)?;
        self.endpoint_from_advert(id, &advert)
    }

    fn lookup_candidates(&self, id: &str) -> Result<Vec<NetworkEndpoint>, BingleError> {
        let (advert, record) = self.fetch_advert(id)?;
        let direct6 = record
            .usable_endpoint6()
            .filter(|addr| self.connectable_endpoint6(addr))
            .filter(|_| can_send_ipv6(Some(&self.api)))
            .map(NetworkEndpoint::new_direct);
        let rest = self.endpoint_from_advert(id, &advert);
        match (direct6, rest) {
            (Some(v6), Ok(rest)) => Ok(vec![v6, rest]),
            // A peer whose other endpoint this node can't reach (a direct IPv4 endpoint, from an
            // IPv6-only node) is still reachable at its endpoint6.
            (Some(v6), Err(_)) => Ok(vec![v6]),
            (None, rest) => rest.map(|endpoint| vec![endpoint]),
        }
    }
}

impl DdbClientImpl {
    /// Whether a peer's `endpoint6` may be connected to (issue #611): an address a node may
    /// publish (global unicast). A peer's own client refuses to sign loopback, but a modified one
    /// could, and the sender would then try that port on its own device first. Loopback is
    /// accepted only when the engine allows it (`Engine::allows_loopback_endpoint6`, the loopback
    /// test topologies).
    fn connectable_endpoint6(&self, addr: &SocketAddr) -> bool {
        crate::ddb::is_emittable_endpoint6(addr)
            || (addr.is_ipv6()
                && addr.ip().is_loopback()
                && allows_loopback_endpoint6(Some(&self.api)))
    }

    /// Find the advert for `id` through a relay, and check its signature (issue #501 split this
    /// out of `lookup`). Returns the advert as JSON, which `endpoint_from_advert` reads, and as a
    /// record.
    fn fetch_advert(&self, id: &str) -> Result<(JsonValue, AdvertRecord), BingleError> {
        // 1) Find relay to talk to
        let relay = match self.find_relay() {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[DdbClientImpl::lookup] find_relay failed: {}", e);
                // No relay was available to query the distributed database (DDB) through: a
                // transient, retryable cause (issue #99).
                return Err(BingleError::Send {
                    kind: SendFailureKind::NoRelayAvailable,
                    detail: format!("no relay available to resolve recipient: {}", e),
                });
            }
        };

        // 2) Query it. When it has no record, ask the other relays before giving up: if
        // replication between relays has broken, the record may be held only by the relay the
        // recipient advertised on (issue #516).
        let resp = match self.query_relay(&relay, id) {
            Ok(resp) => resp,
            Err(BingleError::Send {
                kind: SendFailureKind::RecipientNotAdvertised,
                detail,
            }) => self
                .query_other_relays(&relay, id)
                .ok_or(BingleError::Send {
                    kind: SendFailureKind::RecipientNotAdvertised,
                    detail,
                })?,
            Err(e) => return Err(e),
        };
        // Build NetworkEndpoint from advert (supporting both direct endpoint and relay_id)
        let advert = match resp.get("advert") {
            Some(a) => a,
            None => {
                let err = "missing advert".to_string();
                tracing::error!("[DdbClientImpl::lookup] {}", err);
                return Err(BingleError::Send {
                    kind: SendFailureKind::MalformedAdvert,
                    detail: err,
                });
            }
        };

        // Deserialize advert record and validate signature
        let record: AdvertRecord =
            serde_json::from_value(advert.clone()).map_err(|e| BingleError::Send {
                kind: SendFailureKind::MalformedAdvert,
                detail: format!("Failed to deserialize AdvertRecord: {}", e),
            })?;

        if !record.verify() {
            return Err(BingleError::Send {
                kind: SendFailureKind::MalformedAdvert,
                detail: format!("AdvertRecord signature verification failed for {}", id),
            });
        }

        Ok((advert.clone(), record))
    }

    /// The endpoint `lookup` returns for an advert: its relay when it names one, otherwise its
    /// direct endpoint.
    fn endpoint_from_advert(
        &self,
        id: &str,
        advert: &JsonValue,
    ) -> Result<NetworkEndpoint, BingleError> {
        // Check if this is a relay-based record
        if let Some(relay_id_value) = advert.get("relayId") {
            let relay_id = match relay_id_value.as_str() {
                Some(s) => s.to_string(),
                None => {
                    let err = "relayId is not a string".to_string();
                    tracing::error!("[DdbClientImpl::lookup] {}", err);
                    return Err(BingleError::Send {
                        kind: SendFailureKind::MalformedAdvert,
                        detail: err,
                    });
                }
            };

            // For relay endpoints, we don't have direct address/channel info in the DDB record
            // The relay_id will be used to establish connection via the relay system
            return Ok(NetworkEndpoint::new_relay(relay_id, None, None));
        }

        // Fall back to direct endpoint if no relay_id
        if let Some(endpoint) = advert.get("endpoint") {
            let host = match endpoint.get("host").and_then(|v| v.as_str()) {
                Some(h) => h,
                None => {
                    let err = "missing endpoint.host".to_string();
                    tracing::error!("[DdbClientImpl::lookup] {}", err);
                    return Err(BingleError::Send {
                        kind: SendFailureKind::MalformedAdvert,
                        detail: err,
                    });
                }
            };
            let port = match endpoint.get("port").and_then(|v| v.as_u64()) {
                Some(p) => p as u16,
                None => {
                    let err = "missing endpoint.port".to_string();
                    tracing::error!("[DdbClientImpl::lookup] {}", err);
                    return Err(BingleError::Send {
                        kind: SendFailureKind::MalformedAdvert,
                        detail: err,
                    });
                }
            };
            // IPv4, or IPv6 bracketed or not; IPv4-mapped IPv6 is reduced to IPv4 (#493).
            let candidate = InetSocketAddress {
                host: host.to_string(),
                port,
            };
            let ip: IpAddr = match candidate.ip() {
                Some(ip) => ip,
                None => {
                    let err = format!("invalid host '{}': not an IP address", host);
                    tracing::error!("[DdbClientImpl::lookup] {}", err);
                    return Err(BingleError::Send {
                        kind: SendFailureKind::MalformedAdvert,
                        detail: err,
                    });
                }
            };
            let addr = SocketAddr::new(ip, port);
            // A node that reaches relays over IPv6 has no IPv4 route, so it can't reach a peer's
            // direct IPv4 endpoint. Direct IPv6 to the peer's endpoint6 comes with #501.
            if addr.is_ipv4()
                && crate::relay::relay_finder::relay_family_of(Some(&self.api))
                    == crate::relay::relay_finder::AddrFamily::V6
            {
                return Err(BingleError::Send {
                    kind: SendFailureKind::PeerUnreachable,
                    detail: format!(
                        "{} advertises only a direct IPv4 endpoint {}, and this node reaches the network over IPv6 only",
                        id, addr
                    ),
                });
            }
            return Ok(NetworkEndpoint::new_direct(addr));
        }

        Err(BingleError::Send {
            kind: SendFailureKind::MalformedAdvert,
            detail: "AdvertRecord contains neither relayId nor endpoint".to_string(),
        })
    }
}

/// Whether this node can send over IPv6: IPv6 STUN answered through its socket, so it has an IPv6
/// route and a socket that sends IPv6 (`nat_type_v6` is `OpenFirewalled` or `Open`). A firewalled
/// node can still connect out to an `Open` peer (issue #501). Without an engine, no.
/// Whether the engine behind `api` allows a loopback `endpoint6` (issues #501, #611).
fn allows_loopback_endpoint6(api: Option<&crate::api::bingle_api::BingleApiBothType>) -> bool {
    let Some(api) = api.and_then(|a| a.upgrade()) else {
        return false;
    };
    let mut allows = false;
    api.with_engine(&mut |engine| allows = engine.allows_loopback_endpoint6());
    allows
}

fn can_send_ipv6(api: Option<&crate::api::bingle_api::BingleApiBothType>) -> bool {
    let Some(api) = api.and_then(|a| a.upgrade()) else {
        return false;
    };
    let mut can = false;
    api.with_engine(&mut |engine| {
        can = matches!(
            engine.nat_type_v6(),
            crate::engine::NatTypeV6::OpenFirewalled | crate::engine::NatTypeV6::Open
        )
    });
    can
}
