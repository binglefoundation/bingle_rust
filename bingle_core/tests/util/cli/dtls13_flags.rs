// Issue #770: DTLS 1.3 is accepted and originated by separate switches, both off by default, set
// by `--dtls13-accept` and `--dtls13-originate`, and options saved before the fields existed read
// them as off.

use bingle_core::api::bingle_api::StartOptions;
use bingle_core::util::cli_utils::parse_start_options_from_args;

fn parse(extra: &[&str]) -> StartOptions {
    let mut args = vec!["alice".to_string()];
    args.extend(extra.iter().map(|s| s.to_string()));
    parse_start_options_from_args(args).expect("parse")
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn dtls13_switches_are_off_by_default() {
    let parsed = parse(&[]);
    assert!(!parsed.dtls13_accept && !parsed.dtls13_originate);
    let new = StartOptions::new("alice".into());
    assert!(!new.dtls13_accept && !new.dtls13_originate);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn each_dtls13_flag_turns_on_only_its_own_switch() {
    let accept = parse(&["--dtls13-accept"]);
    assert!(accept.dtls13_accept && !accept.dtls13_originate);
    let originate = parse(&["--dtls13-originate"]);
    assert!(!originate.dtls13_accept && originate.dtls13_originate);
}

#[test]
#[cfg(not(target_os = "ios"))]
pub fn start_options_missing_the_dtls13_fields_deserialise_with_them_off() {
    let mut options = StartOptions::new("alice".into());
    options.dtls13_accept = true;
    options.dtls13_originate = true;
    let mut value = serde_json::to_value(options).expect("serialise");
    let object = value.as_object_mut().expect("an object");
    object.remove("dtls13_accept");
    object.remove("dtls13_originate");
    let opts: StartOptions = serde_json::from_value(value).expect("deserialise");
    assert!(!opts.dtls13_accept && !opts.dtls13_originate);
}
