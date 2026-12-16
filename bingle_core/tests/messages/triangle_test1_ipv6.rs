//! IPv6 triangle tests, relay side (issue #499): a relay accepts a global IPv6 checking endpoint,
//! picks a corner that advertises a usable `endpoint6`, and the corner sends `TriangleTest3` to the
//! IPv6 address. Non-global IPv6 is still dropped.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bingle_core::api::bingle_api::{BingleError, NetworkEndpoint, ProgressCallback, UserId};
use bingle_core::ddb::InetSocketAddress;
use bingle_core::messages::handlers::{
    DefaultPrintingHandler, FromStruct, MessageHandler, find_triangle_corner, usable_endpoint,
};
use bingle_core::messages::types::{RelayTriangleTest1, RelayTriangleTest2};
use bingle_core::relay::relay_finder::{RelayInfo, RelayInfoCache};

use crate::util::reusable_mock_api::{InnerBingleApi, MockApiBoth, to_weak_api_both};
use crate::util::test_util::signed_root_relay;

struct SendCapture {
    sent: Mutex<Vec<(NetworkEndpoint, serde_json::Value)>>,
}

impl InnerBingleApi for SendCapture {
    fn send_message_to_network(
        &self,
        nsk: &NetworkEndpoint,
        _user_id: &UserId,
        message: serde_json::Value,
        _progress: Option<Arc<ProgressCallback>>,
    ) -> Result<bool, BingleError> {
        self.sent.lock().unwrap().push((nsk.clone(), message));
        Ok(true)
    }
}

fn sa(text: &str) -> SocketAddr {
    text.parse().expect("socket address")
}

fn inet(host: &str, port: u16) -> InetSocketAddress {
    InetSocketAddress {
        host: host.to_string(),
        port,
    }
}

fn relay_with_endpoint6(id: &str, endpoint: &str, endpoint6: &str) -> RelayInfo {
    let mut relay = signed_root_relay(id, sa(endpoint));
    relay.advert_record = relay
        .advert_record
        .with_endpoint6(Some(InetSocketAddress::from(sa(endpoint6))));
    relay
}

fn setup() -> (
    Arc<SendCapture>,
    Arc<dyn bingle_core::api::bingle_api::BingleApiBoth>,
    FromStruct,
) {
    let capture = Arc::new(SendCapture {
        sent: Mutex::new(Vec::new()),
    });
    let api: Arc<dyn bingle_core::api::bingle_api::BingleApiBoth> =
        Arc::new(MockApiBoth::new_with_api_override(capture.clone()));
    let router = Arc::new(bingle_core::messages::router::Router::new(
        to_weak_api_both(MockApiBoth::new()),
    ));
    let from = FromStruct::new(
        "SENDER".to_string(),
        NetworkEndpoint::new_direct("127.0.0.1:40000".parse().unwrap()),
        router,
    );
    (capture, api, from)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn usable_endpoint_accepts_global_ipv6() {
    assert_eq!(
        usable_endpoint(&inet("2600:1f18:cd8:ba00::7", 3478)),
        Some(sa("[2600:1f18:cd8:ba00::7]:3478"))
    );
    assert_eq!(
        usable_endpoint(&inet("[2600:1f18:cd8:ba00::7]", 3478)),
        Some(sa("[2600:1f18:cd8:ba00::7]:3478"))
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn usable_endpoint_rejects_non_global_ipv6() {
    for host in ["fe80::1", "fd00::1", "ff02::1", "::"] {
        assert_eq!(usable_endpoint(&inet(host, 3478)), None, "host {:?}", host);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_checking_endpoint_with_no_endpoint6_corner_has_no_corner() {
    let cache = RelayInfoCache::new(vec![
        signed_root_relay("RID_A", sa("198.51.100.1:9000")),
        signed_root_relay("RID_B", sa("198.51.100.2:9000")),
    ]);
    assert!(
        find_triangle_corner(&cache, "SELF", sa("[2001:db8:1:2::1]:5555"), &[]).is_err(),
        "a corner without IPv6 can't send TriangleTest3 to an IPv6 address"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_checking_endpoint_picks_a_corner_that_advertises_endpoint6() {
    let cache = RelayInfoCache::new(vec![
        signed_root_relay("RID_A", sa("198.51.100.1:9000")),
        relay_with_endpoint6("RID_B", "198.51.100.2:9000", "[2001:db8:9:9::2]:9000"),
        signed_root_relay("RID_C", sa("198.51.100.3:9000")),
    ]);
    let corner = find_triangle_corner(&cache, "SELF", sa("[2001:db8:1:2::1]:5555"), &[])
        .expect("RID_B advertises endpoint6");
    assert_eq!(corner.id(), "RID_B");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_corner_needs_a_usable_endpoint6() {
    let cache = RelayInfoCache::new(vec![relay_with_endpoint6(
        "RID_A",
        "198.51.100.1:9000",
        "[fe80::2]:9000",
    )]);
    assert!(find_triangle_corner(&cache, "SELF", sa("[2001:db8:1:2::1]:5555"), &[]).is_err());
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_corner_skips_one_in_a_seen_64() {
    let cache = RelayInfoCache::new(vec![
        relay_with_endpoint6("RID_A", "198.51.100.1:9000", "[2001:db8:7:7::1]:9000"),
        relay_with_endpoint6("RID_B", "198.51.100.2:9000", "[2001:db8:8:8::1]:9000"),
    ]);
    let corner = find_triangle_corner(
        &cache,
        "SELF",
        sa("[2001:db8:1:2::1]:5555"),
        &[sa("[2001:db8:7:7::abcd]:3478")],
    )
    .expect("RID_B is in another /64");
    assert_eq!(corner.id(), "RID_B");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_checking_endpoint_picks_any_corner_as_before() {
    let cache = RelayInfoCache::new(vec![signed_root_relay("RID_A", sa("198.51.100.1:9000"))]);
    let corner = find_triangle_corner(&cache, "SELF", sa("203.0.113.5:5555"), &[])
        .expect("an IPv4 test needs no endpoint6");
    assert_eq!(corner.id(), "RID_A");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn triangle_test1_drops_a_non_global_ipv6_checking_endpoint() {
    for host in ["fe80::1", "fd00::1"] {
        let (capture, api, from) = setup();
        let t1 = RelayTriangleTest1 {
            app: None,
            checking_endpoint: inet(host, 5555),
            do_not_use_endpoints: Vec::new(),
            tag: Some("v6-1".to_string()),
        };
        DefaultPrintingHandler.on_triangle_test1(api, &from, &t1);
        assert!(capture.sent.lock().unwrap().is_empty(), "host {:?}", host);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn triangle_test2_sends_test3_to_an_ipv6_checking_endpoint() {
    let (capture, api, from) = setup();
    let t2 = RelayTriangleTest2 {
        app: None,
        checking_id: "CHECKED".to_string(),
        checking_endpoint: inet("2001:db8:1:2::1", 5555),
        test_tag: None,
    };
    DefaultPrintingHandler.on_triangle_test2(api, &from, &t2);
    let sent = capture.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].0.inet_socket_address(),
        Some(sa("[2001:db8:1:2::1]:5555"))
    );
    assert_eq!(
        sent[0].1.get("type").and_then(|t| t.as_str()),
        Some("TriangleTest3")
    );
}
