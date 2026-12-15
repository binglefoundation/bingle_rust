// Grouped STUN tests

#[path = "endpoint_finder_tests.rs"]
pub mod endpoint_finder_tests;

#[path = "endpoint_finder_impl_send_handler.rs"]
pub mod endpoint_finder_impl_send_handler;

#[path = "simple_server_consistent.rs"]
pub mod simple_server_consistent;

#[path = "simple_server_inconsistent.rs"]
pub mod simple_server_inconsistent;

#[path = "blocked_detection.rs"]
pub mod blocked_detection;

#[path = "reset_state_resumes_polling.rs"]
pub mod reset_state_resumes_polling;

#[path = "blocked_then_recovery.rs"]
pub mod blocked_then_recovery;

#[path = "reset_state_after_blocked.rs"]
pub mod reset_state_after_blocked;

#[path = "mapped_address_families.rs"]
pub mod mapped_address_families;

#[path = "per_family_state.rs"]
pub mod per_family_state;

#[path = "repoll_round.rs"]
pub mod repoll_round;

#[path = "restart_round.rs"]
pub mod restart_round;

#[path = "ipv6_unanswered.rs"]
pub mod ipv6_unanswered;

#[path = "reset_state_polls_at_once.rs"]
pub mod reset_state_polls_at_once;

#[path = "server_list.rs"]
pub mod server_list;
