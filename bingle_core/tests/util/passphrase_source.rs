// Tests for bingle_core::util::passphrase_source (issue #628): where bingle_cli and bingle_webserver
// get the account's recovery phrase.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use bingle_core::util::passphrase_source::resolve_passphrase_args;

const PHRASE: &str = "abandon ability able about above absent absorb abstract";
const OTHER: &str = "zoo zero youth young yellow year wrong write";

/// A file in a fresh directory under the system temporary directory, removed on drop.
struct TempPhraseFile {
    dir: PathBuf,
    path: PathBuf,
}

impl TempPhraseFile {
    fn new(contents: &str) -> TempPhraseFile {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bingle-passphrase-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("phrase");
        fs::write(&path, contents).expect("write phrase file");
        TempPhraseFile { dir, path }
    }

    fn arg(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempPhraseFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// The value following `--passphrase`, and how many times the flag appears.
fn passphrase_of(args: &[String]) -> (Option<String>, usize) {
    let count = args.iter().filter(|a| *a == "--passphrase").count();
    let value = args
        .iter()
        .position(|a| a == "--passphrase")
        .and_then(|i| args.get(i + 1).cloned());
    (value, count)
}

#[test]
pub fn the_environment_value_is_used_when_no_flag_is_given() {
    let out = resolve_passphrase_args(
        strings(&["--handle", "relay-1", "--relay"]),
        Some(PHRASE.to_string()),
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
    assert_eq!(&out[..3], &strings(&["--handle", "relay-1", "--relay"])[..]);
}

#[test]
pub fn a_file_is_read_and_trimmed_when_no_passphrase_flag_is_given() {
    let file = TempPhraseFile::new(&format!("{PHRASE}\n"));
    let out = resolve_passphrase_args(
        strings(&["--handle", "relay-1", "--passphrase-file", &file.arg()]),
        None,
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
    assert!(!out.iter().any(|a| a == "--passphrase-file"), "{out:?}");
    assert!(file.path.exists(), "the file is kept without the flag");
}

#[test]
pub fn the_file_takes_precedence_over_the_environment() {
    let file = TempPhraseFile::new(PHRASE);
    let out = resolve_passphrase_args(
        strings(&["--passphrase-file", &file.arg()]),
        Some(OTHER.to_string()),
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
}

#[test]
pub fn the_passphrase_flag_takes_precedence_over_the_file_and_the_environment() {
    let file = TempPhraseFile::new(OTHER);
    let out = resolve_passphrase_args(
        strings(&["--passphrase", PHRASE, "--passphrase-file", &file.arg()]),
        Some(OTHER.to_string()),
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
    assert!(!out.iter().any(|a| a == "--passphrase-file"), "{out:?}");
}

#[test]
pub fn the_passphrase_flag_value_is_never_read_as_a_flag() {
    // a phrase that looks like a flag stays the value of --passphrase
    let out = resolve_passphrase_args(
        strings(&["--passphrase", "--passphrase-file", "--relay"]),
        None,
    )
    .expect("resolve");
    assert_eq!(
        out,
        strings(&["--passphrase", "--passphrase-file", "--relay"])
    );
}

#[test]
pub fn no_source_leaves_the_arguments_unchanged() {
    let args = strings(&["--handle", "relay-1"]);
    assert_eq!(
        resolve_passphrase_args(args.clone(), None).expect("resolve"),
        args
    );
    // an empty or blank environment value counts as unset
    assert_eq!(
        resolve_passphrase_args(args.clone(), Some("  ".to_string())).expect("resolve"),
        args
    );
}

#[test]
pub fn remove_passphrase_file_deletes_the_file_once_read() {
    let file = TempPhraseFile::new(PHRASE);
    let out = resolve_passphrase_args(
        strings(&[
            "--passphrase-file",
            &file.arg(),
            "--remove-passphrase-file",
            "--relay",
        ]),
        None,
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
    assert!(
        !out.iter().any(|a| a == "--remove-passphrase-file"),
        "{out:?}"
    );
    assert!(!file.path.exists(), "the phrase file was not removed");
}

#[test]
pub fn remove_passphrase_file_keeps_a_file_that_the_flag_overrides() {
    let file = TempPhraseFile::new(OTHER);
    let out = resolve_passphrase_args(
        strings(&[
            "--passphrase",
            PHRASE,
            "--passphrase-file",
            &file.arg(),
            "--remove-passphrase-file",
        ]),
        None,
    )
    .expect("resolve");
    assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
    assert!(
        file.path.exists(),
        "a file the phrase wasn't taken from is left alone"
    );
}

#[test]
pub fn bad_file_arguments_are_errors_that_never_show_the_phrase() {
    let empty = TempPhraseFile::new(" \n");
    let missing = empty.dir.join("missing");
    let missing = missing.to_string_lossy();
    let cases: Vec<Vec<String>> = vec![
        strings(&["--passphrase-file"]),
        strings(&["--passphrase-file", &missing]),
        strings(&["--passphrase-file", &empty.arg()]),
        strings(&["--remove-passphrase-file"]),
        strings(&[
            "--passphrase-file",
            &empty.arg(),
            "--passphrase-file",
            &empty.arg(),
        ]),
    ];
    for args in cases {
        let err = resolve_passphrase_args(args.clone(), Some(PHRASE.to_string()))
            .expect_err(&format!("{args:?} should be refused"));
        assert!(!err.contains("abandon"), "{err}");
    }
}

/// Run this test again in a child process, as `mode`, with `envs` set, and check it passed. The
/// child's command line holds only the test harness's arguments.
#[cfg(target_os = "linux")]
fn run_in_child(test_name: &str, mode: &str, envs: &[(&str, &str)]) {
    let exe = std::env::current_exe().expect("current exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.args([test_name, "--exact", "--test-threads=1", "--nocapture"])
        .env("BINGLE_PASSPHRASE_TEST_CHILD", mode);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run child");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "child failed: {text}");
    assert!(text.contains("1 passed"), "the child ran no test: {text}");
}

#[cfg(target_os = "linux")]
fn proc_self(name: &str) -> String {
    let bytes = fs::read(format!("/proc/self/{name}")).expect("read /proc/self");
    String::from_utf8_lossy(&bytes).replace('\0', "\n")
}

/// A phrase read with --passphrase-file --remove-passphrase-file (how the container start scripts
/// hand it over) is in neither /proc/self/cmdline nor /proc/self/environ, and the file is gone.
#[test]
#[cfg(target_os = "linux")]
pub fn a_phrase_from_a_removed_file_is_not_in_proc_cmdline_or_environ() {
    const NAME: &str =
        "util::passphrase_source::a_phrase_from_a_removed_file_is_not_in_proc_cmdline_or_environ";
    match std::env::var("BINGLE_PASSPHRASE_TEST_CHILD")
        .ok()
        .as_deref()
    {
        None => {
            let file = TempPhraseFile::new(PHRASE);
            run_in_child(
                NAME,
                "file",
                &[("BINGLE_PASSPHRASE_TEST_FILE", &file.arg())],
            );
            assert!(!file.path.exists(), "the child did not remove the file");
        }
        Some(_) => {
            let path = std::env::var("BINGLE_PASSPHRASE_TEST_FILE").expect("file path");
            let out = resolve_passphrase_args(
                strings(&["--passphrase-file", &path, "--remove-passphrase-file"]),
                None,
            )
            .expect("resolve");
            assert_eq!(passphrase_of(&out), (Some(PHRASE.to_string()), 1));
            assert!(!PathBuf::from(&path).exists(), "file not removed");
            let cmdline = proc_self("cmdline");
            assert!(!cmdline.contains("abandon"), "phrase in cmdline: {cmdline}");
            let environ = proc_self("environ");
            assert!(!environ.contains("abandon"), "phrase in environ");
        }
    }
}

/// A phrase from BINGLE_PASSPHRASE is removed from the environment that child processes inherit,
/// but /proc/self/environ still shows it: the kernel reports the environment the process started
/// with, which removing the variable doesn't change. That is why the container start scripts hand
/// the phrase over in a file, and why the variable is documented as a convenience only.
#[test]
#[cfg(target_os = "linux")]
pub fn a_phrase_from_the_environment_is_not_inherited_but_stays_in_proc_environ() {
    const NAME: &str = "util::passphrase_source::a_phrase_from_the_environment_is_not_inherited_but_stays_in_proc_environ";
    match std::env::var("BINGLE_PASSPHRASE_TEST_CHILD")
        .ok()
        .as_deref()
    {
        None => run_in_child(NAME, "env", &[("BINGLE_PASSPHRASE", PHRASE)]),
        Some(_) => {
            // SAFETY: this child process runs only this test (--exact, --test-threads=1); the
            // harness's other thread is blocked waiting for it, so nothing else touches the
            // environment while the variable is removed.
            let taken = unsafe { bingle_core::util::passphrase_source::take_passphrase_env() };
            assert_eq!(taken.as_deref(), Some(PHRASE));
            assert!(std::env::var_os("BINGLE_PASSPHRASE").is_none());
            let inherited = std::process::Command::new("env").output().expect("run env");
            assert!(
                !String::from_utf8_lossy(&inherited.stdout).contains("abandon"),
                "a child process inherited the phrase"
            );
            assert!(
                !proc_self("cmdline").contains("abandon"),
                "phrase in cmdline"
            );
            assert!(
                proc_self("environ").contains("abandon"),
                "the kernel no longer reports the start environment; revisit the issue #628 docs"
            );
        }
    }
}
