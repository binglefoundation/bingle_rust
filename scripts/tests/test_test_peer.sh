#!/usr/bin/env bash
# Tests for aws/test_peer.sh and aws/test_peer.yaml: the peer is TestNet only, its network is open to
# UDP and nothing else (or closed), and `triangle` never exposes the passphrase and always deletes its
# parameter (#653). Offline: a stub `aws` on PATH stands in for the AWS CLI.
set -uo pipefail

TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$TESTS_DIR/../.." && pwd)"
SCRIPT="$REPO_ROOT/aws/test_peer.sh"
TEMPLATE="$REPO_ROOT/aws/test_peer.yaml"

passes=0 fails=0
check() { # <name> <expected> <actual>
  if [[ "$2" == "$3" ]]; then
    passes=$((passes + 1)); echo "  ok   $1"
  else
    fails=$((fails + 1)); echo "  FAIL $1: expected '$2', got '$3'"
  fi
}

# A stub AWS CLI: `sts get-caller-identity` prints STUB_ACCOUNT, `configure get region` prints a
# region, and every other call is recorded in STUB_LOG. Calls the tests need answered are answered;
# the rest fail, so a test sees whether the script got past its guards. send-command copies its
# parameters file to STUB_DIR/params.json, so a test can read the script the instance would run.
STUB_DIR=$(mktemp -d)
trap 'rm -rf "$STUB_DIR"' EXIT
export STUB_LOG="$STUB_DIR/calls" STUB_DIR
cat > "$STUB_DIR/aws" <<'EOF'
#!/usr/bin/env bash
case "$1 $2" in
  "sts get-caller-identity") echo "${STUB_ACCOUNT:-111111111111}" ;;
  "configure get") echo "us-east-1" ;;
  "cloudformation describe-stacks")
    [[ -n "${STUB_INSTANCE:-}" ]] || exit 1
    if [[ "$*" == *InboundUdp* ]]; then echo "${STUB_INBOUND:-open}"; else echo "$STUB_INSTANCE"; fi ;;
  "ecr describe-images") [[ -n "${STUB_IMAGES:-}" ]] && printf '%b' "$STUB_IMAGES" || exit 1 ;;
  "ec2 describe-instances") printf '3.3.3.3\t2600:1f18::5\n' ;;
  "ssm start-session") echo "$*" >> "$STUB_LOG" ;;
  "ssm put-parameter"|"ssm delete-parameter"|"cloudformation deploy") echo "$*" >> "$STUB_LOG" ;;
  "ssm send-command")
    echo "$*" >> "$STUB_LOG"
    [[ -n "${STUB_SEND_FAILS:-}" ]] && exit 1
    prev=""
    for a in "$@"; do
      [[ "$prev" == "--parameters" ]] && cp "${a#file://}" "$STUB_DIR/params.json"
      prev="$a"
    done
    echo "cmd-1" ;;
  "ssm get-command-invocation")
    if [[ "$*" == *StandardOutputContent* ]]; then printf '%b' "${STUB_OUTPUT:-}"; else echo Success; fi ;;
  *) echo "$*" >> "$STUB_LOG"; exit 1 ;;
esac
EOF
chmod +x "$STUB_DIR/aws"
printf '#!/usr/bin/env bash\n' > "$STUB_DIR/session-manager-plugin"
chmod +x "$STUB_DIR/session-manager-plugin"
export PATH="$STUB_DIR:$PATH"
export TEST_PEER_POLL_SECONDS=0

run() { # <network> <inventory file or ''> <args...>; prints the exit status, then "called" if the guard let it through
  local network="$1" inventory="$2"; shift 2
  : > "$STUB_LOG"
  BINGLE_NETWORK="$network" BINGLE_RELAYS_FILE="$inventory" bash "$SCRIPT" "$@" >/dev/null 2>&1
  local status=$?
  if [[ -s "$STUB_LOG" ]]; then echo "$status called"; else echo "$status"; fi
}

# count_calls <pattern>: how many recorded AWS calls match
count_calls() { grep -c -- "$1" "$STUB_LOG"; }

inventory="$STUB_DIR/testnet.env"
printf 'NETWORK=testnet\nACCOUNT_ID=111111111111\n' > "$inventory"

# guards
check "refuses MainNet before any AWS call" "1" "$(run mainnet '' status)"
check "refuses an unset network" "1" "$(run '' '' status)"
check "refuses an account other than the inventory's" "1" "$(STUB_ACCOUNT=222222222222 run testnet "$inventory" up)"
check "TestNet in the inventory's account gets past the guards" "1 called" "$(run testnet "$inventory" up)"
check "TestNet without an inventory gets past the guards" "1 called" "$(run testnet '' up)"

# shell: the image tag is the newest version tag across every page of describe-images, not `latest`
images='2026-12-02T16:34:30+13:00\t0.3.43-5d6f2593\n2026-11-01T10:00:00+13:00\t0.3.39-a860654c\n2026-12-06T09:21:52+13:00\tlatest,0.4.0-23f4ea3d\n2026-12-02T16:14:19+13:00\tnone\n'
shell_out=$(STUB_INSTANCE=i-0123 STUB_IMAGES="$images" BINGLE_NETWORK=testnet BINGLE_RELAYS_FILE="$inventory" bash "$SCRIPT" shell 2>&1)
check "shell picks the newest version tag" "1" "$(grep -c 'bingle-relay:0.4.0-23f4ea3d chat' <<<"$shell_out")"
check "shell never prints latest" "0" "$(grep -c 'bingle-relay:latest' <<<"$shell_out")"
check "the chat command passes --handle" "1" "$(grep -c 'chat --handle <this handle>' <<<"$shell_out")"
check "the chat runs detached, so it outlives the session" "1" "$(grep -c 'docker run -dit --name peer' <<<"$shell_out")"
check "shell no longer passes the retired --ipv6-triangle-test" "0" "$(grep -c -- '--ipv6-triangle-test' <<<"$shell_out")"
check "--tag overrides" "1" "$(STUB_INSTANCE=i-0123 STUB_IMAGES="$images" BINGLE_NETWORK=testnet BINGLE_RELAYS_FILE="$inventory" bash "$SCRIPT" shell --tag 0.3.43-5d6f2593 2>&1 | grep -c 'bingle-relay:0.3.43-5d6f2593 chat')"

# the template's network: inbound UDP on 1024-65535 over both families when InboundUdp is open, and
# no other inbound rule. The security group itself has none, so closed means no inbound traffic.
sg=$(awk '/^  PeerSecurityGroup:/{f=1; next} /^  [A-Za-z0-9]+:$/{f=0} f' "$TEMPLATE")
check "the security group has no inline inbound rule" "0" "$(grep -c 'SecurityGroupIngress:' <<<"$sg")"
ingress=$(awk '/^  [A-Za-z0-9]+:$/{f=0} /Type: AWS::EC2::SecurityGroupIngress/{f=1} f' "$TEMPLATE")
check "two inbound rules" "2" "$(grep -c 'IpProtocol:' <<<"$ingress")"
check "both inbound rules are UDP" "2" "$(grep -c 'IpProtocol: udp' <<<"$ingress")"
check "both inbound rules exist only when open" "2" "$(grep -c 'Condition: InboundOpen' <<<"$ingress")"
check "inbound covers IPv6" "1" "$(grep -c "CidrIpv6: '::/0'" <<<"$ingress")"
check "no SSH port" "0" "$(grep -cE 'FromPort: 22$' "$TEMPLATE")"
check "the instance reads only the passphrase parameter" "1" "$(grep -c 'parameter${PassphraseParameter}' "$TEMPLATE")"

# up: --inbound switches the stack parameter, and only open or closed are accepted
: > "$STUB_LOG"; STUB_INSTANCE=i-0123 BINGLE_NETWORK=testnet bash "$SCRIPT" up --inbound closed >/dev/null 2>&1
check "up --inbound closed sets the parameter" "1" "$(count_calls 'parameter-overrides InboundUdp=closed')"
: > "$STUB_LOG"; STUB_INSTANCE=i-0123 BINGLE_NETWORK=testnet bash "$SCRIPT" up >/dev/null 2>&1
check "up without --inbound keeps the stack's setting" "0" "$(count_calls 'parameter-overrides')"
check "--inbound rejects anything else" "1" "$(run testnet '' up --inbound wide)"

# triangle: guards
phrase_file="$STUB_DIR/phrase"
printf 'alpha bravo charlie' > "$phrase_file"
check "triangle needs --handle" "1" "$(STUB_INSTANCE=i-0123 run testnet '' triangle --passphrase-file "$phrase_file" --tag 0.4.1-abc)"
check "triangle needs a readable passphrase file" "1" "$(STUB_INSTANCE=i-0123 run testnet '' triangle --handle h1 --passphrase-file "$STUB_DIR/missing" --tag 0.4.1-abc)"
check "triangle rejects a handle with shell characters" "1" "$(STUB_INSTANCE=i-0123 run testnet '' triangle --handle 'h1;rm' --passphrase-file "$phrase_file" --tag 0.4.1-abc)"
check "triangle refuses MainNet" "1" "$(STUB_INSTANCE=i-0123 run mainnet '' triangle --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc)"

# triangle: a run on an open peer. The phrase goes only into the parameter, from the file; the
# instance's script reads it into /dev/shm and has bingle_cli delete it; the parameter is deleted.
output='nat_type_v6 Unknown -> OpenFirewalled\nIPv6 triangle result: Succeeded\n[BingleApiImpl::set_nat_type][enter] nat_type=FullCone\n'
: > "$STUB_LOG"; rm -f "$STUB_DIR/params.json"
tri_out=$(STUB_INSTANCE=i-0123 STUB_OUTPUT="$output" BINGLE_NETWORK=testnet bash "$SCRIPT" triangle --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc 2>&1)
check "the verdict reads both families" "1" "$(grep -c 'VERDICT ipv6_triangle=Succeeded ipv4_nat=FullCone no_corner_lines=0 inbound_udp=open' <<<"$tri_out")"
check "the phrase is put from the file" "1" "$(count_calls "put-parameter .*--type SecureString .*--value file://$phrase_file")"
check "the phrase is in no AWS call" "0" "$(count_calls 'alpha bravo')"
check "the phrase is not in the instance's script" "0" "$(grep -c 'alpha bravo' "$STUB_DIR/params.json")"
check "the script reads the phrase into /dev/shm" "1" "$(grep -c 'get-parameter .*--with-decryption .*> /dev/shm/bingle-triangle/phrase' "$STUB_DIR/params.json")"
check "bingle_cli deletes the file once read" "1" "$(grep -c -- '--passphrase-file /run/bingle/phrase --remove-passphrase-file' "$STUB_DIR/params.json")"
check "the script names an image without --passphrase-file" "1" "$(grep -c 'RESULT image-too-old' "$STUB_DIR/params.json")"
check "the instance waits for its setup before using docker" "1" "$(grep -c 'cloud-init status --wait' "$STUB_DIR/params.json")"
check "the run uses the tagged image" "1" "$(grep -c '111111111111.dkr.ecr.us-east-1.amazonaws.com/bingle-relay:0.4.1-abc run --handle h1' "$STUB_DIR/params.json")"
check "the parameter is deleted" "yes" "$([[ $(count_calls 'delete-parameter') -ge 1 ]] && echo yes || echo no)"

# triangle: a failed send still deletes the parameter
: > "$STUB_LOG"
STUB_INSTANCE=i-0123 STUB_SEND_FAILS=1 BINGLE_NETWORK=testnet bash "$SCRIPT" triangle --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc >/dev/null 2>&1
check "a failed send still deletes the parameter" "yes" "$([[ $(count_calls 'delete-parameter') -ge 1 ]] && echo yes || echo no)"

# triangle: a closed peer
closed_out=$(STUB_INSTANCE=i-0123 STUB_INBOUND=closed STUB_OUTPUT='IPv6 triangle result: Failed\n[BingleApiImpl::set_nat_type][enter] nat_type=Restricted\n' BINGLE_NETWORK=testnet bash "$SCRIPT" triangle --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc 2>&1)
check "a closed peer's verdict" "1" "$(grep -c 'VERDICT ipv6_triangle=Failed ipv4_nat=Restricted no_corner_lines=0 inbound_udp=closed' <<<"$closed_out")"

# triangle: a run whose client printed nothing that matches still prints a verdict
empty_out=$(STUB_INSTANCE=i-0123 STUB_OUTPUT='RESULT image-pull-failed\n' BINGLE_NETWORK=testnet bash "$SCRIPT" triangle --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc 2>&1)
check "no matching lines still gives a verdict" "1" "$(grep -c 'VERDICT ipv6_triangle=none ipv4_nat=none no_corner_lines=0' <<<"$empty_out")"

# ipv6-loss (#689): the same guards as triangle, and --loss-seconds is at least 60
check "ipv6-loss needs --handle" "1" "$(STUB_INSTANCE=i-0123 run testnet '' ipv6-loss --passphrase-file "$phrase_file" --tag 0.4.1-abc)"
check "ipv6-loss needs a readable passphrase file" "1" "$(STUB_INSTANCE=i-0123 run testnet '' ipv6-loss --handle h1 --passphrase-file "$STUB_DIR/missing" --tag 0.4.1-abc)"
check "ipv6-loss rejects a handle with shell characters" "1" "$(STUB_INSTANCE=i-0123 run testnet '' ipv6-loss --handle 'h1;rm' --passphrase-file "$phrase_file" --tag 0.4.1-abc)"
check "ipv6-loss refuses MainNet" "1" "$(STUB_INSTANCE=i-0123 run mainnet '' ipv6-loss --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc)"
check "--loss-seconds below 60 is refused before any AWS call" "1" "$(STUB_INSTANCE=i-0123 run testnet '' ipv6-loss --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc --loss-seconds 30)"

# ipv6-loss: the phrase is handled as triangle handles it, the instance's script always turns IPv6
# back on, and the verdict line is passed through
loss_output='MARK 2026-12-22T01:00:00Z registered over IPv6; dropping all off-link IPv6 for 90 s\nVERDICT moving=1 moved_to_v4=1 keep_alive_v4=2 listening_false=0\n'
: > "$STUB_LOG"; rm -f "$STUB_DIR/params.json"
loss_out=$(STUB_INSTANCE=i-0123 STUB_OUTPUT="$loss_output" BINGLE_NETWORK=testnet bash "$SCRIPT" ipv6-loss --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc --loss-seconds 90 2>&1)
check "ipv6-loss repeats the verdict after the client's lines" "1" "$(awk '/^---$/{f=1; next} f' <<<"$loss_out" | grep -c '^VERDICT moving=1 moved_to_v4=1 keep_alive_v4=2 listening_false=0')"
check "ipv6-loss puts the phrase from the file" "1" "$(count_calls "put-parameter .*--type SecureString .*--value file://$phrase_file")"
check "ipv6-loss's phrase is in no AWS call" "0" "$(count_calls 'alpha bravo')"
check "ipv6-loss's phrase is not in the instance's script" "0" "$(grep -c 'alpha bravo' "$STUB_DIR/params.json")"
check "ipv6-loss reads the phrase into /dev/shm" "1" "$(grep -c 'get-parameter .*--with-decryption .*> /dev/shm/bingle-ipv6-loss/phrase' "$STUB_DIR/params.json")"
check "ipv6-loss has bingle_cli delete the file once read" "1" "$(grep -c -- '--passphrase-file /run/bingle/phrase --remove-passphrase-file' "$STUB_DIR/params.json")"
check "the instance's script turns IPv6 back on however it ends" "1" "$(grep -c 'trap cleanup EXIT' "$STUB_DIR/params.json")"
check "IPv6 is cut with the two blackhole routes" "1" "$(grep -c 'ip -6 route add blackhole ::/1 && ip -6 route add blackhole 8000::/1' "$STUB_DIR/params.json")"
check "the loss lasts --loss-seconds" "1" "$(grep -c 'sleep 90' "$STUB_DIR/params.json")"
check "ipv6-loss runs the echo peer from the tagged image" "1" "$(grep -c '111111111111.dkr.ecr.us-east-1.amazonaws.com/bingle-relay:0.4.1-abc run --handle h1 .*--echo' "$STUB_DIR/params.json")"
check "ipv6-loss deletes the parameter" "yes" "$([[ $(count_calls 'delete-parameter') -ge 1 ]] && echo yes || echo no)"

# ipv6-loss: a failed send still deletes the parameter, and a run with no verdict says so
: > "$STUB_LOG"
STUB_INSTANCE=i-0123 STUB_SEND_FAILS=1 BINGLE_NETWORK=testnet bash "$SCRIPT" ipv6-loss --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc >/dev/null 2>&1
check "ipv6-loss: a failed send still deletes the parameter" "yes" "$([[ $(count_calls 'delete-parameter') -ge 1 ]] && echo yes || echo no)"
noverdict_out=$(STUB_INSTANCE=i-0123 STUB_OUTPUT='RESULT not-registered-over-ipv6\n' BINGLE_NETWORK=testnet bash "$SCRIPT" ipv6-loss --handle h1 --passphrase-file "$phrase_file" --tag 0.4.1-abc 2>&1)
check "a run with no verdict says so" "1" "$(grep -c '^VERDICT none' <<<"$noverdict_out")"

# down deletes the parameter too, in case a run was interrupted
: > "$STUB_LOG"; BINGLE_NETWORK=testnet bash "$SCRIPT" down >/dev/null 2>&1
check "down deletes the parameter" "1" "$(count_calls 'delete-parameter')"

echo "  $passes passed, $fails failed"
[[ $fails -eq 0 ]]
