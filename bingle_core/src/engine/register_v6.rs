//! Registering over IPv6 when IPv4 never settles (issue #551, slice 2).
//!
//! Registration normally runs on IPv4: an IPv4 STUN answer leads to the triangle test, then to
//! a direct or relayed registration. On an IPv6-only network without NAT64, no IPv4 server ever
//! answers. The STUN finder's IPv4 state stays `None` from the start, so it never reports a change
//! and nothing drives registration, although IPv6 works.
//!
//! When IPv6 STUN has an answer (`Single` or `Consistent`), the engine schedules a check
//! `IPV4_SETTLE_GRACE` later. If by then IPv4 is still `None` or `Blocked` and the engine is not
//! registered, it switches its relay family to IPv6 and registers through a relay that advertises
//! an IPv6 endpoint: Listen, then the DDB relay registration, both to the relay's IPv6 endpoint
//! (slice 1 routes every relay send by family). It reports `listening=true` with IPv4
//! `NoConnection`. The IPv6 triangle test then runs against that relay, as after any relay
//! registration, and publishes `endpoint6` when it passes (behind `ipv6_triangle_test`).
//!
//! One check runs at a time, and it retries every grace period until it registers, IPv4 settles
//! or IPv6 is lost: repeated IPv6 polls never start a second one.
//!
//! When IPv4 answers later, `Engine::return_relays_to_ipv4` puts the relay family back to IPv4
//! before the IPv4 path registers as usual.
//!
//! Slice 3 covers a dual-stack client that loses one family:
//! - **IPv4 lost while IPv6 answers** (`on_stun_none`): instead of resetting, the client moves its
//!   registration to IPv6, with the same home relay at its IPv6 endpoint when it has one, or
//!   another relay that does. The app is never told it stopped listening. If no relay accepts,
//!   the engine resets as before, and the scheduled check above keeps trying.
//! - **IPv6 lost while registered over IPv6** (`on_ipv6_lost`, issue #689): with `best_ip_family`
//!   on, a client can be registered over IPv6 while IPv4 works, because IPv6 ranks better. When
//!   IPv4 is still consistent with a known NAT type (natively or through NAT64), the client moves
//!   its registration to IPv4, as a re-rank would, and the app is never told it stopped
//!   listening. With no usable IPv4 either, nothing reaches the node, so the engine resets and
//!   tells the app it isn't listening; it also resets the STUN finder, so whichever family
//!   answers next is reported at once and registers again, instead of waiting for a re-poll.
//! - **IPv4 returning** is `return_relays_to_ipv4`, as above: the IPv4 path re-runs the triangle
//!   test and registers over IPv4.
//!
//! IPv4 loss is also seen two ways the finder's own polling misses (issue #624):
//! - **With a network change**: the finder restarts with the new network's servers but keeps the
//!   states it reported for one confirmation round (`StunEndpointFinder::restart`), so an IPv4
//!   family the new network doesn't answer is reported as None and `on_stun_none` runs.
//! - **From relay sends**: when a home relay fails because IPv4 peers can't be reached at all
//!   (the UDP mux notes a "network unreachable" send with no NAT64 to fall back on), while IPv6
//!   answers, `switch_home_relay` moves the registration to IPv6 instead of searching IPv4 relays.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::best_family::ipv4_rank;
use super::{Engine, EngineState, NatType};
use crate::api::bingle_api::IpFamily;
use crate::stun::{AddrFamily, StunState};

/// How long IPv4 STUN has to answer after IPv6 has, before the engine registers over IPv6. It
/// matches the STUN finder's no-response timeout: an IPv4 server that hasn't answered by then is
/// treated as unreachable everywhere else too.
pub const IPV4_SETTLE_GRACE: Duration = Duration::from_secs(30);

/// How often the wait for IPv4 checks whether a send has shown IPv4 can't be reached (#659).
const IPV4_UNREACHABLE_POLL: Duration = Duration::from_millis(250);

/// What to do when IPv4 STUN stops answering (`on_stun_none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4LossAction {
    /// Already registered over IPv6, where IPv4 silence is expected: nothing to do.
    Stay,
    /// IPv6 answers: move the registration to IPv6 instead of resetting.
    MoveToIpv6,
    /// Reset to StunIdentify, as before #551.
    Reset,
}

/// What to do when IPv6 STUN stops answering (`on_ipv6_lost`, issue #689).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv6LossAction {
    /// Not registered over IPv6, or IPv6 answers: nothing to do.
    Stay,
    /// IPv4 can carry the registration: move it to IPv4 instead of resetting.
    MoveToIpv4,
    /// No usable IPv4 either: reset to StunIdentify, and reset the STUN finder.
    Reset,
}

/// What a check for registering over IPv6 did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv6Registration {
    /// Not wanted: IPv4 settled, IPv6 has no answer, the node is a relay, or it is registered.
    NotWanted,
    /// Registered through a relay over IPv6.
    Registered,
    /// Wanted, but no relay with an IPv6 endpoint accepted the registration; tried again later.
    Failed,
}

impl Engine {
    /// Record the IPv4 STUN state, which decides whether registering over IPv6 is wanted.
    pub(crate) fn note_stun_v4_state(&self, state: StunState) {
        // Each IPv4 report ends a wait to confirm a new public IP (issue #721).
        self.ipv4_report_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.stun_v4_state.lock() {
            Ok(mut g) => *g = state,
            Err(_) => tracing::error!("[Engine] stun_v4_state lock poisoned; IPv4 state not noted"),
        }
    }

    /// The latest IPv4 STUN state (`None` until an IPv4 server answers).
    pub fn stun_v4_state(&self) -> StunState {
        match self.stun_v4_state.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] stun_v4_state lock poisoned");
                StunState::None
            }
        }
    }

    /// Whether the engine should register over IPv6 now: a client that isn't registered, whose
    /// IPv4 STUN is `None` or `Blocked` while IPv6 STUN has an answer, and that doesn't already
    /// reach relays over IPv6.
    pub fn ipv6_registration_wanted(&self) -> bool {
        if !self.can_register_over_ipv6() {
            return false;
        }
        if self.relay_family() == AddrFamily::V6 || self.state() == EngineState::Registered {
            return false;
        }
        matches!(self.stun_v4_state(), StunState::None | StunState::Blocked) && self.ipv6_answers()
    }

    /// A client without a static IPv4 address: relays and static nodes register on IPv4 only.
    fn can_register_over_ipv6(&self) -> bool {
        !self.opts().am_relay && self.opts().static_ip.is_none()
    }

    /// Whether IPv6 STUN has an answer (`Single` or `Consistent`).
    pub(crate) fn ipv6_answers(&self) -> bool {
        match self.stun_v6.lock() {
            Ok(g) => matches!(g.0, StunState::Single | StunState::Consistent),
            Err(_) => {
                tracing::error!("[Engine] stun_v6 lock poisoned");
                false
            }
        }
    }

    /// What `on_stun_none` should do. A scheduled IPv6 registration check already running means
    /// a plain reset: that check registers over IPv6 once the engine isn't registered.
    pub fn ipv4_loss_action(&self) -> Ipv4LossAction {
        if self.relay_family() == AddrFamily::V6 {
            return Ipv4LossAction::Stay;
        }
        if self.can_register_over_ipv6()
            && self.ipv6_answers()
            && !self.ipv6_register_pending.load(Ordering::SeqCst)
        {
            return Ipv4LossAction::MoveToIpv6;
        }
        Ipv4LossAction::Reset
    }

    /// IPv4 STUN stopped answering while registered over IPv6 (`Ipv4LossAction::Stay`): the
    /// registration stays, but IPv4 now has no connection. Set the IPv4 type to `NoConnection`,
    /// as a move to IPv6 does, and report it to the app while listening, as an IPv6
    /// reclassification is reported (issue #673). Only a change is reported, so repeated silent
    /// rounds send one event. An IPv4 answer later re-identifies the type as usual.
    pub(crate) fn report_ipv4_lost_while_on_ipv6(&self) {
        let old = self.nat_type();
        if old == NatType::NoConnection {
            return;
        }
        tracing::info!(
            "[Engine] IPv4 lost while registered over IPv6; nat_type {:?} -> NoConnection",
            old
        );
        self.set_nat_type(NatType::NoConnection);
        if self.listening.load(Ordering::SeqCst) {
            self.notify_listening(true);
        }
    }

    /// Whether IPv4 is lost although the STUN finder hasn't said so: sends to IPv4 peers fail for
    /// lack of any route (as the UDP mux notes them) while IPv6 STUN answers, on a client
    /// registered over IPv4 that can move to IPv6 (issue #624).
    pub fn ipv4_unreachable_while_ipv6_answers(&self) -> bool {
        self.relay_family() == AddrFamily::V4
            && self.can_register_over_ipv6()
            && self.nat64.ipv4_unreachable()
            && self.ipv6_answers()
    }

    /// Move the registration to IPv6 on this thread, unless a move or a scheduled IPv6
    /// registration check is already running, which registers over IPv6 itself. Returns whether
    /// this call registered.
    pub(crate) fn move_registration_to_ipv6_unless_pending(&self) -> bool {
        if self.ipv6_register_pending.swap(true, Ordering::SeqCst) {
            tracing::info!("[Engine] an IPv6 registration is already under way");
            return false;
        }
        self.move_registration_to_ipv6()
    }

    /// Run `move_registration_to_ipv6` on a worker thread, off the STUN callback path: it waits
    /// for relay responses. Marked pending so a scheduled check doesn't run alongside it.
    pub(crate) fn spawn_move_registration_to_ipv6(&self) {
        self.ipv6_register_pending.store(true, Ordering::SeqCst);
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] api dropped; not moving registration to IPv6");
                return;
            };
            api.with_engine(&mut |e| {
                e.move_registration_to_ipv6();
            });
        });
    }

    /// IPv4 stopped answering while IPv6 answers: register over IPv6 without telling the app it
    /// stopped listening. The IPv4 state is cleared as a reset would, so an IPv4 answer later
    /// re-identifies as usual. Tries the home relay at its IPv6 endpoint first, then any relay
    /// with one. If none accepts, the engine and the STUN finder reset, and a scheduled check or
    /// the next STUN answers retry. Returns whether it registered. Runs off the STUN callback
    /// path.
    pub fn move_registration_to_ipv6(&self) -> bool {
        tracing::info!(
            "[Engine] no IPv4 STUN answers but IPv6 answers; moving registration to IPv6"
        );
        let home = self
            .last_registered_relay
            .lock()
            .ok()
            .and_then(|g| g.clone());
        self.stop_relay_keep_alive();
        self.registered.store(false, Ordering::SeqCst);
        self.endpoint_ready.store(false, Ordering::SeqCst);
        self.nat_restricted.store(false, Ordering::SeqCst);
        self.set_state_field(EngineState::StunIdentify);
        self.set_relay_family(AddrFamily::V6);
        self.set_nat_type(NatType::NoConnection);
        self.ensure_relay_finder();

        let home_v6 = home.filter(|r| r.usable_endpoint6().is_some());
        let registered = match home_v6 {
            Some(relay) => {
                let id = relay.id().to_string();
                self.register_with_relay(Some(relay)) || {
                    tracing::warn!(
                        "[Engine] home relay {} didn't accept over IPv6; trying another",
                        id
                    );
                    self.register_with_relay(None)
                }
            }
            None => self.register_with_relay(None),
        };
        self.ipv6_register_pending.store(false, Ordering::SeqCst);
        if registered {
            tracing::info!("[Engine] registration moved to IPv6");
            return true;
        }
        tracing::warn!("[Engine] no relay accepted the registration over IPv6; resetting");
        self.reset_to_stun_identify();
        // The finder may still hold settled states from before the outage (it gives up on its
        // servers only after its silence timeout). Reset it too, so the next answers, even ones
        // matching those states, reach the engine and start registration again (issue #657).
        // This runs off the STUN callback path, so the finder isn't locked here.
        self.reset_stun_finder();
        self.maybe_schedule_ipv6_registration();
        false
    }

    /// What `on_ipv6_lost` should do (issue #689).
    pub fn ipv6_loss_action(&self) -> Ipv6LossAction {
        if self.relay_family() != AddrFamily::V6 || self.ipv6_answers() {
            return Ipv6LossAction::Stay;
        }
        if self.ipv4_can_carry_registration() {
            return Ipv6LossAction::MoveToIpv4;
        }
        Ipv6LossAction::Reset
    }

    /// Whether IPv4 can carry the relay registration now: IPv4 STUN is consistent (or
    /// inconsistent, a symmetric NAT) and its NAT type is known, whether IPv4 goes out natively
    /// or through NAT64, including the device's own translator. A node pinned to IPv6 never
    /// moves. Registered over IPv6 because IPv4 never answered or was lost (#551, #624), the IPv4
    /// type is `NoConnection`, so this is false until IPv4 is identified again.
    pub fn ipv4_can_carry_registration(&self) -> bool {
        self.opts().ip_family != IpFamily::V6
            && matches!(
                self.stun_v4_state(),
                StunState::Consistent | StunState::Inconsistent
            )
            && ipv4_rank(self.nat_type(), self.nat64().ipv4_through_nat64()).is_some()
    }

    /// IPv6 STUN stopped answering while registered over IPv6. When IPv4 can carry the
    /// registration (with `best_ip_family` on, IPv6 may only have ranked better), move it to
    /// IPv4 without telling the app it stopped listening. Otherwise nothing reaches the node:
    /// reset, tell the app it isn't listening, and reset the STUN finder so the next answer in
    /// either family is reported as a change and registers again within one search round (issue
    /// #689). Runs on the STUN callback path, so the move and the finder reset run on their own
    /// thread.
    pub(crate) fn on_ipv6_lost(&self) {
        match self.ipv6_loss_action() {
            Ipv6LossAction::Stay => {}
            Ipv6LossAction::MoveToIpv4 => {
                tracing::warn!(
                    "[Engine] IPv6 STUN stopped answering while registered over IPv6; IPv4 {:?} answers, moving the registration to IPv4",
                    self.nat_type()
                );
                self.spawn_off_lost_ipv6(|e| {
                    e.move_registration_off_lost_ipv6();
                });
            }
            Ipv6LossAction::Reset => {
                tracing::warn!(
                    "[Engine] IPv6 STUN stopped answering while registered over IPv6, with no usable IPv4; resetting"
                );
                self.reset_to_stun_identify();
                self.spawn_off_lost_ipv6(|e| e.reset_stun_finder());
            }
        }
    }

    /// Run `work` on the engine from a worker thread, off the STUN callback path, where the
    /// finder is locked and relay responses can't be waited for.
    fn spawn_off_lost_ipv6(&self, work: fn(&Engine)) {
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            let Some(api) = api_weak.upgrade() else {
                tracing::warn!("[Engine] api dropped; not handling the loss of IPv6");
                return;
            };
            api.with_engine(&mut |e| work(e));
        });
    }

    /// IPv6 stopped answering while registered over it and IPv4 can carry the registration: move
    /// it to IPv4, the home relay at its IPv4 endpoint first, without telling the app it stopped
    /// listening (issue #689). Checked again first, as the families may have changed since IPv6
    /// was lost: IPv6 answering again leaves the registration as it is, and IPv4 gone too resets.
    /// If no relay accepts over IPv4, the engine and the STUN finder reset, so the next answers
    /// register again. Returns whether it registered over IPv4. Runs off the STUN callback path.
    pub fn move_registration_off_lost_ipv6(&self) -> bool {
        match self.ipv6_loss_action() {
            Ipv6LossAction::Stay => {
                tracing::info!("[Engine] IPv6 answers again; registration stays on IPv6");
                return false;
            }
            Ipv6LossAction::Reset => {
                tracing::warn!("[Engine] IPv4 is no longer usable either; resetting");
            }
            Ipv6LossAction::MoveToIpv4 => {
                if self.move_registration_to_family(AddrFamily::V4) {
                    return true;
                }
                tracing::warn!(
                    "[Engine] no relay accepted the registration over IPv4 after IPv6 was lost; resetting"
                );
            }
        }
        self.reset_to_stun_identify();
        self.reset_stun_finder();
        false
    }

    /// Schedule a check for registering over IPv6, [`IPV4_SETTLE_GRACE`] from now, unless one is
    /// already scheduled or it isn't wanted. Safe to call on every IPv6 STUN change.
    pub(crate) fn maybe_schedule_ipv6_registration(&self) {
        if !self.ipv6_registration_wanted() {
            return;
        }
        if self.ipv6_register_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let grace = self.ipv4_settle_grace();
        tracing::info!(
            "[Engine] IPv6 answers but IPv4 doesn't; registering over IPv6 in {:?} unless IPv4 settles",
            grace
        );
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            loop {
                // Wait for IPv4 to settle, but no longer once a send (#659) or the STUN name
                // lookup (#674) has shown there is no IPv4 route and no NAT64: IPv4 can't come, so
                // waiting only delays registration.
                let deadline = std::time::Instant::now() + grace;
                while std::time::Instant::now() < deadline {
                    let Some(api) = api_weak.upgrade() else {
                        return;
                    };
                    let mut unreachable = false;
                    api.with_engine(&mut |e| unreachable = e.nat64().ipv4_unreachable());
                    drop(api);
                    if unreachable {
                        tracing::info!(
                            "[Engine] no IPv4 route and no NAT64; registering over IPv6 without waiting"
                        );
                        break;
                    }
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    std::thread::sleep(left.min(IPV4_UNREACHABLE_POLL));
                }
                let Some(api) = api_weak.upgrade() else {
                    return;
                };
                let mut outcome = Ipv6Registration::NotWanted;
                api.with_engine(&mut |e| outcome = e.try_register_over_ipv6());
                if outcome != Ipv6Registration::Failed {
                    api.with_engine(&mut |e| {
                        e.ipv6_register_pending.store(false, Ordering::SeqCst)
                    });
                    return;
                }
            }
        });
    }

    /// Register through a relay over IPv6 if it is still wanted. On failure the relay family goes
    /// back to IPv4, so an IPv4 answer that arrives meanwhile registers as usual.
    pub fn try_register_over_ipv6(&self) -> Ipv6Registration {
        if !self.ipv6_registration_wanted() {
            tracing::info!("[Engine] registering over IPv6 no longer wanted");
            return Ipv6Registration::NotWanted;
        }
        tracing::info!("[Engine] IPv4 STUN never settled; registering through a relay over IPv6");
        self.set_relay_family(AddrFamily::V6);
        self.set_nat_type(NatType::NoConnection);
        self.ensure_relay_finder();
        if self.register_with_relay(None) {
            tracing::info!("[Engine] registered over IPv6");
            Ipv6Registration::Registered
        } else {
            tracing::warn!(
                "[Engine] no relay with an IPv6 endpoint accepted the registration; retrying in {:?}",
                self.ipv4_settle_grace()
            );
            self.set_relay_family(AddrFamily::V4);
            Ipv6Registration::Failed
        }
    }

    /// IPv4 STUN answered while relays are reached over IPv6: put the relay family back to IPv4
    /// and drop the IPv6 registration, so the IPv4 path registers again. A no-op over IPv4.
    /// Returns whether the relays moved back.
    ///
    /// The raw state is left at `TrianglePing` from the first IPv4 registration, and the IPv4 path
    /// takes that as a triangle test still running and doesn't re-drive it, so nothing registered
    /// until the app next came to the foreground (issue #707). It goes back to `StunIdentify`, so
    /// the triangle test runs again when there is no remembered relay to re-register with.
    pub(crate) fn return_relays_to_ipv4(&self, reason: &str) -> bool {
        if self.relay_family() != AddrFamily::V6 {
            return false;
        }
        tracing::info!(
            "[Engine] {}; reaching relays over IPv4 again and re-registering",
            reason
        );
        self.stop_relay_keep_alive();
        self.registered.store(false, Ordering::SeqCst);
        self.set_relay_family(AddrFamily::V4);
        if self.state_field() == EngineState::TrianglePing {
            self.set_state_field(EngineState::StunIdentify);
        }
        true
    }

    /// Build and keep a relay finder when there is none. The IPv4 path builds one in
    /// `stun_consistent_process`, which never runs when IPv4 never answers; the relay refresh and
    /// re-registration paths need one kept. Without an app id there is nothing to discover with,
    /// and `register_with_relay` reports that.
    fn ensure_relay_finder(&self) {
        let Ok(mut finder) = self.relay_finder.lock() else {
            tracing::error!("[Engine] relay_finder lock poisoned; no relay finder built");
            return;
        };
        if finder.is_some() {
            return;
        }
        let Some(app_id) = self.opts().app_id.or_else(|| {
            std::env::var("BINGLE_APP_ID")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
        }) else {
            return;
        };
        let Some(api) = self.bingle_api.upgrade() else {
            tracing::error!("[Engine] bingle_api upgrade failed; no relay finder built");
            return;
        };
        let discover = crate::relay::discovery::indexer_discover_closure(
            app_id,
            self.opts().algo_provider_config.clone(),
            api.get_accounts_cache(),
        );
        *finder = Some(std::sync::Arc::new(
            crate::relay::relay_finder::RelayFinder::new(self.bingle_api.clone(), discover),
        ));
    }

    /// How long IPv4 has to answer after IPv6 before the engine registers over IPv6.
    pub(crate) fn ipv4_settle_grace(&self) -> Duration {
        match self.ipv4_settle_grace.lock() {
            Ok(g) => *g,
            Err(_) => {
                tracing::error!("[Engine] ipv4_settle_grace lock poisoned");
                IPV4_SETTLE_GRACE
            }
        }
    }

    /// Test helper: shorten the wait for IPv4 before registering over IPv6.
    pub fn test_set_ipv4_settle_grace(&self, grace: Duration) {
        if let Ok(mut g) = self.ipv4_settle_grace.lock() {
            *g = grace;
        }
    }

    /// Test helper: record an IPv4 STUN state as the finder's state-change handler would.
    pub fn test_note_stun_v4_state(&self, state: StunState) {
        self.note_stun_v4_state(state);
    }
}
