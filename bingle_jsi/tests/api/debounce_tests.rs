//! Tests for the debounce that collapses a burst of `network_change` calls (issue #526): it acts
//! on the first call, and once more at the end of the window if more calls came in. Times are
//! passed in, so nothing waits for the window.

use bingle_jsi::api::debounce::{Debounce, DebounceCall};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(2);

#[test]
fn the_first_call_fires_and_a_later_one_in_the_window_is_held_to_its_end() {
    let debounce = Debounce::new(WINDOW);
    let t0 = Instant::now();

    assert_eq!(debounce.call(t0), DebounceCall::Fire);
    assert_eq!(
        debounce.call(t0 + Duration::from_millis(500)),
        DebounceCall::ScheduleTrailing(Duration::from_millis(1_500)),
        "held until the window ends"
    );
    assert_eq!(
        debounce.call(t0 + Duration::from_millis(1_999)),
        DebounceCall::Pending,
        "one held call covers the rest of the burst"
    );
    assert!(debounce.fire_trailing(t0 + WINDOW), "the held call acts");
    assert!(!debounce.fire_trailing(t0 + WINDOW), "and only once");
}

#[test]
fn a_lone_call_schedules_nothing() {
    let debounce = Debounce::new(WINDOW);
    let t0 = Instant::now();
    assert_eq!(debounce.call(t0), DebounceCall::Fire);
    assert!(!debounce.fire_trailing(t0 + WINDOW), "nothing was held");
    assert_eq!(debounce.call(t0 + WINDOW * 2), DebounceCall::Fire);
}

#[test]
fn the_held_call_starts_a_new_window() {
    let debounce = Debounce::new(WINDOW);
    let t0 = Instant::now();
    assert_eq!(debounce.call(t0), DebounceCall::Fire);
    assert_eq!(
        debounce.call(t0 + Duration::from_secs(1)),
        DebounceCall::ScheduleTrailing(Duration::from_secs(1))
    );
    assert!(debounce.fire_trailing(t0 + WINDOW));
    // A call just after the held one acted is held again, to the end of the new window.
    assert_eq!(
        debounce.call(t0 + WINDOW + Duration::from_millis(500)),
        DebounceCall::ScheduleTrailing(Duration::from_millis(1_500))
    );
}

#[test]
fn a_call_after_the_window_fires_and_cancels_a_held_one() {
    let debounce = Debounce::new(WINDOW);
    let t0 = Instant::now();
    assert_eq!(debounce.call(t0), DebounceCall::Fire);
    assert!(matches!(
        debounce.call(t0 + Duration::from_secs(1)),
        DebounceCall::ScheduleTrailing(_)
    ));
    // The held call's timer runs late; a call made after the window acts itself.
    assert_eq!(debounce.call(t0 + WINDOW), DebounceCall::Fire);
    assert!(
        !debounce.fire_trailing(t0 + WINDOW + Duration::from_millis(10)),
        "the held call is covered by the later one"
    );
}

#[test]
fn zero_window_fires_every_call() {
    let debounce = Debounce::new(Duration::ZERO);
    let t0 = Instant::now();
    assert_eq!(debounce.call(t0), DebounceCall::Fire);
    assert_eq!(debounce.call(t0), DebounceCall::Fire);
}
