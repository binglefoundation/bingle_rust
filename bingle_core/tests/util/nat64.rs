use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use bingle_core::util::nat64::{
    IPV4ONLY_ARPA, Nat64, Nat64Prefix, Nat64Resolver, STALE_PREFIX_FAILURES,
    is_ipv4_translator_addr, is_network_unreachable_error, is_no_route_error,
    prefixes_from_ipv4only_answer,
};

/// RFC 6052 §2.4: 192.0.2.33 embedded under each prefix length of 2001:db8:122:344::/n.
const RFC6052_EXAMPLES: [(&str, &str); 6] = [
    ("2001:db8::/32", "2001:db8:c000:221::"),
    ("2001:db8:100::/40", "2001:db8:1c0:2:21::"),
    ("2001:db8:122::/48", "2001:db8:122:c000:2:2100::"),
    ("2001:db8:122:300::/56", "2001:db8:122:3c0:0:221::"),
    ("2001:db8:122:344::/64", "2001:db8:122:344:c0:2:2100:0"),
    ("2001:db8:122:344::/96", "2001:db8:122:344::c000:221"),
];

#[test]
#[cfg(not(target_os = "ios"))]
pub fn rfc6052_embedding_for_every_prefix_length() {
    let v4 = Ipv4Addr::new(192, 0, 2, 33);
    for (prefix, expected) in RFC6052_EXAMPLES {
        let p: Nat64Prefix = prefix.parse().unwrap();
        let expected: Ipv6Addr = expected.parse().unwrap();
        assert_eq!(p.embed(v4), expected, "embed under {prefix}");
        assert_eq!(p.extract(expected), Some(v4), "extract under {prefix}");
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn well_known_prefix_and_parse_errors() {
    let p: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    assert_eq!(
        p.embed(Ipv4Addr::new(192, 0, 2, 1)),
        "64:ff9b::c000:201".parse::<Ipv6Addr>().unwrap()
    );
    assert_eq!(
        p.extract("2001:db8::1".parse().unwrap()),
        None,
        "outside the prefix"
    );
    assert_eq!(p.to_string(), "64:ff9b::/96");
    for bad in ["64:ff9b::", "64:ff9b::/80", "nonsense/96", "64:ff9b::/x"] {
        assert!(bad.parse::<Nat64Prefix>().is_err(), "{bad}");
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4only_answer_reveals_the_prefix_at_any_length() {
    for (prefix, _) in RFC6052_EXAMPLES {
        let p: Nat64Prefix = prefix.parse().unwrap();
        let answer = [
            p.embed(Ipv4Addr::new(192, 0, 0, 170)),
            p.embed(Ipv4Addr::new(192, 0, 0, 171)),
        ];
        assert_eq!(prefixes_from_ipv4only_answer(&answer), vec![p], "{prefix}");
    }
    let unrelated: Ipv6Addr = "2001:db8::1".parse().unwrap();
    assert!(prefixes_from_ipv4only_answer(&[unrelated]).is_empty());
}

struct FakeResolver {
    aaaa: Vec<Ipv6Addr>,
    synthesised_prefix: Option<Nat64Prefix>,
}

impl Nat64Resolver for FakeResolver {
    fn aaaa(&self, host: &str) -> Vec<Ipv6Addr> {
        assert_eq!(host, IPV4ONLY_ARPA);
        self.aaaa.clone()
    }
    fn synthesise(&self, v4: Ipv4Addr) -> Option<Ipv6Addr> {
        self.synthesised_prefix.map(|p| p.embed(v4))
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn discovery_translates_both_ways_and_resets_the_route_flag() {
    let p: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![p.embed(Ipv4Addr::new(192, 0, 0, 170))],
            synthesised_prefix: None,
        }),
        None,
    );
    assert!(n.prefixes().is_empty(), "nothing before discovery");
    n.mark_no_ipv4_route();
    assert_eq!(n.rediscover(), vec![p]);
    assert!(
        !n.no_ipv4_route(),
        "rediscovery forgets the old network's route state"
    );

    let peer: SocketAddr = "192.0.2.1:3478".parse().unwrap();
    let synthesised: SocketAddr = "[64:ff9b::c000:201]:3478".parse().unwrap();
    assert_eq!(n.synthesise(peer), Some(synthesised));
    assert_eq!(n.unsynthesise(synthesised), peer);
    let other: SocketAddr = "[2001:db8::1]:9".parse().unwrap();
    assert_eq!(n.unsynthesise(other), other, "native IPv6 is left alone");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn discovery_falls_back_to_platform_synthesis() {
    let p: Nat64Prefix = "2001:db8:64::/96".parse().unwrap();
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![],
            synthesised_prefix: Some(p),
        }),
        None,
    );
    assert_eq!(n.rediscover(), vec![p]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_nat64_network_has_no_prefix() {
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![],
            synthesised_prefix: None,
        }),
        None,
    );
    assert!(n.rediscover().is_empty());
    assert_eq!(n.synthesise("192.0.2.1:1".parse().unwrap()), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn configured_prefix_replaces_discovery() {
    let configured: Nat64Prefix = "2001:db8:aaaa::/96".parse().unwrap();
    let discovered: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![discovered.embed(Ipv4Addr::new(192, 0, 0, 170))],
            synthesised_prefix: None,
        }),
        Some(configured),
    );
    assert_eq!(
        n.prefixes(),
        vec![configured],
        "in use before discovery runs"
    );
    assert_eq!(n.rediscover(), vec![configured]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_route_errors_are_recognised() {
    use std::io::{Error, ErrorKind};
    assert!(is_no_route_error(&Error::from(
        ErrorKind::NetworkUnreachable
    )));
    assert!(is_no_route_error(&Error::from(ErrorKind::HostUnreachable)));
    assert!(is_no_route_error(&Error::from(ErrorKind::AddrNotAvailable)));
    assert!(!is_no_route_error(&Error::from(
        ErrorKind::ConnectionRefused
    )));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn network_unreachable_errors_leave_out_one_unreachable_host() {
    // One host being unreachable says nothing about IPv4 as a whole (issue #624).
    use std::io::{Error, ErrorKind};
    assert!(is_network_unreachable_error(&Error::from(
        ErrorKind::NetworkUnreachable
    )));
    assert!(is_network_unreachable_error(&Error::from(
        ErrorKind::AddrNotAvailable
    )));
    assert!(!is_network_unreachable_error(&Error::from(
        ErrorKind::HostUnreachable
    )));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_route_is_only_recorded_when_a_translator_is_known() {
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![],
            synthesised_prefix: None,
        }),
        None,
    );
    n.rediscover();
    assert!(
        !n.mark_no_ipv4_route(),
        "no prefix: a 'no route' error is just a failed send"
    );
    assert!(
        !n.no_ipv4_route(),
        "IPv4 is not diverted on a network without NAT64"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_route_finding_expires_and_can_be_cleared() {
    let p: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![],
            synthesised_prefix: None,
        }),
        Some(p),
    )
    .with_no_route_hold(std::time::Duration::from_millis(50));
    assert!(n.mark_no_ipv4_route());
    assert!(n.no_ipv4_route());
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(
        !n.no_ipv4_route(),
        "after the hold, IPv4 is tried natively again"
    );

    assert!(n.mark_no_ipv4_route());
    n.clear_no_ipv4_route();
    assert!(!n.no_ipv4_route(), "cleared on recovery");
}

/// Discovery whose `ipv4only.arpa` answer the test changes as it goes.
struct ScriptedNat64 {
    answer: std::sync::Arc<std::sync::Mutex<Vec<Ipv6Addr>>>,
}

impl Nat64Resolver for ScriptedNat64 {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        self.answer.lock().unwrap().clone()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

fn stale() -> Nat64Prefix {
    "2001:db8:64::/96".parse().unwrap()
}

/// NAT64 state whose discovery first finds the stale prefix, and a counter of change reports.
fn scripted(
    hold: std::time::Duration,
) -> (
    Nat64,
    std::sync::Arc<std::sync::Mutex<Vec<Ipv6Addr>>>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let answer = std::sync::Arc::new(std::sync::Mutex::new(vec![
        stale().embed(Ipv4Addr::new(192, 0, 0, 170)),
    ]));
    let n = Nat64::new(
        Box::new(ScriptedNat64 {
            answer: answer.clone(),
        }),
        None,
    )
    .with_stale_prefix_hold(hold);
    let changes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = changes.clone();
    n.set_change_handler(Some(std::sync::Arc::new(move || {
        c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })));
    (n, answer, changes)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn just_after_a_network_change_one_failure_drops_the_prefix_for_a_while() {
    use std::sync::atomic::Ordering;
    let (n, _answer, changes) = scripted(std::time::Duration::from_secs(60));
    assert_eq!(n.rediscover(), vec![stale()]);
    assert_eq!(
        changes.load(Ordering::SeqCst),
        1,
        "a new prefix is a change"
    );
    assert!(n.mark_no_ipv4_route());

    // Issue #626: just after a network change, a send through it had no route.
    n.note_network_change();
    assert!(n.note_prefix_no_route());
    assert!(n.prefixes().is_empty());
    assert!(!n.no_ipv4_route(), "IPv4 is tried natively again");
    assert_eq!(changes.load(Ordering::SeqCst), 2);
    assert!(!n.note_prefix_no_route(), "nothing left to drop");

    // Discovery still returns the cached answer: refused within the hold.
    assert!(n.rediscover().is_empty());
    assert_eq!(changes.load(Ordering::SeqCst), 2, "no change reported");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_brief_drop_on_a_nat64_network_keeps_the_prefix() {
    let (n, _answer, _changes) = scripted(std::time::Duration::from_secs(60));
    n.rediscover();
    // With no network change, a few no-route failures (a Wi-Fi blip) leave the translator alone.
    for _ in 0..STALE_PREFIX_FAILURES {
        assert!(!n.note_prefix_no_route());
    }
    assert_eq!(n.prefixes(), vec![stale()]);
    // A send through it goes out, and the count starts again.
    n.note_nat64_send_ok();
    for _ in 0..STALE_PREFIX_FAILURES {
        assert!(!n.note_prefix_no_route());
    }
    assert_eq!(n.prefixes(), vec![stale()]);

    // One more in a row: the prefix is dropped, but not refused, as no network change came.
    assert!(n.note_prefix_no_route());
    assert!(n.prefixes().is_empty());
    assert_eq!(
        n.rediscover(),
        vec![stale()],
        "discovery can bring it straight back"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_unreachable_prefix_is_taken_back_after_the_hold() {
    let (n, _answer, _changes) = scripted(std::time::Duration::from_millis(20));
    n.rediscover();
    n.note_network_change();
    assert!(n.note_prefix_no_route());
    assert!(n.rediscover().is_empty(), "refused within the hold");
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert_eq!(n.rediscover(), vec![stale()]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_configured_prefix_is_never_dropped() {
    let configured: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    let n = Nat64::new(Box::new(NoNat64ForStale), Some(configured));
    n.note_network_change();
    assert!(!n.note_prefix_no_route());
    assert_eq!(n.prefixes(), vec![configured]);
}

struct NoNat64ForStale;

impl Nat64Resolver for NoNat64ForStale {
    fn aaaa(&self, _host: &str) -> Vec<Ipv6Addr> {
        Vec::new()
    }
    fn synthesise(&self, _v4: Ipv4Addr) -> Option<Ipv6Addr> {
        None
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn addresses_under_a_retired_prefix_are_recognised() {
    let (n, answer, _changes) = scripted(std::time::Duration::from_secs(60));
    n.rediscover();
    let synthesised = SocketAddr::new(stale().embed(Ipv4Addr::new(192, 0, 2, 10)).into(), 3478);
    let plain6: SocketAddr = "[2606:4700::1]:3478".parse().unwrap();
    assert!(
        !n.is_retired_synthesis(&synthesised),
        "under the prefix in use: a real DNS64 answer"
    );

    // The new network has no NAT64: discovery finds nothing, and the old prefix is retired.
    answer.lock().unwrap().clear();
    assert!(n.rediscover().is_empty());
    assert!(n.is_retired_synthesis(&synthesised));
    assert!(!n.is_retired_synthesis(&plain6));
    assert!(!n.is_retired_synthesis(&"192.0.2.10:3478".parse().unwrap()));
}

// ── STUN name lookups as evidence of no IPv4 route (issue #674) ─────────────

fn without_nat64() -> Nat64 {
    Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![],
            synthesised_prefix: None,
        }),
        None,
    )
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_only_lookup_with_no_nat64_marks_ipv4_unreachable() {
    let n = without_nat64();
    assert!(n.rediscover().is_empty());
    n.note_stun_lookup(false, true);
    assert!(n.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lookup_that_returns_nothing_leaves_ipv4_alone() {
    let n = without_nat64();
    n.rediscover();
    n.note_stun_lookup(false, false);
    assert!(!n.ipv4_unreachable());

    // Nor does it undo an earlier finding.
    n.note_stun_lookup(false, true);
    n.note_stun_lookup(false, false);
    assert!(n.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lookup_with_ipv4_clears_the_finding() {
    let n = without_nat64();
    n.rediscover();
    n.note_stun_lookup(false, true);
    assert!(n.ipv4_unreachable());
    n.note_stun_lookup(true, true);
    assert!(!n.ipv4_unreachable());

    // A failed send's finding too: the resolver returning A records means there is a route.
    n.note_ipv4_unreachable();
    n.note_stun_lookup(true, false);
    assert!(!n.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_lookup_before_discovery_waits_for_it() {
    let n = without_nat64();
    n.note_stun_lookup(false, true);
    assert!(
        !n.ipv4_unreachable(),
        "with no discovery yet, no prefix doesn't mean no NAT64"
    );
    n.rediscover();
    assert!(n.ipv4_unreachable(), "discovery found no NAT64");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_only_lookup_on_a_nat64_network_is_not_evidence() {
    // DNS64 answers A-only names with synthesised AAAA records, and IPv4 goes through NAT64.
    let p: Nat64Prefix = "64:ff9b::/96".parse().unwrap();
    let n = Nat64::new(
        Box::new(FakeResolver {
            aaaa: vec![p.embed(Ipv4Addr::new(192, 0, 0, 170))],
            synthesised_prefix: None,
        }),
        None,
    );
    n.note_stun_lookup(false, true);
    assert_eq!(n.rediscover(), vec![p]);
    n.note_stun_lookup(false, true);
    assert!(!n.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_network_change_forgets_the_old_lookup() {
    let n = without_nat64();
    n.note_stun_lookup(false, true);
    n.note_network_change();
    n.rediscover();
    assert!(
        !n.ipv4_unreachable(),
        "the old network's lookup says nothing about the new one"
    );
}

// ── The device's own IPv4-to-IPv6 translator (issue #676) ───────────────────

/// The address iOS gives its translator (CLAT) on an IPv6-only network.
const IOS_CLAT: Ipv4Addr = Ipv4Addr::new(192, 0, 0, 2);

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_translator_range_is_192_0_0_0_slash_29() {
    for last in 0..8 {
        assert!(
            is_ipv4_translator_addr(Ipv4Addr::new(192, 0, 0, last)),
            "192.0.0.{last}"
        );
    }
    for other in [
        Ipv4Addr::new(192, 0, 0, 8),
        // The ipv4only.arpa addresses are in 192.0.0.0/24 but not the translator's /29.
        Ipv4Addr::new(192, 0, 0, 170),
        Ipv4Addr::new(192, 0, 1, 2),
        Ipv4Addr::new(192, 168, 1, 20),
        Ipv4Addr::new(10, 0, 0, 2),
        Ipv4Addr::new(100, 64, 0, 2),
    ] {
        assert!(!is_ipv4_translator_addr(other), "{other}");
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_translator_address_means_ipv4_goes_through_nat64() {
    let n = without_nat64();
    assert!(!n.ipv4_through_nat64());

    assert!(n.note_local_ipv4(Some(IOS_CLAT)), "a change");
    assert!(n.ipv4_translator());
    assert!(n.ipv4_through_nat64());
    assert!(
        !n.no_ipv4_route(),
        "the UDP mux still sends IPv4 natively: the device translates it"
    );
    assert!(!n.note_local_ipv4(Some(IOS_CLAT)), "no change");

    // Another network: an ordinary private address, then no IPv4 at all.
    assert!(n.note_local_ipv4(Some(Ipv4Addr::new(192, 168, 1, 20))));
    assert!(!n.ipv4_through_nat64());
    n.note_local_ipv4(Some(IOS_CLAT));
    assert!(n.note_local_ipv4(None));
    assert!(!n.ipv4_through_nat64());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn behind_the_translator_an_ipv6_only_lookup_does_not_mark_ipv4_unreachable() {
    // The Mac's NAT64 share: DNS answers AAAA only and discovery finds no prefix, but the
    // device's translator carries IPv4 sockets through the network's NAT64.
    let n = without_nat64();
    n.note_local_ipv4(Some(IOS_CLAT));
    n.note_stun_lookup(false, true);
    assert!(n.rediscover().is_empty());
    n.note_stun_lookup(false, true);
    assert!(!n.ipv4_unreachable());

    // Without the translator the same lookup is evidence, as before.
    let plain = without_nat64();
    plain.note_local_ipv4(Some(Ipv4Addr::new(192, 168, 1, 20)));
    plain.rediscover();
    plain.note_stun_lookup(false, true);
    assert!(plain.ipv4_unreachable());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn finding_the_translator_clears_an_earlier_unreachable() {
    let n = without_nat64();
    n.rediscover();
    n.note_stun_lookup(false, true);
    assert!(n.ipv4_unreachable());
    n.note_local_ipv4(Some(IOS_CLAT));
    assert!(!n.ipv4_unreachable());
}
