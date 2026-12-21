//! The client side of the IPv4 triangle test's run tracking (issue #705), as #694 did for IPv6.
//!
//! Each IPv4 test run gets a new tag, sent in `TriangleTest1.tag`. Relays from 0.4.4 copy it into
//! `TriangleTest2` and `TriangleTest3` (`testTag`) and into their `TriangleTest1Response`
//! (`responseTag`). A `TriangleTest3` that arrives over IPv4 proves the public IPv4 address can be
//! reached unsolicited (`FullCone`) only when:
//!
//! - its `testTag` is the tag of the run waiting for a test 3, so it was sent for this run, by the
//!   corner its relay chose; an untagged one, or one from an earlier run, proves nothing;
//! - and it comes from an address this node hasn't sent to, which could otherwise reach it through
//!   the NAT's opening for that send, as the relay's corner choice already assumes (#347).
//!
//! Any other IPv4 test 3 is ignored, and the run ends as it would with none: the registration
//! fallback classifies the NAT as `Restricted`.
//!
//! The tag is an ordinary request/response UUID with a waiter registered for it, so the relay's
//! tagged response comes back to the run's own thread, which applies it and then runs the IPv4
//! registration fallback, as the `TriangleTest1Response` handler does for an untagged response
//! (from a relay older than 0.4.4). The run is forgotten when the public IPv4 address changes.

use std::net::SocketAddr;
use std::sync::Arc;

use super::Engine;
use crate::api::bingle_api::BingleApiBoth;

/// How long the client waits for the relay's `TriangleTest1Response`. The relay sends it
/// `TRIANGLE_TEST_1_DELAY` (10 seconds) after test 2, or at once when it has no corner.
pub const IPV4_TRIANGLE_RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the client waits after a response with a corner before running the registration
/// fallback, as the untagged response handler does: test 3 has normally arrived by then.
pub const IPV4_TRIANGLE_TEST3_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Where an IPv4 triangle test run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ipv4TrianglePhase {
    /// `TriangleTest1` sent; no response yet. A test 3 can already arrive.
    AwaitingResponse,
    /// The relay found a corner; test 3 is due before the grace ends.
    AwaitingTest3,
    /// Decided: a test 3 accepted, no corner, or the grace over.
    Done,
}

/// One IPv4 triangle test run.
#[derive(Debug, Clone)]
pub(crate) struct Ipv4TriangleRun {
    pub(crate) tag: String,
    pub(crate) tested: SocketAddr,
    pub(crate) phase: Ipv4TrianglePhase,
}

/// What the run's thread does with the relay's tagged `TriangleTest1Response`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4TriangleResponse {
    /// A response for a run that has been replaced or already decided: nothing more to do.
    Ignore,
    /// No corner to test with: run the registration fallback now.
    FallbackNow,
    /// A corner was found: wait out the grace for test 3, then run the registration fallback.
    AwaitTest3,
}

/// How the client handles a `TriangleTest3` on the IPv4 path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4Test3 {
    /// For the run waiting, from an address this node hasn't sent to: IPv4 is `FullCone`.
    Accepted,
    /// Untagged, for another run, with no run waiting, or from an address this node has sent to.
    Ignored,
}

impl Engine {
    /// Start a new IPv4 triangle run for the public endpoint `tested`, replacing any earlier one,
    /// and register a waiter for its response. Returns the tag to send in `TriangleTest1`.
    pub(crate) fn begin_ipv4_triangle(&self, tested: SocketAddr) -> uuid::Uuid {
        let tag = uuid::Uuid::new_v4();
        self.register_pending(tag);
        self.set_ipv4_triangle_run(tag.to_string(), tested);
        tag
    }

    fn set_ipv4_triangle_run(&self, tag: String, tested: SocketAddr) {
        match self.ipv4_triangle_run.lock() {
            Ok(mut run) => {
                *run = Some(Ipv4TriangleRun {
                    tag,
                    tested,
                    phase: Ipv4TrianglePhase::AwaitingResponse,
                })
            }
            Err(_) => tracing::error!("[Engine] ipv4_triangle_run lock poisoned; run not recorded"),
        }
    }

    /// Test helper: start an IPv4 triangle run for `tested` without sending anything or waiting
    /// for a response, and return its tag, for a test to send a matching `TriangleTest3`.
    pub fn test_begin_ipv4_triangle(&self, tested: SocketAddr) -> String {
        let tag = uuid::Uuid::new_v4().to_string();
        self.set_ipv4_triangle_run(tag.clone(), tested);
        tag
    }

    /// Forget the IPv4 triangle run: the public IPv4 address it tested has changed, so a test 3
    /// for it no longer says anything about the current address.
    pub(crate) fn forget_ipv4_triangle(&self) {
        if let Ok(mut run) = self.ipv4_triangle_run.lock() {
            *run = None;
        }
    }

    /// After `TriangleTest1` tagged `tag` was sent, wait on a thread for the relay's response,
    /// apply it to the run, and run the IPv4 registration fallback as the untagged response
    /// handler would: at once with no corner, or after the grace for test 3.
    pub(crate) fn await_ipv4_triangle_response(&self, tag: uuid::Uuid) {
        let pending = self.pending_responses_arc();
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(response) =
                Engine::wait_for_response_static(pending, &tag, IPV4_TRIANGLE_RESPONSE_TIMEOUT)
            else {
                tracing::info!(
                    "[Engine] IPv4 triangle: no TriangleTest1Response for tag {}",
                    tag
                );
                return;
            };
            if response.get("type").and_then(|t| t.as_str()) != Some("TriangleTest1Response") {
                tracing::warn!(
                    "[Engine] IPv4 triangle: unexpected response for tag {}: {}; ignored",
                    tag,
                    response
                );
                return;
            }
            let no_corner_node = response
                .get("noCornerNode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tag = tag.to_string();
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] IPv4 triangle: api dropped; response not applied");
                return;
            };
            let mut next = Ipv4TriangleResponse::Ignore;
            api.with_engine(&mut |e| next = e.on_ipv4_triangle_response(&tag, no_corner_node));
            match next {
                Ipv4TriangleResponse::Ignore => {}
                Ipv4TriangleResponse::FallbackNow => run_registration_fallback(api),
                Ipv4TriangleResponse::AwaitTest3 => {
                    drop(api);
                    std::thread::sleep(IPV4_TRIANGLE_TEST3_GRACE);
                    let Some(api) = api_weak.upgrade() else {
                        tracing::warn!("[Engine] IPv4 triangle: api dropped; fallback not run");
                        return;
                    };
                    api.with_engine(&mut |e| e.ipv4_triangle_grace_over(&tag));
                    run_registration_fallback(api);
                }
            }
        });
    }

    /// Apply the relay's `TriangleTest1Response` to the IPv4 run tagged `tag`. Only the run in
    /// flight with that tag is changed.
    pub fn on_ipv4_triangle_response(
        &self,
        tag: &str,
        no_corner_node: bool,
    ) -> Ipv4TriangleResponse {
        tracing::info!(
            "[Engine] IPv4 triangle: TriangleTest1Response (tag {}, no_corner_node={})",
            tag,
            no_corner_node
        );
        let Ok(mut guard) = self.ipv4_triangle_run.lock() else {
            tracing::error!("[Engine] ipv4_triangle_run lock poisoned; IPv4 response dropped");
            return Ipv4TriangleResponse::Ignore;
        };
        let Some(run) = guard.as_mut().filter(|r| r.tag == tag) else {
            tracing::info!(
                "[Engine] IPv4 triangle: response for a stale tag {}; ignored",
                tag
            );
            return Ipv4TriangleResponse::Ignore;
        };
        if no_corner_node {
            tracing::warn!(
                "[Engine] IPv4 triangle: relay has no IPv4 corner for {}",
                run.tested
            );
            run.phase = Ipv4TrianglePhase::Done;
            return Ipv4TriangleResponse::FallbackNow;
        }
        if run.phase == Ipv4TrianglePhase::AwaitingResponse {
            run.phase = Ipv4TrianglePhase::AwaitingTest3;
        }
        // A test 3 that already arrived left the run Done; the fallback after the grace then
        // finds the node settled and does nothing.
        Ipv4TriangleResponse::AwaitTest3
    }

    /// The grace for test 3 of the run tagged `tag` is over: the run is decided either way.
    fn ipv4_triangle_grace_over(&self, tag: &str) {
        if let Ok(mut guard) = self.ipv4_triangle_run.lock()
            && let Some(run) = guard.as_mut().filter(|r| r.tag == tag)
            && run.phase != Ipv4TrianglePhase::Done
        {
            tracing::info!(
                "[Engine] IPv4 triangle: no accepted TriangleTest3 for {} within the grace",
                run.tested
            );
            run.phase = Ipv4TrianglePhase::Done;
        }
    }

    /// Check a `TriangleTest3` on the IPv4 path, from `from` and carrying `test_tag`, against the
    /// run waiting for one (issue #705). On `Accepted` the run is decided, and the caller sets
    /// `FullCone` and registers the public IPv4 address.
    pub fn on_ipv4_triangle_test3(
        &self,
        from: Option<SocketAddr>,
        test_tag: Option<&str>,
    ) -> Ipv4Test3 {
        // The sends the test's corner choice excluded: those that may have gone through the NAT
        // of the address under test (#721).
        let tested = self
            .ipv4_triangle_run
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.tested))
            .and_then(crate::util::ip_addr::ipv4_socket_addr)
            .or_else(|| self.last_public_addr4());
        let seen: Vec<SocketAddr> = self
            .ipv4_test_seen_endpoints(tested)
            .into_iter()
            .filter_map(|ep| SocketAddr::try_from(ep).ok())
            .collect();
        if let Some(from) = from
            && crate::relay::corner_exclusion::is_excluded_corner(from, &seen)
        {
            tracing::info!(
                "[Engine] IPv4 triangle: TriangleTest3 from {} which this node has sent to; ignored",
                from
            );
            return Ipv4Test3::Ignored;
        }
        let accepted = match self.ipv4_triangle_run.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(run)
                    if test_tag == Some(run.tag.as_str())
                        && matches!(
                            run.phase,
                            Ipv4TrianglePhase::AwaitingResponse | Ipv4TrianglePhase::AwaitingTest3
                        ) =>
                {
                    run.phase = Ipv4TrianglePhase::Done;
                    Some(run.tested)
                }
                _ => None,
            },
            Err(_) => {
                tracing::error!("[Engine] ipv4_triangle_run lock poisoned; IPv4 test 3 dropped");
                None
            }
        };
        let Some(tested) = accepted else {
            tracing::info!(
                "[Engine] IPv4 triangle: TriangleTest3 from {:?} (tag {:?}) matches no IPv4 test waiting; ignored",
                from,
                test_tag
            );
            return Ipv4Test3::Ignored;
        };
        tracing::info!(
            "[Engine] IPv4 triangle: TriangleTest3 from {:?} reached {}; FullCone",
            from,
            tested
        );
        Ipv4Test3::Accepted
    }
}

/// The IPv4 registration fallback the untagged `TriangleTest1Response` handler runs: classify the
/// NAT `Restricted` and register with the relay, unless the node has already settled (for example
/// as `FullCone` from an accepted test 3).
fn run_registration_fallback(api: Arc<dyn BingleApiBoth>) {
    crate::messages::handlers::DefaultPrintingHandler::post_triangle_relay_register(api);
}
