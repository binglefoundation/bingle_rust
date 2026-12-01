// Issue #499 slice B: the client's triangle handlers send an IPv6 test 3 and a `v6-` tagged test-1
// response to the IPv6 state, and never into the IPv4 FullCone or registration path.

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::{BingleApiBoth, NetworkEndpoint, StartOptions, UserId};
use bingle_core::engine::{Engine, EngineState, Ipv6Triangle, NatType, NatTypeV6};
use bingle_core::messages::handlers::{DefaultPrintingHandler, FromStruct, MessageHandler};
use bingle_core::messages::router::Router;
use bingle_core::messages::types::{RelayTriangleTest1Response, RelayTriangleTest3};
use bingle_core::stun::StunState;
use bingle_core::util::local_addrs::{LocalAddrSource, LocalIpv6};

use crate::util::reusable_mock_api::{InnerBingleApiInternal, MockApiBoth, to_weak_api_both};

const HOST: Ipv6Addr = Ipv6Addr::new(0x2a01, 0x4f8, 0, 0, 0, 0, 0, 0x42);

struct FixedLocal(LocalIpv6);

impl LocalAddrSource for FixedLocal {
    fn local_ipv6(&self) -> LocalIpv6 {
        self.0.clone()
    }
}

/// Records the IPv4 state calls the handlers make, and hands them a real engine.
struct Recording {
    engine: Arc<Engine>,
    states: Mutex<Vec<EngineState>>,
    nat_types: Mutex<Vec<NatType>>,
}

impl InnerBingleApiInternal for Recording {
    fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
        f(&self.engine)
    }
    fn set_state(&self, state: EngineState) {
        self.states.lock().unwrap().push(state);
    }
    fn set_nat_type(&self, nat: NatType) {
        self.nat_types.lock().unwrap().push(nat);
    }
}

/// An engine with the option on and an IPv6 triangle test in flight, behind a recording API.
/// Returns the API, the recorder and the test's tag.
fn setup() -> (Arc<dyn BingleApiBoth>, Arc<Recording>, String) {
    let mut opts = StartOptions::new("".into());
    opts.ipv6_triangle_test = true;
    let engine = Arc::new(Engine::new(&opts, to_weak_api_both(MockApiBoth::new())));
    engine.set_local_addrs_for_tests(Arc::new(FixedLocal(LocalIpv6 {
        addrs: vec![HOST],
        route: true,
    })));
    let tags: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = tags.clone();
    engine.set_send_via_bingle(Some(Arc::new(
        move |_: &NetworkEndpoint, _: &UserId, json: serde_json::Value| {
            if let Some(t) = json.get("tag").and_then(|t| t.as_str()) {
                sink.lock().unwrap().push(t.to_string());
            }
            true
        },
    )));
    let mut relay =
        crate::util::test_util::signed_non_root_relay("RELAY6", "9.9.9.9:7000".parse().unwrap());
    relay.endpoint6 = Some("[2a01:4f8:1::7]:7000".parse().unwrap());
    engine.test_set_last_registered_relay(relay);
    engine.test_stun_v6_process(
        StunState::Consistent,
        Some(SocketAddr::new(HOST.into(), 4000)),
    );
    let tag = tags
        .lock()
        .unwrap()
        .first()
        .cloned()
        .expect("the IPv6 test was sent");

    let recording = Arc::new(Recording {
        engine,
        states: Mutex::new(Vec::new()),
        nat_types: Mutex::new(Vec::new()),
    });
    let api: Arc<dyn BingleApiBoth> =
        Arc::new(MockApiBoth::new_with_internal_override(recording.clone()));
    (api, recording, tag)
}

fn from(api: &Arc<dyn BingleApiBoth>, addr: SocketAddr) -> FromStruct {
    let router = Arc::new(Router::new(Arc::downgrade(api)));
    FromStruct::new("CORNER".into(), NetworkEndpoint::new_direct(addr), router)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_test3_sets_ipv6_open_and_never_ipv4_full_cone() {
    let (api, rec, _tag) = setup();
    let corner6: SocketAddr = "[2a01:4f8:2::9]:7000".parse().unwrap();
    DefaultPrintingHandler.on_triangle_test3(
        api.clone(),
        &from(&api, corner6),
        &RelayTriangleTest3 { app: None },
    );
    std::thread::sleep(std::time::Duration::from_millis(200));

    assert_eq!(rec.engine.ipv6_triangle_result(), Ipv6Triangle::Succeeded);
    assert_eq!(rec.engine.nat_type_v6(), NatTypeV6::Open);
    assert!(
        rec.states.lock().unwrap().is_empty(),
        "IPv4 state untouched"
    );
    assert!(
        rec.nat_types.lock().unwrap().is_empty(),
        "IPv4 NAT type untouched"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_test3_still_sets_full_cone() {
    let (api, rec, _tag) = setup();
    let corner4: SocketAddr = "8.8.4.4:7000".parse().unwrap();
    DefaultPrintingHandler.on_triangle_test3(
        api.clone(),
        &from(&api, corner4),
        &RelayTriangleTest3 { app: None },
    );
    assert_eq!(*rec.nat_types.lock().unwrap(), vec![NatType::FullCone]);
    assert_eq!(rec.engine.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_ipv6_test1_response_never_runs_the_ipv4_registration() {
    let (api, rec, tag) = setup();
    let relay: SocketAddr = "9.9.9.9:7000".parse().unwrap();
    // A no-corner response runs the IPv4 fallback at once, so its absence is observable here.
    DefaultPrintingHandler.on_triangle_test1_response(
        api.clone(),
        &from(&api, relay),
        &RelayTriangleTest1Response {
            app: None,
            no_corner_node: true,
            response_tag: Some(tag),
        },
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        rec.states.lock().unwrap().is_empty(),
        "no NATRestricted fallback"
    );
    assert!(
        rec.nat_types.lock().unwrap().is_empty(),
        "no Restricted fallback"
    );
    assert_eq!(rec.engine.ipv6_triangle_result(), Ipv6Triangle::Untested);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_untagged_test1_response_still_runs_the_ipv4_fallback() {
    let (api, rec, _tag) = setup();
    let relay: SocketAddr = "9.9.9.9:7000".parse().unwrap();
    DefaultPrintingHandler.on_triangle_test1_response(
        api.clone(),
        &from(&api, relay),
        &RelayTriangleTest1Response {
            app: None,
            no_corner_node: true,
            response_tag: None,
        },
    );
    let start = std::time::Instant::now();
    while rec.nat_types.lock().unwrap().is_empty()
        && start.elapsed() < std::time::Duration::from_secs(5)
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(*rec.nat_types.lock().unwrap(), vec![NatType::Restricted]);
}
