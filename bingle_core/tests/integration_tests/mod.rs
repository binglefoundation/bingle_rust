// All integration tests requiring external resources (localnet blockchain or internet).
// Referenced from integration_all.rs.

// Blockchain integration tests that hit localnet
#[path = "../integration/blockchain/algo_bingle_buy_flow_localnet.rs"]
pub mod algo_bingle_buy_flow_localnet;
#[path = "../integration/blockchain/algo_bingle_cache_localnet.rs"]
pub mod algo_bingle_cache_localnet;
#[path = "../integration/blockchain/algo_bingle_integration_localnet.rs"]
pub mod algo_bingle_integration_localnet;
#[path = "../integration/blockchain/algo_bingle_register_opt_in_app_localnet.rs"]
pub mod algo_bingle_register_opt_in_app_localnet;
#[path = "../integration/blockchain/algo_bingle_sell_flow_localnet.rs"]
pub mod algo_bingle_sell_flow_localnet;
#[path = "../integration/blockchain/algo_bingle_static_endpoint_integration.rs"]
pub mod algo_bingle_static_endpoint_integration;
#[path = "../integration/blockchain/unique_handle.rs"]
pub mod unique_handle;
// API integration tests that need localnet
#[path = "../integration/api/connection_tests.rs"]
pub mod connection_tests;
#[path = "../integration/api/send_message_to_id_integration.rs"]
pub mod send_message_to_id_integration;
#[path = "../integration/api/signoff_on_stop_localnet.rs"]
pub mod signoff_on_stop_localnet;
// API tests needing localnet
#[path = "../api/endpoint_identify_integration.rs"]
pub mod endpoint_identify_integration;
// Blockchain unit-ish tests gated by localnet
// (dapp_app_integration moved to the algo_ops crate)
#[path = "../blockchain/algo_bingle/register_collision.rs"]
pub mod register_collision;
#[path = "../blockchain/algo_bingle/register_uniqueness.rs"]
pub mod register_uniqueness;
// Engine integration tests needing localnet
#[path = "../integration/engine/advert_expiry_localnet.rs"]
pub mod advert_expiry_localnet;
#[path = "../integration/engine/direct_ipv6_localnet.rs"]
pub mod direct_ipv6_localnet;
#[path = "../integration/engine/handle_lookup_localnet.rs"]
pub mod handle_lookup_localnet;
#[path = "../integration/engine/relay_permission_eviction_localnet.rs"]
pub mod relay_permission_eviction_localnet;
#[path = "../integration/engine/route_incoming_sender_auth_localnet.rs"]
pub mod route_incoming_sender_auth_localnet;
#[path = "../integration/engine/triangle_v6_localnet.rs"]
pub mod triangle_v6_localnet;
// Relay localnet test
#[path = "../integration/relay/relay_discovery_allow_relay_localnet.rs"]
pub mod relay_discovery_allow_relay_localnet;
#[path = "../integration/relay/relay_selection_dead_relays_localnet.rs"]
pub mod relay_selection_dead_relays_localnet;
#[path = "../relay/relay_updater_localnet.rs"]
pub mod relay_updater_localnet;
// Internet tests: live STUN over real internet UDP
#[path = "../stun/stun_live_udp_mux.rs"]
pub mod stun_live_udp_mux;
