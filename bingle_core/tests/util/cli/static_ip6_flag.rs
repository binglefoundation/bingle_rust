// Tests for the `--static-ip6 <ipv6-addr>` relay flag (issue #500): a static relay's global IPv6
// address, published on chain beside its IPv4 static endpoint and sharing its port.

use std::net::Ipv6Addr;

use bingle_core::util::cli_utils::{args_static_ip6, parse_start_options_from_args};

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_accepts_a_global_static_ip6_with_static_ip() {
    let opts = parse_start_options_from_args(args(&[
        "relay-1",
        "--static-ip",
        "203.0.113.7:12121",
        "--static-ip6",
        "2600:1f18::7",
    ]))
    .expect("a global IPv6 address with --static-ip parses");
    assert_eq!(opts.handle, "relay-1");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn args_static_ip6_extracts_the_address() {
    let list = args(&[
        "relay-1",
        "--static-ip",
        "203.0.113.7:12121",
        "--static-ip6",
        "2600:1f18::7",
    ]);
    assert_eq!(
        args_static_ip6(&list),
        Ok(Some("2600:1f18::7".parse::<Ipv6Addr>().unwrap()))
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn args_static_ip6_is_none_without_the_flag() {
    let list = args(&["relay-1", "--static-ip", "203.0.113.7:12121"]);
    assert_eq!(args_static_ip6(&list), Ok(None));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_rejects_static_ip6_without_static_ip() {
    let err = parse_start_options_from_args(args(&["relay-1", "--static-ip6", "2600:1f18::7"]))
        .expect_err("--static-ip6 shares the --static-ip port, so needs it");
    assert!(err.contains("--static-ip6 requires --static-ip"), "{err}");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_rejects_static_ip6_without_a_value() {
    let err = parse_start_options_from_args(args(&[
        "relay-1",
        "--static-ip",
        "203.0.113.7:12121",
        "--static-ip6",
    ]))
    .expect_err("missing value");
    assert!(err.contains("--static-ip6 requires"), "{err}");
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_rejects_static_ip6_that_is_not_an_ipv6_address() {
    for bad in ["203.0.113.7", "not-an-address", "[2600:1f18::7]:12121"] {
        let err = parse_start_options_from_args(args(&[
            "relay-1",
            "--static-ip",
            "203.0.113.7:12121",
            "--static-ip6",
            bad,
        ]))
        .expect_err(bad);
        assert!(err.contains("Invalid --static-ip6"), "{bad}: {err}");
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_rejects_static_ip6_that_is_not_advertisable() {
    // link-local, unique local, multicast, IPv4-mapped, unspecified
    for bad in ["fe80::1", "fd00::1", "ff02::1", "::ffff:203.0.113.7", "::"] {
        let err = parse_start_options_from_args(args(&[
            "relay-1",
            "--static-ip",
            "203.0.113.7:12121",
            "--static-ip6",
            bad,
        ]))
        .expect_err(bad);
        assert!(
            err.contains("not a global IPv6 address"),
            "{bad} should be refused as not global: {err}"
        );
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn args_static_ip6_reports_an_invalid_value() {
    let list = args(&[
        "relay-1",
        "--static-ip",
        "203.0.113.7:12121",
        "--static-ip6",
        "fe80::1",
    ]);
    assert!(args_static_ip6(&list).is_err());
}
