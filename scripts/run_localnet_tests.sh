#!/usr/bin/env bash
# scripts/run_localnet_tests.sh
#
# Purpose: run the localnet integration suite locally, the way integration-tests.yml runs it in
# continuous integration (CI): the bingle_core and bingle_cli `integration` targets under nextest's
# `integration` profile, with the store-and-forward cases (issue #767).
#
# Usage:
#   scripts/run_localnet_tests.sh [nextest arguments...]
#
# Extra arguments go to `cargo nextest run`, for example a filter:
#   scripts/run_localnet_tests.sh -E 'test(store_and_forward_e2e)'
#
# Before running, it starts algokit localnet if it's down and waits for algod (port 4001) and the
# indexer (port 8980), and it checks for the pinned sw-node and the compiled dapp artifacts. Each
# missing prerequisite fails the script with the command that fixes it: the localnet cases skip, and
# so pass, when localnet is unreachable, so running without one would look like a pass. A run that
# selects no tests fails too.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$REPO_ROOT"

WORKFLOW=.github/workflows/integration-tests.yml
ARTIFACT_DIR=dapp_projects/smart_contracts/artifacts/bingle_dapp

fail() {
    echo "ERROR: $*" >&2
    exit 1
}

command -v algokit > /dev/null || fail "algokit not found. Install it with: pipx install algokit"
command -v cargo-nextest > /dev/null || fail "cargo-nextest not found. Install it with: cargo install cargo-nextest --locked"
command -v nc > /dev/null || fail "nc (netcat) not found; it's used to wait for localnet's ports"

# The sw-node pin lives in the workflow, so CI and this script can't drift apart.
SW_NODE_VERSION=$(sed -n 's/^ *SW_NODE_VERSION: *"\([^"]*\)".*/\1/p' "$WORKFLOW" | head -n 1)
[ -n "$SW_NODE_VERSION" ] || fail "couldn't read SW_NODE_VERSION from $WORKFLOW"
SW_NODE_INSTALL="cargo install sidewinder-node --version $SW_NODE_VERSION --locked --force"
command -v sw-node > /dev/null || fail "sw-node not found. Install it with: $SW_NODE_INSTALL"
INSTALLED_SW_NODE=$(sw-node --version 2>/dev/null | awk '{print $2}')
[ "$INSTALLED_SW_NODE" = "$SW_NODE_VERSION" ] || fail "sw-node is ${INSTALLED_SW_NODE:-unknown}, CI pins $SW_NODE_VERSION. Install the pinned one with: $SW_NODE_INSTALL"

for artifact in BingleDapp.approval.teal BingleDapp.clear.teal BingleDapp.arc56.json; do
    [ -f "$ARTIFACT_DIR/$artifact" ] || fail "$ARTIFACT_DIR/$artifact is missing. Build the dapp with: scripts/build_dapp.sh --no-schema-check"
done

localnet_up() {
    nc -z localhost 4001 > /dev/null 2>&1 && nc -z localhost 8980 > /dev/null 2>&1
}

if localnet_up; then
    echo "Localnet is up."
else
    echo "Starting algokit localnet..."
    algokit localnet start
    for _ in $(seq 1 60); do
        localnet_up && break
        sleep 2
    done
    localnet_up || fail "localnet isn't reachable on ports 4001 (algod) and 8980 (indexer). Check it with: algokit localnet status"
fi

# The same command as integration-tests.yml's "Run integration tests" step. --no-tests=fail makes a
# filter that selects nothing an error rather than a pass.
echo "Running the localnet integration suite..."
cargo nextest run --profile integration --no-fail-fast --no-tests=fail -p bingle_core -p bingle_cli --features bingle_cli/sidewinder_localnet --test integration "$@"
