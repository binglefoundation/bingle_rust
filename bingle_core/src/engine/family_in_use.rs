//! Which IP families the node can be reached over now, reported with the listening state
//! (issue #601).
//!
//! The family of a relay registration is taken from the last successful exchange with the home
//! relay (a Listen or a keep-alive), not from the STUN state: after IPv4 is lost, STUN can hold
//! IPv4 for minutes while every send to the relay fails (#624). A family the node publishes as
//! open (IPv4 `FullCone`, IPv6 `Open`) counts too, as peers reach it there directly.

use super::{Engine, NatType, NatTypeV6};
use crate::api::bingle_api::ListeningReport;
use crate::stun::AddrFamily;
use std::sync::Mutex;

/// The IP families a node can be reached over now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpFamilyInUse {
    /// Not reachable: not listening, or its home relay isn't answering and no family is open.
    None,
    V4,
    V6,
    Both,
}

impl IpFamilyInUse {
    pub fn as_str(&self) -> &'static str {
        match self {
            IpFamilyInUse::None => "None",
            IpFamilyInUse::V4 => "V4",
            IpFamilyInUse::V6 => "V6",
            IpFamilyInUse::Both => "Both",
        }
    }

    fn of(v4: bool, v6: bool) -> IpFamilyInUse {
        match (v4, v6) {
            (true, true) => IpFamilyInUse::Both,
            (true, false) => IpFamilyInUse::V4,
            (false, true) => IpFamilyInUse::V6,
            (false, false) => IpFamilyInUse::None,
        }
    }
}

/// The families a node can be reached over: none unless listening; otherwise the family of its
/// last successful exchange with its home relay, plus IPv4 when it is `FullCone` and IPv6 when it
/// is `Open`.
pub fn family_in_use(
    listening: bool,
    relay_exchange: Option<AddrFamily>,
    nat_type: NatType,
    nat_type_v6: NatTypeV6,
) -> IpFamilyInUse {
    if !listening {
        return IpFamilyInUse::None;
    }
    IpFamilyInUse::of(
        relay_exchange == Some(AddrFamily::V4) || nat_type == NatType::FullCone,
        relay_exchange == Some(AddrFamily::V6) || nat_type_v6 == NatTypeV6::Open,
    )
}

/// Whether IPv4 traffic to the home relay goes through NAT64: the last relay exchange went over
/// IPv4 while IPv4 sends go through NAT64, by the engine's own synthesis or by the device's
/// IPv4-to-IPv6 translator (issue #676).
pub fn ipv4_via_nat64(relay_exchange: Option<AddrFamily>, ipv4_through_nat64: bool) -> bool {
    relay_exchange == Some(AddrFamily::V4) && ipv4_through_nat64
}

/// The engine's record of relay exchanges, and what was last reported.
#[derive(Default)]
pub(crate) struct FamilyInUseState {
    // The family of the last successful exchange with the home relay; None after a failed one,
    // or once the registration is dropped.
    relay_exchange: Mutex<Option<AddrFamily>>,
    // The (family in use, IPv4 through NAT64) last reported to the app.
    last_reported: Mutex<Option<(IpFamilyInUse, bool)>>,
}

impl Engine {
    /// The families this node can be reached over now (issue #601).
    pub fn ip_family_in_use(&self) -> IpFamilyInUse {
        family_in_use(
            self.listening.load(std::sync::atomic::Ordering::SeqCst),
            self.relay_exchange_family(),
            self.nat_type(),
            self.nat_type_v6(),
        )
    }

    /// Whether IPv4 traffic to the home relay is going through NAT64 (issue #601).
    pub fn ipv4_via_nat64(&self) -> bool {
        ipv4_via_nat64(
            self.relay_exchange_family(),
            self.nat64().ipv4_through_nat64(),
        )
    }

    /// Read the device's IPv4 address on its active interface and note whether it is the
    /// device's own IPv4-to-IPv6 translator's (`192.0.0.0/29`, issue #676), whose IPv4 traffic
    /// crosses the network's NAT64. Run at start and on each network change. When that changes
    /// while listening, the app is told again, and the family ranking is checked.
    pub fn check_ipv4_translator(&self) {
        let Ok(source) = self.local_addrs.lock().map(|g| g.clone()) else {
            tracing::error!("[Engine] local_addrs lock poisoned; IPv4 translator not checked");
            return;
        };
        if self.nat64.note_local_ipv4(source.local_ipv4()) {
            self.report_family_change();
            self.maybe_schedule_rerank();
        }
    }

    fn relay_exchange_family(&self) -> Option<AddrFamily> {
        self.family_in_use_state
            .relay_exchange
            .lock()
            .ok()
            .and_then(|g| *g)
    }

    /// Note the outcome of an exchange with the home relay over `family`. A success makes it the
    /// family in use; a failure clears it. When the family in use changes while listening, the app
    /// is told again. Each exchange also checks the family ranking, which notices IPv4 starting
    /// or stopping going through NAT64 (issue #601).
    pub fn note_relay_exchange(&self, family: AddrFamily, ok: bool) {
        if let Ok(mut g) = self.family_in_use_state.relay_exchange.lock() {
            if ok {
                *g = Some(family);
            } else if *g == Some(family) {
                *g = None;
            }
        }
        self.report_family_change();
        self.maybe_schedule_rerank();
    }

    /// Forget the relay registration's family: it was dropped (a reset, or a move to the other
    /// family).
    pub(crate) fn forget_relay_exchange(&self) {
        if let Ok(mut g) = self.family_in_use_state.relay_exchange.lock() {
            *g = None;
        }
    }

    /// The report for the app's listening handler, with `nat_type` as the IPv4 type, and the
    /// listening flag and what is reported remembered, so a later change can be told apart. Not
    /// listening means the relay registration is gone, so its family is forgotten.
    pub fn listening_report(&self, listening: bool, nat_type: NatType) -> ListeningReport {
        self.note_listening(listening);
        if !listening {
            self.forget_relay_exchange();
        }
        let ip_family_in_use = family_in_use(
            listening,
            self.relay_exchange_family(),
            nat_type,
            self.nat_type_v6(),
        );
        let ipv4_via_nat64 = listening && self.ipv4_via_nat64();
        if let Ok(mut g) = self.family_in_use_state.last_reported.lock() {
            *g = Some((ip_family_in_use, ipv4_via_nat64));
        }
        ListeningReport {
            listening,
            nat_type,
            nat_type_v6: self.nat_type_v6(),
            ip_family_in_use,
            ipv4_via_nat64,
        }
    }

    /// Tell the app again when the family in use, or whether IPv4 goes through NAT64, changed
    /// while it is listening.
    fn report_family_change(&self) {
        let listening = self.listening.load(std::sync::atomic::Ordering::SeqCst);
        if !listening {
            return;
        }
        let now = (self.ip_family_in_use(), self.ipv4_via_nat64());
        let changed = self
            .family_in_use_state
            .last_reported
            .lock()
            .map(|g| *g != Some(now))
            .unwrap_or(true);
        if changed {
            tracing::info!(
                "[Engine] family in use -> {} (IPv4 via NAT64: {})",
                now.0.as_str(),
                now.1
            );
            self.notify_listening(true);
        }
    }
}
