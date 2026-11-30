// Tests for the pure decisions of a static relay's endpoint lifecycle (issue #500): what start writes
// to the IPv6 record, which app-calls one atomic group carries, and what shutdown clears.

use std::net::{Ipv6Addr, SocketAddrV6};

use bingle_core::blockchain::relay_endpoint_lifecycle::{
    Endpoint6Write, OnChainEndpoints, RegisteredEndpoints, ShutdownClears, endpoint_calls,
    endpoint6_write_at_start, shutdown_clears,
};
use bingle_core::blockchain::relay_endpoint6::SignedRelayEndpoint6;
use ed25519_dalek::SigningKey;

const APP_ID: u64 = 1001;

fn record(timestamp: u64) -> SignedRelayEndpoint6 {
    let key = SigningKey::from_bytes(&[7u8; 32]);
    let endpoint = SocketAddrV6::new(Ipv6Addr::new(0x2600, 0x1f18, 0, 0, 0, 0, 0, 7), 12121, 0, 0);
    SignedRelayEndpoint6::new_signed(endpoint, timestamp, APP_ID, &key).expect("sign record")
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_with_static_ip6_sets_our_record() {
    let ours = record(100);
    assert_eq!(
        endpoint6_write_at_start(Some(ours), Some(&record(50))),
        Endpoint6Write::Set(ours)
    );
    assert_eq!(
        endpoint6_write_at_start(Some(ours), None),
        Endpoint6Write::Set(ours)
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_without_static_ip6_clears_a_stale_record() {
    assert_eq!(
        endpoint6_write_at_start(None, Some(&record(50))),
        Endpoint6Write::Clear
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_without_static_ip6_or_a_stale_record_leaves_ipv6_alone() {
    assert_eq!(endpoint6_write_at_start(None, None), Endpoint6Write::Keep);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn group_carries_ipv4_then_ipv6_record() {
    let ours = record(100);
    let calls = endpoint_calls(Some("ipv4-csv"), &Endpoint6Write::Set(ours));
    assert_eq!(
        calls,
        vec![
            ("register_endpoint(string)void", b"ipv4-csv".to_vec()),
            ("register_endpoint6(byte[])void", ours.to_bytes()),
        ]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn group_clears_ipv6_with_an_empty_value() {
    let calls = endpoint_calls(Some("ipv4-csv"), &Endpoint6Write::Clear);
    assert_eq!(
        calls,
        vec![
            ("register_endpoint(string)void", b"ipv4-csv".to_vec()),
            ("register_endpoint6(byte[])void", Vec::new()),
        ]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn group_keeping_ipv6_has_only_the_ipv4_call() {
    let calls = endpoint_calls(Some("ipv4-csv"), &Endpoint6Write::Keep);
    assert_eq!(
        calls,
        vec![("register_endpoint(string)void", b"ipv4-csv".to_vec())]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_group_clears_both_with_empty_values() {
    let calls = endpoint_calls(Some(""), &Endpoint6Write::Clear);
    assert_eq!(
        calls,
        vec![
            ("register_endpoint(string)void", Vec::new()),
            ("register_endpoint6(byte[])void", Vec::new()),
        ]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn untouched_ipv4_and_kept_ipv6_is_no_calls() {
    assert!(endpoint_calls(None, &Endpoint6Write::Keep).is_empty());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_clears_both_records_when_both_are_still_ours() {
    let registered = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(100)),
    };
    let on_chain = OnChainEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(100)),
    };
    assert_eq!(
        shutdown_clears(&registered, Some(&on_chain)),
        ShutdownClears {
            ipv4: true,
            ipv6: true
        }
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_skips_records_a_replacement_task_wrote() {
    let registered = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(100)),
    };
    let on_chain = OnChainEndpoints {
        ipv4: Some("newer".to_string()),
        ipv6: Some(record(200)),
    };
    assert_eq!(
        shutdown_clears(&registered, Some(&on_chain)),
        ShutdownClears {
            ipv4: false,
            ipv6: false
        }
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_judges_each_record_on_its_own() {
    // the replacement task replaced the IPv6 record only
    let registered = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(100)),
    };
    let on_chain = OnChainEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(200)),
    };
    assert_eq!(
        shutdown_clears(&registered, Some(&on_chain)),
        ShutdownClears {
            ipv4: true,
            ipv6: false
        }
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_leaves_an_ipv6_record_this_process_never_wrote() {
    let registered = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: None,
    };
    let on_chain = OnChainEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(200)),
    };
    assert_eq!(
        shutdown_clears(&registered, Some(&on_chain)),
        ShutdownClears {
            ipv4: true,
            ipv6: false
        }
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn shutdown_with_unreadable_state_clears_ipv4_and_our_ipv6() {
    // keeps the IPv4 behaviour from before #500 (clear anyway when the read fails) and clears the
    // IPv6 record only when this process wrote one
    let with6 = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: Some(record(100)),
    };
    assert_eq!(
        shutdown_clears(&with6, None),
        ShutdownClears {
            ipv4: true,
            ipv6: true
        }
    );
    let without6 = RegisteredEndpoints {
        ipv4: Some("ours".to_string()),
        ipv6: None,
    };
    assert_eq!(
        shutdown_clears(&without6, None),
        ShutdownClears {
            ipv4: true,
            ipv6: false
        }
    );
}
