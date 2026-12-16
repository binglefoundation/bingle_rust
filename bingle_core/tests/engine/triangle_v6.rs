// Issue #499 slice B: the client runs an IPv6 triangle test, behind the default-off
// `StartOptions::ipv6_triangle_test`, only against a relay that advertises an IPv6 endpoint, and
// records the result on the IPv6 state alone.

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::{NetworkEndpoint, StartOptions, UserId};
use bingle_core::engine::triangle_v6::{Ipv6Test3, Ipv6TriangleResponse};
use bingle_core::engine::{Engine, EngineState, Ipv6Triangle, NatType, NatTypeV6};
use bingle_core::relay::relay_finder::RelayInfo;
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};

use crate::util::reusable_mock_api::{MockApiBoth, to_weak_api_both};

const HOST: Ipv6Addr = Ipv6Addr::new(0x2a01, 0x4f8, 0, 0, 0, 0, 0, 0x42);
const ROTATED: Ipv6Addr = Ipv6Addr::new(0x2a01, 0x4f8, 0, 0, 0, 0, 0, 0x43);

/// A fixed view of the host's IPv6 addresses.
struct FixedLocal(LocalIpv6);

impl LocalAddrSource for FixedLocal {
    fn local_ipv6(&self) -> LocalIpv6 {
        self.0.clone()
    }
    fn local_ipv4(&self) -> Option<std::net::Ipv4Addr> {
        None
    }
}

/// The messages the engine sent through `send_via_bingle`, with the user id they went to.
type Sent = Arc<Mutex<Vec<(SocketAddr, String, serde_json::Value)>>>;

/// An engine with the IPv6 triangle option `option_on` and IP family ranking off, recording what
/// it sends.
fn engine(option_on: bool) -> (Engine, Sent) {
    engine_with_ranking(option_on, false)
}

/// An engine with the IPv6 triangle option `option_on` and IP family ranking (`best_ip_family`)
/// `ranking`, recording what it sends.
fn engine_with_ranking(option_on: bool, ranking: bool) -> (Engine, Sent) {
    let api = to_weak_api_both(MockApiBoth::new());
    let mut opts = StartOptions::new("".into());
    opts.ipv6_triangle_test = option_on;
    opts.best_ip_family = ranking;
    let eng = Engine::new(&opts, api);
    eng.set_local_addrs_for_tests(Arc::new(FixedLocal(LocalIpv6 {
        addrs: vec![Ipv6Addr::LOCALHOST, HOST, ROTATED],
        route: true,
    })));
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    eng.set_send_via_bingle(Some(Arc::new(
        move |nsk: &NetworkEndpoint, uid: &UserId, json: serde_json::Value| {
            let to = nsk
                .inet_socket_address()
                .expect("triangle test is sent direct");
            sink.lock().unwrap().push((to, uid.to_string(), json));
            true
        },
    )));
    (eng, sent)
}

fn relay_addr() -> SocketAddr {
    "9.9.9.9:7000".parse().unwrap()
}

/// A relay with no IPv6 endpoint: not able to run an IPv6 triangle.
fn v4_only_relay() -> RelayInfo {
    crate::util::test_util::signed_non_root_relay("RELAY4", relay_addr())
}

/// A relay with a signed IPv6 endpoint: able to run an IPv6 triangle (#499 decision 1).
fn v6_capable_relay() -> RelayInfo {
    let mut r = crate::util::test_util::signed_non_root_relay("RELAY6", relay_addr());
    r.endpoint6 = Some("[2a01:4f8:1::7]:7000".parse().unwrap());
    r
}

fn host_mapped() -> SocketAddr {
    SocketAddr::new(HOST.into(), 40000)
}

fn rotated_mapped() -> SocketAddr {
    SocketAddr::new(ROTATED.into(), 40000)
}

/// The IPv6 triangle tests the engine has sent: TriangleTest1 messages checking an IPv6 address.
fn ipv6_tests(sent: &Sent) -> Vec<(SocketAddr, String, serde_json::Value)> {
    sent.lock()
        .unwrap()
        .iter()
        .filter(|(_, _, m)| {
            m.get("type").and_then(|t| t.as_str()) == Some("TriangleTest1")
                && m.get("checkingEndpoint")
                    .and_then(|v| {
                        serde_json::from_value::<bingle_core::messages::types::InetSocketAddress>(
                            v.clone(),
                        )
                        .ok()
                    })
                    .and_then(|ep| SocketAddr::try_from(ep).ok())
                    .is_some_and(|a| a.is_ipv6())
        })
        .cloned()
        .collect()
}

fn tag_of(m: &serde_json::Value) -> String {
    m.get("tag")
        .and_then(|t| t.as_str())
        .expect("an IPv6 test carries a tag")
        .to_string()
}

/// An engine with a capable registration relay whose IPv6 STUN state says "no NAT", so the IPv6
/// triangle test has been sent. Returns the tag it was sent with.
fn engine_with_test_sent() -> (Engine, Sent, String) {
    let (eng, sent) = engine(true);
    eng.test_set_last_registered_relay(v6_capable_relay());
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    let tests = ipv6_tests(&sent);
    assert_eq!(tests.len(), 1, "one IPv6 test sent: {tests:?}");
    let tag = tag_of(&tests[0].2);
    (eng, sent, tag)
}

fn v6_corner() -> SocketAddr {
    "[2a01:4f8:2::9]:7000".parse().unwrap()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_relay_without_an_ipv6_endpoint_is_never_sent_an_ipv6_triangle() {
    let (eng, sent) = engine(true);
    eng.test_set_last_registered_relay(v4_only_relay());
    for _ in 0..3 {
        eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
        eng.maybe_start_ipv6_triangle();
    }
    assert!(
        ipv6_tests(&sent).is_empty(),
        "sent: {:?}",
        sent.lock().unwrap()
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_capable_relay_is_sent_a_tagged_test_for_the_ipv6_mapped_address() {
    let (eng, sent) = engine(true);
    eng.test_mark_endpoint_seen("1.2.3.4:5000".parse().unwrap());
    let seen6: SocketAddr = "[2a01:4f8:3::5]:6000".parse().unwrap();
    eng.test_mark_endpoint_seen(seen6);
    eng.test_set_last_registered_relay(v6_capable_relay());
    eng.test_stun_v6_process(StunState::Single, Some(host_mapped()));

    let tests = ipv6_tests(&sent);
    assert_eq!(tests.len(), 1, "sent: {tests:?}");
    let (to, uid, m) = &tests[0];
    assert_eq!(*to, relay_addr(), "sent to the registration relay");
    assert_eq!(uid, "RELAY6");
    assert_eq!(
        m.get("checkingEndpoint").map(|v| v.to_string()),
        Some(
            serde_json::to_value(bingle_core::messages::types::InetSocketAddress::from(
                host_mapped()
            ))
            .unwrap()
            .to_string()
        ),
        "checks the IPv6 mapped address: {m}"
    );
    let dnu: Vec<SocketAddr> = m
        .get("doNotUseEndpoints")
        .and_then(|v| v.as_array())
        .expect("doNotUseEndpoints present")
        .iter()
        .map(|v| {
            let ep: bingle_core::messages::types::InetSocketAddress =
                serde_json::from_value(v.clone()).unwrap();
            SocketAddr::try_from(ep).unwrap()
        })
        .collect();
    assert_eq!(
        dnu,
        vec![seen6],
        "only the IPv6 seen endpoints are excluded"
    );
}

/// The `doNotUseEndpoints` of the one IPv6 test `sent` holds.
fn exclusions_sent(sent: &Sent) -> Vec<SocketAddr> {
    let tests = ipv6_tests(sent);
    assert_eq!(tests.len(), 1, "sent: {tests:?}");
    tests[0]
        .2
        .get("doNotUseEndpoints")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|v| {
                    let ep: bingle_core::messages::types::InetSocketAddress =
                        serde_json::from_value(v.clone()).unwrap();
                    SocketAddr::try_from(ep).unwrap()
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_ranking_on_the_test_excludes_the_relays_own_ipv6_address() {
    // Issue #694: with best_ip_family on, the client may register with this relay over IPv6 before
    // test 3 arrives, so the relay must not be its own corner (#642).
    let (eng, sent) = engine_with_ranking(true, true);
    let seen6: SocketAddr = "[2a01:4f8:3::5]:6000".parse().unwrap();
    eng.test_mark_endpoint_seen(seen6);
    let relay = v6_capable_relay();
    let relay6 = relay.usable_endpoint6().expect("the relay's IPv6 endpoint");
    eng.test_set_last_registered_relay(relay);
    eng.test_stun_v6_process(StunState::Single, Some(host_mapped()));

    assert_eq!(exclusions_sent(&sent), vec![seen6, relay6]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn reaching_relays_over_ipv6_excludes_the_relays_own_ipv6_address_once() {
    // With relays reached over IPv6 the client has sent to that address already: it is excluded
    // once, not twice.
    let (eng, sent) = engine(true);
    eng.test_set_relay_family(bingle_core::stun::AddrFamily::V6);
    let relay = v6_capable_relay();
    let relay6 = relay.usable_endpoint6().expect("the relay's IPv6 endpoint");
    eng.test_mark_endpoint_seen(relay6);
    eng.test_set_last_registered_relay(relay);
    eng.test_stun_v6_process(StunState::Single, Some(host_mapped()));

    assert_eq!(exclusions_sent(&sent), vec![relay6]);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn with_the_option_off_no_ipv6_triangle_is_sent() {
    let (eng, sent) = engine(false);
    eng.test_set_last_registered_relay(v6_capable_relay());
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    eng.maybe_start_ipv6_triangle();
    assert!(
        sent.lock().unwrap().is_empty(),
        "sent: {:?}",
        sent.lock().unwrap()
    );

    // Test 3 is left to the IPv4 path, as before the option existed.
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), None),
        Ipv6Test3::Ipv4Path
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_consistent_mapping_behind_nat66_is_tested_and_can_pass() {
    // #643: a NAT66 or prefix translator (NPTv6) mapping that isn't one of the host's addresses.
    let (eng, sent) = engine(true);
    eng.test_set_last_registered_relay(v6_capable_relay());
    let translated: SocketAddr = "[2a02:6b8:ffff::9]:5000".parse().unwrap();
    eng.test_stun_v6_process(StunState::Consistent, Some(translated));

    let tests = ipv6_tests(&sent);
    assert_eq!(tests.len(), 1, "sent: {tests:?}");
    assert_eq!(
        tests[0].2.get("checkingEndpoint").map(|v| v.to_string()),
        Some(
            serde_json::to_value(bingle_core::messages::types::InetSocketAddress::from(
                translated
            ))
            .unwrap()
            .to_string()
        ),
        "checks the translated address"
    );
    let tag = tag_of(&tests[0].2);
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::AwaitTest3
    );
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Accepted
    );
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Open);
    assert_eq!(eng.ipv6_open_endpoint(), Some(translated));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_test3_needs_its_runs_tag() {
    // Issue #694: an untagged test 3, or one tagged for another run, proves nothing.
    let (eng, _sent, tag) = engine_with_test_sent();
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::AwaitTest3
    );
    for wrong in [None, Some("another-run")] {
        assert_eq!(
            eng.on_ipv6_triangle_test3(Some(v6_corner()), wrong),
            Ipv6Test3::Ipv6Ignored,
            "tag {wrong:?}"
        );
        assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    }
    // The run is still waiting, so its own test 3 still passes it.
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Accepted
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Succeeded);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_test3_from_an_address_sent_to_during_the_test_is_ignored() {
    // Issue #694, the 0.4.3 device run (d1): the relay chose itself as the corner (#642), as the
    // client had not sent to its IPv6 address when test 1 went out. Before the relay's test 3
    // arrived, the client registered with that relay over IPv6, which let test 3 through the
    // firewall and passed the test. A test 3 from an address the client has sent to by the time
    // it arrives proves nothing, whatever the tag.
    let (eng, _sent, tag) = engine_with_test_sent();
    eng.test_mark_endpoint_seen(v6_corner());
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Ignored
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    assert_ne!(eng.nat_type_v6(), NatTypeV6::Open);

    // The same /64 counts as the same host (#499): hosts rotate addresses within it.
    let (eng, _sent, tag) = engine_with_test_sent();
    eng.test_mark_endpoint_seen("[2a01:4f8:2::77]:7000".parse().unwrap());
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Ignored
    );

    // With the corner's test 3 ignored, the deadline decides: Failed, so IPv6 reads firewalled.
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::AwaitTest3
    );
    eng.ipv6_triangle_deadline(&tag);
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Failed);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn disagreeing_or_absent_ipv6_mappings_are_not_tested() {
    let (eng, sent) = engine(true);
    eng.test_set_last_registered_relay(v6_capable_relay());
    for state in [StunState::Inconsistent, StunState::None, StunState::Blocked] {
        eng.test_stun_v6_process(state, None);
        eng.maybe_start_ipv6_triangle();
    }
    assert!(
        ipv6_tests(&sent).is_empty(),
        "sent: {:?}",
        sent.lock().unwrap()
    );
}

/// An engine over the recording relay network (see `relay_family`) with the IPv6 test on, a
/// dual-stack relay to choose, and its `send_via_bingle` messages recorded.
fn family_engine_with_sends() -> (Arc<super::relay_family::Network>, Sent) {
    use super::relay_family::{RELAY_B, build_with, engine as family_engine, relay, v4, v6};
    use bingle_core::relay::relay_finder::AddrFamily;

    let mut opts = StartOptions::new("triangle-order".into());
    opts.ipv6_triangle_test = true;
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    let (network, _api) = build_with(AddrFamily::V4, &opts, |eng| {
        eng.set_local_addrs_for_tests(Arc::new(FixedLocal(LocalIpv6 {
            addrs: vec![HOST],
            route: true,
        })));
        eng.set_send_via_bingle(Some(Arc::new(
            move |nsk: &NetworkEndpoint, uid: &UserId, json: serde_json::Value| {
                let to = nsk.inet_socket_address().expect("sent direct");
                sink.lock().unwrap().push((to, uid.to_string(), json));
                true
            },
        )));
    });
    family_engine(&network).test_set_relay_finder_for_inconsistent(vec![relay(
        RELAY_B,
        v4(7201),
        Some(v6(7201)),
    )]);
    (network, sent)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_ipv6_test_is_sent_before_the_ipv4_test_when_both_are_due() {
    // #643: IPv6 STUN settles first, with no relay known yet, so its test waits; when IPv4 STUN
    // settles and a triangle relay is chosen, both tests are due and the IPv6 one goes first.
    let (network, sent) = family_engine_with_sends();
    let eng = super::relay_family::engine(&network);

    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert!(ipv6_tests(&sent).is_empty(), "waits for a relay");

    eng.test_stun_consistent_process_with_addr("203.0.113.5:4000".parse().unwrap());

    let order: Vec<&'static str> = sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, _, m)| m.get("type").and_then(|t| t.as_str()) == Some("TriangleTest1"))
        .map(|(_, _, m)| {
            let ep: bingle_core::messages::types::InetSocketAddress =
                serde_json::from_value(m.get("checkingEndpoint").cloned().unwrap()).unwrap();
            if SocketAddr::try_from(ep).unwrap().is_ipv6() {
                "v6"
            } else {
                "v4"
            }
        })
        .collect();
    assert_eq!(order, vec!["v6", "v4"]);
    eng.stop();
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_test_waits_for_a_relay_and_is_sent_once_per_address() {
    let (eng, sent) = engine(true);
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert!(ipv6_tests(&sent).is_empty(), "no relay known yet");

    eng.test_set_last_registered_relay(v6_capable_relay());
    assert!(
        eng.maybe_start_ipv6_triangle(),
        "sent once a relay is known"
    );
    for _ in 0..3 {
        eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
        eng.maybe_start_ipv6_triangle();
    }
    assert_eq!(ipv6_tests(&sent).len(), 1, "STUN re-polls do not re-send");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn only_the_matching_tag_is_taken_as_the_ipv6_response() {
    let (eng, _sent, tag) = engine_with_test_sent();
    assert_eq!(
        eng.on_ipv6_triangle_response(&uuid::Uuid::new_v4().to_string(), false),
        Ipv6TriangleResponse::Ignore
    );
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::AwaitTest3
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

/// The test's tag is an ordinary request/response UUID with a waiter registered, so the DTLS
/// handler hands the relay's response to that waiter rather than to the `TriangleTest1Response`
/// handler, which would run the IPv4 registration fallback.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_test_is_tagged_with_a_registered_response_waiter() {
    let (eng, _sent, tag) = engine_with_test_sent();
    let tag = uuid::Uuid::parse_str(&tag).expect("the tag is a UUID");
    assert!(
        eng.pending_responses_arc()
            .lock()
            .unwrap()
            .contains_key(&tag),
        "a waiter is registered for the tag"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_test3_sets_the_ipv6_result_without_touching_ipv4() {
    let (eng, _sent, tag) = engine_with_test_sent();
    let v4: SocketAddr = "1.2.3.4:5000".parse().unwrap();
    eng.set_last_public_addr4(Some(crate::util::test_util::ipv4(v4)));
    eng.set_nat_type(NatType::Restricted);
    let state_before = eng.state();

    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Accepted
    );

    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Succeeded);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Open);
    assert_eq!(eng.ipv6_open_endpoint(), Some(host_mapped()));
    assert_eq!(
        eng.nat_type(),
        NatType::Restricted,
        "IPv4 NAT type untouched"
    );
    assert_eq!(
        eng.last_public_addr4().map(std::net::SocketAddr::V4),
        Some(v4),
        "IPv4 address untouched"
    );
    assert_eq!(eng.state(), state_before, "engine state untouched");

    // The response that follows (the relay sends it after test 2) is a no-op.
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::Ignore
    );
    eng.ipv6_triangle_deadline(&tag);
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Succeeded);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_test3_takes_the_ipv4_path_while_an_ipv6_test_runs() {
    let (eng, _sent, tag) = engine_with_test_sent();
    let corner4: SocketAddr = "8.8.4.4:7000".parse().unwrap();
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(corner4), Some(&tag)),
        Ipv6Test3::Ipv4Path
    );
    assert_eq!(
        eng.on_ipv6_triangle_test3(None, Some(&tag)),
        Ipv6Test3::Ipv4Path
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_unrequested_ipv6_test3_is_ignored() {
    let (eng, _sent) = engine(true);
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some("any-tag")),
        Ipv6Test3::Ipv6Ignored
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(eng.state(), EngineState::StunIdentify);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_test3_by_the_deadline_is_failed() {
    let (eng, _sent, tag) = engine_with_test_sent();
    assert!(matches!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::AwaitTest3
    ));
    eng.ipv6_triangle_deadline(&tag);
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Failed);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(eng.ipv6_open_endpoint(), None);

    // A late test 3 does not overturn the result.
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Ignored
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Failed);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_response_at_all_stays_untested() {
    let (eng, sent, tag) = engine_with_test_sent();
    // A deadline only runs after a response; one for a test with no response changes nothing.
    eng.ipv6_triangle_deadline(&tag);
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    // An old relay never answers: the test is not re-sent on every STUN poll.
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert_eq!(ipv6_tests(&sent).len(), 1);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_corner_node_stays_untested_and_is_not_re_sent() {
    let (eng, sent, tag) = engine_with_test_sent();
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, true),
        Ipv6TriangleResponse::Ignore
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert_eq!(ipv6_tests(&sent).len(), 1);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_mapping_change_resets_the_result_and_re_runs_the_test() {
    let (eng, sent, old_tag) = engine_with_test_sent();
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&old_tag)),
        Ipv6Test3::Ipv6Accepted
    );
    assert_eq!(eng.nat_type_v6(), NatTypeV6::Open);

    eng.test_stun_v6_process(StunState::Consistent, Some(rotated_mapped()));

    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
    assert_eq!(eng.nat_type_v6(), NatTypeV6::OpenFirewalled);
    assert_eq!(eng.ipv6_open_endpoint(), None);
    let tests = ipv6_tests(&sent);
    assert_eq!(tests.len(), 2, "re-run for the new address: {tests:?}");
    let new_tag = tag_of(&tests[1].2);
    assert_ne!(new_tag, old_tag, "each run has its own tag");
    assert_eq!(
        tests[1].2.get("checkingEndpoint").map(|v| v.to_string()),
        Some(
            serde_json::to_value(bingle_core::messages::types::InetSocketAddress::from(
                rotated_mapped()
            ))
            .unwrap()
            .to_string()
        )
    );

    // The old run's messages no longer match: its response, nor its test 3 (issue #694).
    assert_eq!(
        eng.on_ipv6_triangle_response(&old_tag, false),
        Ipv6TriangleResponse::Ignore
    );
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&old_tag)),
        Ipv6Test3::Ipv6Ignored
    );
    assert_eq!(eng.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn losing_the_ipv6_mapping_forgets_the_run() {
    let (eng, sent, tag) = engine_with_test_sent();
    eng.test_stun_v6_process(StunState::Blocked, None);
    assert_eq!(
        eng.on_ipv6_triangle_response(&tag, false),
        Ipv6TriangleResponse::Ignore
    );
    assert_eq!(
        eng.on_ipv6_triangle_test3(Some(v6_corner()), Some(&tag)),
        Ipv6Test3::Ipv6Ignored
    );

    // The same address coming back is a new mapping, tested again.
    eng.test_stun_v6_process(StunState::Consistent, Some(host_mapped()));
    assert_eq!(ipv6_tests(&sent).len(), 2);
}
