use bingle_cli::listening_report::{LISTENING_REPORT_PREFIX, listening_report_line};
use bingle_core::api::bingle_api::ListeningReport;
use bingle_core::engine::{IpFamilyInUse, NatType, NatTypeV6};

fn report(
    listening: bool,
    nat_type: NatType,
    nat_type_v6: NatTypeV6,
    ip_family_in_use: IpFamilyInUse,
    ipv4_via_nat64: bool,
) -> ListeningReport {
    ListeningReport {
        listening,
        nat_type,
        nat_type_v6,
        ip_family_in_use,
        ipv4_via_nat64,
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn listening_report_line_names_every_field() {
    let line = listening_report_line(&report(
        true,
        NatType::Restricted,
        NatTypeV6::OpenFirewalled,
        IpFamilyInUse::V6,
        false,
    ));
    assert_eq!(
        line,
        "LISTENING listening=true nat_type=Restricted nat_type_v6=OpenFirewalled ip_family_in_use=V6 ipv4_via_nat64=false"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn listening_report_line_reports_stopped_and_nat64() {
    let line = listening_report_line(&report(
        false,
        NatType::NoConnection,
        NatTypeV6::Open,
        IpFamilyInUse::Both,
        true,
    ));
    assert_eq!(
        line,
        "LISTENING listening=false nat_type=NoConnection nat_type_v6=Open ip_family_in_use=Both ipv4_via_nat64=true"
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn listening_report_line_is_one_line_of_key_value_pairs_after_the_prefix() {
    let line = listening_report_line(&report(
        true,
        NatType::Symmetric,
        NatTypeV6::None,
        IpFamilyInUse::V4,
        false,
    ));
    assert!(!line.contains('\n'));
    let mut words = line.split(' ');
    assert_eq!(words.next(), Some(LISTENING_REPORT_PREFIX));
    let keys: Vec<&str> = words
        .map(|w| w.split_once('=').expect("key=value").0)
        .collect();
    assert_eq!(
        keys,
        [
            "listening",
            "nat_type",
            "nat_type_v6",
            "ip_family_in_use",
            "ipv4_via_nat64"
        ]
    );
}
