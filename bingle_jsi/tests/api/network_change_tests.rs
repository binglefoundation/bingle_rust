//! Tests for `network_change` (issue #526): the host app calls it on each connectivity event, and
//! it passes the first call of a burst to the engine at once and one more at the burst's end. The
//! engine then rediscovers the NAT64 prefix and re-resolves the STUN servers (that part is covered
//! in bingle_core's `tests/engine/network_change.rs`).

use super::message_queue_integration_tests::{MockBingleApi, mock_api};
use bingle_jsi::api::bingle_jsi_api::BingleJsiApi;
use bingle_jsi::api::bingle_jsi_api_impl::BingleJsiApiImpl;
use bingle_jsi::api::debounce::NETWORK_CHANGE_DEBOUNCE;
use bingle_local::api::bingle_local_api::BingleLocalApi;
use bingle_local::api::bingle_local_api_impl::{BingleApiLocalImpl, LocalApiConfig};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A JSI over `api` and an empty local store, with the given debounce window. Not started.
fn jsi_with_window(api: Arc<MockBingleApi>, window: Duration) -> Arc<BingleJsiApiImpl> {
    let local: Arc<Mutex<Box<dyn BingleLocalApi>>> = Arc::new(Mutex::new(Box::new(
        BingleApiLocalImpl::new(LocalApiConfig::default()),
    )));
    BingleJsiApiImpl::init_for_tests_with_network_change_window(api, Some(local), window)
}

fn engine_calls(api: &MockBingleApi) -> usize {
    api.network_changes.load(Ordering::SeqCst)
}

#[test]
fn network_change_without_a_running_engine_is_a_no_op() {
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), Duration::ZERO);

    jsi.network_change()
        .expect("resolves with no engine running");

    assert_eq!(engine_calls(&api), 0, "nothing reaches the engine");
}

#[test]
fn a_burst_of_network_changes_causes_one_rediscovery_now_and_one_at_its_end() {
    let window = Duration::from_millis(200);
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), window);
    jsi.start().expect("start");

    for _ in 0..5 {
        jsi.network_change().expect("network_change");
    }
    assert_eq!(engine_calls(&api), 1, "the first call acts at once");

    // The rest of the burst acts once at the window's end, for the network the device settled on.
    wait_for_engine_calls(&api, 2, window * 10);
    std::thread::sleep(window * 2);
    assert_eq!(engine_calls(&api), 2, "one more for the whole burst");
    jsi.stop().expect("stop");
}

#[test]
fn a_single_network_change_causes_one_rediscovery() {
    let window = Duration::from_millis(100);
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), window);
    jsi.start().expect("start");

    jsi.network_change().expect("network_change");
    std::thread::sleep(window * 3);

    assert_eq!(engine_calls(&api), 1, "nothing held, nothing more");
    jsi.stop().expect("stop");
}

#[test]
fn the_end_of_burst_rediscovery_is_skipped_once_stopped() {
    let window = Duration::from_millis(200);
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), window);
    jsi.start().expect("start");

    jsi.network_change().expect("first");
    jsi.network_change().expect("held");
    jsi.stop().expect("stop");
    std::thread::sleep(window * 3);

    assert_eq!(
        engine_calls(&api),
        1,
        "a stopped engine is not asked to rediscover"
    );
}

/// Wait up to `limit` for the engine to have had `n` rediscoveries.
fn wait_for_engine_calls(api: &MockBingleApi, n: usize, limit: Duration) {
    let start = std::time::Instant::now();
    while engine_calls(api) < n && start.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn network_changes_outside_the_window_each_cause_a_rediscovery() {
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), Duration::ZERO);
    jsi.start().expect("start");

    for _ in 0..3 {
        jsi.network_change().expect("network_change");
    }

    assert_eq!(engine_calls(&api), 3);
    jsi.stop().expect("stop");
}

#[test]
fn calls_before_start_do_not_hold_off_the_first_one_after() {
    let api = mock_api(vec![], 0);
    let jsi = jsi_with_window(api.clone(), NETWORK_CHANGE_DEBOUNCE);
    jsi.network_change().expect("before start");

    jsi.start().expect("start");
    jsi.network_change().expect("after start");

    assert_eq!(engine_calls(&api), 1);
    jsi.stop().expect("stop");
}
