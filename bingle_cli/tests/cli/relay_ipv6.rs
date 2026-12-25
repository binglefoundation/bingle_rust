// Tests for the IPv6 step of aws/deploy_relay.sh (issue #502): redeploying an ec2 relay gives the
// instance's primary network interface an IPv6 address when its subnet has an IPv6 block and the
// interface has none, before the new relay task starts, so docker_start.sh finds the address.
//
// Each test runs the real aws/deploy_relay.sh --redeploy-only --no-build (and so the real
// aws/lib/changeset.sh and aws/lib/ec2_ipv6.sh) from the repository root, with stub `aws` and
// `docker` programs on PATH. The stub `aws` answers every query a redeploy makes and logs the calls
// that change something: "assign <eni>", "execute <stack>" (the change set that replaces the task),
// and "restart <service>" (a forced new deployment). Nothing reaches AWS.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

pub const STACK: &str = "bingle-relay-test";
const ENI: &str = "eni-0123456789abcdef0";
const IMAGE: &str = "111111111111.dkr.ecr.us-east-1.amazonaws.com/bingle-relay@sha256:bbbb";

/// The stack is ec2 (STUB_MODE=ec2: it has an InstanceType) or express. Its instance's interface
/// has STUB_ENI_IPV6 IPv6 addresses, and its subnet's IPv6 block is STUB_SUBNET_IPV6 ("None" for
/// none). The service's primary deployment changes once the change set executes.
const STUB_AWS: &str = r#"#!/usr/bin/env bash
args="$*"
query=""
for ((i = 1; i <= $#; i++)); do
  [[ "${!i}" == --query ]] && { j=$((i + 1)); query=${!j}; }
done
case "$1 $2" in
  "configure get") echo us-east-1 ;;
  "sts get-caller-identity") echo 111111111111 ;;
  "cloudformation describe-stacks")
    if [[ "$query" == *InstanceType* ]]; then
      if [[ "$STUB_MODE" == ec2 ]]; then echo t4g.micro; else echo None; fi
    elif [[ "$query" == *NodeFile* ]]; then
      echo "$STUB_NODE_FILE"
    elif [[ "$args" == *"--output json"* ]]; then
      cat "$STUB_FIXTURES/stack.json"
    fi ;;
  "cloudformation describe-stack-resource")
    case "$args" in
      *ECSAutoScalingGroup*) echo "$STUB_STACK-ECSAutoScalingGroup-ABC" ;;
      *ECSCluster*) echo "$STUB_STACK-Cluster" ;;
      *RelayService*) echo relay-service ;;
      *) exit 1 ;;
    esac ;;
  "cloudformation get-template-summary") cat "$STUB_FIXTURES/template_summary.json" ;;
  "cloudformation describe-change-set") cat "$STUB_FIXTURES/image_only.json" ;;
  "cloudformation execute-change-set") echo "execute $STUB_STACK" >>"$STUB_LOG"; touch "$STUB_STATE/executed" ;;
  "cloudformation create-change-set"|"cloudformation wait"|"cloudformation delete-change-set") ;;
  "ecr describe-repositories"|"ecr get-login-password") ;;
  "ecr describe-images") echo sha256:bbbb ;;
  "ecs describe-services")
    if [[ "$query" == *"length(deployments)"* ]]; then
      printf '1\tCOMPLETED\t1\t1\ttask-def-2\n'
    elif [[ -f "$STUB_STATE/executed" ]]; then
      echo deployment-2
    else
      echo deployment-1
    fi ;;
  "ecs update-service") echo "restart relay-service" >>"$STUB_LOG"; echo deployment-3 ;;
  "ecs wait") ;;
  "ecs describe-task-definition") echo "$STUB_IMAGE" ;;
  "autoscaling describe-auto-scaling-groups")
    echo "describe-asg" >>"$STUB_LOG"
    echo i-0d55d0ab5326db2d0 ;;
  "ec2 describe-instances") printf '%s\tsubnet-0aaa\t%s\n' "$STUB_ENI" "$STUB_ENI_IPV6" ;;
  "ec2 describe-subnets") echo "$STUB_SUBNET_IPV6" ;;
  "ec2 assign-ipv6-addresses")
    eni=""
    for ((i = 1; i <= $#; i++)); do
      [[ "${!i}" == --network-interface-id ]] && { j=$((i + 1)); eni=${!j}; }
    done
    echo "assign $eni" >>"$STUB_LOG"
    [[ "${STUB_ASSIGN_FAILS:-0}" != 1 ]] || { echo "An error occurred (UnauthorizedOperation)" >&2; exit 254; } ;;
  *) echo "stub aws: unexpected call: $args" >&2; exit 1 ;;
esac
exit 0
"#;

fn write_exe(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The deploy harness, shared with relay_dtls13.rs. `node_file` is the stack's NodeFile.
pub struct Deploy {
    dir: TempDir,
    mode: &'static str,
    eni_ipv6: u32,
    subnet_ipv6: &'static str,
    assign_fails: bool,
    pub node_file: &'static str,
}

impl Default for Deploy {
    fn default() -> Self {
        Self::new()
    }
}

impl Deploy {
    /// An ec2 stack whose interface has no IPv6 address, on a subnet with an IPv6 block.
    pub fn new() -> Deploy {
        let dir = tempfile::tempdir().expect("tempdir");
        for sub in ["stubs", "state", "tmp"] {
            fs::create_dir_all(dir.path().join(sub)).expect("mkdir");
        }
        write_exe(&dir.path().join("stubs/aws"), STUB_AWS);
        write_exe(
            &dir.path().join("stubs/docker"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        fs::write(dir.path().join("log"), "").expect("write log");
        Deploy {
            dir,
            mode: "ec2",
            eni_ipv6: 0,
            subnet_ipv6: "2600:1f18:abcd:1200::/64",
            assign_fails: false,
            node_file: "/app/nodely_staging_testnet_node.json",
        }
    }

    pub fn run(&self, extra: &[&str]) -> Output {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let path = format!(
            "{}:{}",
            self.dir.path().join("stubs").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg("aws/deploy_relay.sh")
            .args([
                "--redeploy-only",
                "--no-build",
                "--handle",
                "test",
                "--stack-name",
                STACK,
                "--region",
                "us-east-1",
                "--tag",
                "0.1.1-b1.abc1234",
            ])
            .args(extra)
            .current_dir(&root)
            .env("PATH", path)
            .env("TMPDIR", self.dir.path().join("tmp"))
            .env("IPV6_SETTLE_SECONDS", "0")
            .env_remove("CS_REPORT")
            .env_remove("CS_APPROVED")
            .env("STUB_MODE", self.mode)
            .env("STUB_STACK", STACK)
            .env("STUB_ENI", ENI)
            .env("STUB_ENI_IPV6", self.eni_ipv6.to_string())
            .env("STUB_SUBNET_IPV6", self.subnet_ipv6)
            .env(
                "STUB_ASSIGN_FAILS",
                if self.assign_fails { "1" } else { "0" },
            )
            .env("STUB_IMAGE", IMAGE)
            .env("STUB_NODE_FILE", self.node_file)
            .env("STUB_LOG", self.dir.path().join("log"))
            .env("STUB_STATE", self.dir.path().join("state"))
            .env(
                "STUB_FIXTURES",
                root.join("scripts/tests/fixtures/changeset"),
            )
            .output()
            .expect("run deploy_relay.sh")
    }

    pub fn log(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("log"))
            .expect("read log")
            .lines()
            .map(str::to_string)
            .collect()
    }
}

pub fn printed(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
pub fn an_interface_without_ipv6_gets_an_address_before_the_task_restarts() {
    let deploy = Deploy::new();
    let out = deploy.run(&[]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert_eq!(
        deploy.log(),
        vec![
            "describe-asg".to_string(),
            format!("assign {ENI}"),
            format!("execute {STACK}"),
        ],
        "the address is assigned before the change set replaces the task: {text}"
    );
    assert!(text.contains("assigning one"), "{text}");
}

#[test]
pub fn an_interface_that_has_ipv6_is_left_alone() {
    let mut deploy = Deploy::new();
    deploy.eni_ipv6 = 1;
    let out = deploy.run(&[]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert!(
        !deploy.log().iter().any(|l| l.starts_with("assign")),
        "{:?}",
        deploy.log()
    );
    assert!(text.contains("already has an IPv6 address"), "{text}");
    assert!(deploy.log().contains(&format!("execute {STACK}")));
}

#[test]
pub fn a_subnet_without_ipv6_assigns_nothing() {
    let mut deploy = Deploy::new();
    deploy.subnet_ipv6 = "None";
    let out = deploy.run(&[]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert!(
        !deploy.log().iter().any(|l| l.starts_with("assign")),
        "{:?}",
        deploy.log()
    );
    assert!(text.contains("has no IPv6 block"), "{text}");
}

#[test]
pub fn a_dry_run_prints_the_assignment_and_makes_none() {
    let deploy = Deploy::new();
    let out = deploy.run(&["--dry-run"]);
    let text = printed(&out);
    assert!(out.status.success(), "the dry run failed: {text}");
    assert_eq!(
        deploy.log(),
        vec!["describe-asg"],
        "nothing assigned or executed: {text}"
    );
    assert!(
        text.contains(&format!("Dry run: would assign an IPv6 address to {ENI}")),
        "{text}"
    );
}

#[test]
pub fn an_express_relay_is_untouched() {
    let mut deploy = Deploy::new();
    deploy.mode = "express";
    let out = deploy.run(&["--express"]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert_eq!(
        deploy.log(),
        vec![format!("execute {STACK}")],
        "no instance lookup and no assignment: {text}"
    );
}

#[test]
pub fn a_failed_assignment_warns_and_the_relay_still_rolls() {
    let mut deploy = Deploy::new();
    deploy.assign_fails = true;
    let out = deploy.run(&[]);
    let text = printed(&out);
    assert!(out.status.success(), "the redeploy failed: {text}");
    assert!(
        text.contains("the relay stays IPv4-only"),
        "the failure is reported: {text}"
    );
    assert!(deploy.log().contains(&format!("execute {STACK}")));
}
