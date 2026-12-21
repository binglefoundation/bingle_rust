//! Which IP families the node can be reached over now, reported with the listening state
//! (issue #601).
//!
//! The family of a relay registration is taken from the last successful exchange with the home
//! relay (a Listen or a keep-alive), not from the STUN state: after IPv4 is lost, STUN can hold
//! IPv4 for minutes while every send to the relay fails (#624). A family the node publishes as
//! open (IPv4 `FullCone`, IPv6 `Open`) counts too, as peers reach it there directly.
//!
//! The same exchanges keep the IPv4 type honest (#706, #707): one that succeeds over IPv4 shows
//! IPv4 is connected, and one that fails for lack of any route shows it isn't. Any change to what
//! the app was last told is reported while listening.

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

/// The engine's record of relay exchanges, and what was last reported.
#[derive(Default)]
pub(crate) struct FamilyInUseState {
    // The family of the last successful exchange with the home relay; None after a failed one,
    // or once the registration is dropped.
    relay_exchange: Mutex<Option<AddrFamily>>,
    // What was last reported to the app.
    last_reported: Mutex<Option<Reported>>,
}

/// The parts of a listening report that can change while listening: the family in use, whether
/// IPv4 goes through NAT64, and the IPv4 and IPv6 types.
type Reported = (IpFamilyInUse, bool, NatType, NatTypeV6);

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

    /// Whether this device's IPv4 traffic goes through NAT64 (issue #601): the engine sends IPv4
    /// through a NAT64 prefix, or the device's own IPv4-to-IPv6 translator carries it (issue #676).
    ///
    /// It doesn't depend on the family the home relay is reached over (issue #723). It used to
    /// count only while the relay was reached over IPv4, so on joining an IPv6-only network while
    /// registered over IPv6 the app was told only once the registration moved to IPv4, about a
    /// minute later.
    pub fn ipv4_via_nat64(&self) -> bool {
        self.nat64().ipv4_through_nat64()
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
            self.report_listening_change();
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
    /// family in use; a failure clears it. A success over IPv4 also shows IPv4 is connected, so an
    /// IPv4 type of `NoConnection` or `Unknown`, left from while IPv4 was down, becomes
    /// `Restricted`, as a registration through a relay over IPv4 reports (issue #707). When the
    /// report changes while listening, the app is told again. Each exchange also checks the family
    /// ranking, which notices IPv4 starting or stopping going through NAT64 (issue #601).
    pub fn note_relay_exchange(&self, family: AddrFamily, ok: bool) {
        if let Ok(mut g) = self.family_in_use_state.relay_exchange.lock() {
            if ok {
                *g = Some(family);
            } else if *g == Some(family) {
                *g = None;
            }
        }
        if ok
            && family == AddrFamily::V4
            && matches!(self.nat_type(), NatType::NoConnection | NatType::Unknown)
        {
            tracing::info!(
                "[Engine] the home relay answered over IPv4; IPv4 type {:?} -> Restricted",
                self.nat_type()
            );
            self.set_nat_type(NatType::Restricted);
        }
        // An answer over IPv6 shows IPv6 has a route again, and restores its classification
        // (issue #720).
        if ok && family == AddrFamily::V6 {
            self.clear_ipv6_no_route();
        }
        self.report_listening_change();
        self.maybe_schedule_rerank();
    }

    /// Note that an exchange with the home relay over `family` failed because this device has no
    /// route to that family at all, as when every network is gone. That family then has no
    /// connection, reported at once rather than after its next STUN round: IPv4 (issue #706)
    /// unless IPv4 goes through NAT64, which carries it over IPv6, and IPv6 (issue #720).
    ///
    /// Registered over IPv6, the keep-alive never tries IPv4, so on an IPv6 no-route IPv4 is
    /// also set to `NoConnection` when the device has no IPv4 address at all (and IPv4 doesn't go
    /// through NAT64): without it the IPv4 type stayed at its last value, and the app showed a
    /// connection, until the IPv4 STUN check gave up about a minute later. Call it before
    /// `note_relay_exchange` for the same failure, which reports it.
    pub fn note_relay_no_route(&self, family: AddrFamily) {
        match family {
            AddrFamily::V4 => self.mark_ipv4_no_connection("no route to the home relay over IPv4"),
            AddrFamily::V6 => {
                self.mark_ipv6_no_route();
                if self.device_has_no_ipv4_address() {
                    self.mark_ipv4_no_connection("no route over IPv6, and no IPv4 address");
                }
            }
        }
    }

    /// Set IPv4 to `NoConnection`, logging `why`, unless IPv4 goes through NAT64.
    fn mark_ipv4_no_connection(&self, why: &str) {
        if self.nat64().ipv4_through_nat64() || self.nat_type() == NatType::NoConnection {
            return;
        }
        tracing::info!(
            "[Engine] {why}; IPv4 type {:?} -> NoConnection",
            self.nat_type()
        );
        self.set_nat_type(NatType::NoConnection);
    }

    /// Whether the device has no IPv4 address on its active interface.
    fn device_has_no_ipv4_address(&self) -> bool {
        match self.local_addrs.lock() {
            Ok(source) => source.local_ipv4().is_none(),
            Err(_) => {
                tracing::error!("[Engine] local_addrs lock poisoned; IPv4 address not checked");
                false
            }
        }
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
            *g = Some((
                ip_family_in_use,
                ipv4_via_nat64,
                nat_type,
                self.nat_type_v6(),
            ));
        }
        ListeningReport {
            listening,
            nat_type,
            nat_type_v6: self.nat_type_v6(),
            ip_family_in_use,
            ipv4_via_nat64,
        }
    }

    /// Tell the app again when anything it was last told changed while it is listening: the
    /// family in use, whether IPv4 goes through NAT64, or either family's type (issue #707).
    fn report_listening_change(&self) {
        let listening = self.listening.load(std::sync::atomic::Ordering::SeqCst);
        if !listening {
            return;
        }
        let now: Reported = (
            self.ip_family_in_use(),
            self.ipv4_via_nat64(),
            self.nat_type(),
            self.nat_type_v6(),
        );
        let changed = self
            .family_in_use_state
            .last_reported
            .lock()
            .map(|g| *g != Some(now))
            .unwrap_or(true);
        if changed {
            tracing::info!(
                "[Engine] family in use -> {} (IPv4 via NAT64: {}; IPv4 {:?}, IPv6 {:?})",
                now.0.as_str(),
                now.1,
                now.2,
                now.3
            );
            self.notify_listening(true);
        }
    }
}
