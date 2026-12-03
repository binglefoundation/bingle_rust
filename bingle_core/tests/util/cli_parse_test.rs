use bingle_core::util::cli_utils::parse_start_options_from_args;
use std::net::SocketAddr;

use crate::util::test_util::write_project_tmp_file;

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_positional_handle_and_flags() {
    let args = vec![
        "myhandle".to_string(),
        "--passphrase".to_string(),
        "secret words".to_string(),
        "--relay".to_string(),
    ];
    let opts = parse_start_options_from_args(args).expect("parse ok");
    assert_eq!(opts.handle, "myhandle");
    assert_eq!(opts.algo_passphrase.as_deref(), Some("secret words"));
    assert!(opts.am_relay);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_handle_flag_and_static_ip() {
    let args = vec![
        "--handle".to_string(),
        "bob".to_string(),
        "--static-ip".to_string(),
        "127.0.0.1:12345".to_string(),
    ];
    let opts = parse_start_options_from_args(args).expect("parse ok");
    assert_eq!(opts.handle, "bob");
    assert_eq!(
        opts.static_ip,
        Some("127.0.0.1:12345".parse::<SocketAddr>().unwrap())
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_stun_servers_list() {
    let args = vec![
        "alice".to_string(),
        "--stun-servers".to_string(),
        "1.2.3.4:3478, 5.6.7.8:3478".to_string(),
    ];
    let opts = parse_start_options_from_args(args).expect("parse ok");
    // Passed through unresolved so the engine can resolve again after a network change (#496).
    assert_eq!(opts.stun_servers, None);
    let list = opts.stun_hosts.expect("stun_hosts present");
    assert_eq!(
        list,
        vec!["1.2.3.4:3478".to_string(), "5.6.7.8:3478".to_string()]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn parse_stun_servers_file() {
    let path = write_project_tmp_file("stun", ".txt", "10.0.0.1:3478\n10.0.0.2:3478")
        .to_string_lossy()
        .to_string();

    let args = vec![
        "charlie".to_string(),
        "--stun-servers-file".to_string(),
        path,
    ];
    let opts = parse_start_options_from_args(args).expect("parse ok");
    let list = opts.stun_hosts.expect("stun_hosts present");
    assert_eq!(
        list,
        vec!["10.0.0.1:3478".to_string(), "10.0.0.2:3478".to_string()]
    );
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn error_on_missing_handle() {
    let args = vec!["--relay".to_string()];
    let err = parse_start_options_from_args(args).unwrap_err();
    assert!(err.contains("Missing handle"));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn error_on_invalid_static_ip() {
    let args = vec![
        "dave".to_string(),
        "--static-ip".to_string(),
        "bad".to_string(),
    ];
    let err = parse_start_options_from_args(args).unwrap_err();
    assert!(err.contains("Invalid --static-ip"));
}

// The engine's public address is IPv4 (`last_public_addr4`): an IPv6 address goes in --static-ip6.
#[test]
#[cfg(not(target_os = "ios"))]
pub fn error_on_ipv6_static_ip() {
    let args = vec![
        "dave".to_string(),
        "--static-ip".to_string(),
        "[2001:db8::1]:12121".to_string(),
    ];
    let err = parse_start_options_from_args(args).unwrap_err();
    assert!(err.contains("must be IPv4"), "{}", err);
    assert!(err.contains("--static-ip6"), "{}", err);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv4_mapped_static_ip_is_stored_as_ipv4() {
    let args = vec![
        "dave".to_string(),
        "--static-ip".to_string(),
        "[::ffff:203.0.113.5]:12121".to_string(),
    ];
    let opts = parse_start_options_from_args(args).expect("parses");
    assert_eq!(opts.static_ip, Some("203.0.113.5:12121".parse().unwrap()));
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn error_on_unknown_option() {
    let args = vec!["erin".to_string(), "--unknown".to_string()];
    let err = parse_start_options_from_args(args).unwrap_err();
    assert!(err.contains("Unknown option"));
}
