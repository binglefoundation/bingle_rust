#!/usr/bin/env bash
# aws/test_peer.sh
#
# Purpose: create, use and delete a temporary TestNet test peer: an EC2 instance on an Open IPv6
# network (public addresses, inbound UDP open), for the checks that need an Open peer, such as the
# IPv6 triangle test (#587, #653) and direct IPv6 (#501). See aws/test_peer.yaml.
#
# Usage:
#   aws/test_peer.sh up [--inbound open|closed]   create the stack (or switch its inbound UDP rules), then print its addresses
#   aws/test_peer.sh triangle --handle <h> --passphrase-file <file> [--tag <tag>] [--seconds <n>] [--relay-logs]
#                                                 run the IPv6 triangle test on it and print the result
#   aws/test_peer.sh ipv6-loss --handle <h> --passphrase-file <file> [--tag <tag>] [--loss-seconds <n>]
#                                                 register over IPv6, turn IPv6 off for a while, and check
#                                                 the registration moves to IPv4 (#689)
#   aws/test_peer.sh image                       build this checkout's bingle-relay image and push it to this account's ECR
#   aws/test_peer.sh shell [--tag <tag>]          open a shell on it, and print the commands to run there
#   aws/test_peer.sh status                       show the stack, the instance and its addresses
#   aws/test_peer.sh down                         delete the stack
#   Every command also takes --region <region>.
#
# Run it after `source ~/.config/bingle/bingle_env.sh testnet` (or with BINGLE_NETWORK=testnet and
# AWS credentials for the TestNet account, or your own). It refuses any other network, and, when
# BINGLE_RELAYS_FILE names an inventory, any AWS account but that inventory's. The shell needs the
# AWS CLI's Session Manager plugin. The instance costs a few cents an hour: run `down` when done.
#
# triangle: the passphrase file holds the account's phrase and nothing else. The phrase is put in a
# temporary SSM SecureString parameter, which the instance copies to a file in /dev/shm that
# bingle_cli deletes once read (--remove-passphrase-file); the parameter is deleted when the run
# ends, however it ends. The phrase is never in a command line or the Run Command history.
#
# ipv6-loss: the same passphrase handling. It runs `bingle_cli run --echo` (ranking on, the default)
# until the peer registers over IPv6, then drops all off-link IPv6 for --loss-seconds (default 180;
# on 22 Dec 2026 the move came 96 s into the loss, as IPv6 STUN has to go unanswered first)
# with blackhole routes for ::/1 and 8000::/1, and removes them, whatever happens. The address,
# link-local and on-link routes stay, as on a phone whose router turns IPv6 off: packets just stop
# getting through. The routes are more specific than the default, so router advertisements don't
# replace them. IPv4 is untouched. A chat to the peer's handle during the loss checks that messages still
# flow. The verdict counts the #689 lines between the IPv6 registration and IPv6 coming back.

set -euo pipefail

STACK_NAME="bingle-test-peer"
TEMPLATE="$(cd "$(dirname "$0")" && pwd)/test_peer.yaml"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REGION="${AWS_REGION:-$(aws configure get region 2>/dev/null || true)}"
REGION="${REGION:-us-east-1}"
REPO_NAME="bingle-relay"
PASSPHRASE_PARAMETER="/bingle-test-peer/passphrase"
NODE_FILE_IN_IMAGE="/app/nodely_staging_testnet_node.json"
RELAY_LOG_PREFIX="/bingle/relay/"
TAG=""
INBOUND=""
HANDLE=""
PASSPHRASE_FILE=""
SECONDS_TO_RUN=120
LOSS_SECONDS=180
RELAY_LOGS=0
POLL_SECONDS="${TEST_PEER_POLL_SECONDS:-5}"

die() { echo "test_peer: $*" >&2; exit 1; }

usage() {
  sed -n '8,19p' "$0" | sed 's/^# \{0,1\}//'
  exit 1
}

[[ $# -ge 1 ]] || usage
CMD="$1"; shift
while [[ $# -gt 0 ]]; do
  case "$1" in
    --region) REGION="$2"; shift 2 ;;
    --tag) TAG="$2"; shift 2 ;;
    --inbound) INBOUND="$2"; shift 2 ;;
    --handle) HANDLE="$2"; shift 2 ;;
    --passphrase-file) PASSPHRASE_FILE="$2"; shift 2 ;;
    --seconds) SECONDS_TO_RUN="$2"; shift 2 ;;
    --loss-seconds) LOSS_SECONDS="$2"; shift 2 ;;
    --relay-logs) RELAY_LOGS=1; shift ;;
    -h|--help) usage ;;
    *) die "unknown option $1" ;;
  esac
done

case "$INBOUND" in
  ""|open|closed) ;;
  *) die "--inbound is open or closed, not '$INBOUND'" ;;
esac
[[ "$SECONDS_TO_RUN" =~ ^[0-9]+$ && "$SECONDS_TO_RUN" -ge 30 ]] || die "--seconds is a whole number, at least 30 (the triangle test takes about 20 s after STUN)"
[[ "$LOSS_SECONDS" =~ ^[0-9]+$ && "$LOSS_SECONDS" -ge 60 ]] || die "--loss-seconds is a whole number, at least 60 (the move waits for IPv6 STUN to go unanswered, then a 10 s debounce)"

# TestNet only: the peer opens inbound UDP to the world and is meant for test accounts.
check_network() {
  [[ "${BINGLE_NETWORK:-}" == "testnet" ]] || die "BINGLE_NETWORK is '${BINGLE_NETWORK:-}', not testnet; run: source ~/.config/bingle/bingle_env.sh testnet"
  ACCOUNT_ID=$(aws sts get-caller-identity --query Account --output text) || die "not signed in to AWS"
  if [[ -n "${BINGLE_RELAYS_FILE:-}" && -f "${BINGLE_RELAYS_FILE}" ]]; then
    local inv_account
    inv_account=$(sed -n 's/^ACCOUNT_ID=//p' "$BINGLE_RELAYS_FILE" | head -1)
    [[ -z "$inv_account" || "$inv_account" == "$ACCOUNT_ID" ]] || die "signed in to AWS account $ACCOUNT_ID, but the TestNet inventory is in $inv_account"
  fi
}

instance_id() {
  aws cloudformation describe-stacks --region "$REGION" --stack-name "$STACK_NAME" --query "Stacks[0].Outputs[?OutputKey=='InstanceId'].OutputValue" --output text 2>/dev/null || true
}

print_addresses() {
  local id="$1"
  aws ec2 describe-instances --region "$REGION" --instance-ids "$id" --query 'Reservations[0].Instances[0].{state:State.Name,ipv4:PublicIpAddress,ipv6:NetworkInterfaces[0].Ipv6Addresses[0].Ipv6Address}' --output table
}

# "<ipv4> <ipv6>" of the instance.
addresses() {
  aws ec2 describe-instances --region "$REGION" --instance-ids "$1" --query 'Reservations[0].Instances[0].[PublicIpAddress,NetworkInterfaces[0].Ipv6Addresses[0].Ipv6Address]' --output text
}

# The newest image's version tag (x.y.z-commit), when --tag isn't given. The CLI applies --query to
# each page of results separately, so every image is listed and sorted here instead; and `latest`
# is skipped, as it names the image only by when it was pushed.
latest_tag() {
  aws ecr describe-images --region "$REGION" --repository-name "$REPO_NAME" --query 'imageDetails[].[imagePushedAt,join(`,`,imageTags||[`none`])]' --output text | pick_version_tag
}

# Reads "<pushed at><TAB><tag,tag,...>" lines and prints the first version tag of the newest one.
pick_version_tag() {
  sort | tr ',\t' '\n\n' | grep -E '^[0-9]+\.[0-9]+\.[0-9]+' | tail -n 1
}

# The script Run Command runs on the instance, as root. It holds no secret: the phrase is fetched
# from the parameter into /dev/shm, and bingle_cli deletes that file once read.
remote_script() { # <image> <handle> <seconds>
  local image="$1" handle="$2" seconds="$3" registry="${1%%/*}"
  cat <<EOF
set -uo pipefail
cloud-init status --wait >/dev/null 2>&1
command -v docker >/dev/null && systemctl is-active --quiet docker || { echo 'RESULT docker-not-ready'; exit 1; }
aws ecr get-login-password --region ${REGION} | docker login --username AWS --password-stdin ${registry} >/dev/null || { echo 'RESULT ecr-login-failed'; exit 1; }
docker pull -q ${image} >/dev/null || { echo 'RESULT image-pull-failed'; exit 1; }
docker rm -f bingle-triangle >/dev/null 2>&1
install -d -m 700 /dev/shm/bingle-triangle
( umask 077; aws ssm get-parameter --region ${REGION} --name ${PASSPHRASE_PARAMETER} --with-decryption --query Parameter.Value --output text > /dev/shm/bingle-triangle/phrase ) || { echo 'RESULT passphrase-read-failed'; rm -rf /dev/shm/bingle-triangle; exit 1; }
log=/var/tmp/bingle-triangle-\$(date -u +%Y%m%dT%H%M%SZ).log
timeout ${seconds} docker run --rm --name bingle-triangle --network host -v /dev/shm/bingle-triangle:/run/bingle --entrypoint /app/bingle_cli ${image} run --handle ${handle} --node-file ${NODE_FILE_IN_IMAGE} --passphrase-file /run/bingle/phrase --remove-passphrase-file --info > "\$log" 2>&1
docker rm -f bingle-triangle >/dev/null 2>&1
rm -rf /dev/shm/bingle-triangle
echo "LOG \$log"
grep -q 'Unknown option: --passphrase-file' "\$log" && { echo 'RESULT image-too-old: its bingle_cli has no --passphrase-file (#628, in 0.4.1); pass a newer --tag'; exit 1; }
grep -E 'nat_type_v6 |IPv6 triangle|TriangleTest1 for|set_nat_type\]\[enter\]|noCornerNode":true|no corner node|endpoint6|RELAY STARTUP ABORTED|Error:' "\$log" | grep -v -i passphrase | cut -c1-300 | tail -n 40 || true
EOF
}

# The ipv6-loss script for Run Command (#689), as root. Like remote_script, it holds no secret. It
# removes the blackhole routes however it ends (the EXIT trap), so the instance never stays without IPv6.
remote_ipv6_loss_script() { # <image> <handle> <loss seconds>
  local image="$1" handle="$2" loss="$3" registry="${1%%/*}"
  cat <<EOF
set -uo pipefail
cloud-init status --wait >/dev/null 2>&1
command -v docker >/dev/null && systemctl is-active --quiet docker || { echo 'RESULT docker-not-ready'; exit 1; }
[ -n "\$(ip -6 route show default)" ] || { echo 'RESULT no-ipv6-default-route'; exit 1; }
ipv6_on() { ip -6 route del blackhole ::/1 2>/dev/null; ip -6 route del blackhole 8000::/1 2>/dev/null; return 0; }
ipv6_off() { ip -6 route add blackhole ::/1 && ip -6 route add blackhole 8000::/1; }
cleanup() { ipv6_on; docker rm -f bingle-ipv6-loss >/dev/null 2>&1; rm -rf /dev/shm/bingle-ipv6-loss; }
trap cleanup EXIT
aws ecr get-login-password --region ${REGION} | docker login --username AWS --password-stdin ${registry} >/dev/null || { echo 'RESULT ecr-login-failed'; exit 1; }
docker pull -q ${image} >/dev/null || { echo 'RESULT image-pull-failed'; exit 1; }
docker rm -f bingle-ipv6-loss >/dev/null 2>&1
install -d -m 700 /dev/shm/bingle-ipv6-loss
( umask 077; aws ssm get-parameter --region ${REGION} --name ${PASSPHRASE_PARAMETER} --with-decryption --query Parameter.Value --output text > /dev/shm/bingle-ipv6-loss/phrase ) || { echo 'RESULT passphrase-read-failed'; exit 1; }
log=/var/tmp/bingle-ipv6-loss-\$(date -u +%Y%m%dT%H%M%SZ).log
docker run -d --name bingle-ipv6-loss --network host -v /dev/shm/bingle-ipv6-loss:/run/bingle --entrypoint /app/bingle_cli ${image} run --handle ${handle} --node-file ${NODE_FILE_IN_IMAGE} --passphrase-file /run/bingle/phrase --remove-passphrase-file --echo --info >/dev/null || { echo 'RESULT run-failed'; exit 1; }
# bingle_cli logs no ip_family_in_use (the app's on_listening does): the keep-alive line names the
# relay address it registered over, an IPv6 one in brackets.
v6_keep_alive='keep-alive to relay [A-Z0-9]+ \(\['
v4_keep_alive='keep-alive to relay [A-Z0-9]+ \([0-9]'
registered=0
for _ in \$(seq 1 90); do
  grep -qE "\$v6_keep_alive" <<<"\$(docker logs bingle-ipv6-loss 2>&1)" && { registered=1; break; }
  sleep 2
done
if [ \$registered -eq 0 ]; then
  docker logs bingle-ipv6-loss > "\$log" 2>&1
  echo "LOG \$log"
  grep -E 'notify_listening|keep-alive to relay|best IP family|Error:|RELAY STARTUP ABORTED' "\$log" | grep -v -i passphrase | cut -c1-300 | tail -n 20
  echo 'RESULT not-registered-over-ipv6: the move from IPv6 needs a registration over IPv6 first'
  exit 1
fi
echo "MARK \$(date -u +%FT%TZ) registered over IPv6; dropping all off-link IPv6 for ${loss} s"
ipv6_off || { echo 'RESULT could-not-add-the-blackhole-routes'; exit 1; }
sleep ${loss}
lines_at_restore=\$(docker logs bingle-ipv6-loss 2>&1 | wc -l)
echo "MARK \$(date -u +%FT%TZ) turning IPv6 back on"
ipv6_on
sleep 60
docker logs bingle-ipv6-loss > "\$log" 2>&1
echo "LOG \$log"
first_v6=\$(grep -nE "\$v6_keep_alive" "\$log" | head -n 1 | cut -d: -f1)
window=\$(sed -n "\${first_v6},\${lines_at_restore}p" "\$log")
grep -E 'notify_listening|keep-alive to relay|STUN stopped answering|moving the registration|registration moved|delivered|Echo|Error:|RELAY STARTUP ABORTED' <<<"\$window" | grep -v -i passphrase | cut -c1-300 | tail -n 40
echo "--- after IPv6 came back"
tail -n +"\$((lines_at_restore + 1))" "\$log" | grep -E 'notify_listening|keep-alive to relay|registration moved|moving the registration' | cut -c1-300 | tail -n 10
echo "VERDICT moving=\$(grep -c 'moving the registration to IPv4' <<<"\$window") moved_to_v4=\$(grep -c 'registration moved to V4' <<<"\$window") keep_alive_v4=\$(grep -cE "\$v4_keep_alive" <<<"\$window") listening_false=\$(grep -c 'listening=false' <<<"\$window")"
EOF
}

# Prints the verdict from the client's lines on stdin: the IPv6 triangle result and the IPv4 NAT type.
# Every grep may match nothing, which pipefail would turn into an exit, hence the `|| true`s.
verdict() {
  local lines v6 v4 corner
  lines=$(cat)
  v6=$(grep -oE 'IPv6 triangle result: [A-Za-z]+' <<<"$lines" | tail -n 1 | awk '{print $4}' || true)
  v4=$(grep -oE 'set_nat_type\]\[enter\] nat_type=[A-Za-z]+' <<<"$lines" | tail -n 1 | sed 's/.*=//' || true)
  corner=$(grep -cE 'noCornerNode":true|no corner node' <<<"$lines" || true)
  echo "VERDICT ipv6_triangle=${v6:-none} ipv4_nat=${v4:-none} no_corner_lines=${corner}"
}

# Deletes the passphrase parameter; run on every exit of `triangle`.
delete_parameter() {
  aws ssm delete-parameter --region "$REGION" --name "$PASSPHRASE_PARAMETER" >/dev/null 2>&1 || true
}

# The relays' CloudWatch lines that mention the peer's addresses between two times (epoch ms).
relay_lines() { # <ipv4> <ipv6> <start ms> <end ms>
  local v4="$1" v6="$2" start="$3" end="$4" group groups
  groups=$(aws logs describe-log-groups --region "$REGION" --log-group-name-prefix "$RELAY_LOG_PREFIX" --query 'logGroups[].logGroupName' --output text 2>/dev/null || true)
  [[ -n "$groups" && "$groups" != "None" ]] || { echo "  (no log groups under $RELAY_LOG_PREFIX in $REGION)"; return 0; }
  for group in $groups; do
    echo "== $group"
    aws logs filter-log-events --region "$REGION" --log-group-name "$group" --start-time "$start" --end-time "$end" --filter-pattern "?\"$v4\" ?\"$v6\"" --query 'events[].message' --output text 2>/dev/null | tr '\t' '\n' | grep -E 'TriangleTest[123]|on_triangle_test|connect timeout' | grep -v -i passphrase | cut -c1-300 | head -n 30 || echo "  (no triangle lines for the peer)"
  done
}

now_ms() { echo "$(( $(date +%s) * 1000 ))"; }

# Checks --handle and --passphrase-file and finds the instance and the image, for triangle and
# ipv6-loss. Sets id, image, peer_v4, peer_v6 and inbound.
prepare_run() { # <command name>
  [[ -n "$HANDLE" ]] || die "$1 needs --handle <the account's handle>"
  [[ "$HANDLE" =~ ^[A-Za-z0-9._-]+$ ]] || die "--handle '$HANDLE' has characters a handle can't have"
  [[ -n "$PASSPHRASE_FILE" && -r "$PASSPHRASE_FILE" ]] || die "$1 needs --passphrase-file <a readable file holding the phrase>"
  id=$(instance_id)
  [[ -n "$id" && "$id" != "None" ]] || die "no test peer in $REGION; run: aws/test_peer.sh up"
  [[ -n "$TAG" ]] || TAG=$(latest_tag)
  [[ -n "$TAG" ]] || die "no version tag in $REPO_NAME; pass --tag, or push one with aws/test_peer.sh image"
  image="${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com/${REPO_NAME}:${TAG}"
  read -r peer_v4 peer_v6 <<<"$(addresses "$id")"
  inbound=$(aws cloudformation describe-stacks --region "$REGION" --stack-name "$STACK_NAME" --query "Stacks[0].Outputs[?OutputKey=='InboundUdp'].OutputValue" --output text 2>/dev/null || true)
}

# Runs a script on the instance with Run Command and waits for it, with the passphrase in its
# parameter for the duration. Sets command_id, status, output, start and end (epoch ms). The caller
# sets an EXIT trap that runs delete_parameter first, so the parameter goes however the run ends.
run_on_peer() { # <script file> <seconds the script may take> <comment>
  local script="$1" seconds="$2" comment="$3" params
  aws ssm put-parameter --region "$REGION" --name "$PASSPHRASE_PARAMETER" --type SecureString --overwrite --value "file://$PASSPHRASE_FILE" >/dev/null || die "could not store the passphrase parameter"
  params="$script.params.json"
  python3 -c 'import json,sys; print(json.dumps({"commands": open(sys.argv[1]).read().splitlines(), "executionTimeout": [str(int(sys.argv[2]) + 300)]}))' "$script" "$seconds" > "$params"
  start=$(now_ms)
  command_id=$(aws ssm send-command --region "$REGION" --instance-ids "$id" --document-name AWS-RunShellScript --comment "$comment" --parameters "file://$params" --query Command.CommandId --output text) || die "send-command failed"
  status="Pending"
  for _ in $(seq 1 $(( (seconds + 300) / 5 ))); do
    sleep "$POLL_SECONDS"
    status=$(aws ssm get-command-invocation --region "$REGION" --command-id "$command_id" --instance-id "$id" --query Status --output text 2>/dev/null || echo Pending)
    case "$status" in Pending|InProgress|Delayed) ;; *) break ;; esac
  done
  end=$(now_ms)
  delete_parameter
  output=$(aws ssm get-command-invocation --region "$REGION" --command-id "$command_id" --instance-id "$id" --query StandardOutputContent --output text 2>/dev/null || true)
}

check_network

case "$CMD" in
  up)
    params=()
    [[ -n "$INBOUND" ]] && params=(--parameter-overrides "InboundUdp=$INBOUND")
    echo "==> creating or updating stack $STACK_NAME in $REGION (account $ACCOUNT_ID)${INBOUND:+, inbound UDP $INBOUND}"
    aws cloudformation deploy --region "$REGION" --stack-name "$STACK_NAME" --template-file "$TEMPLATE" --capabilities CAPABILITY_IAM --no-fail-on-empty-changeset ${params[@]+"${params[@]}"}
    id=$(instance_id)
    [[ -n "$id" && "$id" != "None" ]] || die "the stack has no instance"
    print_addresses "$id"
    echo "Next: aws/test_peer.sh triangle or shell. Delete it afterwards with aws/test_peer.sh down."
    ;;
  status)
    aws cloudformation describe-stacks --region "$REGION" --stack-name "$STACK_NAME" --query 'Stacks[0].StackStatus' --output text 2>/dev/null || { echo "no stack $STACK_NAME in $REGION"; exit 0; }
    aws cloudformation describe-stacks --region "$REGION" --stack-name "$STACK_NAME" --query "Stacks[0].Outputs[?OutputKey=='InboundUdp'].OutputValue" --output text 2>/dev/null | sed 's/^/inbound UDP: /'
    id=$(instance_id)
    [[ -n "$id" && "$id" != "None" ]] && print_addresses "$id"
    ;;
  image)
    command -v docker >/dev/null || die "docker is not installed"
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO_ROOT/bingle_core/Cargo.toml" | head -n 1)
    [[ -n "$version" ]] || die "could not read the version from bingle_core/Cargo.toml"
    TAG="${TAG:-$version-$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD)}"
    registry="${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com"
    echo "==> building $REPO_NAME:$TAG (arm64) from $REPO_ROOT"
    bash "$REPO_ROOT/scripts/build_cli_image.sh" --platform linux/arm64 --tag "$REPO_NAME:$TAG"
    aws ecr describe-repositories --region "$REGION" --repository-names "$REPO_NAME" >/dev/null 2>&1 || aws ecr create-repository --region "$REGION" --repository-name "$REPO_NAME" >/dev/null
    aws ecr get-login-password --region "$REGION" | docker login --username AWS --password-stdin "$registry"
    docker tag "$REPO_NAME:$TAG" "$registry/$REPO_NAME:$TAG"
    docker push "$registry/$REPO_NAME:$TAG"
    echo "pushed $registry/$REPO_NAME:$TAG; run: aws/test_peer.sh triangle --tag $TAG ..."
    ;;
  triangle)
    prepare_run triangle
    echo "==> IPv6 triangle test on $id ($peer_v4, $peer_v6; inbound UDP ${inbound:-open}) as $HANDLE, image $TAG, for ${SECONDS_TO_RUN} s"
    work=$(mktemp -d)
    trap 'delete_parameter; rm -rf "$work"' EXIT
    remote_script "$image" "$HANDLE" "$SECONDS_TO_RUN" > "$work/script.sh"
    run_on_peer "$work/script.sh" "$SECONDS_TO_RUN" "bingle IPv6 triangle test (#653)"
    echo "--- client (command $command_id, $status)"
    echo "$output"
    if [[ $RELAY_LOGS -eq 1 ]]; then
      echo "--- relays"
      relay_lines "$peer_v4" "$peer_v6" "$(( start - 5000 ))" "$(( end + 5000 ))"
    fi
    echo "---"
    verdict <<<"$output" | sed "s/\$/ inbound_udp=${inbound:-open}/"
    ;;
  ipv6-loss)
    prepare_run ipv6-loss
    # Registration over IPv6 (up to 180 s), the loss, then 60 s with IPv6 back.
    total=$(( 180 + LOSS_SECONDS + 60 ))
    echo "==> IPv6 loss on $id ($peer_v4, $peer_v6; inbound UDP ${inbound:-open}) as $HANDLE, image $TAG: IPv6 off for ${LOSS_SECONDS} s once registered over it; up to ${total} s"
    echo "    During the loss, chat to $HANDLE from another account: the peer runs with --echo."
    work=$(mktemp -d)
    trap 'delete_parameter; rm -rf "$work"' EXIT
    remote_ipv6_loss_script "$image" "$HANDLE" "$LOSS_SECONDS" > "$work/script.sh"
    run_on_peer "$work/script.sh" "$total" "bingle IPv6 loss test (#689)"
    echo "--- client (command $command_id, $status)"
    echo "$output"
    echo "---"
    grep -E '^VERDICT' <<<"$output" || echo "VERDICT none (see RESULT above)"
    echo "Passes with moving=1 or more, moved_to_v4=1 or more, keep_alive_v4=1 or more and listening_false=0."
    ;;
  shell)
    id=$(instance_id)
    [[ -n "$id" && "$id" != "None" ]] || die "no test peer in $REGION; run: aws/test_peer.sh up"
    command -v session-manager-plugin >/dev/null || die "the AWS CLI Session Manager plugin is not installed"
    [[ -n "$TAG" ]] || TAG=$(latest_tag)
    [[ -n "$TAG" ]] || die "no version tag in $REPO_NAME; pass --tag"
    image="${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com/${REPO_NAME}:${TAG}"
    cat <<EOF
On the peer, paste these one at a time. Each is one line. Fill in the account's own handle and the
other side's handle: without a state file, chat needs --handle.

1. Pull the image:
  aws ecr get-login-password --region ${REGION} | sudo docker login --username AWS --password-stdin ${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com && sudo docker pull ${image}

2. Start the chat in the background, so it outlives this session (it asks for the passphrase):
  sudo docker rm -f peer 2>/dev/null; read -rsp 'Passphrase: ' P && echo && sudo docker run -dit --name peer --network host --entrypoint /app/bingle_cli ${image} chat --handle <this handle> --node-file ${NODE_FILE_IN_IMAGE} --passphrase "\$P" --to <other handle> --info; unset P

3. Watch the lines that matter (Ctrl-C stops watching; the chat keeps running):
  sudo docker logs -f peer 2>&1 | grep -E --line-buffered 'IPv6 triangle|endpoint6|direct IPv6|Connected|delivered'

4. To send, attach and type a line: sudo docker attach peer
   Session Manager may not pass Docker's detach keys (Ctrl-P Ctrl-Q); Ctrl-C there ends the chat.

Host networking gives bingle_cli the instance's own addresses, so its IPv6 triangle test (on by
default) should succeed. Type 'exit' to leave the shell; run aws/test_peer.sh down when done.
EOF
    aws ssm start-session --region "$REGION" --target "$id"
    ;;
  down)
    echo "==> deleting stack $STACK_NAME in $REGION"
    delete_parameter
    aws cloudformation delete-stack --region "$REGION" --stack-name "$STACK_NAME"
    aws cloudformation wait stack-delete-complete --region "$REGION" --stack-name "$STACK_NAME"
    echo "deleted"
    ;;
  *) usage ;;
esac
