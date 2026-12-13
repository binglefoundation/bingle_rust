// Issue #601: the families a node can be reached over are reported with the listening state. The
// relay registration's family comes from the last successful exchange with the home relay, not
// from STUN, and each family published as open counts too.

use bingle_core::api::bingle_api::ListeningReport;
use bingle_core::engine::family_in_use::{family_in_use, ipv4_via_nat64};
use bingle_core::engine::{IpFamilyInUse, NatType, NatTypeV6};
use bingle_core::stun::AddrFamily;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::ipv4_lost_network_change::{
    registered_dual_stack_client, registered_over_ipv6, wait_for,
};

#[test]
pub fn nothing_is_in_use_while_not_listening() {
    assert_eq!(
        family_in_use(
            false,
            Some(AddrFamily::V4),
            NatType::FullCone,
            NatTypeV6::Open
        ),
        IpFamilyInUse::None
    );
}

#[test]
pub fn the_relay_registration_family_is_in_use() {
    assert_eq!(
        family_in_use(
            true,
            Some(AddrFamily::V4),
            NatType::Restricted,
            NatTypeV6::OpenFirewalled
        ),
        IpFamilyInUse::V4
    );
    assert_eq!(
        family_in_use(
            true,
            Some(AddrFamily::V6),
            NatType::NoConnection,
            NatTypeV6::OpenFirewalled
        ),
        IpFamilyInUse::V6
    );
}

#[test]
pub fn an_open_family_is_in_use_too() {
    // IPv4 full cone, published directly, with no relay registration.
    assert_eq!(
        family_in_use(true, None, NatType::FullCone, NatTypeV6::OpenFirewalled),
        IpFamilyInUse::V4
    );
    // Registered over IPv4 and IPv6 open.
    assert_eq!(
        family_in_use(
            true,
            Some(AddrFamily::V4),
            NatType::Restricted,
            NatTypeV6::Open
        ),
        IpFamilyInUse::Both
    );
    // Both open.
    assert_eq!(
        family_in_use(true, None, NatType::FullCone, NatTypeV6::Open),
        IpFamilyInUse::Both
    );
}

#[test]
pub fn nothing_is_in_use_when_the_relay_stops_answering_and_no_family_is_open() {
    // STUN still says Restricted, as after IPv4 is lost (#624): that doesn't make IPv4 usable.
    assert_eq!(
        family_in_use(true, None, NatType::Restricted, NatTypeV6::OpenFirewalled),
        IpFamilyInUse::None
    );
}

#[test]
pub fn ipv4_goes_through_nat64_only_when_the_relay_is_reached_that_way() {
    assert!(ipv4_via_nat64(Some(AddrFamily::V4), true));
    assert!(!ipv4_via_nat64(Some(AddrFamily::V4), false));
    assert!(!ipv4_via_nat64(Some(AddrFamily::V6), true));
    assert!(!ipv4_via_nat64(None, true));
}

type Reports = Arc<Mutex<Vec<ListeningReport>>>;

fn record_reports(eng: &bingle_core::engine::Engine) -> Reports {
    let reports: Reports = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    eng.set_on_listening_handler(Some(Arc::new(move |r: &ListeningReport| {
        sink.lock().unwrap().push(*r);
    })));
    reports
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_registration_over_ipv4_reports_ipv4_in_use() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    let reports = record_reports(eng);

    assert_eq!(eng.ip_family_in_use(), IpFamilyInUse::V4);
    assert!(!eng.ipv4_via_nat64());
    eng.notify_listening(true);
    let last = *reports.lock().unwrap().last().expect("a report");
    assert!(last.listening);
    assert_eq!(last.ip_family_in_use, IpFamilyInUse::V4);
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn moving_the_registration_to_ipv6_reports_ipv6_in_use() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    let reports = record_reports(eng);

    client.lose_ipv4();
    eng.network_change();
    wait_for(
        "the registration to move to IPv6",
        Duration::from_secs(20),
        || registered_over_ipv6(eng),
    );
    wait_for("IPv6 in use to be reported", Duration::from_secs(5), || {
        reports
            .lock()
            .unwrap()
            .last()
            .is_some_and(|r| r.listening && r.ip_family_in_use == IpFamilyInUse::V6)
    });
    assert_eq!(eng.ip_family_in_use(), IpFamilyInUse::V6);
    assert!(
        reports.lock().unwrap().iter().all(|r| r.listening),
        "the move never reports listening=false"
    );
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn a_failed_relay_exchange_is_reported_without_dropping_listening() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    eng.notify_listening(true);
    let reports = record_reports(eng);

    // A keep-alive to the home relay fails: nothing is in use, and the app is told at once.
    eng.note_relay_exchange(AddrFamily::V4, false);
    let last = *reports.lock().unwrap().last().expect("a report");
    assert!(last.listening, "listening is unchanged");
    assert_eq!(last.ip_family_in_use, IpFamilyInUse::None);

    // The next keep-alive succeeds.
    eng.note_relay_exchange(AddrFamily::V4, true);
    let last = *reports.lock().unwrap().last().expect("a report");
    assert_eq!(last.ip_family_in_use, IpFamilyInUse::V4);

    // A repeat changes nothing, so nothing more is reported.
    let count = reports.lock().unwrap().len();
    eng.note_relay_exchange(AddrFamily::V4, true);
    assert_eq!(reports.lock().unwrap().len(), count);
    eng.stop();
}

#[ntest::timeout(40_000)]
#[test]
#[cfg(not(target_os = "ios"))]
pub fn not_listening_forgets_the_relay_family() {
    let client = registered_dual_stack_client(None);
    let eng = client.engine();
    let reports = record_reports(eng);

    eng.notify_listening(false);
    let last = *reports.lock().unwrap().last().expect("a report");
    assert!(!last.listening);
    assert_eq!(last.ip_family_in_use, IpFamilyInUse::None);
    // Listening again without a new relay exchange: nothing in use yet.
    eng.notify_listening(true);
    assert_eq!(eng.ip_family_in_use(), IpFamilyInUse::None);
    eng.stop();
}
