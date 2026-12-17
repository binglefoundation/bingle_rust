//! The one-line form of a listening report, printed by `bingle_cli run --print-listening` (#709).
//!
//! Each report the engine gives the app (listening, the IPv4 NAT type, IPv6 reachability, the
//! family in use and whether IPv4 goes through NAT64) is printed on stdout as one line, so a test
//! harness can follow what the app would show. The format is stable: `LISTENING` followed by
//! `key=value` pairs separated by single spaces, the values being the engine's enum variant names.

use bingle_core::api::bingle_api::ListeningReport;

/// The line's first word, by which a harness finds report lines among other output.
pub const LISTENING_REPORT_PREFIX: &str = "LISTENING";

/// Formats a listening report as one line, for example
/// `LISTENING listening=true nat_type=Restricted nat_type_v6=OpenFirewalled ip_family_in_use=V6 ipv4_via_nat64=false`.
pub fn listening_report_line(report: &ListeningReport) -> String {
    format!(
        "{} listening={} nat_type={:?} nat_type_v6={:?} ip_family_in_use={:?} ipv4_via_nat64={}",
        LISTENING_REPORT_PREFIX,
        report.listening,
        report.nat_type,
        report.nat_type_v6,
        report.ip_family_in_use,
        report.ipv4_via_nat64
    )
}
