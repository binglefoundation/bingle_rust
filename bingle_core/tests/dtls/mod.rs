// Grouped DTLS tests

#[path = "dtls_client_echo_roundtrip.rs"]
pub mod dtls_client_echo_roundtrip;

#[path = "dtls_external_openssl_server.rs"]
pub mod dtls_external_openssl_server;

#[path = "dtls_loopback_e2e.rs"]
pub mod dtls_loopback_e2e;

#[path = "dtls_simultaneous_connect.rs"]
pub mod dtls_simultaneous_connect;

#[path = "dtls_multi_client_loopback_e2e.rs"]
pub mod dtls_multi_client_loopback_e2e;

#[path = "dtls_openssl_smoke.rs"]
pub mod dtls_openssl_smoke;

#[path = "dtls_peer_certificate_handlers.rs"]
pub mod dtls_peer_certificate_handlers;

#[path = "dtls_server_peer_cert_rejection.rs"]
pub mod dtls_server_peer_cert_rejection;

#[path = "dtls_start_with_network_mux.rs"]
pub mod dtls_start_with_network_mux;

#[path = "dtls_client_keeps_stream_open.rs"]
pub mod dtls_client_keeps_stream_open;

#[path = "dtls_stun_interleave_handshake.rs"]
pub mod dtls_stun_interleave_handshake;

#[path = "network_mux_udp_tests.rs"]
pub mod network_mux_udp_tests;

#[path = "network_mux_udp_dual_stack.rs"]
pub mod network_mux_udp_dual_stack;

#[path = "network_mux_nat64.rs"]
pub mod network_mux_nat64;

#[path = "dtls_ipv6_loopback_e2e.rs"]
pub mod dtls_ipv6_loopback_e2e;

#[path = "dtls_connect_deadline.rs"]
pub mod dtls_connect_deadline;

#[path = "network_mux_udp_reprocess.rs"]
pub mod network_mux_udp_reprocess;

#[path = "dtls_debug_alert.rs"]
pub mod dtls_debug_alert;

#[path = "dtls_debug_sequence.rs"]
pub mod dtls_debug_sequence;

#[path = "dtls_client_reconnect.rs"]
pub mod dtls_client_reconnect;
use crate::util::pki;
#[path = "test_handlers.rs"]
pub mod test_handlers;

#[path = "dtls_debug_handshake.rs"]
pub mod dtls_debug_handshake;

#[path = "dtls_issuer_mapping.rs"]
pub mod dtls_issuer_mapping;

#[path = "dtls_peer_certificate_issuer_trim.rs"]
pub mod dtls_peer_certificate_issuer_trim;

#[path = "dtls_handshake_failure_retry.rs"]
pub mod dtls_handshake_failure_retry;
#[path = "dtls_send_signature.rs"]
pub mod dtls_send_signature;
#[path = "network_mux_udp_socket_close.rs"]
pub mod network_mux_udp_socket_close;

#[path = "dtls_send_stream_lock_contention.rs"]
pub mod dtls_send_stream_lock_contention;

#[path = "dtls_peer_worker_stage1.rs"]
pub mod dtls_peer_worker_stage1;

#[path = "peer_cmd_display.rs"]
pub mod peer_cmd_display;

#[path = "dtls_reconnect_after_worker_close.rs"]
pub mod dtls_reconnect_after_worker_close;

#[path = "dtls_client_peer_cert_rejection.rs"]
pub mod dtls_client_peer_cert_rejection;

#[path = "dtls_app_layer_verification.rs"]
pub mod dtls_app_layer_verification;

#[path = "dtls_forged_ca_rejection.rs"]
pub mod dtls_forged_ca_rejection;

#[path = "dtls_expected_peer_id.rs"]
pub mod dtls_expected_peer_id;

#[path = "dtls_nat_rebind.rs"]
pub mod dtls_nat_rebind;

#[path = "dtls_accept_handover.rs"]
pub mod dtls_accept_handover;

#[path = "dtls_cookie.rs"]
pub mod dtls_cookie;

#[path = "dtls_send_during_handshake.rs"]
pub mod dtls_send_during_handshake;

#[path = "dtls_handshake_loss.rs"]
pub mod dtls_handshake_loss;

#[path = "dtls13_switches.rs"]
pub mod dtls13_switches;

#[path = "dtls_debug_unified_header.rs"]
pub mod dtls_debug_unified_header;
#[path = "dtls_mtu.rs"]
pub mod dtls_mtu;

#[path = "network_mux_ipv4_port_claim.rs"]
pub mod network_mux_ipv4_port_claim;

#[path = "dtls_session_generation.rs"]
pub mod dtls_session_generation;

#[path = "dtls_session_protocol_on_receive.rs"]
pub mod dtls_session_protocol_on_receive;
