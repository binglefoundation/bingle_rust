//! The seen endpoints expire after a fixed time instead of being kept forever (issue #644): an
//! address sent to within the expiry is kept out of the triangle test's corner choice, one sent to
//! longer ago isn't, a new send renews an entry, and a network change keeps the list.

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::engine::Engine;
use bingle_core::engine::seen_endpoints::SEEN_ENDPOINT_EXPIRY;

use crate::util::reusable_mock_api::MockApiBoth;

fn engine() -> (Arc<MockApiBoth>, Engine) {
    let api = Arc::new(MockApiBoth::new());
    let engine = Engine::new(&StartOptions::new("".into()), Arc::downgrade(&api) as _);
    (api, engine)
}

fn is_seen(engine: &Engine, addr: SocketAddr) -> bool {
    engine
        .current_seen_endpoints()
        .iter()
        .any(|a| a.to_string() == addr.to_string())
}

#[test]
pub fn the_expiry_is_ten_minutes() {
    assert_eq!(SEEN_ENDPOINT_EXPIRY, Duration::from_secs(600));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_address_sent_to_within_the_expiry_is_seen_and_an_older_one_is_not() {
    let (_api, engine) = engine();
    engine.test_set_seen_endpoint_expiry(Duration::from_millis(300));
    let old: SocketAddr = "203.0.113.10:12121".parse().unwrap();
    let recent: SocketAddr = "[2001:db8::10]:12121".parse().unwrap();

    engine.test_mark_endpoint_seen(old);
    sleep(Duration::from_millis(450));
    engine.test_mark_endpoint_seen(recent);

    assert!(
        !is_seen(&engine, old),
        "an expired address is no longer seen"
    );
    assert!(is_seen(&engine, recent), "a recent address is seen");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn sending_to_an_address_again_renews_its_entry() {
    let (_api, engine) = engine();
    engine.test_set_seen_endpoint_expiry(Duration::from_millis(500));
    let addr: SocketAddr = "203.0.113.11:12121".parse().unwrap();

    engine.test_mark_endpoint_seen(addr);
    sleep(Duration::from_millis(300));
    engine.test_mark_endpoint_seen(addr);
    sleep(Duration::from_millis(300));

    // 600 ms since the first send, 300 ms since the second.
    assert!(is_seen(&engine, addr), "the second send renewed the entry");
    assert_eq!(
        engine.current_seen_endpoints().len(),
        1,
        "no duplicate entry"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn an_entry_expires_without_any_later_send() {
    let (_api, engine) = engine();
    engine.test_set_seen_endpoint_expiry(Duration::from_millis(200));
    let addr: SocketAddr = "203.0.113.12:12121".parse().unwrap();

    engine.test_mark_endpoint_seen(addr);
    assert!(is_seen(&engine, addr));
    sleep(Duration::from_millis(350));

    assert!(
        engine.current_seen_endpoints().is_empty(),
        "expiry needs no further send to take effect"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_network_change_keeps_the_list() {
    let (_api, engine) = engine();
    let v4: SocketAddr = "203.0.113.13:12121".parse().unwrap();
    let v6: SocketAddr = "[2001:db8::13]:12121".parse().unwrap();
    engine.test_mark_endpoint_seen(v4);
    engine.test_mark_endpoint_seen(v6);

    engine.network_change();

    assert!(is_seen(&engine, v4), "a network change keeps IPv4 entries");
    assert!(is_seen(&engine, v6), "a network change keeps IPv6 entries");
}
