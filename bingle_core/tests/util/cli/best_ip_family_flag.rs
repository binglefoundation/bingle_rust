// Issue #601: ranking the IP families for the relay registration is on by default,
// `--no-best-ip-family` turns it off, `--best-ip-family` is still accepted, and options saved
// before the field existed read it as on.

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::util::cli_utils::parse_start_options_from_args;

fn parse(extra: &[&str]) -> Result<StartOptions, String> {
    let mut args = vec!["alice".to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_start_options_from_args(args)
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn best_ip_family_is_on_by_default() {
    assert!(parse(&[]).unwrap().best_ip_family);
    assert!(StartOptions::new("alice".into()).best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn best_ip_family_flag_is_still_accepted() {
    assert!(parse(&["--best-ip-family"]).unwrap().best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn no_best_ip_family_flag_turns_it_off() {
    assert!(!parse(&["--no-best-ip-family"]).unwrap().best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_options_missing_the_field_deserialise_with_it_on() {
    let mut value = serde_json::to_value(StartOptions::new("alice".into())).expect("serialise");
    value
        .as_object_mut()
        .expect("an object")
        .remove("best_ip_family");
    let opts: StartOptions = serde_json::from_value(value).expect("deserialise");
    assert!(opts.best_ip_family);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_options_with_the_field_false_deserialise_with_it_off() {
    let mut options = StartOptions::new("alice".into());
    options.best_ip_family = false;
    let value = serde_json::to_value(options).expect("serialise");
    let opts: StartOptions = serde_json::from_value(value).expect("deserialise");
    assert!(!opts.best_ip_family);
}
