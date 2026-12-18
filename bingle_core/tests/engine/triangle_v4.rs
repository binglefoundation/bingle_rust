// Issue #705: the IPv4 triangle test, like the IPv6 one (#694), counts a TriangleTest3 only when it
// carries the tag of the run waiting for one and comes from an address this node hasn't sent to.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::triangle_v4::{Ipv4Test3, Ipv4TriangleResponse};
use bingle_core::engine::{Engine, EngineState, NatType};
use bingle_core::messages::handlers::{DefaultPrintingHandler, FromStruct, MessageHandler};
use bingle_core::messages::router::Router;
use bingle_core::messages::types::RelayTriangleTest3;

use crate::util::reusable_mock_api::{InnerBingleApiInternal, MockApiBoth, to_weak_api_both};

const TESTED: &str = "198.51.100.7:40000";
const CORNER: &str = "203.0.113.9:12121";

fn engine() -> Engine {
    Engine::new(
        &StartOptions::new("".into()),
        to_weak_api_both(MockApiBoth::new()),
    )
}

fn corner() -> Option<SocketAddr> {
    Some(CORNER.parse().unwrap())
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_test3_with_the_runs_tag_from_a_fresh_address_is_accepted_once() {
    let e = engine();
    let tag = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&tag)),
        Ipv4Test3::Accepted
    );
    // The run is decided: a repeat proves nothing more.
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&tag)),
        Ipv4Test3::Ignored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_untagged_or_wrongly_tagged_test3_is_ignored() {
    let e = engine();
    let _tag = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    assert_eq!(e.on_ipv4_triangle_test3(corner(), None), Ipv4Test3::Ignored);
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some("another-run")),
        Ipv4Test3::Ignored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_test3_with_no_run_waiting_is_ignored() {
    let e = engine();
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some("any")),
        Ipv4Test3::Ignored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_test3_from_an_address_this_node_has_sent_to_is_ignored() {
    // The NAT lets that address in through the opening for the send, so its test 3 proves
    // nothing (#347), even with the run's tag.
    let e = engine();
    let tag = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    e.test_mark_endpoint_seen(CORNER.parse().unwrap());
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&tag)),
        Ipv4Test3::Ignored
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_test3_for_an_earlier_run_is_ignored() {
    let e = engine();
    let earlier = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    let current = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&earlier)),
        Ipv4Test3::Ignored
    );
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&current)),
        Ipv4Test3::Accepted
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_response_applies_only_to_its_own_run() {
    let e = engine();
    let tag = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    assert_eq!(
        e.on_ipv4_triangle_response("stale", false),
        Ipv4TriangleResponse::Ignore
    );
    assert_eq!(
        e.on_ipv4_triangle_response(&tag, false),
        Ipv4TriangleResponse::AwaitTest3
    );
    // A test 3 can still arrive while the run waits after the response.
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&tag)),
        Ipv4Test3::Accepted
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_response_with_no_corner_runs_the_fallback_and_ends_the_run() {
    let e = engine();
    let tag = e.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    assert_eq!(
        e.on_ipv4_triangle_response(&tag, true),
        Ipv4TriangleResponse::FallbackNow
    );
    assert_eq!(
        e.on_ipv4_triangle_test3(corner(), Some(&tag)),
        Ipv4Test3::Ignored
    );
}

/// Hands the handler a real engine and records the NAT types it sets.
struct Recording {
    engine: Arc<Engine>,
    nat_types: Mutex<Vec<NatType>>,
}

impl InnerBingleApiInternal for Recording {
    fn with_engine(&self, f: &mut dyn FnMut(&Engine)) {
        f(&self.engine)
    }
    fn set_nat_type(&self, nat: NatType) {
        self.nat_types.lock().unwrap().push(nat);
    }
    fn set_state(&self, _state: EngineState) {}
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn the_handler_sets_full_cone_only_for_the_runs_test3() {
    let engine = Arc::new(engine());
    let tag = engine.test_begin_ipv4_triangle(TESTED.parse().unwrap());
    let rec = Arc::new(Recording {
        engine,
        nat_types: Mutex::new(Vec::new()),
    });
    let api: Arc<dyn bingle_core::api::bingle_api::BingleApiBoth> =
        Arc::new(MockApiBoth::new_with_internal_override(rec.clone()));
    let router = Arc::new(Router::new(Arc::downgrade(&api)));
    let from = FromStruct::new(
        "CORNER".into(),
        bingle_core::api::bingle_api::NetworkEndpoint::new_direct(CORNER.parse().unwrap()),
        router,
    );
    for test_tag in [None, Some("another-run".to_string())] {
        DefaultPrintingHandler.on_triangle_test3(
            api.clone(),
            &from,
            &RelayTriangleTest3 {
                app: None,
                test_tag,
            },
        );
    }
    assert!(
        rec.nat_types.lock().unwrap().is_empty(),
        "an untagged or wrongly tagged IPv4 test 3 must not set FullCone"
    );
    DefaultPrintingHandler.on_triangle_test3(
        api.clone(),
        &from,
        &RelayTriangleTest3 {
            app: None,
            test_tag: Some(tag),
        },
    );
    assert_eq!(*rec.nat_types.lock().unwrap(), vec![NatType::FullCone]);
}
