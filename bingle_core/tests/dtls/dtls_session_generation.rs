// Issue #775: a peer state's generation marks which thread owns it, so a stale thread can't tear
// down the state that replaced it. Generations were counted from the state being replaced, so once
// `forget_peer` removed a peer's state, the next session to that peer got the old session's
// generation. The old session's read loop then matched the new session and closed it mid-handshake,
// failing a retry on a fresh session. Every generation now comes from one counter, so none is
// reused.

use crate::dtls::dtls13_switches::{delivered_within, peers};
use bingle_core::api::bingle_api::NetworkEndpoint;
use bingle_core::dtls::Dtls;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[ntest::timeout(30_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_session_after_forget_peer_gets_a_new_generation() {
    let p = peers(false, false);
    let endpoint = NetworkEndpoint::new_direct(p.server_addr);

    p.client.send(&endpoint, b"hello").expect("first send");
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    let first = p
        .client
        .peer_generation_for_tests(&endpoint)
        .expect("a peer state after the first session");

    p.client.forget_peer(&endpoint);
    p.delivered.store(false, Ordering::SeqCst);
    p.client
        .send(&endpoint, b"hello")
        .expect("send on a new session");
    assert!(delivered_within(&p.delivered, Duration::from_secs(5)));
    let second = p
        .client
        .peer_generation_for_tests(&endpoint)
        .expect("a peer state after the second session");

    assert_ne!(
        second, first,
        "the new session reused the forgotten session's generation, so the old session's read loop could close it"
    );
}
