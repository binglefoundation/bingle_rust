#!/usr/bin/env bash
# scripts/natlab_matrix.sh
#
# Purpose: run bingle_cli through each network configuration a natlab lab router offers, and in
# mid-session network changes, and check what the engine reports (#709). natlab is a Raspberry Pi
# Wi-Fi router whose IP configuration is a setting; its lab client is a network namespace on the
# Pi that gets exactly what a phone on the lab's Wi-Fi gets, so bingle_cli needs no Docker or VPN.
#
# Usage:
#   scripts/natlab_matrix.sh --host <user@pi> --handle <handle> --passphrase-file <file> [--expect <file>] [--seconds <n>] [--only <name,...>] [--binary <path>] [--node-file <file>]
#
#   --host             the natlab Pi, for ssh (key login, with passwordless sudo for natlab)
#   --handle           a TestNet account used only for this test (one account on two devices
#                      misroutes messages), and --passphrase-file the file holding its phrase alone
#   --expect           what each preset should give on this uplink (default scripts/natlab/expect_starlink.conf)
#   --seconds          how long bingle_cli runs in each preset (default 120)
#   --only             a comma-separated subset of: dual v4only v6only nat64 symmetric
#                      v4-lost-and-back (#707) network-gone (#706) v6-lost (#689)
#   --binary           an aarch64 Linux bingle_cli to use instead of building this checkout
#   --node-file        the Algorand node file (default nodely_staging_testnet_node.json); TestNet only
#
# It builds bingle_cli from this checkout as a static aarch64-unknown-linux-musl binary (cargo
# zigbuild), copies it to ~/natlab-bingle on the Pi with the node file, stunservers.txt, the
# expectations and scripts/natlab/matrix_remote.sh, and runs that. The passphrase goes to the Pi on
# ssh's standard input, into /dev/shm/natlab-bingle, and is deleted when the run ends; it is never
# on a command line. Prints one RESULT line per preset and scenario, copies the logs to
# tmp/natlab_matrix/<time>/, and exits non-zero if anything failed. Takes about 20 minutes for all.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TARGET=aarch64-unknown-linux-musl
REMOTE_DIR=natlab-bingle
HOST="" HANDLE="" PASSPHRASE_FILE="" BINARY=""
EXPECT_FILE=$REPO_ROOT/scripts/natlab/expect_starlink.conf
NODE_FILE=$REPO_ROOT/nodely_staging_testnet_node.json
SECS=120
ONLY=all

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
    -h | --help) usage 0 ;;
    *) usage 1 ;;
  esac
done

[[ -n $HOST ]] || die "--host <user@pi> is required"
[[ -n $HANDLE ]] || die "--handle <handle> is required"
[[ -n $PASSPHRASE_FILE && -r $PASSPHRASE_FILE ]] || die "--passphrase-file <a readable file holding the phrase> is required"
[[ -r $EXPECT_FILE ]] || die "no expectations file $EXPECT_FILE"
[[ -r $NODE_FILE ]] || die "no node file $NODE_FILE"
grep -qi testnet <<<"$(basename "$NODE_FILE")" || die "the node file must be a TestNet one: this test registers and runs an account"
[[ $SECS =~ ^[0-9]+$ && $SECS -ge 60 ]] || die "--seconds is a whole number, at least 60 (STUN and the triangle test take about 30 s)"
if [[ $ONLY != all ]]; then
  for name in ${ONLY//,/ }; do
    [[ " dual v4only v6only nat64 symmetric v4-lost-and-back network-gone v6-lost " == *" $name "* ]] || die "unknown --only name: $name"
  done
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
scp -q "$REPO_ROOT/stunservers.txt" "$HOST:$REMOTE_DIR/stunservers.txt"
scp -q "$EXPECT_FILE" "$HOST:$REMOTE_DIR/expect.conf"
scp -q "$REPO_ROOT/scripts/natlab/matrix_remote.sh" "$HOST:$REMOTE_DIR/matrix_remote.sh"

# shellcheck disable=SC2329 # invoked by the EXIT trap
cleanup() { ssh -o BatchMode=yes "$HOST" 'rm -rf /dev/shm/natlab-bingle' 2>/dev/null || true; }
trap cleanup EXIT
ssh -o BatchMode=yes "$HOST" 'umask 077 && mkdir -p /dev/shm/natlab-bingle && cat > /dev/shm/natlab-bingle/phrase.master' <"$PASSPHRASE_FILE"

echo "==> running the matrix as $HANDLE, ${SECS} s per preset, names: $ONLY"
status=0
ssh -o BatchMode=yes "$HOST" "bash $REMOTE_DIR/matrix_remote.sh \"\$HOME/$REMOTE_DIR\" '$HANDLE' $SECS '$ONLY'" || status=$?

out=$REPO_ROOT/tmp/natlab_matrix/$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$out"
scp -q "$HOST:$REMOTE_DIR/logs/*.log" "$out/" 2>/dev/null || true
echo "==> logs in $out"
exit "$status"
