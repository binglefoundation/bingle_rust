#!/usr/bin/env bash
# scripts/natlab_matrix.sh
#
# Purpose: run bingle_cli through each network configuration a natlab lab router offers, and in
# mid-session network changes, and check what the engine reports (#709). natlab is a Raspberry Pi
# Wi-Fi router whose IP configuration is a setting; its lab client is a network namespace on the
# Pi that gets exactly what a phone on the lab's Wi-Fi gets, so bingle_cli needs no Docker or VPN.
#
# Usage:
#   scripts/natlab_matrix.sh --host <user@pi> --handle <handle> --passphrase-file <file> [--expect <file>] [--seconds <n>] [--only <name,...>] [--binary <path>] [--node-file <file>] [--aws <natlab checkout>] [--cli-args '<flags>']
#
#   --host             the natlab Pi, for ssh (key login, with passwordless sudo for natlab)
#   --handle           a TestNet account used only for this test (one account on two devices
#                      misroutes messages), and --passphrase-file the file holding its phrase alone
#   --expect           what each preset should give on this uplink (default scripts/natlab/expect_starlink.conf)
#   --seconds          how long bingle_cli runs in each preset (default 120)
#   --only             a comma-separated subset of: dual v4only v6only nat64 symmetric
#                      aws-open aws-restricted aws-portrestricted aws-symmetric
#                      v4-lost-and-back (#707) network-gone (#706) network-gone-v6 (#720)
#                      v6-lost (#689) move-to-aws-open (#721, needs --aws)
#   --binary           an aarch64 Linux bingle_cli to use instead of building this checkout; the run
#                      prints the commit it was built from, and stops before any preset if it
#                      doesn't accept every --cli-args flag
#   --node-file        the Algorand node file (default nodely_staging_testnet_node.json); TestNet only
#   --aws              a natlab checkout: bring its AWS entry node up first (aws/natlab_aws.sh up, about
#                      5 minutes, using the shell's AWS credentials) and take it down when the run ends,
#                      however it ends. The aws-* presets run only when an entry node is attached; without
#                      one they are skipped.
#   --cli-args         further bingle_cli run flags for every preset, space-separated, for example
#                      '--dtls13-accept --dtls13-originate' (#770); letters, digits and - = . , : / only
#
# It builds bingle_cli from this checkout as a static aarch64-unknown-linux-musl binary (cargo
# zigbuild), copies it to ~/natlab-bingle on the Pi with the node file, the expectations and
# scripts/natlab/matrix_remote.sh, and runs that. bingle_cli uses its built-in STUN list, as the app
# does, so the run also checks that list in each configuration (#695). The passphrase goes to the
# Pi on ssh's standard input, into /dev/shm/natlab-bingle, and is deleted when the run ends; it is never
# on a command line. Prints one RESULT line per preset and scenario, copies the logs to
# tmp/natlab_matrix/<time>/, and exits non-zero if anything failed. Takes about 20 minutes for all,
# and about 35 with --aws.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TARGET=aarch64-unknown-linux-musl
REMOTE_DIR=natlab-bingle
HOST="" HANDLE="" PASSPHRASE_FILE="" BINARY="" AWS_NATLAB=""
EXPECT_FILE=$REPO_ROOT/scripts/natlab/expect_starlink.conf
NODE_FILE=$REPO_ROOT/nodely_staging_testnet_node.json
SECS=120
ONLY=all
CLI_ARGS=

die() { echo "natlab_matrix: $*" >&2; exit 1; }
usage() { sed -n '/^# Usage:/,/^# It builds/p' "${BASH_SOURCE[0]}" | sed '$d; s/^# \{0,1\}//'; exit "${1:-0}"; }

while [[ $# -gt 0 ]]; do
  case $1 in
    --host) HOST=${2:-}; shift 2 ;;
    --handle) HANDLE=${2:-}; shift 2 ;;
    --passphrase-file) PASSPHRASE_FILE=${2:-}; shift 2 ;;
    --expect) EXPECT_FILE=${2:-}; shift 2 ;;
    --seconds) SECS=${2:-}; shift 2 ;;
    --only) ONLY=${2:-}; shift 2 ;;
    --binary) BINARY=${2:-}; shift 2 ;;
    --node-file) NODE_FILE=${2:-}; shift 2 ;;
    --aws) AWS_NATLAB=${2:-}; shift 2 ;;
    --cli-args) CLI_ARGS=${2:-}; shift 2 ;;
    -h | --help) usage 0 ;;
    *) usage 1 ;;
  esac
done

[[ -n $HOST ]] || die "--host <user@pi> is required"
# The flags travel to the Pi inside an ssh command line, so keep them to characters that need no quoting.
[[ $CLI_ARGS =~ ^[-a-zA-Z0-9=.,:/\ ]*$ ]] || die "--cli-args may hold only letters, digits, spaces and - = . , : /"
[[ -n $HANDLE ]] || die "--handle <handle> is required"
[[ -n $PASSPHRASE_FILE && -r $PASSPHRASE_FILE ]] || die "--passphrase-file <a readable file holding the phrase> is required"
[[ -r $EXPECT_FILE ]] || die "no expectations file $EXPECT_FILE"
[[ -r $NODE_FILE ]] || die "no node file $NODE_FILE"
grep -qi testnet <<<"$(basename "$NODE_FILE")" || die "the node file must be a TestNet one: this test registers and runs an account"
[[ $SECS =~ ^[0-9]+$ && $SECS -ge 60 ]] || die "--seconds is a whole number, at least 60 (STUN and the triangle test take about 30 s)"
if [[ $ONLY != all ]]; then
  for name in ${ONLY//,/ }; do
    [[ " dual v4only v6only nat64 symmetric aws-open aws-restricted aws-portrestricted aws-symmetric v4-lost-and-back network-gone network-gone-v6 v6-lost move-to-aws-open " == *" $name "* ]] || die "unknown --only name: $name"
  done
fi
AWS_SCRIPT=""
if [[ -n $AWS_NATLAB ]]; then
  AWS_SCRIPT=$AWS_NATLAB/aws/natlab_aws.sh
  [[ -x $AWS_SCRIPT ]] || die "--aws: no aws/natlab_aws.sh in $AWS_NATLAB"
  aws sts get-caller-identity >/dev/null 2>&1 || die "--aws: no AWS credentials in this shell (for example, set AWS_PROFILE and run aws sso login)"
fi

ssh -o BatchMode=yes "$HOST" 'sudo -n /usr/local/sbin/natlab help 2>/dev/null | grep -q "natlab client"' || die "$HOST has no natlab with the client command, or no passwordless sudo for it"

if [[ -z $BINARY ]]; then
  echo "==> building bingle_cli for $TARGET (release)"
  (cd "$REPO_ROOT" && NO_COLOR=1 cargo zigbuild --release -p bingle_cli --bin bingle_cli --target "$TARGET")
  BINARY=$REPO_ROOT/target/$TARGET/release/bingle_cli
fi
[[ -x $BINARY ]] || die "no bingle_cli binary at $BINARY"

echo "==> copying bingle_cli and the test files to $HOST:$REMOTE_DIR"
ssh -o BatchMode=yes "$HOST" "mkdir -p $REMOTE_DIR"
scp -q "$BINARY" "$HOST:$REMOTE_DIR/bingle_cli"
scp -q "$NODE_FILE" "$HOST:$REMOTE_DIR/node.json"
scp -q "$EXPECT_FILE" "$HOST:$REMOTE_DIR/expect.conf"
scp -q "$REPO_ROOT/scripts/natlab/matrix_remote.sh" "$HOST:$REMOTE_DIR/matrix_remote.sh"

# Before the AWS entry node and the presets, check that this bingle_cli knows every --cli-args flag:
# one it doesn't know makes every preset fail after its full wait (a stale --binary did, #785).
# `run` parses all its options before it does anything else, so a final option no bingle_cli knows
# shows the flags before it were accepted. The startup line names the commit the binary was built from.
ARG_CHECK=--natlab-arg-check
check_out=$(ssh -o BatchMode=yes "$HOST" "cd /tmp && \$HOME/$REMOTE_DIR/bingle_cli run --handle natlab-arg-check $CLI_ARGS $ARG_CHECK 2>&1" || true)
built_from=$(sed -n 's/.*(git \([0-9a-f]*\),.*/\1/p' <<<"$check_out" | head -1)
echo "==> bingle_cli was built from ${built_from:-an unknown commit}"
if ! grep -q -- "Unknown option: $ARG_CHECK" <<<"$check_out"; then
  die "bingle_cli doesn't accept --cli-args '$CLI_ARGS':"$'\n'"$(grep -m1 -i 'error' <<<"$check_out")"
fi
head_commit=$(git -C "$REPO_ROOT" rev-parse HEAD)
[[ -z $built_from || $built_from == "$head_commit" ]] || echo "==> note: this checkout is at $head_commit, not the commit the binary was built from"

AWS_UP=0
# shellcheck disable=SC2329 # invoked by the EXIT trap
cleanup() {
  ssh -o BatchMode=yes "$HOST" 'rm -rf /dev/shm/natlab-bingle' 2>/dev/null || true
  if [[ $AWS_UP == 1 ]]; then
    echo "==> taking the AWS entry node down"
    "$AWS_SCRIPT" down --host "$HOST" || echo "natlab_matrix: the AWS entry node did not come down: run $AWS_SCRIPT down --host $HOST" >&2
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM
ssh -o BatchMode=yes "$HOST" 'umask 077 && mkdir -p /dev/shm/natlab-bingle && cat > /dev/shm/natlab-bingle/phrase.master' <"$PASSPHRASE_FILE"

if [[ -n $AWS_SCRIPT ]]; then
  echo "==> bringing the AWS entry node up (about 5 minutes)"
  AWS_UP=1
  "$AWS_SCRIPT" up --host "$HOST"
fi

echo "==> running the matrix as $HANDLE, ${SECS} s per preset, names: $ONLY"
status=0
ssh -o BatchMode=yes "$HOST" "bash $REMOTE_DIR/matrix_remote.sh \"\$HOME/$REMOTE_DIR\" '$HANDLE' $SECS '$ONLY' '$CLI_ARGS'" || status=$?

out=$REPO_ROOT/tmp/natlab_matrix/$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$out"
scp -q "$HOST:$REMOTE_DIR/logs/*.log" "$out/" 2>/dev/null || true
echo "==> logs in $out"
exit "$status"
