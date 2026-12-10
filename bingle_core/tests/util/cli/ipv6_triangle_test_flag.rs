// Issues #499 and #587: the client's IPv6 triangle test is on by default, `--no-ipv6-triangle-test`
// turns it off, and `--ipv6-triangle-test` is still accepted.

use bingle_core::util::cli_utils::parse_start_options_from_args;

fn parse(extra: &[&str]) -> Result<bingle_core::api::bingle_api::StartOptions, String> {
    let mut args = vec!["alice".to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_start_options_from_args(args)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_test_is_on_by_default() {
    assert!(parse(&[]).unwrap().ipv6_triangle_test);
    assert!(bingle_core::api::bingle_api::StartOptions::new("alice".into()).ipv6_triangle_test);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_options_missing_the_field_deserialise_with_it_on() {
    let mut value = serde_json::to_value(bingle_core::api::bingle_api::StartOptions::new(
        "alice".into(),
    ))
    .expect("serialise");
    value
        .as_object_mut()
        .expect("an object")
        .remove("ipv6_triangle_test");
    let opts: bingle_core::api::bingle_api::StartOptions =
        serde_json::from_value(value).expect("deserialise");
    assert!(opts.ipv6_triangle_test);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn ipv6_triangle_test_flag_is_still_accepted() {
    assert!(parse(&["--ipv6-triangle-test"]).unwrap().ipv6_triangle_test);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_ipv6_triangle_test_flag_turns_it_off() {
    assert!(
        !parse(&["--no-ipv6-triangle-test"])
            .unwrap()
            .ipv6_triangle_test
    );
}
