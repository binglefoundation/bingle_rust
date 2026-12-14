// Issue #601: ranking the IP families for the relay registration is off by default,
// `--best-ip-family` turns it on, and options saved before it existed read it as off.

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::util::cli_utils::parse_start_options_from_args;

fn parse(extra: &[&str]) -> Result<StartOptions, String> {
    let mut args = vec!["alice".to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_start_options_from_args(args)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn best_ip_family_is_off_by_default() {
    assert!(!parse(&[]).unwrap().best_ip_family);
    assert!(!StartOptions::new("alice".into()).best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn best_ip_family_flag_turns_it_on() {
    assert!(parse(&["--best-ip-family"]).unwrap().best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_options_missing_the_field_deserialise_with_it_off() {
    let mut value = serde_json::to_value(StartOptions::new("alice".into())).expect("serialise");
    value
        .as_object_mut()
        .expect("an object")
        .remove("best_ip_family");
    let opts: StartOptions = serde_json::from_value(value).expect("deserialise");
    assert!(!opts.best_ip_family);
}
