#!/usr/bin/env bash
# Roll a network's relays onto one commit, and record what each network runs (issue #399).
#
#   scripts/roll_relays.sh --dry-run          # the pre-flight alone: check everything and show each
#                                             # stack's change set, then delete it; change no stack
#   scripts/roll_relays.sh                    # roll every relay in the inventory
#   scripts/roll_relays.sh --yes              # roll without asking, even when a change set goes
#                                             # beyond the expected task definition and service update
#   scripts/roll_relays.sh --check-relays RELAY_CLIENT
#         after the roll, also run `bingle_cli checkrelays` as that account (a file name in
#         BINGLE_ACCOUNTS_DIR, without .json) and require it to pass
#   scripts/roll_relays.sh --check-inventory <file>
#         parse and print an inventory file, then exit (no AWS or git needed)
#   scripts/roll_relays.sh --allow-earlier    # TestNet: roll an earlier staging commit on purpose
#   scripts/roll_relays.sh --force            # roll even though the network already runs this commit
#   scripts/roll_relays.sh --dtls13-accept 1  # also set every relay stack's Dtls13Accept, so the
#                                             # relays answer DTLS 1.3 as well as 1.2 (#770); 0 turns
#                                             # it off. Left out, each stack keeps its value. With
#                                             # --force it changes the setting on the commit the
#                                             # network already runs. 1 is refused on
#                                             # MainNet: TestNet field tests only (#762)
#
# Run it after `source ~/.config/bingle/bingle_env.sh testnet|mainnet`, which signs in to AWS and
# sets BINGLE_NETWORK and BINGLE_RELAYS_FILE. The relays come from that inventory file (the format
# is aws/relays.example.env); this repository names no relay of its own.
#
# What it rolls:
#   testnet  the commit checked out here, which must be the head of origin/staging (an earlier
#            staging commit only with --allow-earlier, #546)
#   mainnet  the commit checked out here, which must be origin/deployed and carry its vX.Y.Z tag
# Before anything changes it prints the commit the network runs now (its latest successful
# deployment record) and the one it will run, and it stops if they are the same unless --force.
# The tree must be clean, because the image is built from this checkout.
#
# The relay image is built once, as bingle-relay:<tag>; every relay runs the same image, since its
# handle and passphrase come from its stack. Each relay is then rolled in inventory order with
# aws/deploy_relay.sh --redeploy-only --no-build, then health-gated: the relay must log a start of
# this commit's build within START_TIMEOUT seconds, and no RELAY STARTUP ABORTED. The first relay
# that fails stops the roll, so the rest keep their old image. A relay already on this image and
# template is restarted on it, so re-running is safe.
#
# Each redeploy applies the template in this checkout (aws/relay_stack.yaml or
# aws/relay_express.yaml, by the relay's mode) along with the new image, keeping every other stack parameter, so template changes ship with the roll (#528). It
# goes through a CloudFormation change set. One that only replaces the task definition and updates
# the service is expected; anything else (IAM, networking, another replacement, an added or removed
# resource) needs review. The passphrase stays in the stack's Secrets Manager secret.
#
# For an ec2 relay, deploy_relay.sh also gives the instance's network interface an IPv6 address
# before the task is replaced, when the subnet has IPv6 and the interface has none (an instance
# launched before the stack became dual stack, #502; aws/lib/ec2_ipv6.sh). The pre-flight's dry run
# prints the assignment it would make.
#
# Pre-flight (#548): before it builds or changes anything, the roll creates, prints and deletes every
# relay stack's change set (with its gateway's image, where it runs one), as --dry-run does. A stack
# that cannot be previewed stops the roll. It then lists the stacks whose change sets need review and asks once whether to
# roll them all; a refusal changes no stack, and --yes answers yes. During the roll a stack whose
# real change set has only the review changes approved at the start executes without asking again;
# one with a change that was not approved (the image digest is only final after the push) stops at a
# y/N prompt for that stack, and a refusal there fails the roll like a failed deploy.
#
# On MainNet the inventory can also name the email gateway (GATEWAY lines, #489; there is no TestNet
# gateway, so a TestNet inventory may not have one). The gateway runs in its relay's task (#672), so
# it rolls with that relay (#718): its image is built once, as bingle-gateway:<tag>, alongside the
# relay image, and the relay's step passes aws/deploy_relay.sh --gateway-tag, which changes the relay
# stack's ImageUri and GatewayImageUri in one change set. The service rolls once, and the relay
# restarts once. The step checks the relay and both gateway containers run the pushed images, then
# health-gates both: the relay and logclient must each log a start of this commit's build. A gateway
# that fails fails the roll there, like its relay. Its recipient, sender and other settings are kept,
# and the gateway stack itself changes only on a full deploy (aws/deploy_gateway.sh).
#
# The roll is recorded as a GitHub deployment in the `testnet` or `mainnet` environment, with its
# outcome. That record says which commit each network runs, and the release reads it (#399). The
# record holds only the commit, version, image tag and relay and gateway counts: bingle_rust is
# public, so no AWS account, stack name or relay handle goes into it.
#
# Env: START_TIMEOUT (300s), GH_REPO (binglefoundation/bingle_rust), BINGLE_NO_RECORD=1 (skip the
# GitHub deployment record, e.g. when gh has no deployments permission).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# An inventory path is relative to where the script was run, not the repository root.
CALLER_DIR=$PWD
cd "$REPO_ROOT"

GH_REPO=${GH_REPO:-binglefoundation/bingle_rust}
# The image repository deploy_relay.sh pushes to by default.
IMAGE_REPO=bingle-relay
# The image repository deploy_gateway.sh pushes to by default.
GATEWAY_IMAGE_REPO=bingle-gateway
START_TIMEOUT=${START_TIMEOUT:-300}

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
ok()   { printf '    \033[1;32mok\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarn:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# ── inventory ─────────────────────────────────────────────────────────
# The inventory is data, read line by line and never sourced: RELAY repeats, and its values hold
# spaces. Sets INV_NETWORK, INV_ACCOUNT and the parallel arrays R_HANDLE, R_STACK, R_REGION, R_MODE,
# R_NODE_FILE, one entry per RELAY line in file order, and G_STACK, G_RELAY_STACK, G_REGION, one per
# GATEWAY line.
parse_inventory() { # <file>
  local file=$1 line n=0 rest extra
  [[ "$file" == /* ]] || file="$CALLER_DIR/$file"
  local handle stack region mode node_file relay_stack
  [[ -f "$file" ]] || die "relay inventory '$file' not found"
  INV_NETWORK="" INV_ACCOUNT=""
  R_HANDLE=() R_STACK=() R_REGION=() R_MODE=() R_NODE_FILE=()
  G_STACK=() G_RELAY_STACK=() G_REGION=()
  while IFS= read -r line || [[ -n "$line" ]]; do
    n=$((n + 1))
    line=${line%$'\r'}
    case "$line" in
      ''|'#'*) continue ;;
      NETWORK=*)
        [[ -z "$INV_NETWORK" ]] || die "$file:$n: NETWORK given twice"
        INV_NETWORK=${line#NETWORK=} ;;
      ACCOUNT_ID=*)
        [[ -z "$INV_ACCOUNT" ]] || die "$file:$n: ACCOUNT_ID given twice"
        INV_ACCOUNT=${line#ACCOUNT_ID=}
        [[ "$INV_ACCOUNT" =~ ^[0-9]{12}$ ]] || die "$file:$n: ACCOUNT_ID must be a 12-digit AWS account id" ;;
      RELAY=*)
        rest=${line#RELAY=}
        extra=""
        read -r handle stack region mode node_file extra <<< "$rest"
        [[ -n "$node_file" && -z "$extra" ]] \
          || die "$file:$n: a RELAY line has five fields: <handle> <stack name> <region> <ec2|express> <in-container node file>"
        [[ "$mode" == ec2 || "$mode" == express ]] || die "$file:$n: mode must be ec2 or express, not '$mode'"
        [[ "$node_file" == /app/* ]] || die "$file:$n: the node file is the path inside the container (/app/...), not '$node_file'"
        R_HANDLE+=("$handle") R_STACK+=("$stack") R_REGION+=("$region") R_MODE+=("$mode") R_NODE_FILE+=("$node_file") ;;
      GATEWAY=*)
        rest=${line#GATEWAY=}
        extra=""
        read -r stack relay_stack region extra <<< "$rest"
        [[ -n "$region" && -z "$extra" ]] \
          || die "$file:$n: a GATEWAY line has three fields: <gateway stack name> <relay stack name> <region>"
        G_STACK+=("$stack") G_RELAY_STACK+=("$relay_stack") G_REGION+=("$region") ;;
      *) die "$file:$n: unrecognised line (expected NETWORK=, ACCOUNT_ID=, RELAY=, GATEWAY= or a # comment): $line" ;;
    esac
  done < "$file"
  [[ "$INV_NETWORK" == testnet || "$INV_NETWORK" == mainnet ]] || die "$file: NETWORK must be testnet or mainnet (got '${INV_NETWORK}')"
  [[ -n "$INV_ACCOUNT" ]] || die "$file: ACCOUNT_ID is missing"
  [[ ${#R_HANDLE[@]} -gt 0 ]] || die "$file: no RELAY lines"
  [[ ${#G_STACK[@]} -eq 0 || "$INV_NETWORK" == mainnet ]] \
    || die "$file: GATEWAY lines are for MainNet only; there is no $INV_NETWORK gateway"
  local i j found
  for ((i = 0; i < ${#R_STACK[@]}; i++)); do
    for ((j = i + 1; j < ${#R_STACK[@]}; j++)); do
      [[ "${R_STACK[i]}/${R_REGION[i]}" != "${R_STACK[j]}/${R_REGION[j]}" ]] || die "$file: stack ${R_STACK[i]} in ${R_REGION[i]} is listed twice"
      [[ "${R_HANDLE[i]}" != "${R_HANDLE[j]}" ]] \
        || die "$file: handle ${R_HANDLE[i]} is listed for two relays; one account runs one relay"
    done
  done
  # A gateway runs in a relay stack's cluster, so that relay must be in this inventory, in the same
  # region.
  for ((i = 0; i < ${#G_STACK[@]}; i++)); do
    found=0
    for ((j = 0; j < ${#R_STACK[@]}; j++)); do
      [[ "${R_STACK[j]}/${R_REGION[j]}" == "${G_RELAY_STACK[i]}/${G_REGION[i]}" ]] && found=1
    done
    [[ $found -eq 1 ]] \
      || die "$file: gateway ${G_STACK[i]} runs on relay stack ${G_RELAY_STACK[i]} in ${G_REGION[i]}, which is not a RELAY in this inventory"
    for ((j = i + 1; j < ${#G_STACK[@]}; j++)); do
      [[ "${G_STACK[i]}/${G_REGION[i]}" != "${G_STACK[j]}/${G_REGION[j]}" ]] || die "$file: gateway ${G_STACK[i]} in ${G_REGION[i]} is listed twice"
    done
  done
}

# gateway_of_relay <relay index>: the index of the GATEWAY line on that relay's stack, or nothing.
# parse_inventory makes every gateway's relay stack a RELAY, so each gateway has exactly one.
gateway_of_relay() {
  local j
  for ((j = 0; j < ${#G_STACK[@]}; j++)); do
    if [[ "${G_RELAY_STACK[j]}/${G_REGION[j]}" == "${R_STACK[$1]}/${R_REGION[$1]}" ]]; then
      echo "$j"
      return 0
    fi
  done
}

# "1 email gateway" or "2 email gateways": the only gateway kind is the email gateway (#489).
email_gateways() {
  [[ $1 -eq 1 ]] && echo "1 email gateway" || echo "$1 email gateways"
}

print_inventory() {
  local i
  echo "network $INV_NETWORK, AWS account $INV_ACCOUNT, ${#R_HANDLE[@]} relay(s):"
  for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
    printf '  %d. %-20s stack %-32s %-14s %-7s %s\n' $((i + 1)) "${R_HANDLE[i]}" "${R_STACK[i]}" "${R_REGION[i]}" "${R_MODE[i]}" "${R_NODE_FILE[i]}"
  done
  [[ ${#G_STACK[@]} -gt 0 ]] || return 0
  echo "$(email_gateways ${#G_STACK[@]}), each rolled with its relay:"
  for ((i = 0; i < ${#G_STACK[@]}; i++)); do
    printf '  %d. stack %-32s on relay stack %-24s %s\n' $((i + 1)) "${G_STACK[i]}" "${G_RELAY_STACK[i]}" "${G_REGION[i]}"
  done
}

# ── arguments ─────────────────────────────────────────────────────────
DRY_RUN=0
YES=0
ALLOW_EARLIER=0
FORCE=0
DTLS13_ACCEPT=""
CHECK_ACCOUNT=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    --yes) YES=1; shift ;;
    --allow-earlier) ALLOW_EARLIER=1; shift ;;
    --force) FORCE=1; shift ;;
    --dtls13-accept)
      [[ "${2:-}" == 0 || "${2:-}" == 1 ]] || die "--dtls13-accept takes 0 or 1"
      DTLS13_ACCEPT=$2; shift 2 ;;
    --check-relays) [[ -n "${2:-}" ]] || die "--check-relays needs an account name"; CHECK_ACCOUNT=$2; shift 2 ;;
    --check-inventory)
      [[ -n "${2:-}" ]] || die "--check-inventory needs a file"
      parse_inventory "$2"; print_inventory; exit 0 ;;
    -h|--help) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

# ── preflight ─────────────────────────────────────────────────────────
need() { command -v "$1" >/dev/null 2>&1 || die "required tool '$1' not found on PATH"; }
need git; need aws; need python3
[[ $DRY_RUN -eq 1 ]] || need docker
[[ -n "${BINGLE_NETWORK:-}" ]] || die "BINGLE_NETWORK is not set; run: source ~/.config/bingle/bingle_env.sh testnet (or mainnet)"
[[ -n "${BINGLE_RELAYS_FILE:-}" ]] || die "BINGLE_RELAYS_FILE is not set; point it at your relay inventory (format: aws/relays.example.env)"

info "relay inventory $BINGLE_RELAYS_FILE"
parse_inventory "$BINGLE_RELAYS_FILE"
print_inventory
[[ "$INV_NETWORK" == "$BINGLE_NETWORK" ]] \
  || die "the inventory is for $INV_NETWORK, but BINGLE_NETWORK is $BINGLE_NETWORK; run bingle_env $INV_NETWORK"
# DTLS 1.3 is for field tests on TestNet until #762 turns it on; turning it off is always allowed.
[[ "$BINGLE_NETWORK" != mainnet || "$DTLS13_ACCEPT" != 1 ]] \
  || die "--dtls13-accept 1 is for TestNet only; MainNet relays keep DTLS 1.2 until #762"

caller_account=$(aws sts get-caller-identity --query Account --output text 2>/dev/null) \
  || die "not signed in to AWS (AWS_PROFILE=${AWS_PROFILE:-<unset>}); run bingle_aws_login"
[[ "$caller_account" == "$INV_ACCOUNT" ]] \
  || die "signed in to AWS account $caller_account, but the $INV_NETWORK relays are in $INV_ACCOUNT; refusing to roll"
ok "AWS account $caller_account is the $INV_NETWORK account"

# ── the commit ────────────────────────────────────────────────────────
git fetch --quiet --tags origin staging deployed || die "could not fetch origin"
SHA=$(git rev-parse HEAD)
SHORT=$(git rev-parse --short=8 HEAD)
# the build number file is rewritten by some builds; any other change means the image would not be
# the commit being recorded.
if [[ -n "$(git status --porcelain --untracked-files=no -- . ':!.build_number')" ]]; then
  die "the tree has uncommitted changes; the image is built from this checkout, so commit or discard them first"
fi
# version_at <ref>: the crate version bingle_core/Cargo.toml carries at a commit.
version_at() {
  git show "$1:bingle_core/Cargo.toml" 2>/dev/null | python3 -c '
import re, sys
m = re.search(r"\[package\][^\[]*?\nversion\s*=\s*\"([^\"]*)\"", sys.stdin.read(), re.S)
print(m.group(1) if m else "")'
}
VERSION=$(version_at HEAD)
[[ -n "$VERSION" ]] || die "could not read the version from bingle_core/Cargo.toml"

case "$INV_NETWORK" in
  testnet)
    git merge-base --is-ancestor "$SHA" origin/staging \
      || die "HEAD $SHORT is not on origin/staging; TestNet only runs staging commits (git checkout staging && git pull)"
    if [[ "$SHA" != "$(git rev-parse origin/staging)" ]]; then
      staging_short=$(git rev-parse --short=8 origin/staging)
      staging_version=$(version_at origin/staging)
      [[ $ALLOW_EARLIER -eq 1 ]] \
        || die "HEAD $SHORT ($VERSION) is an earlier staging commit, not the head of origin/staging, $staging_short ($staging_version). Update this checkout (git pull --ff-only), or add --allow-earlier to roll $SHORT on purpose"
      warn "HEAD $SHORT ($VERSION) is an earlier staging commit, not the head of origin/staging, $staging_short ($staging_version); rolling it because of --allow-earlier"
    fi
    TAG="$VERSION-$SHORT" ;;
  mainnet)
    [[ "$SHA" == "$(git rev-parse origin/deployed)" ]] \
      || die "HEAD $SHORT is not origin/deployed ($(git rev-parse --short=8 origin/deployed)); MainNet only runs the released commit. Check it out, e.g. git worktree add tmp/deployed origin/deployed"
    tag_sha=$(git rev-parse -q --verify "refs/tags/v$VERSION^{commit}" 2>/dev/null || true)
    [[ "$tag_sha" == "$SHA" ]] \
      || die "v$VERSION does not name HEAD $SHORT (it names ${tag_sha:-nothing}); MainNet runs only a tagged release"
    TAG="$VERSION" ;;
esac
ok "commit $SHORT, version $VERSION, image tag $TAG"

# ── what the network runs now ─────────────────────────────────────────
# current_deployment <environment>: "<sha> <version>" of the newest deployment whose latest status
# is success, or nothing.
current_deployment() {
  local id sha ver state
  gh api "repos/$GH_REPO/deployments?environment=$1&per_page=20" \
    --jq '.[] | "\(.id) \(.sha) \(.payload.version // "?")"' 2>/dev/null \
    | while read -r id sha ver; do
        state=$(gh api "repos/$GH_REPO/deployments/$id/statuses?per_page=1" --jq '.[0].state // ""' 2>/dev/null || true)
        if [[ "$state" == success ]]; then
          echo "$sha $ver"
          return 0
        fi
      done
}
current=""
if command -v gh >/dev/null 2>&1; then
  current=$(current_deployment "$INV_NETWORK" || true)
fi
if [[ -n "$current" ]]; then
  read -r current_sha current_version <<< "$current"
  info "rolling $INV_NETWORK from ${current_sha:0:8} ($current_version) to $SHORT ($VERSION)"
  if [[ "$current_sha" == "$SHA" ]]; then
    [[ $FORCE -eq 1 ]] \
      || die "$INV_NETWORK already runs $SHORT ($VERSION). If you meant a newer commit, update this checkout (git pull --ff-only); to redeploy $SHORT anyway, add --force"
    warn "$INV_NETWORK already runs $SHORT; redeploying it because of --force"
  fi
else
  warn "could not read which commit $INV_NETWORK runs now (no successful deployment record, or gh unavailable); rolling to $SHORT ($VERSION)"
fi

# ── the stacks ────────────────────────────────────────────────────────
# Each stack must exist and run the handle and node file the inventory says, so a stale inventory or
# a hand-made stack is caught before anything changes.
stack_param() { # <stack> <region> <key>
  aws cloudformation describe-stacks --stack-name "$1" --region "$2" \
    --query "Stacks[0].Parameters[?ParameterKey=='$3'] | [0].ParameterValue" --output text
}
info "checking the stacks"
for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
  stack=${R_STACK[i]} region=${R_REGION[i]}
  aws cloudformation describe-stacks --stack-name "$stack" --region "$region" >/dev/null 2>&1 \
    || die "stack $stack is not in $region; deploy it first (admin runbook) or fix the inventory"
  live_handle=$(stack_param "$stack" "$region" Handle)
  live_node=$(stack_param "$stack" "$region" NodeFile)
  # Only the ec2 template has InstanceType; the roll applies the template of the inventory's mode.
  live_mode=express
  [[ "$(stack_param "$stack" "$region" InstanceType)" == None ]] || live_mode=ec2
  [[ "$live_handle" == "${R_HANDLE[i]}" ]] || die "stack $stack runs handle '$live_handle', but the inventory says '${R_HANDLE[i]}'"
  [[ "$live_node" == "${R_NODE_FILE[i]}" ]] || die "stack $stack reads node file '$live_node', but the inventory says '${R_NODE_FILE[i]}'"
  [[ "$live_mode" == "${R_MODE[i]}" ]] || die "stack $stack is an $live_mode stack, but the inventory says ${R_MODE[i]}"
  ok "$stack ($region): $live_mode, handle ${R_HANDLE[i]}, node file $live_node"
done
for ((i = 0; i < ${#G_STACK[@]}; i++)); do
  stack=${G_STACK[i]} region=${G_REGION[i]}
  aws cloudformation describe-stacks --stack-name "$stack" --region "$region" >/dev/null 2>&1 \
    || die "gateway stack $stack is not in $region; deploy it first (aws/deploy_gateway.sh, SUPPORT_EMAIL.md) or fix the inventory"
  ok "gateway $stack ($region) on relay stack ${G_RELAY_STACK[i]}"
done

if [[ -n "$CHECK_ACCOUNT" ]]; then
  [[ -n "${BINGLE_ACCOUNTS_DIR:-}" && -f "$BINGLE_ACCOUNTS_DIR/$CHECK_ACCOUNT.json" ]] \
    || die "--check-relays: $CHECK_ACCOUNT.json is not in BINGLE_ACCOUNTS_DIR (${BINGLE_ACCOUNTS_DIR:-<unset>})"
  [[ -n "${BINGLE_NODE_FILE:-}" && -f "$BINGLE_NODE_FILE" ]] || die "--check-relays: BINGLE_NODE_FILE is not set or missing"
fi

if [[ $DRY_RUN -eq 1 ]]; then
  info "dry run: would build image $TAG from $SHORT once, then roll, in order:"
  echo "    scripts/build_cli_image.sh --platform linux/arm64 --tag $IMAGE_REPO:$TAG"
  [[ ${#G_STACK[@]} -eq 0 ]] \
    || echo "    scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag $GATEWAY_IMAGE_REPO:$TAG"
  for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
    g=$(gateway_of_relay "$i")
    echo "    aws/deploy_relay.sh --redeploy-only --no-build --handle ${R_HANDLE[i]} --stack-name ${R_STACK[i]} --region ${R_REGION[i]} --tag $TAG$([[ ${R_MODE[i]} == express ]] && echo ' --express')$([[ -n "$g" ]] && echo " --gateway-tag $TAG")"
    [[ -z "$g" ]] || echo "      (one change set for the relay and gateway ${G_STACK[g]})"
  done
  [[ -n "$CHECK_ACCOUNT" ]] && echo "    then: bingle_cli checkrelays as $CHECK_ACCOUNT"
  [[ "${BINGLE_NO_RECORD:-0}" == 1 ]] || echo "    and record a $INV_NETWORK deployment of $SHORT in $GH_REPO"
fi

# ── pre-flight ────────────────────────────────────────────────────────
# Every stack's change set is created, printed, classified and deleted before anything is built or
# changed (#548). The image is not built yet, so a change set names the tag's digest if ECR already
# has it, or else the tag; either way only the task definition differs from the real one. A relay
# stack that runs the gateway has one change set for both images (#718). Each classification is kept
# in PREFLIGHT_DIR as relay-<n>.
PREFLIGHT_DIR=$(mktemp -d "${TMPDIR:-/tmp}/roll-preflight.XXXXXX")
cleanup() { rm -rf "$PREFLIGHT_DIR"; }
trap cleanup EXIT
# relay_args <relay index>: deploy_relay.sh's arguments for that relay's mode and gateway.
relay_args() {
  local g
  [[ "${R_MODE[$1]}" == express ]] && echo --express
  [[ -z "$DTLS13_ACCEPT" ]] || printf '%s\n' --dtls13-accept "$DTLS13_ACCEPT"
  g=$(gateway_of_relay "$1")
  [[ -z "$g" ]] || printf '%s\n' --gateway-tag "$TAG"
}
preview_failed=0
for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
  g=$(gateway_of_relay "$i")
  info "pre-flight: change set for ${R_HANDLE[i]} (${R_STACK[i]}, ${R_REGION[i]})$([[ -n "$g" ]] && echo ", with gateway ${G_STACK[g]}")"
  extra_args=()
  while IFS= read -r arg; do extra_args+=("$arg"); done < <(relay_args "$i")
  CS_REPORT="$PREFLIGHT_DIR/relay-$i" aws/deploy_relay.sh --redeploy-only --dry-run --handle "${R_HANDLE[i]}" --stack-name "${R_STACK[i]}" --region "${R_REGION[i]}" --tag "$TAG" ${extra_args[@]+"${extra_args[@]}"} \
    || { warn "${R_STACK[i]}: no change set (see above)"; preview_failed=1; }
done
[[ $preview_failed -eq 0 ]] || die "pre-flight: a change set could not be created; no stack was changed"

# needs_review <report file>: true when the stack's change set needs review.
needs_review() { [[ "$(head -n 1 "$1" 2>/dev/null)" == review ]]; }
review_count=0
for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
  needs_review "$PREFLIGHT_DIR/relay-$i" && review_count=$((review_count + 1))
done
stack_count=${#R_HANDLE[@]}
if [[ $review_count -eq 0 ]]; then
  ok "pre-flight: every change set is the expected task definition and service update, or empty"
else
  info "pre-flight: $review_count of $stack_count stack(s) change more than the task definition and service:"
  for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
    needs_review "$PREFLIGHT_DIR/relay-$i" || continue
    echo "    ${R_STACK[i]} (${R_REGION[i]}):"
    tail -n +2 "$PREFLIGHT_DIR/relay-$i" | sed 's/^/      - /'
  done
  if [[ $DRY_RUN -eq 1 ]]; then
    info "dry run: a roll would ask once, here, before changing any stack (or run them with --yes)"
  elif [[ $YES -eq 1 ]]; then
    warn "rolling them because of --yes"
  else
    [[ -t 0 ]] || die "pre-flight: $review_count stack(s) need review and there is no terminal to ask on; review the changes above and rerun with --yes"
    read -r -p "Roll all $stack_count stack(s), including these changes? [y/N] " answer || answer=""
    [[ "$answer" == y || "$answer" == Y ]] || die "not rolled; no stack was changed"
  fi
fi

if [[ $DRY_RUN -eq 1 ]]; then
  info "dry run: no stack changed"
  exit 0
fi

yes_args=()
[[ $YES -eq 1 ]] && yes_args=(--yes)

# ── the image ─────────────────────────────────────────────────────────
# Built once here; each deploy below pushes and deploys it without rebuilding.
info "building image $IMAGE_REPO:$TAG from $SHORT"
bash scripts/build_cli_image.sh --platform linux/arm64 --tag "$IMAGE_REPO:$TAG" \
  || die "could not build image $IMAGE_REPO:$TAG"
ok "built image $IMAGE_REPO:$TAG"
if [[ ${#G_STACK[@]} -gt 0 ]]; then
  info "building image $GATEWAY_IMAGE_REPO:$TAG from $SHORT"
  bash scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag "$GATEWAY_IMAGE_REPO:$TAG" \
    || die "could not build image $GATEWAY_IMAGE_REPO:$TAG"
  ok "built image $GATEWAY_IMAGE_REPO:$TAG"
fi

# ── the deployment record ─────────────────────────────────────────────
DEPLOYMENT_ID=""
RUN_STATE=failure
record_status() { # <state> <description>
  [[ -n "$DEPLOYMENT_ID" ]] || return 0
  gh api -X POST "repos/$GH_REPO/deployments/$DEPLOYMENT_ID/statuses" -f state="$1" -f description="$2" >/dev/null \
    || warn "could not record the deployment status '$1'"
}
finish() {
  local ec=$?
  if [[ $ec -ne 0 || "$RUN_STATE" != success ]]; then
    record_status failure "$TAG: failed"
    [[ -n "$DEPLOYMENT_ID" ]] && warn "recorded a failed $INV_NETWORK deployment of $SHORT"
  fi
  cleanup
}
trap finish EXIT

if [[ "${BINGLE_NO_RECORD:-0}" != 1 ]]; then
  need gh
  production=false
  [[ "$INV_NETWORK" == mainnet ]] && production=true
  DEPLOYMENT_ID=$(python3 -c '
import json, sys
sha, env, version, tag, n, g, prod = sys.argv[1:]
print(json.dumps({"ref": sha, "environment": env, "auto_merge": False, "required_contexts": [],
  "transient_environment": False, "production_environment": prod == "true",
  "description": ("relays and gateway " if int(g) else "relays ") + tag,
  "payload": {"version": version, "image_tag": tag, "relays": int(n), "gateways": int(g)}}))
' "$SHA" "$INV_NETWORK" "$VERSION" "$TAG" "${#R_HANDLE[@]}" "${#G_STACK[@]}" "$production" \
    | gh api -X POST "repos/$GH_REPO/deployments" --input - -q .id) \
    || die "could not record a $INV_NETWORK deployment in $GH_REPO (set BINGLE_NO_RECORD=1 to roll without one)"
  record_status in_progress "rolling $TAG"
  ok "recorded $INV_NETWORK deployment $DEPLOYMENT_ID (in progress)"
fi

# ── roll ──────────────────────────────────────────────────────────────
# wait_for_start <stack> <region> <since ms> [log group]: the relay (or gateway) must log a start of
# this commit's build, and must not log RELAY STARTUP ABORTED. Version lines read
# "Bingle CLI starting. Version: X (git <sha>, ...". The log group defaults to the relay's.
wait_for_start() {
  local stack=$1 region=$2 since=$3 log_group=${4:-/bingle/relay/$1} deadline events
  deadline=$(( $(date +%s) + START_TIMEOUT ))
  while :; do
    events=$(aws logs filter-log-events --log-group-name "$log_group" --region "$region" \
      --start-time "$since" --query "events[].message" --output text 2>/dev/null || true)
    if grep -q "RELAY STARTUP ABORTED" <<< "$events"; then
      grep -A 8 "RELAY STARTUP ABORTED" <<< "$events" | head -n 20 >&2
      return 1
    fi
    if grep -q "Bingle CLI starting.*(git $SHA" <<< "$events"; then
      return 0
    fi
    [[ $(date +%s) -lt $deadline ]] || { warn "$stack logged no start of $SHORT within ${START_TIMEOUT}s"; return 1; }
    sleep 10
  done
}

for ((i = 0; i < ${#R_HANDLE[@]}; i++)); do
  handle=${R_HANDLE[i]} stack=${R_STACK[i]} region=${R_REGION[i]}
  g=$(gateway_of_relay "$i")
  info "rolling $handle ($stack, $region)$([[ -n "$g" ]] && echo " and gateway ${G_STACK[g]}") onto $TAG"
  since=$(( $(date +%s) * 1000 ))
  extra_args=()
  while IFS= read -r arg; do extra_args+=("$arg"); done < <(relay_args "$i")
  CS_APPROVED="$PREFLIGHT_DIR/relay-$i" aws/deploy_relay.sh --redeploy-only --no-build --handle "$handle" --stack-name "$stack" --region "$region" --tag "$TAG" ${extra_args[@]+"${extra_args[@]}"} ${yes_args[@]+"${yes_args[@]}"} \
    || die "$stack failed to roll; the relays after it were not touched"
  wait_for_start "$stack" "$region" "$since" \
    || die "$stack did not start cleanly on $SHORT; the relays after it were not touched"
  ok "$handle is running $SHORT"
  if [[ -n "$g" ]]; then
    wait_for_start "${G_STACK[g]}" "$region" "$since" "/bingle/gateway/${G_STACK[g]}" \
      || die "gateway ${G_STACK[g]} did not start cleanly on $SHORT; the relays after $stack were not touched"
    ok "gateway ${G_STACK[g]} is running $SHORT"
  fi
done

if [[ -n "$CHECK_ACCOUNT" ]]; then
  info "checking relay discovery as $CHECK_ACCOUNT"
  cargo build -q -p bingle_cli --bin bingle_cli
  passphrase=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["passphrase"])' "$BINGLE_ACCOUNTS_DIR/$CHECK_ACCOUNT.json")
  target/debug/bingle_cli checkrelays --passphrase "$passphrase" --node-file "$BINGLE_NODE_FILE" --stun-servers-file stunservers.txt \
    || die "bingle_cli checkrelays failed after the roll"
  ok "relay discovery passed"
fi

RUN_STATE=success
record_status success "$TAG: success"
info "rolled ${#R_HANDLE[@]} $INV_NETWORK relay(s)$([[ ${#G_STACK[@]} -gt 0 ]] && echo " and $(email_gateways ${#G_STACK[@]})") onto $SHORT ($TAG)"
