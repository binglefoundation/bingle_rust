//! Tests for the leading-edge debounce that collapses a burst of `network_change` calls (issue
//! #526). Times are passed in, so nothing waits for the window.

use bingle_jsi::api::debounce::Debounce;
use std::time::{Duration, Instant};

#[test]
fn debounce_ignores_calls_within_the_window_of_the_last_one_acted_on() {
    let window = Duration::from_secs(2);
    let debounce = Debounce::new(window);
    let t0 = Instant::now();

    assert!(debounce.should_fire(t0), "the first call acts");
    assert!(!debounce.should_fire(t0 + Duration::from_millis(500)));
    assert!(!debounce.should_fire(t0 + Duration::from_millis(1_999)));
    assert!(
        debounce.should_fire(t0 + window),
        "the window runs from the last call acted on"
    );
    assert!(!debounce.should_fire(t0 + window + Duration::from_millis(1)));
}

#[test]
fn debounce_window_runs_from_the_last_call_acted_on_not_the_last_seen() {
    let window = Duration::from_secs(2);
    let debounce = Debounce::new(window);
    let t0 = Instant::now();

    assert!(debounce.should_fire(t0));
    // Ignored calls every second do not keep pushing the window out.
    assert!(!debounce.should_fire(t0 + Duration::from_secs(1)));
    assert!(debounce.should_fire(t0 + Duration::from_secs(2)));
}

#[test]
fn zero_window_lets_every_call_through() {
    let debounce = Debounce::new(Duration::ZERO);
    let t0 = Instant::now();
    assert!(debounce.should_fire(t0));
    assert!(debounce.should_fire(t0));
}
