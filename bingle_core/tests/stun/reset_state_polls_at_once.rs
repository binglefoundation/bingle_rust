// Issue #689: after `reset_state` the finder must poll its servers on the next tick. The reset
// restarts the tick clock at 0, but kept the tick of the last poll, so a finder that had run for a
// while sent nothing until its clock caught up again: hours on a device. The engine resets the
// finder so that a family answering again is reported at once (#657, #689); with no poll, no
// answer came.

use std::sync::{Arc, Mutex};

use bingle_core::stun::{AddrFamily, StunEndpointFinder, StunState};

use super::repoll_round::DualStack;

/// Re-poll every 600 ticks (a minute), as a settled finder on a device does.
const REPEAT_TICKS: u64 = 600;

#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_reset_finder_polls_every_server_on_the_next_tick() {
    let mut d = DualStack::settled(REPEAT_TICKS, None);
    // Run for several re-poll rounds, every server answering, so the last poll is long after the
    // clock's start.
    for _ in 0..5 {
        d.finder.test_ticks(REPEAT_TICKS as u32);
        d.reply_all();
    }
    assert!(d.events().is_empty(), "{:?}", d.events());

    let polled: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = polled.clone();
    d.finder
        .set_send_packet_handler(Some(Arc::new(move |host, port, _payload| {
            sink.lock().unwrap().push(format!("{host}:{port}"));
        })));

    d.finder.reset_state();
    d.finder.test_ticks(1);
    let sent = polled.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        4,
        "every server is polled on the first tick after the reset: {sent:?}"
    );

    // The answers to that poll are reported as changes, although they match the states before.
    d.reply_all();
    assert_eq!(
        d.last(AddrFamily::V4),
        Some((StunState::Consistent, Some(d.mapped4)))
    );
    assert_eq!(
        d.last(AddrFamily::V6),
        Some((StunState::Consistent, Some(d.mapped6)))
    );
}
