//! The client side of the IPv6 triangle test (issue #499, slice B), behind the default-off
//! `StartOptions::ipv6_triangle_test`.
//!
//! When the IPv6 STUN result shows a consistent mapping (one server, or several in agreement), the
//! client sends `TriangleTest1 {checkingEndpoint: <IPv6 mapped>, doNotUseEndpoints: <IPv6 seen>, tag}` to
//! its registration relay, but only to a relay that advertises an IPv6 endpoint: that is the
//! capability signal (#499 decision 1). The relay has a corner relay send `TriangleTest3` to the
//! IPv6 address and answers with a `TriangleTest1Response` echoing the tag.
//!
//! The mapped address may be the host's own or one a NAT66 or prefix translator (NPTv6) maps to it
//! (#643): whether it can be reached unsolicited is what the test finds out. When both tests are
//! due, the IPv6 one is sent first, so a reachable IPv6 address is published as early as possible.
//!
//! The tag is an ordinary request/response UUID with a waiter registered for it, so the response
//! goes to the waiter, never to the `TriangleTest1Response` handler that runs the IPv4 registration
//! fallback. A thread waits for it and applies it to the run.
//!
//! - A test 3 that arrives over IPv6 while the test runs: `Succeeded`, so IPv6 is `Open`.
//! - A response with a corner, then no test 3 by the deadline: `Failed` (`OpenFirewalled`).
//! - No response at all (a relay without the relay side), or no corner: stays `Untested`.
//!
//! None of this touches the IPv4 state: an IPv6 test 3 never sets `FullCone` and an IPv6 response
//! never runs the IPv4 registration fallback. The test runs once per IPv6 mapping; the IPv6 STUN
//! handler forgets the run and the result when the mapping changes, and a new mapping is tested
//! again.

use std::net::SocketAddr;

use super::{Engine, Ipv6Triangle, NatTypeV6};
use crate::api::bingle_api::NetworkEndpoint;
use crate::messages::types::{InetSocketAddress, Message, RelayMessage, RelayTriangleTest1};
use crate::relay::relay_finder::{RelayFinderTrait, RelayInfo};
use crate::stun::StunState;

/// How long the client waits for the relay's `TriangleTest1Response`. The relay sends it
/// `TRIANGLE_TEST_1_DELAY` (10 seconds) after test 2; a relay without the relay side never answers,
/// and the result stays `Untested`.
pub const IPV6_TRIANGLE_RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the client waits for test 3 after the relay's response. The relay sends its response
/// `TRIANGLE_TEST_1_DELAY` after test 2, so test 3 has normally arrived by then; this matches the
/// wait the IPv4 path allows after the response before falling back.
pub const IPV6_TRIANGLE_TEST3_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// How the client handles a `TriangleTest1Response`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ipv6TriangleResponse {
    /// An IPv6 test's response that needs nothing more: a stale tag, a test already decided, or a
    /// relay with no corner to test with (the result stays `Untested`).
    Ignore,
    /// The relay found a corner: wait for test 3 until the deadline, then call
    /// [`Engine::ipv6_triangle_deadline`].
    AwaitTest3,
}

/// How the client handles a `TriangleTest3`, by the address family it arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv6Test3 {
    /// Arrived over IPv4 (or the option is off): the IPv4 path handles it.
    Ipv4Path,
    /// Arrived over IPv6 for the test in flight: IPv6 is `Open`.
    Ipv6Accepted,
    /// Arrived over IPv6 with no test waiting for it: dropped.
    Ipv6Ignored,
}

/// Where an IPv6 triangle test run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ipv6TrianglePhase {
    /// `TriangleTest1` sent; no response yet. An old relay never answers, and the run stays here.
    AwaitingResponse,
    /// The relay found a corner; test 3 is due before the deadline.
    AwaitingTest3,
    /// Decided (a result recorded, or no corner to test with). Kept so the address isn't re-sent.
    Done,
}

/// One IPv6 triangle test run, for one IPv6 mapped address.
#[derive(Debug, Clone)]
pub(crate) struct Ipv6TriangleRun {
    pub(crate) tag: String,
    pub(crate) tested: SocketAddr,
    pub(crate) phase: Ipv6TrianglePhase,
}

/// Whether `relay` can run an IPv6 triangle test: it advertises a usable IPv6 endpoint, preferring
/// its signed on-chain record (#499 decision 1, #573).
pub fn relay_runs_ipv6_triangle(relay: &RelayInfo) -> bool {
    relay.usable_endpoint6().is_some()
}

impl Engine {
    /// Send the IPv6 triangle test if it is due: the option is on, the IPv6 STUN mapping is consistent,
    /// the address has no run yet and has not been decided, and the registration relay (or, for a
    /// client that never registered, the IPv4 triangle relay) advertises an IPv6 endpoint. Returns
    /// true when a test was sent. Safe to call on every STUN poll and relay change.
    pub fn maybe_start_ipv6_triangle(&self) -> bool {
        // A relay publishes its static IPv6 endpoint and never tests it.
        if !self.opts().ipv6_triangle_test || self.opts().am_relay {
            return false;
        }
        let Some(mapped) = self.ipv6_consistent_mapping() else {
            return false;
        };
        let result = self.ipv6_triangle_result();
        if result != Ipv6Triangle::Untested {
            self.log_ipv6_triangle_skip(mapped, &format!("already decided ({result:?})"));
            return false;
        }
        let Ok(mut run) = self.ipv6_triangle_run.lock() else {
            tracing::error!("[Engine] ipv6_triangle_run lock poisoned; IPv6 triangle not sent");
            return false;
        };
        if let Some(phase) = run.as_ref().filter(|r| r.tested == mapped).map(|r| r.phase) {
            drop(run);
            // Done with the result still Untested: the relay had no corner to test with.
            let reason = match phase {
                Ipv6TrianglePhase::Done => "the relay had no corner to test with".to_string(),
                other => format!("already running ({other:?})"),
            };
            self.log_ipv6_triangle_skip(mapped, &reason);
            return false;
        }
        let Some(relay) = self.ipv6_triangle_relay() else {
            drop(run);
            self.log_ipv6_triangle_skip(mapped, "no home relay that advertises an IPv6 endpoint");
            return false;
        };
        let Some(send) = self.send_via_bingle.lock().ok().and_then(|g| g.clone()) else {
            tracing::warn!("[Engine] IPv6 triangle: send_via_bingle not installed; not sent");
            return false;
        };
        // Reached over the node's relay family: IPv4 on a dual-stack host, IPv6 when registration
        // runs over IPv6 (issue #551). When this device is known to have no IPv4 route and no
        // NAT64, over IPv6 whatever the relay family says, as an IPv4 send can't leave (#659).
        let Some(relay_addr) = self.routable_relay_addr(&relay) else {
            drop(run);
            let reason = format!(
                "relay {} has no {:?} address to send it to",
                relay.id(),
                self.relay_family()
            );
            self.log_ipv6_triangle_skip(mapped, &reason);
            return false;
        };

        let tag = uuid::Uuid::new_v4();
        // Register the waiter and record the run before sending, and send without holding the
        // lock, so a fast response or test 3 finds them.
        self.register_pending(tag);
        *run = Some(Ipv6TriangleRun {
            tag: tag.to_string(),
            tested: mapped,
            phase: Ipv6TrianglePhase::AwaitingResponse,
        });
        drop(run);
        let msg = Message::Relay(RelayMessage::TriangleTest1(RelayTriangleTest1 {
            app: None,
            checking_endpoint: mapped.into(),
            do_not_use_endpoints: self.ipv6_triangle_exclusions(&relay),
            tag: Some(tag.to_string()),
        }));
        let json = crate::messages::marshal::to_json_value(&msg);
        let ok = send(
            &NetworkEndpoint::new_direct(relay_addr),
            &relay.id().to_string(),
            json,
        );
        tracing::info!(
            "[Engine] IPv6 triangle: TriangleTest1 for {} sent to relay {} (id={}, tag={}) ok={}",
            mapped,
            relay_addr,
            relay.id(),
            tag,
            ok
        );
        if ok {
            self.await_ipv6_triangle_response(tag);
        } else {
            // Like a relay that never answers: the run stays waiting and is not re-sent.
            self.remove_pending(&tag);
        }
        true
    }

    /// Wait on a thread for the response to the IPv6 test tagged `tag`, then apply it to the run;
    /// when the relay found a corner, wait out the test 3 deadline as well.
    fn await_ipv6_triangle_response(&self, tag: uuid::Uuid) {
        let pending = self.pending_responses_arc();
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(response) =
                Engine::wait_for_response_static(pending, &tag, IPV6_TRIANGLE_RESPONSE_TIMEOUT)
            else {
                tracing::info!(
                    "[Engine] IPv6 triangle: no TriangleTest1Response for tag {}; result stays Untested",
                    tag
                );
                return;
            };
            if response.get("type").and_then(|t| t.as_str()) != Some("TriangleTest1Response") {
                tracing::warn!(
                    "[Engine] IPv6 triangle: unexpected response for tag {}: {}; ignored",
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
                tracing::warn!("[Engine] IPv6 triangle: api dropped; response not applied");
                return;
            };
            let mut next = Ipv6TriangleResponse::Ignore;
            api.with_engine(&mut |e| next = e.on_ipv6_triangle_response(&tag, no_corner_node));
            drop(api);
            if next != Ipv6TriangleResponse::AwaitTest3 {
                return;
            }
            std::thread::sleep(IPV6_TRIANGLE_TEST3_GRACE);
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] IPv6 triangle: api dropped; deadline not applied");
                return;
            };
            api.with_engine(&mut |e| e.ipv6_triangle_deadline(&tag));
        });
    }

    /// Apply the relay's `TriangleTest1Response` to the IPv6 test tagged `tag`. Only the run in
    /// flight with that tag, still waiting for its response, is changed.
    pub fn on_ipv6_triangle_response(
        &self,
        tag: &str,
        no_corner_node: bool,
    ) -> Ipv6TriangleResponse {
        let Ok(mut guard) = self.ipv6_triangle_run.lock() else {
            tracing::error!("[Engine] ipv6_triangle_run lock poisoned; IPv6 response dropped");
            return Ipv6TriangleResponse::Ignore;
        };
        let Some(run) = guard.as_mut().filter(|r| r.tag == tag) else {
            tracing::info!(
                "[Engine] IPv6 triangle: response for a stale tag {}; ignored",
                tag
            );
            return Ipv6TriangleResponse::Ignore;
        };
        if run.phase != Ipv6TrianglePhase::AwaitingResponse {
            return Ipv6TriangleResponse::Ignore;
        }
        if no_corner_node {
            tracing::warn!(
                "[Engine] IPv6 triangle: relay has no IPv6 corner for {}; result stays Untested",
                run.tested
            );
            run.phase = Ipv6TrianglePhase::Done;
            return Ipv6TriangleResponse::Ignore;
        }
        run.phase = Ipv6TrianglePhase::AwaitingTest3;
        Ipv6TriangleResponse::AwaitTest3
    }

    /// The deadline for test 3 of the run tagged `tag` has passed. If that run is still waiting
    /// for test 3, the address could not be reached unsolicited: the result is `Failed`. A run
    /// that never had a response, or that is already decided or replaced, is left alone.
    pub fn ipv6_triangle_deadline(&self, tag: &str) {
        let failed = match self.ipv6_triangle_run.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(run) if run.tag == tag && run.phase == Ipv6TrianglePhase::AwaitingTest3 => {
                    run.phase = Ipv6TrianglePhase::Done;
                    Some(run.tested)
                }
                _ => None,
            },
            Err(_) => {
                tracing::error!("[Engine] ipv6_triangle_run lock poisoned; deadline dropped");
                None
            }
        };
        if let Some(tested) = failed {
            tracing::info!(
                "[Engine] IPv6 triangle: no TriangleTest3 for {} by the deadline; Failed",
                tested
            );
            self.set_ipv6_triangle_result(Ipv6Triangle::Failed);
        }
    }

    /// Handle a `TriangleTest3` that arrived from `from`, carrying `test_tag`. With the option on,
    /// one that arrived over IPv6 belongs to the IPv6 test: it passes the run in flight for the
    /// current address only when it carries that run's tag and comes from an address this node
    /// hasn't sent to, and is dropped otherwise (issue #694). Anything else goes to the IPv4 path,
    /// as before the option existed.
    ///
    /// The tag shows the test 3 was sent for this run, by the corner its relay chose: an untagged
    /// one, or one from an earlier run, proves nothing. A sender this node has sent to could reach
    /// it through the firewall's opening for that send, so its test 3 proves nothing either, as the
    /// relay's corner choice already assumes (#347, #499).
    pub fn on_ipv6_triangle_test3(
        &self,
        from: Option<SocketAddr>,
        test_tag: Option<&str>,
    ) -> Ipv6Test3 {
        if !self.opts().ipv6_triangle_test {
            return Ipv6Test3::Ipv4Path;
        }
        let Some(from) = from.filter(|a| a.is_ipv6()) else {
            return Ipv6Test3::Ipv4Path;
        };
        let seen: Vec<SocketAddr> = self
            .seen_ipv6_endpoints()
            .into_iter()
            .filter_map(|ep| SocketAddr::try_from(ep).ok())
            .collect();
        if crate::relay::corner_exclusion::is_excluded_corner(from, &seen) {
            tracing::info!(
                "[Engine] IPv6 triangle: TriangleTest3 from {} which this node has sent to; ignored",
                from
            );
            return Ipv6Test3::Ipv6Ignored;
        }
        let current = self.last_public_addr6();
        let passed = match self.ipv6_triangle_run.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(run)
                    if Some(run.tested) == current
                        && test_tag == Some(run.tag.as_str())
                        && matches!(
                            run.phase,
                            Ipv6TrianglePhase::AwaitingResponse | Ipv6TrianglePhase::AwaitingTest3
                        ) =>
                {
                    run.phase = Ipv6TrianglePhase::Done;
                    Some(run.tested)
                }
                _ => None,
            },
            Err(_) => {
                tracing::error!("[Engine] ipv6_triangle_run lock poisoned; IPv6 test 3 dropped");
                None
            }
        };
        let Some(tested) = passed else {
            tracing::info!(
                "[Engine] IPv6 triangle: TriangleTest3 from {} (tag {:?}) matches no IPv6 test waiting; ignored",
                from,
                test_tag
            );
            return Ipv6Test3::Ipv6Ignored;
        };
        tracing::info!(
            "[Engine] IPv6 triangle: TriangleTest3 from {} reached {}; Succeeded",
            from,
            tested
        );
        self.set_ipv6_triangle_result(Ipv6Triangle::Succeeded);
        Ipv6Test3::Ipv6Accepted
    }

    /// The IPv6 triangle test outcome for the current IPv6 address (`Untested` until a test is
    /// decided, and again after the address changes).
    pub fn ipv6_triangle_result(&self) -> Ipv6Triangle {
        match self.ipv6_triangle.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] ipv6_triangle lock poisoned");
                Ipv6Triangle::Untested
            }
        }
    }

    /// The IPv6 address this node is reachable at unsolicited: its current IPv6 mapped address when
    /// the triangle test passed for it (IPv6 `Open`), else `None`. This is the address to publish
    /// as `endpoint6`; it becomes `None` when the test fails or the mapping changes.
    pub fn ipv6_open_endpoint(&self) -> Option<SocketAddr> {
        if self.nat_type_v6() == NatTypeV6::Open {
            self.last_public_addr6()
        } else {
            None
        }
    }

    /// Test helper: mark `addr` as an endpoint this node has sent to.
    pub fn test_mark_endpoint_seen(&self, addr: SocketAddr) {
        self.record_seen_endpoint(addr.into());
    }

    /// The IPv6 mapped address when the IPv6 STUN result is one server, or several in agreement,
    /// whether the address is the host's own or a translated one (#643).
    fn ipv6_consistent_mapping(&self) -> Option<SocketAddr> {
        let (state, ep) = match self.stun_v6.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] stun_v6 lock poisoned");
                return None;
            }
        };
        if !matches!(state, StunState::Single | StunState::Consistent) {
            return None;
        }
        ep
    }

    /// The relay to send the IPv6 test to: the registration relay, else the relay the IPv4 triangle
    /// test went to, and only if it advertises an IPv6 endpoint.
    ///
    /// The remembered relay is a copy taken at registration. A relay first cached from another
    /// relay's status has no IPv6 endpoint there (#723), so the copy can lack one the relay
    /// finder's cache has since learned: that is used instead (issue #721).
    fn ipv6_triangle_relay(&self) -> Option<RelayInfo> {
        let registered = self
            .last_registered_relay
            .lock()
            .ok()
            .and_then(|g| g.clone());
        let relay = match registered {
            Some(r) => Some(r),
            None => self.triangle_relay.lock().ok().and_then(|g| g.clone()),
        }?;
        if relay_runs_ipv6_triangle(&relay) {
            return Some(relay);
        }
        let finder = self.relay_finder.lock().ok().and_then(|g| g.clone())?;
        finder
            .list_root_relays(relay.id(), true)
            .into_iter()
            .find(|cached| cached.id() == relay.id() && relay_runs_ipv6_triangle(cached))
    }

    /// Log once per IPv6 mapped address why its triangle test wasn't sent, so a device log can
    /// tell "not run" from "ran and failed" (issue #721). The test is considered on every STUN
    /// poll, so logging each skip would flood the log.
    fn log_ipv6_triangle_skip(&self, mapped: SocketAddr, reason: &str) {
        let Ok(mut logged) = self.ipv6_triangle_skip_logged.lock() else {
            return;
        };
        if logged
            .as_ref()
            .is_some_and(|(addr, why)| *addr == mapped && why == reason)
        {
            return;
        }
        tracing::info!(
            "[Engine] IPv6 triangle for {}: not sent: {}",
            mapped,
            reason
        );
        *logged = Some((mapped, reason.to_string()));
    }

    /// The IPv6 endpoints this node has sent to, for the corner exclusion.
    fn seen_ipv6_endpoints(&self) -> Vec<InetSocketAddress> {
        self.current_seen_endpoints()
            .into_iter()
            .filter(|ep| {
                SocketAddr::try_from(ep.clone()).is_ok_and(|a| a.ip().to_canonical().is_ipv6())
            })
            .collect()
    }

    /// The IPv6 test's `doNotUseEndpoints` for a test sent to `relay`: the IPv6 endpoints this
    /// node has sent to, plus `relay`'s own IPv6 endpoint when this node may register with it over
    /// IPv6 during the test (issue #694).
    ///
    /// A test 1 sent over IPv4 lets the relay be its own corner (#642), from its IPv6 address. With
    /// `best_ip_family` on, or relays reached over IPv6, this node is likely to send to that address
    /// before the corner's test 3 arrives, which lets test 3 through any firewall; the client then
    /// ignores it as from an address it has sent to, so the test would always fail. Excluding the
    /// relay's IPv6 address up front makes the relay pick another corner, or answer that it has
    /// none.
    fn ipv6_triangle_exclusions(&self, relay: &RelayInfo) -> Vec<InetSocketAddress> {
        let mut exclusions = self.seen_ipv6_endpoints();
        let may_register_over_ipv6 =
            self.best_ip_family_on() || self.relay_family() == crate::stun::AddrFamily::V6;
        if may_register_over_ipv6 && let Some(endpoint6) = relay.usable_endpoint6() {
            let endpoint6: InetSocketAddress = endpoint6.into();
            if !exclusions.contains(&endpoint6) {
                exclusions.push(endpoint6);
            }
        }
        exclusions
    }
}
