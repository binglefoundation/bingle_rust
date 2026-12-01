// Issue #499: `--ipv6-triangle-test` turns on the client's IPv6 triangle test, which is off by
// default.

use bingle_core::util::cli_utils::parse_start_options_from_args;

fn parse(extra: &[&str]) -> Result<bingle_core::api::bingle_api::StartOptions, String> {
    let mut args = vec!["alice".to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_start_options_from_args(args)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_test_is_off_by_default() {
    assert!(!parse(&[]).unwrap().ipv6_triangle_test);
    assert!(!bingle_core::api::bingle_api::StartOptions::new("alice".into()).ipv6_triangle_test);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_test_flag_turns_it_on() {
    assert!(parse(&["--ipv6-triangle-test"]).unwrap().ipv6_triangle_test);
}
