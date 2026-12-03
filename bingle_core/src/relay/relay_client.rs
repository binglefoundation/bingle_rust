use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value as JsonValue;

use crate::api::bingle_api::{BingleError, NetworkEndpoint, SendFailureKind};
use crate::ddb::client::DdbClient;
use crate::messages::marshal::to_json_value;
use crate::messages::types::RelayCall;
use crate::messages::{Message, RelayMessage};
use crate::stun::AddrFamily;

/// How long to wait for a relay to answer a `Call` (issue #278). A relay that knows the target
/// answers promptly, so this matches the DTLS connect timeout rather than the generic response
/// timeout: when the target is offline, a send gives up in seconds instead of a minute and a half.
const RELAY_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// RelayClient: opens a relay channel to a target id via a given relay NSK.
///
/// Behaviour:
/// - Accept a relay NetworkEndpoint (NSK) that carries a relay_id and optionally a relay_address.
/// - If relay_address is missing, look it up via DdbClient::lookup(relay_id) and extract the direct address.
/// - Send Relay::Call(calledId = target_id) to the relay using BingleApi and await response.
/// - Parse the RelayResponse to obtain the allocated channel.
/// - Return a populated NetworkEndpoint with relay_id, relay_address and relay_channel.
#[derive(Clone)]
pub struct RelayClient {
    api: crate::api::bingle_api::BingleApiBothType,
    ddb: Arc<dyn DdbClient>,
}

impl RelayClient {
    pub fn new(api: crate::api::bingle_api::BingleApiBothType, ddb: Arc<dyn DdbClient>) -> Self {
        Self { api, ddb }
    }

    fn api(&self) -> Result<Arc<dyn crate::api::bingle_api::BingleApiBoth>, BingleError> {
        self.api.upgrade().ok_or_else(|| {
            let err = "BingleApi dropped".to_string();
            tracing::error!("[RelayClient::api] {}", err);
            BingleError::Other(err)
        })
    }

    /// The IPv6 endpoint of the relay `relay_id`, from the engine's relay finder. An error when the
    /// relay has none, since a node that reaches relays over IPv6 can't use its IPv4 endpoint.
    fn relay_ipv6_endpoint(&self, relay_id: &str) -> Result<SocketAddr, BingleError> {
        let mut found = None;
        self.api()?
            .with_engine(&mut |e| found = e.relay_address_by_id(relay_id));
        found
            .filter(|a| a.is_ipv6())
            .ok_or_else(|| BingleError::Send {
                kind: SendFailureKind::NoRelayAvailable,
                detail: format!(
                    "relay {} has no IPv6 endpoint, and this node reaches relays over IPv6 only",
                    relay_id
                ),
            })
    }

    /// Open a channel via the relay identified in `relay_nsk` to the provided `target_id`.
    /// Returns a NetworkEndpoint suitable for sending data via the relay (with channel and address set).
    pub fn call(
        &self,
        relay_nsk: &NetworkEndpoint,
        target_id: &str,
    ) -> Result<NetworkEndpoint, BingleError> {
        tracing::info!(
            "[RelayClient::call] my_id={:?}, relay_nsk: {:?}, target_id: {}",
            self.api.upgrade().and_then(|a| a.get_my_id()),
            relay_nsk,
            target_id
        );

        // Validate the relay id is present
        let relay_id = relay_nsk
            .relay_id()
            .ok_or_else(|| {
                BingleError::Other("RelayClient::call: relay_nsk has no relay_id".to_string())
            })?
            .to_string();

        // Ensure we have a relay address (SocketAddr)
        let family = crate::relay::relay_finder::relay_family_of(Some(&self.api));
        let relay_addr: SocketAddr = if family == AddrFamily::V6 {
            // Over IPv6 the relay's advert gives only its IPv4 endpoint; its IPv6 endpoint comes
            // from its on-chain record, through the relay finder (issue #551).
            match relay_nsk.relay_address().filter(|a| a.is_ipv6()) {
                Some(addr) => addr,
                None => self.relay_ipv6_endpoint(&relay_id)?,
            }
        } else if let Some(addr) = relay_nsk.relay_address() {
            addr
        } else {
            // Resolve via DDB using the relay's id
            let resolved = self
                .ddb
                .lookup(&relay_id)
                .map_err(|e| BingleError::Other(e.to_string()))?;
            // The relay should advertise a direct endpoint in DDB
            resolved.inet_socket_address().ok_or_else(|| {
                BingleError::Other(
                    "RelayClient::call: DDB lookup for relay did not return a direct endpoint"
                        .to_string(),
                )
            })?
        };

        // Build the Relay::Call message
        let msg = Message::Relay(RelayMessage::Call(RelayCall {
            app: None,
            called_id: target_id.to_string(),
            tag: None,
        }));
        let json: JsonValue = to_json_value(&msg);

        // Send to the relay and await response
        let relay_endpoint = NetworkEndpoint::new_direct(relay_addr);
        let resp = self.api()?.send_message_to_network_with_response_timeout(
            &relay_endpoint,
            &relay_id,
            json,
            None,
            RELAY_CALL_TIMEOUT,
        )?;

        // Parse channel from the RelayResponse
        let ty = resp
            .get("type")
            .and_then(|v: &serde_json::Value| v.as_str())
            .unwrap_or("");
        let channel_opt = match ty {
            "RelayResponse" => resp
                .get("channel")
                .and_then(|v: &serde_json::Value| v.as_u64())
                .map(|v| v as u16),
            _ => None,
        };
        let channel = channel_opt.ok_or_else(|| {
            BingleError::Other(
                "RelayClient::call: unexpected response (missing channel)".to_string(),
            )
        })?;

        // Return a relay endpoint configured with address + channel + relay id
        Ok(NetworkEndpoint::new_relay(
            relay_id,
            Some(relay_addr),
            Some(channel),
        ))
    }
}
