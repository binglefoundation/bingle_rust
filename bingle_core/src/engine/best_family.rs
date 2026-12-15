//! Registering with the relay over the IP family with the best connectivity (issue #601).
//!
//! With `StartOptions::best_ip_family` on, a client ranks each family by its connectivity and
//! registers with its relay over the best one, moving the registration when the ranking changes.
//! The `ip_family` setting pins the family. Off (the default), a client registers over IPv4
//! unless IPv4 never answers (#551).

use super::{Engine, EngineState, NatType, NatTypeV6};
use crate::api::bingle_api::IpFamily;
use crate::relay::relay_finder::RelayInfo;
use crate::stun::AddrFamily;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long a classification change must last before the registration moves, so a flapping
/// network doesn't move it back and forth.
pub const RERANK_DEBOUNCE: Duration = Duration::from_secs(10);

/// The rank of IPv4 for a relay registration, best first; `None` when it can't carry one.
/// Reachable unsolicited is best; a cone NAT next; a symmetric NAT, or IPv4 reached through NAT64,
/// last.
pub fn ipv4_rank(nat_type: NatType, via_nat64: bool) -> Option<u8> {
    match nat_type {
        NatType::Unknown | NatType::NoConnection => None,
        _ if via_nat64 => Some(4),
        NatType::FullCone => Some(1),
        NatType::Restricted => Some(3),
        NatType::Symmetric => Some(4),
    }
}

/// The rank of IPv6 for a relay registration, best first; `None` when it can't carry one.
/// Reachable unsolicited is best; native IPv6 behind a firewall next.
pub fn ipv6_rank(nat_type_v6: NatTypeV6) -> Option<u8> {
    match nat_type_v6 {
        NatTypeV6::Open => Some(1),
        NatTypeV6::OpenFirewalled => Some(2),
        NatTypeV6::Unknown | NatTypeV6::None | NatTypeV6::NoConnection => None,
    }
}

/// The family to register with the relay over: the one `pin` names, or with `Auto` the
/// better-ranked one, IPv6 on a tie (no address translation, so no port remap to lose; a
/// firewall on it still forgets idle flows, so its keep-alive is as short as a NAT's, see
/// `RELAY_KEEP_ALIVE_STATEFUL_INTERVAL`). `None` when neither family can carry a registration.
pub fn best_family(
    pin: IpFamily,
    nat_type: NatType,
    via_nat64: bool,
    nat_type_v6: NatTypeV6,
) -> Option<AddrFamily> {
    match pin {
        IpFamily::V4 => return Some(AddrFamily::V4),
        IpFamily::V6 => return Some(AddrFamily::V6),
        IpFamily::Auto => {}
    }
    match (ipv4_rank(nat_type, via_nat64), ipv6_rank(nat_type_v6)) {
        (Some(v4), Some(v6)) if v4 < v6 => Some(AddrFamily::V4),
        (_, Some(_)) => Some(AddrFamily::V6),
        (Some(_), None) => Some(AddrFamily::V4),
        (None, None) => None,
    }
}

/// The engine's re-ranking state.
pub(crate) struct BestFamilyState {
    // A re-rank is scheduled and hasn't run yet.
    pending: AtomicBool,
    debounce: Mutex<Duration>,
}

impl Default for BestFamilyState {
    fn default() -> Self {
        BestFamilyState {
            pending: AtomicBool::new(false),
            debounce: Mutex::new(RERANK_DEBOUNCE),
        }
    }
}

impl Engine {
    /// Whether this node ranks families for its relay registration: a client (not a relay or a
    /// node with a static address) with `best_ip_family` on.
    pub fn best_ip_family_on(&self) -> bool {
        let opts = self.opts();
        opts.best_ip_family && !opts.am_relay && opts.static_ip.is_none()
    }

    /// The family this node should register with its relay over now, from its classifications.
    pub fn best_relay_family(&self) -> Option<AddrFamily> {
        best_family(
            self.opts().ip_family,
            self.nat_type(),
            self.nat64().ipv4_through_nat64(),
            self.nat_type_v6(),
        )
    }

    /// Before a registration, switch the relay family to the best one when ranking is on.
    /// Returns the family it replaced, if it changed.
    pub(crate) fn choose_relay_family(&self) -> Option<AddrFamily> {
        if !self.best_ip_family_on() {
            return None;
        }
        let current = self.relay_family();
        let best = self.best_relay_family()?;
        if best == current {
            return None;
        }
        tracing::info!(
            "[Engine] best IP family for the relay registration is {:?} (IPv4 {:?}, IPv6 {:?})",
            best,
            self.nat_type(),
            self.nat_type_v6()
        );
        self.set_relay_family(best);
        Some(current)
    }

    /// Register with a relay (as [`Engine::register_with_relay_in_family`]) over the best family
    /// when ranking is on. If the best family fails, for example because no relay has an address
    /// in it, try the family it replaced.
    pub(crate) fn register_with_relay(&self, relay_info_override: Option<RelayInfo>) -> bool {
        let replaced = self.choose_relay_family();
        if self.register_with_relay_in_family(relay_info_override.clone()) {
            return true;
        }
        let Some(previous) = replaced else {
            return false;
        };
        tracing::warn!(
            "[Engine] no relay accepted the registration over {:?}; trying {:?}",
            self.relay_family(),
            previous
        );
        self.set_relay_family(previous);
        self.register_with_relay_in_family(relay_info_override)
    }

    /// After a change in either family's classification, check the ranking again once it has
    /// lasted [`RERANK_DEBOUNCE`], and move the registration if the best family changed. Called on
    /// an IPv6 reclassification, an IPv4 NAT type change, and every exchange with the home relay
    /// (which notices IPv4 starting or stopping going through NAT64). Cheap when nothing changed:
    /// it schedules only when the best family differs from the one in use. Safe from the STUN
    /// callback path: the check runs on its own thread.
    pub(crate) fn maybe_schedule_rerank(&self) {
        if !self.best_ip_family_on() || self.state() != EngineState::Registered {
            return;
        }
        if self.best_relay_family() == Some(self.relay_family()) {
            return;
        }
        if self.best_family_state.pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let debounce = self
            .best_family_state
            .debounce
            .lock()
            .map(|g| *g)
            .unwrap_or(RERANK_DEBOUNCE);
        let api_weak = self.bingle_api.clone();
        let span = self.span();
        std::thread::spawn(move || {
            let _guard = span.enter();
            std::thread::sleep(debounce);
            let Some(api) = api_weak.upgrade() else {
                return;
            };
            api.with_engine(&mut |e| e.rerank_now());
        });
    }

    /// Move the registration to the best family if it isn't there already.
    pub(crate) fn rerank_now(&self) {
        self.best_family_state
            .pending
            .store(false, Ordering::SeqCst);
        if !self.best_ip_family_on() || self.state() != EngineState::Registered {
            return;
        }
        let current = self.relay_family();
        match self.best_relay_family() {
            Some(best) if best != current => {
                tracing::info!(
                    "[Engine] best IP family changed from {:?} to {:?}; moving the registration",
                    current,
                    best
                );
                self.move_registration_to(best, current);
            }
            _ => {}
        }
    }

    /// Re-register with the home relay (or another) over `family`, without telling the app it
    /// stopped listening. If no relay accepts, register over `previous` again; if that fails too,
    /// reset.
    fn move_registration_to(&self, family: AddrFamily, previous: AddrFamily) {
        if self.move_registration_to_family(family) {
            return;
        }
        tracing::warn!(
            "[Engine] no relay accepted the registration over {:?}; staying on {:?}",
            family,
            previous
        );
        self.set_relay_family(previous);
        // A failed registration doesn't change the home relay.
        let home = self.home_relay();
        if !self.register_with_relay_in_family(home) && !self.register_with_relay_in_family(None) {
            self.reset_to_stun_identify();
        }
    }

    /// Re-register over `family`, with the home relay at its endpoint in that family when it has
    /// one, or another relay that does, without telling the app it stopped listening. Returns
    /// whether a relay accepted; if none did, the relay family is left at `family` and the node
    /// isn't registered.
    pub(crate) fn move_registration_to_family(&self, family: AddrFamily) -> bool {
        let home = self.home_relay();
        self.stop_relay_keep_alive();
        self.clear_registration_flags();
        self.set_relay_family(family);
        let home_in_family = home.filter(|r| r.address_for(family).is_some());
        let moved = match home_in_family {
            Some(relay) => {
                self.register_with_relay_in_family(Some(relay))
                    || self.register_with_relay_in_family(None)
            }
            None => self.register_with_relay_in_family(None),
        };
        if moved {
            tracing::info!("[Engine] registration moved to {:?}", family);
        }
        moved
    }

    /// The relay this node last registered with, if any.
    fn home_relay(&self) -> Option<RelayInfo> {
        self.last_registered_relay
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Drop the registration flags before re-registering, as a move between families does: the
    /// app isn't told, as the node keeps listening through the move.
    fn clear_registration_flags(&self) {
        self.registered.store(false, Ordering::SeqCst);
        self.endpoint_ready.store(false, Ordering::SeqCst);
        self.nat_restricted.store(false, Ordering::SeqCst);
        self.set_state_field(EngineState::StunIdentify);
    }

    /// Test hook: the re-rank debounce.
    pub fn test_set_rerank_debounce(&self, debounce: Duration) {
        if let Ok(mut g) = self.best_family_state.debounce.lock() {
            *g = debounce;
        }
    }
}
