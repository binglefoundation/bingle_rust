#!/usr/bin/env bash
# scripts/natlab/matrix_remote.sh
#
# Purpose: the half of the natlab matrix (#709) that runs on the natlab Pi. It runs bingle_cli as
# natlab's lab client in each network configuration, and in mid-session scenarios, and checks the
# engine's listening reports (`bingle_cli run --print-listening`). scripts/natlab_matrix.sh copies
# it to the Pi with the binary and runs it; run that, not this.
#
# Usage (on the Pi): matrix_remote.sh <dir> <handle> <seconds per preset> <comma-separated names, or all> [<bingle_cli flags>]
#   <dir> holds bingle_cli, node.json and expect.conf. bingle_cli uses its built-in STUN list, as the
#   app does, so a STUN server that fails in a configuration fails the run. The account's passphrase is
#   in /dev/shm/natlab-bingle/phrase.master, which this script deletes when it ends.
#
# Prints one `RESULT <name> PASS|FAIL|SKIP <detail>` line per preset and scenario, and leaves each
# run's log in <dir>/logs. Exits non-zero if anything failed. The lab's mode is restored at the end.

set -Eeuo pipefail

DIR=$1
HANDLE=$2
SECS=$3
ONLY=$4
# Further bingle_cli run flags for every preset, space-separated (#770).
read -ra CLI_ARGS <<<"${5:-}"
SHM=/dev/shm/natlab-bingle
LOGS=$DIR/logs
EXPECT=$DIR/expect.conf
PRESETS=(dual v4only v6only nat64 symmetric)
# Through natlab's AWS entry node: a public IPv4 address behind a chosen NAT type and a public IPv6
# address no home router filters. They run only when the Pi is attached to an entry node.
AWS_PRESETS=(aws-open aws-restricted aws-portrestricted aws-symmetric)
SCENARIOS=(v4-lost-and-back network-gone network-gone-v6 v6-lost move-to-aws-open)
# How long after the link goes down both families must read no connection: one 20 s keep-alive,
# the failed send, and a margin. Waiting for the STUN check to give up takes about a minute (#720).
GONE_SECS=45
# How long after moving networks the new network must be classified: a STUN round, the wait to
# confirm a new public address (PENDING_IP_CONFIRM_DELAY, 20 s), and both triangle tests (#721).
MOVE_SECS=240
# A STUN round is about a minute; the waits below allow one round plus a margin.
CLASSIFY_SECS=180
CHANGE_SECS=150
CLASSIFIED='nat_type=(Restricted|FullCone|Symmetric)'

FAILS=0
CLI_LOG=""
SAVED_MODE=()

natlab() { sudo -n /usr/local/sbin/natlab "$@"; }

# What each preset and scenario checks, printed as it starts and in the summary.
describe() {
  case $1 in
    dual) echo "home uplink, IPv4 behind the lab's NAT and IPv6 behind the home firewall: registers over IPv6" ;;
    v4only) echo "home uplink, IPv4 only: registers over IPv4, IPv6 reads None" ;;
    v6only) echo "home uplink, IPv6 only with no NAT64: registers over IPv6, IPv4 reads NoConnection" ;;
    nat64) echo "home uplink, IPv6 with NAT64 and no IPv4: IPv4 classified through NAT64" ;;
    symmetric) echo "home uplink, IPv4 behind a symmetric NAT: reads Symmetric" ;;
    aws-open) echo "AWS entry node, full cone IPv4 and open IPv6: IPv4 FullCone and IPv6 Open (#705, #711, #694)" ;;
    aws-restricted) echo "AWS entry node, restricted cone IPv4, firewalled IPv6: Restricted, and IPv6 not Open (#694)" ;;
    aws-portrestricted) echo "AWS entry node, port-restricted cone IPv4, firewalled IPv6: Restricted" ;;
    aws-symmetric) echo "AWS entry node, symmetric IPv4, firewalled IPv6: Symmetric" ;;
    v4-lost-and-back) echo "IPv4 taken away mid-session, then back: loss reported, then IPv4 classified again (#707)" ;;
    network-gone) echo "every network taken away while registered over IPv4: no connection on both families within a keep-alive (#706)" ;;
    network-gone-v6) echo "every network taken away while registered over IPv6: no connection on both families within a keep-alive (#720)" ;;
    v6-lost) echo "IPv6 taken away while registered over it: moves to IPv4 without stopping (#689)" ;;
    move-to-aws-open) echo "moved from the home network to the AWS entry node's open preset mid-session: both families classified again, and the IPv4 test re-run, without a restart (#721)" ;;
    *) echo "$1" ;;
  esac
}

SUMMARY=()

# Announces a preset or scenario as it starts.
announce() { echo "--- $1: $(describe "$1")"; }

result() {
  local name=$1 verdict=$2 detail=$3
  echo "RESULT $name $verdict $detail"
  SUMMARY+=("$(printf '%-4s %-19s %s' "$verdict" "$name" "$(describe "$name")")")
  [[ $verdict == FAIL ]] && FAILS=$((FAILS + 1))
  return 0
}

wanted() {
  [[ $ONLY == all ]] && return 0
  [[ ,$ONLY, == *,"$1",* ]]
}

save_mode() {
  local line
  line=$(natlab status | grep '^Mode:')
  SAVED_MODE=(--ipv4 "$(sed -E 's/.*ipv4=([a-z]+).*/\1/' <<<"$line")" --ipv6 "$(sed -E 's/.*ipv6=([a-z]+).*/\1/' <<<"$line")" --nat64 "$(sed -E 's/.*nat64=([a-z]+).*/\1/' <<<"$line")")
  # The uplink first, as it decides which IPv4 modes are allowed.
  if [[ $line == *uplink=* ]]; then
    SAVED_MODE=(--uplink "$(sed -E 's/.*uplink=([a-z]+).*/\1/' <<<"$line")" "${SAVED_MODE[@]}")
  fi
}

# Whether the Pi is attached to natlab's AWS entry node, which the aws-* presets need.
aws_attached() { grep -q '^AWS entry node:' <<<"$(natlab status)"; }

cleanup() {
  stop_cli
  rm -rf "$SHM"
  natlab client down >/dev/null 2>&1 || true
  if [[ ${#SAVED_MODE[@]} -gt 0 ]]; then
    natlab mode "${SAVED_MODE[@]}" >/dev/null 2>&1 || echo "warning: could not restore the lab's mode" >&2
  fi
}

# Starts bingle_cli in the lab, logging to <dir>/logs/<name>.log, with any further arguments
# passed on to `bingle_cli run`. Each run reads its own copy of the passphrase, which bingle_cli
# deletes once read; the phrase is never on a command line.
start_cli() {
  local name=$1
  shift
  CLI_LOG=$LOGS/$name.log
  install -m 0600 "$SHM/phrase.master" "$SHM/phrase.$name"
  natlab client exec --user "$(id -un)" -- "$DIR/bingle_cli" run --handle "$HANDLE" --node-file "$DIR/node.json" --passphrase-file "$SHM/phrase.$name" --remove-passphrase-file --print-listening --info "${CLI_ARGS[@]}" "$@" >"$CLI_LOG" 2>&1 &
}

stop_cli() {
  pkill -TERM -u "$(id -un)" -f "^$DIR/bingle_cli run" 2>/dev/null || return 0
  local i
  for ((i = 0; i < 30; i++)); do
    pgrep -u "$(id -un)" -f "^$DIR/bingle_cli run" >/dev/null || break
    sleep 1
  done
  pkill -KILL -u "$(id -un)" -f "^$DIR/bingle_cli run" 2>/dev/null || true
  wait 2>/dev/null || true
}

reports() { grep '^LISTENING ' "$CLI_LOG" 2>/dev/null || true; }
report_count() { reports | wc -l | tr -d ' '; }
last_report() { reports | tail -n 1; }
# The reports after the first <skip>.
reports_after() { reports | tail -n +"$(($1 + 1))"; }

# wait_report <regex> <timeout s> [<reports to skip>]: waits for a report after the first <skip>
# that matches; prints the seconds taken, or fails.
wait_report() {
  local regex=$1 timeout=$2 skip=${3:-0} start=$SECONDS
  while ((SECONDS - start < timeout)); do
    if grep -Eq "$regex" <<<"$(reports_after "$skip")"; then
      echo $((SECONDS - start))
      return 0
    fi
    sleep 2
  done
  return 1
}

field() { sed -nE "s/.* $1=([^ ]+).*/\1/p" <<<"$2"; }

# The expectation for a preset: the expect.conf line's values, `*` for any, `a|b` for either.
check_expect() {
  local preset=$1 report=$2 want got key i
  local keys=(nat_type nat_type_v6 ip_family_in_use ipv4_via_nat64)
  local line
  line=$(grep -E "^${preset}[[:space:]]" "$EXPECT" || true)
  [[ -n $line ]] || { echo "no expectation for $preset in expect.conf"; return 1; }
  read -r -a want <<<"$line"
  local bad=""
  for i in "${!keys[@]}"; do
    key=${keys[$i]}
    got=$(field "$key" "$report")
    [[ ${want[$((i + 1))]:-*} == "*" ]] && continue
    if [[ ! "|${want[$((i + 1))]}|" == *"|$got|"* ]]; then
      bad+=" $key=$got (expected ${want[$((i + 1))]})"
    fi
  done
  [[ -z $bad ]] || { echo "${bad# }"; return 1; }
}

join_lab() {
  natlab preset "$1" >/dev/null
  natlab client rejoin >/dev/null
}

run_preset() {
  local preset=$1 detail last
  announce "$preset"
  join_lab "$preset"
  start_cli "$preset"
  sleep "$SECS"
  # Before stopping: shutdown adds a final listening=false report.
  last=$(last_report)
  stop_cli
  if [[ -z $last ]]; then
    result "$preset" FAIL "no listening report in ${SECS} s"
  elif detail=$(check_expect "$preset" "$last"); then
    result "$preset" PASS "${last#LISTENING }"
  else
    result "$preset" FAIL "$detail; last: ${last#LISTENING }"
  fi
}

# #707: IPv4 lost and back while listening; the final report must classify IPv4 again.
scenario_v4_lost_and_back() {
  local name=v4-lost-and-back t mark lost
  announce "$name"
  join_lab dual
  start_cli "$name"
  if ! t=$(wait_report "listening=true .*$CLASSIFIED" "$CLASSIFY_SECS"); then
    stop_cli
    result "$name" FAIL "IPv4 never classified before the change"
    return
  fi
  mark=$(report_count)
  natlab mode --ipv4 blocked >/dev/null
  lost=$(wait_report 'nat_type=NoConnection' "$CHANGE_SECS" "$mark" || echo never)
  mark=$(report_count)
  natlab mode --ipv4 home >/dev/null
  if t=$(wait_report "$CLASSIFIED" "$CHANGE_SECS" "$mark"); then
    result "$name" PASS "loss reported after ${lost} s; IPv4 classified again ${t} s after it came back"
  else
    result "$name" FAIL "IPv4 still not classified ${CHANGE_SECS} s after it came back (loss reported after ${lost} s); last: $(last_report)"
  fi
  stop_cli
}

# Every network gone (the client's link down) while registered over <family> (v4 or v6): both
# families must read no connection, which is what turns the app's indicator red, within a
# keep-alive. `ip_family_in_use=None` alone isn't enough: it was reported at once while the types
# still showed a connection for about a minute (#720).
network_gone() {
  local name=$1 family=$2 t mark registered
  announce "$name"
  join_lab dual
  start_cli "$name" --ip-family "$family"
  if [[ $family == v6 ]]; then
    registered='listening=true .*ip_family_in_use=(V6|Both)'
  else
    registered="listening=true .*$CLASSIFIED.*ip_family_in_use=(V4|Both)"
  fi
  if ! wait_report "$registered" "$CLASSIFY_SECS" >/dev/null; then
    stop_cli
    result "$name" FAIL "never registered over $family before the change; last: $(last_report)"
    return
  fi
  mark=$(report_count)
  natlab client exec -- ip link set dev natlab-t1 down
  if t=$(wait_report 'listening=false|nat_type=NoConnection nat_type_v6=(None|NoConnection)' "$GONE_SECS" "$mark"); then
    result "$name" PASS "no connection reported ${t} s after the link went down"
  else
    result "$name" FAIL "no connection on both families within ${GONE_SECS} s of the link going down; last: $(last_report)"
  fi
  natlab client rejoin >/dev/null
  stop_cli
}

# #706: every network gone while registered over IPv4.
scenario_network_gone() { network_gone network-gone v4; }

# #720: every network gone while registered over IPv6.
scenario_network_gone_v6() { network_gone network-gone-v6 v6; }

# #689: IPv6 lost while registered over it; the client must move to IPv4 without a reset.
scenario_v6_lost() {
  local name=v6-lost t mark
  announce "$name"
  join_lab dual
  start_cli "$name"
  if ! wait_report 'listening=true .*ip_family_in_use=(V6|Both)' "$CLASSIFY_SECS" >/dev/null; then
    stop_cli
    result "$name" SKIP "never registered over IPv6 here; last: $(last_report)"
    return
  fi
  mark=$(report_count)
  natlab mode --ipv6 blocked >/dev/null
  if t=$(wait_report 'listening=true .*ip_family_in_use=V4' "$CHANGE_SECS" "$mark"); then
    if grep -q 'listening=false' <<<"$(reports_after "$mark")"; then
      result "$name" FAIL "moved to IPv4 after ${t} s, but stopped listening on the way (a reset)"
    else
      result "$name" PASS "moved to IPv4 ${t} s after IPv6 was blocked, without stopping"
    fi
  else
    result "$name" FAIL "not on IPv4 ${CHANGE_SECS} s after IPv6 was blocked; last: $(last_report)"
  fi
  natlab mode --ipv6 open >/dev/null
  stop_cli
}

# #721: a move to another network mid-session, as a phone that changes Wi-Fi networks: from the
# home network (dual) to the AWS entry node's open preset, with a new public IPv4 address and a new
# IPv6 /64. Without a restart, the client must test both families again and reach FullCone and
# Open. Needs the AWS entry node.
scenario_move_to_aws_open() {
  local name=move-to-aws-open t mark
  if ! aws_attached; then
    if [[ $ONLY == all ]]; then
      result "$name" SKIP "no AWS entry node attached (scripts/natlab_matrix.sh --aws brings one up)"
    else
      result "$name" FAIL "asked for, but no AWS entry node is attached"
    fi
    return
  fi
  announce "$name"
  join_lab dual
  start_cli "$name"
  if ! wait_report "listening=true .*$CLASSIFIED" "$CLASSIFY_SECS" >/dev/null; then
    stop_cli
    result "$name" FAIL "never classified on the home network; last: $(last_report)"
    return
  fi
  mark=$(report_count)
  join_lab aws-open
  # The move is noticed: the engine resets its IPv4 type. Then both families are classified again,
  # and the IPv4 triangle test runs for the new address, all without a restart. FullCone isn't
  # required: with two relays the client has probed both from the new network by the time of the
  # test, which rules out every corner, so Restricted is the expected result (FullCone after a
  # move is #730).
  if ! t=$(wait_report 'listening=false|nat_type=Unknown' "$MOVE_SECS" "$mark"); then
    stop_cli
    result "$name" FAIL "the move wasn't noticed within ${MOVE_SECS} s; last: $(last_report)"
    return
  fi
  local reset
  reset=$(reports_after "$mark" | grep -nE 'listening=false|nat_type=Unknown' | head -n 1 | cut -d: -f1)
  reset=$((mark + reset))
  if t=$(wait_report "listening=true .*$CLASSIFIED nat_type_v6=(Open|OpenFirewalled)" "$((MOVE_SECS - t))" "$reset") \
    && grep -q 'IPv4 triangle after a move: testing' "$CLI_LOG"; then
    result "$name" PASS "classified again without a restart; last: $(last_report)"
  else
    result "$name" FAIL "not classified again on both families, with the IPv4 test re-run, within ${MOVE_SECS} s of the move; last: $(last_report)"
  fi
  stop_cli
}

main() {
  [[ -r $SHM/phrase.master ]] || { echo "no passphrase in $SHM" >&2; exit 2; }
  rm -rf "$LOGS"
  mkdir -p "$LOGS"
  save_mode
  trap cleanup EXIT
  natlab client up >/dev/null
  local p s
  for p in "${PRESETS[@]}"; do
    wanted "$p" && run_preset "$p"
  done
  local attached=0
  aws_attached && attached=1
  for p in "${AWS_PRESETS[@]}"; do
    wanted "$p" || continue
    if [[ $attached == 1 ]]; then
      run_preset "$p"
    elif [[ $ONLY == all ]]; then
      result "$p" SKIP "no AWS entry node attached (scripts/natlab_matrix.sh --aws brings one up)"
    else
      result "$p" FAIL "asked for, but no AWS entry node is attached"
    fi
  done
  for s in "${SCENARIOS[@]}"; do
    if wanted "$s"; then
      "scenario_${s//-/_}"
    fi
  done
  echo
  echo "SUMMARY: what each test checked"
  printf '%s\n' "${SUMMARY[@]}"
  echo "MATRIX done, ${#SUMMARY[@]} run, $FAILS failed"
  [[ $FAILS -eq 0 ]]
}

main
