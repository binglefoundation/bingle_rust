// Tests for scripts/docker_start.sh (relay image) and scripts/docker_webserver_start.sh (webserver
// image). They run each entrypoint with a stub program in place of the binary, which records the
// arguments and environment it was handed, and check what the script prints. The recovery phrase
// reaches the binary only in a mode 0600 file named by --passphrase-file (issue #628).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const PHRASE: &str = "abandon ability able about above absent absorb abstract";

/// A stand-in program: writes each argument on its own line to $STUB_OUT/args, and the environment
/// it was started with to $STUB_OUT/env (from /proc on Linux, which is what other processes see).
pub const STUB: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$@" >"$STUB_OUT/args"
if [[ -r /proc/$$/environ ]]; then
  tr '\0' '\n' </proc/$$/environ >"$STUB_OUT/env"
else
  env >"$STUB_OUT/env"
fi
"#;

struct Harness {
    dir: TempDir,
}

impl Harness {
    fn new() -> Harness {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("out")).expect("mkdir");
        fs::create_dir(dir.path().join("secrets")).expect("mkdir");
        let stub = dir.path().join("stub");
        fs::write(&stub, STUB).expect("write stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod");
        // the relay script refuses to start without non-empty STUN and node files
        fs::write(dir.path().join("stun.txt"), "stun.example.com:3478\n").expect("write stun");
        fs::write(dir.path().join("node.json"), "{}\n").expect("write node");
        Harness { dir }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.dir.path().join(sub)
    }

    /// Run `script` with only `env` set, plus the stub in place of the binary named by `bin_var`.
    fn run(&self, script: &str, bin_var: &str, env: &[(&str, &str)]) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts")
            .join(script);
        let mut cmd = Command::new("bash");
        cmd.arg(script)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env(bin_var, self.path("stub"))
            .env("STUB_OUT", self.path("out"))
            .env("STUN_FILE", self.path("stun.txt"))
            .env("NODE_FILE", self.path("node.json"))
            .env("HANDLE", "relay-1")
            .env("PASSPHRASE", PHRASE)
            .env("PASSPHRASE_DIR", self.path("secrets"))
            .env("PORT", "12121");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().expect("run entrypoint")
    }

    fn args(&self) -> Vec<String> {
        fs::read_to_string(self.path("out/args"))
            .expect("stub args")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn env(&self) -> String {
        fs::read_to_string(self.path("out/env")).expect("stub env")
    }
}

/// Check the phrase reached the binary only in the file named by --passphrase-file, which has mode
/// 0600 and is marked for removal, and not in its arguments or environment.
pub fn assert_phrase_handed_over_in_a_file(args: &[String], env: &str, phrase: &str) {
    assert!(
        !args.iter().any(|a| a == "--passphrase"),
        "--passphrase passed: {args:?}"
    );
    assert!(
        !args.iter().any(|a| a.contains("abandon")),
        "phrase in the arguments: {args:?}"
    );
    assert!(!env.contains("abandon"), "phrase in the environment: {env}");
    assert!(
        args.iter().any(|a| a == "--remove-passphrase-file"),
        "the phrase file is not marked for removal: {args:?}"
    );
    let file = value_of(args, "--passphrase-file").expect("--passphrase-file passed");
    assert_eq!(fs::read_to_string(file).expect("phrase file"), phrase);
    let mode = fs::metadata(file)
        .expect("phrase file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "phrase file mode {mode:o}");
}

fn printed(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

pub fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == flag)?;
    args.get(i + 1).map(String::as_str)
}

#[test]
pub fn relay_start_logs_the_command_without_the_passphrase() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[("RELAY", "1"), ("EXTERNAL_IP", "192.0.2.1")],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let text = printed(&out);
    assert!(!text.contains(PHRASE), "passphrase printed: {text}");
    assert!(
        !text.contains("abandon"),
        "part of the passphrase printed: {text}"
    );
    assert!(
        text.contains("--passphrase-file"),
        "command line not logged: {text}"
    );
    assert!(
        text.contains("--handle relay-1"),
        "handle not logged: {text}"
    );
}

#[test]
pub fn relay_start_hands_the_passphrase_to_the_binary_in_a_file() {
    let h = Harness::new();
    let out = h.run("docker_start.sh", "BINGLE_CLI", &[]);
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert_phrase_handed_over_in_a_file(&args, &h.env(), PHRASE);
    assert_eq!(value_of(&args, "--handle"), Some("relay-1"));
}

#[test]
pub fn relay_start_in_a_relay_hands_the_passphrase_to_the_binary_in_a_file() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[("RELAY", "1"), ("EXTERNAL_IP", "192.0.2.1")],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    assert_phrase_handed_over_in_a_file(&h.args(), &h.env(), PHRASE);
}

#[test]
pub fn webserver_start_logs_the_command_without_the_passphrase() {
    let h = Harness::new();
    let out = h.run("docker_webserver_start.sh", "BINGLE_WEBSERVER", &[]);
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let text = printed(&out);
    assert!(
        !text.contains("abandon"),
        "part of the passphrase printed: {text}"
    );
    assert!(
        text.contains("--passphrase-file"),
        "command line not logged: {text}"
    );
    assert_phrase_handed_over_in_a_file(&h.args(), &h.env(), PHRASE);
}

#[test]
pub fn relay_start_passes_a_global_ipv6_address_as_static_ip6() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("RELAY", "1"),
            ("EXTERNAL_IP", "192.0.2.1"),
            ("EXTERNAL_IP6", "2600:1f18::7"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert_eq!(value_of(&args, "--static-ip"), Some("192.0.2.1:12121"));
    assert_eq!(value_of(&args, "--static-ip6"), Some("2600:1f18::7"));
}

#[test]
pub fn relay_start_does_not_pass_a_non_global_ipv6_address() {
    for addr in ["fd00::7", "fe80::7"] {
        let h = Harness::new();
        let out = h.run(
            "docker_start.sh",
            "BINGLE_CLI",
            &[
                ("RELAY", "1"),
                ("EXTERNAL_IP", "192.0.2.1"),
                ("EXTERNAL_IP6", addr),
            ],
        );
        assert!(out.status.success(), "script failed: {}", printed(&out));
        let args = h.args();
        assert_eq!(value_of(&args, "--static-ip"), Some("192.0.2.1:12121"));
        assert!(
            !args.iter().any(|a| a == "--static-ip6"),
            "{addr} passed as --static-ip6: {args:?}"
        );
    }
}

#[test]
pub fn relay_start_needs_a_static_ip_to_pass_static_ip6() {
    // --static-ip6 shares the --static-ip port, so without an IPv4 static endpoint it is not passed
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("RELAY", "1"),
            ("STUN_ONLY", "1"),
            ("EXTERNAL_IP6", "2600:1f18::7"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert!(!args.iter().any(|a| a == "--static-ip"), "{args:?}");
    assert!(!args.iter().any(|a| a == "--static-ip6"), "{args:?}");
}

#[test]
pub fn relay_start_rejects_legacy_advert_dates() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[("RELAY", "1"), ("EXTERNAL_IP", "192.0.2.1")],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert!(
        args.iter().any(|a| a == "--reject-legacy-advert-dates"),
        "{args:?}"
    );
}

#[test]
pub fn relay_start_can_accept_legacy_advert_dates_again() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("RELAY", "1"),
            ("EXTERNAL_IP", "192.0.2.1"),
            ("ACCEPT_LEGACY_ADVERT_DATES", "1"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert!(
        !args.iter().any(|a| a == "--reject-legacy-advert-dates"),
        "{args:?}"
    );
}

#[test]
pub fn non_relay_start_does_not_reject_legacy_advert_dates() {
    let h = Harness::new();
    let out = h.run("docker_start.sh", "BINGLE_CLI", &[]);
    assert!(out.status.success(), "script failed: {}", printed(&out));
    assert!(!h.args().iter().any(|a| a == "--reject-legacy-advert-dates"));
}

#[test]
pub fn non_relay_start_does_not_pass_static_ip6() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("EXTERNAL_IP", "192.0.2.1"),
            ("EXTERNAL_IP6", "2600:1f18::7"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    assert!(!h.args().iter().any(|a| a == "--static-ip6"));
}

#[test]
pub fn start_passes_dtls13_accept_when_set() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("RELAY", "1"),
            ("EXTERNAL_IP", "192.0.2.1"),
            ("DTLS13_ACCEPT", "1"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    let args = h.args();
    assert!(args.iter().any(|a| a == "--dtls13-accept"), "{args:?}");
}

#[test]
pub fn start_leaves_out_dtls13_accept_by_default() {
    let h = Harness::new();
    let out = h.run(
        "docker_start.sh",
        "BINGLE_CLI",
        &[
            ("RELAY", "1"),
            ("EXTERNAL_IP", "192.0.2.1"),
            ("DTLS13_ACCEPT", "0"),
        ],
    );
    assert!(out.status.success(), "script failed: {}", printed(&out));
    assert!(!h.args().iter().any(|a| a == "--dtls13-accept"));
}
