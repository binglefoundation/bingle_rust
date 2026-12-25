// This util mod groups utilities and tests under util/ namespace for the integration test crate.
// Expose common test utilities as a submodule so imports like crate::util::test_util::X work.
// test_util and pki are declared here only, once per test target, and used elsewhere as
// `crate::util::test_util` / `crate::util::pki` (issue #11): tooling that rewrites source, such as
// `clippy --fix`, corrupts a file that is `#[path]`-included more than once.
#[macro_use]
#[path = "../test_util.rs"]
pub mod test_util;
#[path = "../dtls/pki.rs"]
pub mod pki;

#[path = "arc_retry.rs"]
pub mod arc_retry;
pub mod mock_bingle_api;
pub mod net_det;
pub mod periodic_task;
pub mod reusable_mock_api;
pub mod version;

#[path = "deprecation.rs"]
pub mod deprecation;

#[path = "cli_parse_test.rs"]
pub mod cli_parse_test;

#[path = "cli/debug_flag.rs"]
pub mod cli_debug_flag;

#[path = "cli/ip_family_flag.rs"]
pub mod cli_ip_family_flag;

#[path = "cli/ipv6_triangle_test_flag.rs"]
pub mod cli_ipv6_triangle_test_flag;

#[path = "cli/best_ip_family_flag.rs"]
pub mod cli_best_ip_family_flag;

#[path = "cli/dtls13_flags.rs"]
pub mod cli_dtls13_flags;

#[path = "cli/auto_migrate_flag.rs"]
pub mod cli_auto_migrate_flag;

#[path = "cli/static_ip6_flag.rs"]
pub mod cli_static_ip6_flag;

#[path = "cli/node_file_ids.rs"]
pub mod cli_node_file_ids;

#[path = "cli/node_file_null_and_missing.rs"]
pub mod cli_node_file_null_and_missing;

#[path = "cli/node_file_override.rs"]
pub mod cli_node_file_override;

#[path = "price_parse.rs"]
pub mod price_parse;

#[path = "printing_enable.rs"]
pub mod printing_enable;

#[path = "stun/comments.rs"]
pub mod stun_comments;

#[path = "stun/both_families.rs"]
pub mod stun_both_families;

pub mod message_mocks;
#[path = "parse_algos_test.rs"]
pub mod parse_algos_test;
pub mod relay_test_util;

#[path = "nat64.rs"]
pub mod nat64;

#[path = "passphrase_source.rs"]
pub mod passphrase_source;

#[path = "stun_servers.rs"]
pub mod stun_servers;

#[path = "tmp_paths.rs"]
pub mod tmp_paths;

#[path = "local_addrs.rs"]
pub mod local_addrs;

#[path = "ip_addr.rs"]
pub mod ip_addr;
