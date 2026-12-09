// Tests that bingle_cli takes the account's recovery phrase from --passphrase, --passphrase-file or
// the BINGLE_PASSPHRASE environment variable (issue #628). They run the binary's `migrate` command,
// which reports a missing phrase and an invalid one differently, before it touches the network.

use std::fs;
use std::process::{Command, Output};

const INVALID: &str = "not a valid account mnemonic";
const MISSING_MSG: &str = "requires --passphrase";
const INVALID_MSG: &str = "Invalid passphrase";

fn migrate(extra: &[&str], env: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bingle_cli"));
    cmd.args(["migrate", "--app-id", "1", "--asset-id", "2"])
        .args(extra)
        .env_remove("BINGLE_PASSPHRASE");
    if let Some(value) = env {
        cmd.env("BINGLE_PASSPHRASE", value);
    }
    cmd.output().expect("run bingle_cli")
}

fn printed(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
pub fn migrate_without_a_phrase_reports_it_missing() {
    let out = migrate(&[], None);
    assert!(!out.status.success());
    assert!(printed(&out).contains(MISSING_MSG), "{}", printed(&out));
}

#[test]
pub fn migrate_takes_the_phrase_from_the_environment() {
    let out = migrate(&[], Some(INVALID));
    assert!(!out.status.success());
    let text = printed(&out);
    assert!(text.contains(INVALID_MSG), "{text}");
    assert!(!text.contains(INVALID), "phrase printed: {text}");
}

#[test]
pub fn migrate_takes_the_phrase_from_a_file_and_removes_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("phrase");
    fs::write(&file, format!("{INVALID}\n")).expect("write phrase file");
    let path = file.to_string_lossy().into_owned();

    let out = migrate(
        &["--passphrase-file", &path, "--remove-passphrase-file"],
        None,
    );

    assert!(!out.status.success());
    assert!(printed(&out).contains(INVALID_MSG), "{}", printed(&out));
    assert!(!file.exists(), "the phrase file was not removed");
}

#[test]
pub fn the_passphrase_flag_takes_precedence_over_a_file_and_the_environment() {
    // the file is unreadable, so the command gets as far as the phrase check only if
    // --passphrase wins
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing").to_string_lossy().into_owned();

    let out = migrate(
        &["--passphrase", INVALID, "--passphrase-file", &missing],
        Some("ignored"),
    );

    assert!(!out.status.success());
    assert!(printed(&out).contains(INVALID_MSG), "{}", printed(&out));
}

#[test]
pub fn an_unreadable_phrase_file_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing").to_string_lossy().into_owned();

    let out = migrate(&["--passphrase-file", &missing], Some(INVALID));

    assert_eq!(out.status.code(), Some(2));
    assert!(
        printed(&out).contains("cannot read --passphrase-file"),
        "{}",
        printed(&out)
    );
}
