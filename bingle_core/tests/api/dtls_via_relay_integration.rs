use bingle_core::dtls::HandleTurn;
use bingle_core::engine::BingleAccessUnsafeForTests;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::util::test_util::init_test_logging;
use crate::util::test_util::{ADDRESS_10MIL, ADDRESS_RECEIVE, ADDRESS_SPEND};
use bingle_core::api::bingle_api::{BingleApi, BingleError, Handle, NetworkEndpoint, StartOptions};
use bingle_core::api::bingle_api_impl::BingleApiImpl;
use bingle_core::dtls::network_mux_trait::NetworkMux;
use bingle_core::dtls::network_mux_udp::UdpNetworkMux;
use bingle_core::dtls::{Dtls, DtlsOpenSsl};
use bingle_core::messages::types::{RelayCall, RelayListen};
use bingle_core::messages::{Message, PlainTextMessage, RelayMessage};
use bingle_core::turn::turn_handler::TurnHandler;

use crate::util::test_util;

use crate::util::pki;

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

#[ntest::timeout(90_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls_send_via_relay_end_to_end() {
    let protocol = send_via_relay(false).expect("negotiated protocol");
    assert_eq!(protocol.version, "DTLSv1.2");
}

/// Issues #737 and #772: a client that originates DTLS 1.3 and a server that accepts it negotiate
/// it, with the hybrid post-quantum group, through a relay's TURN channel. The relay itself stays on DTLS 1.2, so each peer's own session
/// with the relay is a mixed 1.3/1.2 pair, and the first ClientHello (over 1 KB with the hybrid key
/// share) crosses the relay in fragments.
#[ntest::timeout(90_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_send_via_relay_negotiates_x25519mlkem768() {
    let protocol = send_via_relay(true).expect("negotiated protocol");
    assert_eq!(protocol.version, "DTLSv1.3");
    assert_eq!(protocol.group, "X25519MLKEM768");
}

/// Send "Via relay" from a client to a server through a relay's TURN channel, check it arrives,
/// and return what the client's session over the relay negotiated.
fn send_via_relay(dtls13: bool) -> Option<bingle_core::dtls::dtls13::NegotiatedProtocol> {
    init_test_logging();

    // 1) Start a DTLS target node (server) with its own UDP mux and capture received payloads
    let certs = pki::generate_ed25519_test_certs();
    let server_cert_pem: Vec<u8> = certs.server_crt.clone();
    let server_key_pem: Vec<u8> = certs.server_key.clone();
    let ca_pem: Vec<u8> = certs.ca_crt.clone();

    // Bind to an OS-assigned port (0) rather than find_unused_loopback_port(), which drops its
    // probe socket before we re-bind — a TOCTOU window a parallel test can win (observed as
    // "Address already in use"). The target's address is read back from the mux via local_addr()
    // wherever it is needed.
    let mut mux_target = UdpNetworkMux::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind target mux");

    // Server will record the first plaintext message it receives
    let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let received_clone = received.clone();

    let dtls_server = DtlsOpenSsl::new("server".to_string())
        .with_dtls13_accept(dtls13)
        .with_dangerous_debug(true)
        .with_server_signing_cert(server_cert_pem.clone())
        .with_server_signing_private_key(server_key_pem.clone())
        .with_client_cert(certs.client_crt.clone())
        .with_client_private_key(certs.client_key.clone())
        .with_ca_cert(ca_pem.clone())
        // App-layer verification keeps things simple for tests using custom PKI
        .with_app_layer_only_verification(true)
        .with_handle_message(Arc::new(move |_server, _from, _issuer, data| {
            if let Ok(mut g) = received_clone.lock() {
                g.push(test_util::maybe_unwrap_data_single(data).to_vec());
            }
        }));

    // Add TURN handler to dtls_server for client mode (non-relay)
    let turn_client = Arc::new(bingle_core::turn::turn_handler::TurnClientImpl::new());

    // Install TURN handler on the mutable mux_target before wrapping in Arc
    {
        let turn_client_clone = turn_client.clone();
        let local_address = Some(mux_target.local_addr().unwrap());
        let th: HandleTurn = Arc::new(
            move |source: &dyn NetworkMux, from: &SocketAddr, packet: &[u8]| {
                // Handle TURN ChannelData for client (non-relay) mode
                if let Some(wrapped) =
                    turn_client_clone.handle_turn_incoming(Some(from), local_address, packet)
                {
                    // Non-relay role: this packet is for us. Re-inject the stripped payload into the UDP mux
                    if let Some(udp) = source
                        .as_any()
                        .downcast_ref::<bingle_core::dtls::network_mux_udp::UdpNetworkMux>(
                    ) {
                        udp.reprocess(&wrapped.network_endpoint, &wrapped.message);
                        tracing::info!(
                            "[handle turn target] reprocessed {} bytes from {}",
                            wrapped.message.len(),
                            wrapped.network_endpoint
                        );
                    } else {
                        tracing::warn!(
                            "[handle turn target] source is not UdpNetworkMux; cannot reprocess"
                        );
                    }
                } else {
                    tracing::debug!(
                        "[handle_turn target] handle_turn_incoming returned None (ignored)"
                    );
                }
            },
        );
        mux_target.set_handle_turn(Some(&th));
    }
    let mux_target_arc = Arc::new(mux_target);
    mux_target_arc.start().expect("start target mux");
    dtls_server
        .start(mux_target_arc.clone())
        .expect("start dtls server");

    // 2) Start a relay node using the BingleApiImpl pattern (as in endpoint_identify_via_forced_stun).
    // Bind to an OS-assigned port (0) and read the actual bound address back after start (see the
    // note on the target mux above re: the find_unused_loopback_port TOCTOU). The relay is
    // addressed directly by that resolved address below, so an ephemeral port is fine.
    let relay_opts = StartOptions {
        handle: Handle::from("relay"),
        algo_passphrase: Some(test_util::PASSPHRASE_10MIL.to_string()),
        static_ip: Some(addr(0)),
        am_relay: true,
        stun_servers: None,
        algo_provider_config: None,
        algo_network: None,
        app_id: None,
        asset_id: None,
        log_level: None,
        handle_cache_expiry: None,
        dangerous_debug: true,
        log_mode: bingle_core::util::logging::LogMode::Plain,
        wait_response_timeout: None,
        advert_ttl: None,
        ip_family: Default::default(),
        stun_hosts: None,
        nat64_prefix: None,
        reject_legacy_advert_dates: false,
        ipv6_triangle_test: false,
        best_ip_family: false,
        dtls13_accept: false,
        dtls13_originate: false,
    };
    let relay_api = BingleApiImpl::new(&relay_opts);
    relay_api.set_id_to_handle_lookup_mock_for_tests(Box::new(|user_id| {
        if user_id.is_empty() {
            Ok(None)
        } else {
            Ok(Some("mock-dtls-peer".to_string()))
        }
    }));
    relay_api
        .access_unsafe_for_tests(|a: &mut BingleApiImpl| a.start(&relay_opts))
        .expect("start relay api");
    // Resolve the relay's actual loopback address from its bound mux and use it for all
    // subsequent direct addressing (Listen/Call sends and the relay endpoint).
    let relay_addr = addr(
        relay_api
            .engine_mux_for_tests()
            .expect("relay mux should be available")
            .local_addr()
            .expect("relay mux should have a bound address")
            .port(),
    );
    if !test_util::wait_for_relay_available(&relay_api, Duration::from_secs(30)) {
        panic!("relay did not become Available within 30s");
    }

    // 3) Send RelayListen from the DTLS target node to the relay and validate registration
    let listen_msg = Message::Relay(RelayMessage::Listen(RelayListen {
        app: None,
        tag: None,
    }));
    let listen_msg_bytes = serde_json::to_vec(&listen_msg).expect("serialize listenMsg");
    dtls_server
        .send(&NetworkEndpoint::new_direct(relay_addr), &listen_msg_bytes)
        .expect("send listenMsg");

    turn_client.handle_listen(ADDRESS_10MIL, &relay_addr);

    // 1) Start a DTLS source node (client) with its own UDP mux and capture received payloads
    let certs2 = pki::generate_ed25519_test_certs_with_key(ADDRESS_SPEND.to_string().as_str());
    let server_cert_pem2: Vec<u8> = certs2.server_crt.clone();
    let server_key_pem2: Vec<u8> = certs2.server_key.clone();
    let ca_pem2: Vec<u8> = certs2.ca_crt.clone();

    // Bind to an OS-assigned port (0); the client's address is read back via local_addr() where
    // needed (see the target mux note above re: the find_unused_loopback_port TOCTOU).
    let mut mux_client = UdpNetworkMux::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind target mux 2");

    // Add TURN handler to dtls_client for client mode (non-relay)
    let turn_client2 = Arc::new(bingle_core::turn::turn_handler::TurnClientImpl::new());
    let turn_client2_clone = turn_client2.clone();

    // Install TURN handler on the mutable mux_client before wrapping in Arc
    {
        let local_address = Some(mux_client.local_addr().unwrap());
        let th: HandleTurn = Arc::new(
            move |source: &dyn NetworkMux, from: &SocketAddr, packet: &[u8]| {
                // Handle TURN ChannelData for client (non-relay) mode
                if let Some(wrapped) =
                    turn_client2_clone.handle_turn_incoming(Some(from), local_address, packet)
                {
                    // Non-relay role: this packet is for us. Re-inject the stripped payload into the UDP mux
                    if let Some(udp) = source
                        .as_any()
                        .downcast_ref::<bingle_core::dtls::network_mux_udp::UdpNetworkMux>(
                    ) {
                        udp.reprocess(&wrapped.network_endpoint, &wrapped.message);
                        tracing::info!(
                            "[handle turn client] reprocessed {} bytes from {}",
                            wrapped.message.len(),
                            wrapped.network_endpoint
                        );
                    } else {
                        tracing::warn!(
                            "[handle turn client] source is not UdpNetworkMux; cannot reprocess"
                        );
                    }
                } else {
                    tracing::debug!(
                        "[handle_turn client] handle_turn_incoming returned None (ignored)"
                    );
                }
            },
        );
        mux_client.set_handle_turn(Some(&th));
    }

    let mux_client_arc = Arc::new(mux_client);

    // Shared state to capture the channel from RelayResponse
    let captured_channel: Arc<Mutex<Option<u16>>> = Arc::new(Mutex::new(None));
    let captured_channel_clone = captured_channel.clone();

    let dtls_client = DtlsOpenSsl::new("client".to_string())
        .with_dtls13_originate(dtls13)
        .with_dangerous_debug(true)
        .with_server_signing_cert(server_cert_pem2.clone())
        .with_server_signing_private_key(server_key_pem2.clone())
        .with_client_cert(certs2.client_crt.clone())
        .with_client_private_key(certs2.client_key.clone())
        .with_ca_cert(ca_pem2.clone())
        // App-layer verification keeps things simple for tests using custom PKI
        .with_app_layer_only_verification(true)
        .with_handle_message(Arc::new(move |_server, _from, issuer, data| {
            let unwrapped = test_util::maybe_unwrap_data_single(data);
            tracing::info!("dtls_client received: {:?} on ${issuer}", unwrapped);
            if let Ok(message) = serde_json::from_slice::<Message>(unwrapped) {
                tracing::info!("Parsed message: {:?}", message);
                if let Message::Relay(RelayMessage::RelayResponse(relay_response)) = message
                    && let Some(channel) = relay_response.channel
                    && let Ok(mut guard) = captured_channel_clone.lock()
                {
                    *guard = Some(channel);
                    tracing::info!("Captured channel: {}", channel);
                }
            } else {
                tracing::warn!("Failed to parse message from JSON bytes");
            }
        }));

    mux_client_arc.start().expect("start client mux");
    dtls_client
        .start(mux_client_arc.clone())
        .expect("start dtls client");

    // 4) Send RelayCall from dtls client to relay
    let call_msg = Message::Relay(RelayMessage::Call(RelayCall {
        app: None,
        called_id: ADDRESS_RECEIVE.to_string(),
        tag: None,
    }));
    let call_msg_bytes = serde_json::to_vec(&call_msg).expect("serialize call_msg");
    dtls_client
        .send(&NetworkEndpoint::new_direct(relay_addr), &call_msg_bytes)
        .expect("send listenMsg");

    // Wait long enough for relay-side send to include packet-transport ACK wait.
    // Without retries implemented yet, send may pause for the ACK wait timeout.
    let start = Instant::now();
    let mut channel_received = false;
    while start.elapsed() < Duration::from_secs(60) {
        if let Ok(guard) = captured_channel.lock()
            && guard.is_some()
        {
            channel_received = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        channel_received,
        "Should receive RelayResponse with channel"
    );

    // Extract the channel value and create relay endpoint
    let channel = {
        let guard = captured_channel.lock().expect("lock captured_channel");
        guard.expect("channel should be present")
    };

    TurnHandler::handle_call_response(
        turn_client2.as_ref(),
        &(relay_addr.clone()),
        &(mux_target_arc
            .local_addr()
            .expect("mux target has local addr")),
        channel,
        ADDRESS_10MIL,
    );

    let relay_endpoint =
        NetworkEndpoint::new_relay(ADDRESS_10MIL.to_string(), Some(relay_addr), Some(channel));

    let test_msg = Message::PlainText(PlainTextMessage {
        app: None,
        r#type: None,
        text: "Via relay".to_string(),
        cipher_suite: None,
        protocol_version: None,
        key_exchange_group: None,
        sent_time: None,
        signature: None,
    });
    let test_msg_bytes = serde_json::to_vec(&test_msg).expect("serialize listenMsg");

    dtls_client
        .send(&relay_endpoint, &test_msg_bytes)
        .expect("send test_msg");

    let start = Instant::now();
    let arrived = || {
        received.lock().is_ok_and(|g| {
            g.iter()
                .any(|m| String::from_utf8_lossy(m).contains("Via relay"))
        })
    };
    while !arrived() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        arrived(),
        "the server did not receive the message via the relay"
    );
    dtls_client.negotiated_protocol(&relay_endpoint)
}

// Minimal API stub for Router context in this test
#[allow(dead_code)]
struct MockApi;
impl bingle_core::api::bingle_api::BingleApi for MockApi {
    fn sent_session_security(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::SessionSecurity> {
        None
    }
    fn list_all_relays(
        &self,
        _include_self: bool,
    ) -> Vec<bingle_core::relay::relay_finder::RelayInfo> {
        Vec::new()
    }
    fn set_on_listening(
        &self,
        _handler: Option<std::sync::Arc<bingle_core::api::bingle_api::OnListeningHandler>>,
    ) {
    }
    fn get_algo_provider_config(&self) -> Option<algo_ops::AlgoChainConfig> {
        None
    }
    fn get_handle(&self) -> Option<String> {
        None
    }
    fn get_user_id(&self) -> Option<String> {
        None
    }
    fn debug_print_options(&self) {}
    fn get_my_id(&self) -> Option<String> {
        None
    }
    fn get_app_id(&self) -> Option<u64> {
        None
    }
    fn start(&self, _options: &StartOptions) -> Result<(), BingleError> {
        Ok(())
    }
    fn stop(&self) {}
    fn network_change(&self) {}
    fn handle_lookup(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Result<Option<bingle_core::api::bingle_api::UserId>, BingleError> {
        Ok(None)
    }
    fn handle_lookup_partial(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Result<
        Option<(
            bingle_core::api::bingle_api::UserId,
            bingle_core::api::bingle_api::Handle,
        )>,
        BingleError,
    > {
        Ok(None)
    }
    fn handle_lookup_by_id(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
    ) -> Option<bingle_core::api::bingle_api::Handle> {
        None
    }
    fn send_message_to_id(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        Ok(false)
    }
    fn send_message_to_handle(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        Ok(false)
    }
    fn send_message_to_network(
        &self,
        _network_source_key: &NetworkEndpoint,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        Ok(false)
    }
    fn send_message_to_id_with_response(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Err(BingleError::Other("ni".into()))
    }
    fn send_message_to_handle_with_response(
        &self,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Err(BingleError::Other("ni".into()))
    }
    fn send_message_to_network_with_response(
        &self,
        _network_source_key: &NetworkEndpoint,
        _user_id: &bingle_core::api::bingle_api::UserId,
        _message: serde_json::Value,
        _progress: Option<Arc<bingle_core::api::bingle_api::ProgressCallback>>,
    ) -> Result<serde_json::Value, BingleError> {
        Err(BingleError::Other("ni".into()))
    }
    fn set_on_message(
        &self,
        _handler: Option<Arc<bingle_core::api::bingle_api::OnMessageHandler>>,
    ) {
    }
    fn set_on_connect(
        &self,
        _handler: Option<Arc<bingle_core::api::bingle_api::OnConnectHandler>>,
    ) {
    }
}

impl bingle_core::api::bingle_api::BingleApiInternal for MockApi {
    fn get_relay_state(&self) -> String {
        "off".to_string()
    }
}
