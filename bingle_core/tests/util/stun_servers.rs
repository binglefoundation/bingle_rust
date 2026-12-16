use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::Engine;
use bingle_core::util::stun_servers::{
    DEFAULT_STUN_SERVERS, StunResolver, effective_entries, resolve_stun_entries, split_stun_entries,
};

#[test]
#[cfg(not(target_os = "ios"))]
pub fn split_accepts_hosts_and_both_families_and_strips_comments() {
    let got = split_stun_entries(
        "# comment\nstun.example.com:3478, 192.0.2.1:3478\n[2001:db8::1]:3478 # trailing\n",
    )
    .unwrap();
    assert_eq!(
        got,
        vec![
            "stun.example.com:3478",
            "192.0.2.1:3478",
            "[2001:db8::1]:3478"
        ]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn split_rejects_bad_entries() {
    for bad in [
        "stun.example.com",
        "stun.example.com:notaport",
        ":3478",
        "2001:db8::1:3478x",
    ] {
        assert!(split_stun_entries(bad).is_err(), "{bad}");
    }
}

struct FakeResolver {
    delay: Duration,
}

impl StunResolver for FakeResolver {
    fn resolve(&self, entry: &str) -> std::io::Result<Vec<SocketAddr>> {
        std::thread::sleep(self.delay);
        match entry {
            "dual.example:3478" => Ok(vec![
                "[2001:db8::1]:3478".parse().unwrap(),
                "192.0.2.1:3478".parse().unwrap(),
            ]),
            "mapped.example:3478" => Ok(vec!["[::ffff:192.0.2.1]:3478".parse().unwrap()]),
            "slow.example:3478" => {
                std::thread::sleep(Duration::from_secs(2));
                Ok(vec!["192.0.2.9:3478".parse().unwrap()])
            }
            _ => Err(std::io::Error::other("no such host")),
        }
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn resolve_keeps_both_families_dedups_and_skips_failures() {
    let entries: Vec<String> = [
        "dual.example:3478",
        "missing.example:3478",
        "mapped.example:3478",
        "198.51.100.7:3478",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let got = resolve_stun_entries(
        &entries,
        Arc::new(FakeResolver {
            delay: Duration::ZERO,
        }),
        Duration::from_secs(1),
    );
    let expected: Vec<SocketAddr> = vec![
        "[2001:db8::1]:3478".parse().unwrap(),
        "192.0.2.1:3478".parse().unwrap(),
        "198.51.100.7:3478".parse().unwrap(),
    ];
    assert_eq!(
        got, expected,
        "mapped duplicate of 192.0.2.1 dropped, failed name skipped"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_hanging_resolver_does_not_block_past_the_deadline() {
    let entries: Vec<String> = vec!["slow.example:3478".into(), "192.0.2.2:3478".into()];
    let start = Instant::now();
    let got = resolve_stun_entries(
        &entries,
        Arc::new(FakeResolver {
            delay: Duration::ZERO,
        }),
        Duration::from_millis(200),
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "returned at the deadline"
    );
    assert_eq!(got, vec!["192.0.2.2:3478".parse::<SocketAddr>().unwrap()]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn names_resolve_in_parallel() {
    let entries: Vec<String> = vec!["dual.example:3478".into(), "mapped.example:3478".into()];
    let start = Instant::now();
    let got = resolve_stun_entries(
        &entries,
        Arc::new(FakeResolver {
            delay: Duration::from_millis(300),
        }),
        Duration::from_secs(2),
    );
    assert!(
        start.elapsed() < Duration::from_millis(550),
        "two 300 ms lookups overlapped"
    );
    assert_eq!(got.len(), 2);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn default_list_is_used_without_a_configured_one() {
    let default: Vec<String> = DEFAULT_STUN_SERVERS.iter().map(|s| s.to_string()).collect();
    assert_eq!(effective_entries(None), default);
    assert_eq!(effective_entries(Some(&[])), default);
    let configured = vec!["192.0.2.1:3478".to_string()];
    assert_eq!(effective_entries(Some(&configured)), configured);
    // Three operators, each answering over IPv4 and IPv6 (issue #695: no single-family server).
    assert_eq!(
        DEFAULT_STUN_SERVERS,
        &[
            "stun.cloudflare.com:3478",
            "stun.l.google.com:19302",
            "stun.nextcloud.com:443",
        ]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn repository_stun_file_matches_the_default_list() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../stunservers.txt");
    let text = std::fs::read_to_string(path).unwrap();
    let entries = split_stun_entries(&text).unwrap();
    let default: Vec<String> = DEFAULT_STUN_SERVERS.iter().map(|s| s.to_string()).collect();
    assert_eq!(entries, default);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn engine_prefers_explicit_addresses_then_stun_hosts() {
    let explicit: SocketAddr = "127.0.0.1:3478".parse().unwrap();
    let opts = StartOptions {
        stun_servers: Some(vec![explicit]),
        stun_hosts: Some(vec!["192.0.2.1:3478".into()]),
        ..StartOptions::new("t".into())
    };
    assert_eq!(Engine::stun_server_addresses(&opts), vec![explicit]);

    // Literal entries resolve without DNS.
    let opts = StartOptions {
        stun_hosts: Some(vec!["192.0.2.1:3478".into(), "[2001:db8::1]:3478".into()]),
        ..StartOptions::new("t".into())
    };
    let expected: Vec<SocketAddr> = vec![
        "192.0.2.1:3478".parse().unwrap(),
        "[2001:db8::1]:3478".parse().unwrap(),
    ];
    assert_eq!(Engine::stun_server_addresses(&opts), expected);
}

fn sa(s: &str) -> std::net::SocketAddr {
    s.parse().unwrap()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_family_that_resolves_to_nothing_keeps_its_last_known_servers() {
    use bingle_core::util::stun_servers::carry_missing_families;
    let previous = vec![sa("192.0.2.1:3478"), sa("[2001:db8::1]:3478")];
    // Issue #625: looked up with no IPv4 route, only IPv6 comes back.
    let resolved = vec![sa("[2001:db8::2]:3478")];
    assert_eq!(
        carry_missing_families(resolved, &previous),
        vec![sa("[2001:db8::2]:3478"), sa("192.0.2.1:3478")],
        "the IPv4 servers are kept; the old IPv6 one is replaced by the new lookup"
    );
    let both = vec![sa("198.51.100.1:3478"), sa("[2001:db8::2]:3478")];
    assert_eq!(
        carry_missing_families(both.clone(), &previous),
        both,
        "a family that resolves replaces the old list"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn only_the_servers_of_a_missing_family_are_added() {
    use bingle_core::util::stun_servers::missing_family_addresses;
    let current = vec![sa("[2001:db8::1]:3478")];
    let resolved = vec![sa("[2001:db8::9]:3478"), sa("192.0.2.1:3478")];
    assert_eq!(
        missing_family_addresses(&resolved, &current),
        vec![sa("192.0.2.1:3478")]
    );
    let complete = vec![sa("[2001:db8::1]:3478"), sa("192.0.2.7:3478")];
    assert!(missing_family_addresses(&resolved, &complete).is_empty());
}
