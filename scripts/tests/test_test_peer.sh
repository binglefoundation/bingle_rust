#!/usr/bin/env bash
# Tests for aws/test_peer.sh and aws/test_peer.yaml: the peer is TestNet only, and its network is
# open to UDP and nothing else. Offline: a stub `aws` on PATH stands in for the AWS CLI.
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
# region, and every other call is recorded in STUB_LOG and fails, so a test sees whether the script
# got past its guards.
STUB_DIR=$(mktemp -d)
trap 'rm -rf "$STUB_DIR"' EXIT
export STUB_LOG="$STUB_DIR/calls"
cat > "$STUB_DIR/aws" <<'EOF'
#!/usr/bin/env bash
case "$1 $2" in
  "sts get-caller-identity") echo "${STUB_ACCOUNT:-111111111111}" ;;
  "configure get") echo "us-east-1" ;;
  "cloudformation describe-stacks") [[ -n "${STUB_INSTANCE:-}" ]] && echo "$STUB_INSTANCE" || exit 1 ;;
  "ecr describe-images") [[ -n "${STUB_IMAGES:-}" ]] && printf '%b' "$STUB_IMAGES" || exit 1 ;;
  "ssm start-session") echo "$*" >> "$STUB_LOG" ;;
  *) echo "$*" >> "$STUB_LOG"; exit 1 ;;
esac
EOF
chmod +x "$STUB_DIR/aws"
printf '#!/usr/bin/env bash\n' > "$STUB_DIR/session-manager-plugin"
chmod +x "$STUB_DIR/session-manager-plugin"
export PATH="$STUB_DIR:$PATH"

run() { # <network> <inventory file or ''> <args...>; prints the exit status, then "called" if the guard let it through
  local network="$1" inventory="$2"; shift 2
  : > "$STUB_LOG"
  BINGLE_NETWORK="$network" BINGLE_RELAYS_FILE="$inventory" bash "$SCRIPT" "$@" >/dev/null 2>&1
  local status=$?
  if [[ -s "$STUB_LOG" ]]; then echo "$status called"; else echo "$status"; fi
}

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
check "--tag overrides" "1" "$(STUB_INSTANCE=i-0123 STUB_IMAGES="$images" BINGLE_NETWORK=testnet BINGLE_RELAYS_FILE="$inventory" bash "$SCRIPT" shell --tag 0.3.43-5d6f2593 2>&1 | grep -c 'bingle-relay:0.3.43-5d6f2593 chat')"

# the template's network: inbound UDP on 1024-65535 over both families, and no other inbound rule
ingress=$(awk '/SecurityGroupIngress:/{f=1;next} /SecurityGroupEgress:/{f=0} f' "$TEMPLATE")
check "two inbound rules" "2" "$(grep -c 'IpProtocol:' <<<"$ingress")"
check "both inbound rules are UDP" "2" "$(grep -c 'IpProtocol: udp' <<<"$ingress")"
check "inbound covers IPv6" "1" "$(grep -c "CidrIpv6: '::/0'" <<<"$ingress")"
check "no SSH port" "0" "$(grep -cE 'FromPort: 22$' "$TEMPLATE")"

echo "  $passes passed, $fails failed"
[[ $fails -eq 0 ]]
