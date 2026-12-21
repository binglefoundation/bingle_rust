// Grouped engine tests

#[path = "dtls_send_no_lazy_start.rs"]
pub mod dtls_send_no_lazy_start;

#[path = "engine_bingle_dtls_basic.rs"]
pub mod engine_bingle_dtls_basic;

#[path = "engine_connections.rs"]
pub mod engine_connections;

#[path = "turn_relay_integration.rs"]
pub mod turn_relay_integration;

#[path = "turn_relay_forwards_dtls.rs"]
pub mod turn_relay_forwards_dtls;

#[path = "ddb_upsert.rs"]
pub mod ddb_upsert;

#[path = "ddb_client_non_optional.rs"]
pub mod ddb_client_non_optional;

#[path = "seen_endpoints.rs"]
pub mod seen_endpoints;

#[path = "seen_endpoints_expiry.rs"]
pub mod seen_endpoints_expiry;

#[path = "engine_bind_unspecified_ip.rs"]
pub mod engine_bind_unspecified_ip;

#[path = "engine_start.rs"]
pub mod engine_start;

#[path = "relay_roots_ddb.rs"]
pub mod relay_roots_ddb;

#[path = "start_with_addr_listening.rs"]
pub mod start_with_addr_listening;

#[path = "turn_no_public_addr.rs"]
pub mod turn_no_public_addr;

#[path = "set_public_addr.rs"]
pub mod set_public_addr;

#[path = "send_to_peer_guards.rs"]
pub mod send_to_peer_guards;

#[path = "stun_state_engine.rs"]
pub mod stun_state_engine;

#[path = "cipher_suite_injection.rs"]
pub mod cipher_suite_injection;

#[path = "send_status.rs"]
pub mod send_status;

#[path = "no_connection.rs"]
pub mod no_connection;

#[path = "no_connection_retry.rs"]
pub mod no_connection_retry;

#[path = "stun_no_response_no_connection.rs"]
pub mod stun_no_response_no_connection;

#[path = "stun_address_change.rs"]
pub mod stun_address_change;

#[path = "engine_restart_reidentify.rs"]
pub mod engine_restart_reidentify;

#[path = "sender_auth.rs"]
pub mod sender_auth;

#[path = "ddb_upsert_relay_check.rs"]
pub mod ddb_upsert_relay_check;

#[path = "advert_refresh.rs"]
pub mod advert_refresh;

#[path = "relay_keep_alive_engine.rs"]
pub mod relay_keep_alive_engine;

#[path = "relay_reregister_triggers.rs"]
pub mod relay_reregister_triggers;

#[path = "register_v6.rs"]
pub mod register_v6;

#[path = "ipv4_lost.rs"]
pub mod ipv4_lost;
#[path = "ipv4_lost_on_ipv6.rs"]
pub mod ipv4_lost_on_ipv6;
#[path = "ipv6_lost_on_ipv6.rs"]
pub mod ipv6_lost_on_ipv6;
#[path = "relay_family.rs"]
pub mod relay_family;

#[path = "stun_inconsistent_relay.rs"]
pub mod stun_inconsistent_relay;

#[path = "symmetric_nat_turn.rs"]
pub mod symmetric_nat_turn;

#[path = "nat_v6.rs"]
pub mod nat_v6;

#[path = "stun_per_family.rs"]
pub mod stun_per_family;

#[path = "triangle_v4.rs"]
pub mod triangle_v4;

#[path = "triangle_v6.rs"]
pub mod triangle_v6;

#[path = "relay_suspect_recovery.rs"]
pub mod relay_suspect_recovery;

#[path = "endpoint6_advert.rs"]
pub mod endpoint6_advert;

#[path = "network_change.rs"]
pub mod network_change;

#[path = "ipv4_lost_network_change.rs"]
pub mod ipv4_lost_network_change;

#[path = "ipv4_returns.rs"]
pub mod ipv4_returns;

#[path = "family_in_use.rs"]
pub mod family_in_use;

#[path = "best_family.rs"]
pub mod best_family;

#[path = "no_route.rs"]
pub mod no_route;

#[path = "stun_lookup_ipv4.rs"]
pub mod stun_lookup_ipv4;

#[path = "ipv4_translator.rs"]
pub mod ipv4_translator;

#[path = "ipv6_no_route.rs"]
pub mod ipv6_no_route;

#[path = "ipv6_settle.rs"]
pub mod ipv6_settle;

#[path = "nat_idle_keep_alive.rs"]
pub mod nat_idle_keep_alive;

#[path = "reregister_after_reset.rs"]
pub mod reregister_after_reset;

#[path = "nat64_switch.rs"]
pub mod nat64_switch;

#[path = "network_move_retest.rs"]
pub mod network_move_retest;
