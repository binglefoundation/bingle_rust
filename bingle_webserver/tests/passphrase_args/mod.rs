// Tests that bingle_webserver resolves --passphrase-file before anything else (issue #628). Each
// run passes an invalid --port, so the server stops at the port check, after the phrase has been
// resolved and before it starts anything. The resolution itself (file, BINGLE_PASSPHRASE and the
// precedence of --passphrase) is tested in bingle_core's tests/util/passphrase_source.rs.

use std::fs;
use std::process::{Command, Output};

const PHRASE: &str = "abandon ability able about above absent absorb abstract";

fn webserver(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bingle_webserver"))
        .args(args)
        .env_remove("BINGLE_PASSPHRASE")
        .output()
        .expect("run bingle_webserver")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
pub fn a_phrase_file_is_read_and_removed_at_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("phrase");
    fs::write(&file, PHRASE).expect("write phrase file");
    let path = file.to_string_lossy().into_owned();

    let out = webserver(&[
        "--passphrase-file",
        &path,
        "--remove-passphrase-file",
        "--port",
        "not-a-port",
    ]);

    assert!(!out.status.success());
    assert!(
        !stderr(&out).contains("passphrase-file"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("abandon"), "{}", stderr(&out));
    assert!(!file.exists(), "the phrase file was not removed");
}

#[test]
pub fn an_unreadable_phrase_file_stops_the_server() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing").to_string_lossy().into_owned();

    let out = webserver(&["--passphrase-file", &missing, "--port", "not-a-port"]);

    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("cannot read --passphrase-file"),
        "{}",
        stderr(&out)
    );
}

#[test]
pub fn the_passphrase_flag_takes_precedence_over_a_phrase_file() {
    // the file is unreadable, so the server reaches the port check only if --passphrase wins
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing").to_string_lossy().into_owned();

    let out = webserver(&[
        "--passphrase",
        PHRASE,
        "--passphrase-file",
        &missing,
        "--port",
        "not-a-port",
    ]);

    assert!(!out.status.success());
    assert!(
        !stderr(&out).contains("passphrase-file"),
        "{}",
        stderr(&out)
    );
}
