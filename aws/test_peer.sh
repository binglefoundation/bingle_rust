#!/usr/bin/env bash
# aws/test_peer.sh
#
# Purpose: create, use and delete a temporary TestNet test peer: an EC2 instance on an Open IPv6
# network (public addresses, inbound UDP open), for the checks that need an Open peer, such as the
# IPv6 triangle test (#587) and direct IPv6 (#501). See aws/test_peer.yaml.
#
# Usage:
#   aws/test_peer.sh up [--region <region>]       create the stack, then print the instance's addresses
#   aws/test_peer.sh shell [--tag <x.y.z>]        open a shell on it, and print the commands to run there
#   aws/test_peer.sh status [--region <region>]   show the stack, the instance and its addresses
#   aws/test_peer.sh down [--region <region>]     delete the stack
#
# Run it after `source ~/.config/bingle/bingle_env.sh testnet` (or with BINGLE_NETWORK=testnet and
# AWS credentials for the TestNet account). It refuses any other network, and, when BINGLE_RELAYS_FILE
# names an inventory, any AWS account but that inventory's. The shell needs the AWS CLI's Session
# Manager plugin. The instance costs a few cents an hour: run `down` when the check is done.

set -euo pipefail

STACK_NAME="bingle-test-peer"
TEMPLATE="$(cd "$(dirname "$0")" && pwd)/test_peer.yaml"
REGION="${AWS_REGION:-$(aws configure get region 2>/dev/null || true)}"
REGION="${REGION:-us-east-1}"
REPO_NAME="bingle-relay"
TAG=""

die() { echo "test_peer: $*" >&2; exit 1; }

usage() {
  sed -n '7,12p' "$0" | sed 's/^# \{0,1\}//'
  exit 1
}

[[ $# -ge 1 ]] || usage
CMD="$1"; shift
while [[ $# -gt 0 ]]; do
  case "$1" in
    --region) REGION="$2"; shift 2 ;;
    --tag) TAG="$2"; shift 2 ;;
    -h|--help) usage ;;
    *) die "unknown option $1" ;;
  esac
done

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

check_network

case "$CMD" in
  up)
    echo "==> creating stack $STACK_NAME in $REGION (account $ACCOUNT_ID)"
    aws cloudformation deploy --region "$REGION" --stack-name "$STACK_NAME" --template-file "$TEMPLATE" --capabilities CAPABILITY_IAM --no-fail-on-empty-changeset
    id=$(instance_id)
    [[ -n "$id" && "$id" != "None" ]] || die "the stack has no instance"
    print_addresses "$id"
    echo "Next: aws/test_peer.sh shell. Delete it afterwards with aws/test_peer.sh down."
    ;;
  status)
    aws cloudformation describe-stacks --region "$REGION" --stack-name "$STACK_NAME" --query 'Stacks[0].StackStatus' --output text 2>/dev/null || { echo "no stack $STACK_NAME in $REGION"; exit 0; }
    id=$(instance_id)
    [[ -n "$id" && "$id" != "None" ]] && print_addresses "$id"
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
  sudo docker rm -f peer 2>/dev/null; read -rsp 'Passphrase: ' P && echo && sudo docker run -dit --name peer --network host --entrypoint /app/bingle_cli ${image} chat --handle <this handle> --node-file /app/nodely_staging_testnet_node.json --passphrase "\$P" --to <other handle> --ipv6-triangle-test --info; unset P

3. Watch the lines that matter (Ctrl-C stops watching; the chat keeps running):
  sudo docker logs -f peer 2>&1 | grep -E --line-buffered 'IPv6 triangle|endpoint6|direct IPv6|Connected|delivered'

4. To send, attach and type a line: sudo docker attach peer
   Session Manager may not pass Docker's detach keys (Ctrl-P Ctrl-Q); Ctrl-C there ends the chat.

Host networking gives bingle_cli the instance's own addresses, so its IPv6 triangle test should
succeed. Type 'exit' to leave the shell; run aws/test_peer.sh down when the check is done.
EOF
    aws ssm start-session --region "$REGION" --target "$id"
    ;;
  down)
    echo "==> deleting stack $STACK_NAME in $REGION"
    aws cloudformation delete-stack --region "$REGION" --stack-name "$STACK_NAME"
    aws cloudformation wait stack-delete-complete --region "$REGION" --stack-name "$STACK_NAME"
    echo "deleted"
    ;;
  *) usage ;;
esac
