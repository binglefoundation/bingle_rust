// Aggregator for DDB tests

#[path = "ddb/advert_record_json.rs"]
pub mod advert_record_json;

#[path = "ddb/backend.rs"]
pub mod backend;

#[path = "ddb/relay_eviction.rs"]
pub mod relay_eviction;

#[path = "ddb/advert_expiry.rs"]
pub mod advert_expiry;

#[path = "ddb/advert_dates.rs"]
pub mod advert_dates;

#[path = "ddb/client/register_ip.rs"]
pub mod ddb_client_register_ip;

#[path = "ddb/client/lookup.rs"]
pub mod ddb_client_lookup;

#[path = "ddb/client/register_relay.rs"]
pub mod ddb_client_register_relay;

#[path = "ddb/client/signoff.rs"]
pub mod ddb_client_signoff;

#[path = "ddb/advert_record_signing.rs"]
pub mod advert_record_signing;

#[path = "ddb/advert_record_csv.rs"]
pub mod advert_record_csv;

#[path = "ddb/mandatory_verification.rs"]
pub mod mandatory_verification;

#[path = "ddb/client/lookup_validation.rs"]
pub mod ddb_client_lookup_validation;

#[path = "ddb/inet_socket_address_ipv6_tests.rs"]
pub mod inet_socket_address_ipv6_tests;

#[path = "ddb/client/lookup_ipv6_tests.rs"]
pub mod ddb_client_lookup_ipv6_tests;

#[path = "ddb/client/lookup_candidates.rs"]
pub mod ddb_client_lookup_candidates;

#[path = "ddb/advert_record_endpoint6.rs"]
pub mod advert_record_endpoint6;

#[path = "ddb/client/lookup_fallthrough.rs"]
pub mod ddb_client_lookup_fallthrough;

#[path = "ddb/advert_date_source.rs"]
pub mod advert_date_source;
