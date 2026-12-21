#!/usr/bin/env bash
# aws/deploy_gateway.sh
#
# Purpose: build and deploy the Bingle email gateway (epic #63, issue #473): `bingle_cli logclient`
# and `scripts/mailer.sh` as two more containers in an express relay's Fargate task (#672), with the
# state file and Maildir on EFS. See SUPPORT_EMAIL.md.
#
# Two stacks take part:
#   - the gateway stack (aws/gateway_stack.yaml) owns the EFS volume, the task security group, the
#     SES and first-start secret permissions (granted to the relay stack's roles), the log group
#     and the alarms;
#   - the relay stack (aws/relay_express.yaml) runs the containers, from its Gateway* parameters.
# A full deploy applies the gateway stack, then sets the relay stack's Gateway* parameters, which
# restarts the relay task. --redeploy-only changes only the relay stack's gateway image.
#
# A gateway deployed before #672 runs as its own service in the gateway stack. The first full
# deploy with this script moves it: the gateway stack update removes that service (logclient saves
# its state file as it stops), then the relay task starts the containers on the same EFS volume.
#
# Usage:
#   aws/deploy_gateway.sh --relay-stack <name> --to <email> --from <address> [options]
#   aws/deploy_gateway.sh --relay-stack <name> --redeploy-only [options]
#
# Options:
#   --relay-stack <name>       (Required) The express relay stack whose task runs the gateway
#   --to <email>               Where the emails go (required for a new gateway; a full deploy of
#                              an existing one keeps its current value)
#   --from <address>           The verified SES address they come from (as for --to)
#   --handle <handle>          The account handle, with --passphrase-secret
#   --passphrase-secret <arn>  Secrets Manager secret holding the account's recovery phrase, read
#                              on the first start to import the account into the state file. A
#                              new stack needs it; a later full deploy without it stops passing it.
#   --spam-limit <n>           Per-sender daily limit on forwarded messages (default: the current
#                              value, or 20 for a new gateway)
#   --poll-interval <secs>     Seconds between Sidewinder Mailbox reads (default: the current
#                              value, or 900 for a new gateway; 0 reads it only on start)
#   --node-file <path>         Algorand node file in the image (default: the current value, or the
#                              relay stack's)
#   --alarm-email <email>      Turn on the gateway alarms (#487), sent to this address through SNS.
#                              AWS emails it a confirmation link to click once. A full deploy of an
#                              existing stack without it keeps the stack's current alarm address
#   --no-alarms                Turn the alarms off (a full deploy)
#   --stack-name <name>        Gateway stack name (default: bingle-gateway-<relay stack>)
#   --region <region>          AWS region (default: from aws configure)
#   --repo-name <name>         ECR repository name (default: bingle-gateway)
#   --redeploy-only            Apply the checked-out aws/relay_express.yaml and the new gateway
#                              image to the relay stack, keeping every other parameter's value. It
#                              goes through a change set (aws/lib/changeset.sh, #528): printed,
#                              then executed without asking when it only replaces the task
#                              definition and updates the service, and otherwise only after a y/N
#                              prompt. The gateway stack is not changed: a change to
#                              aws/gateway_stack.yaml needs a full deploy. A roll doesn't use
#                              it: aws/deploy_relay.sh --gateway-tag changes both images in the
#                              relay's own change set, so the relay restarts once (#718). It is
#                              for a gateway-only redeploy
#   --yes                      With --redeploy-only, execute the change set without asking
#   --dry-run                  With --redeploy-only, create and print the change set, then delete
#                              it: nothing is built, pushed or changed
#   --tag <tag>                Image tag (default: latest, or from .build_number if it exists)
#   --no-build                 Deploy the local image <repo-name>:<tag> as built
#   --cost-tag <tag>           Cost allocation tag (default: bingle_dev)

set -euo pipefail

RELAY_STACK=""
STACK_NAME=""
TO_EMAIL=""
FROM_ADDRESS=""
HANDLE=""
PASSPHRASE_SECRET=""
SPAM_LIMIT=""
# set when --spam-limit is given, since an empty limit (no limit) is a value of its own
SPAM_LIMIT_SET=0
POLL_INTERVAL=""
NODE_FILE=""
ALARM_EMAIL=""
NO_ALARMS=0
REGION=$(aws configure get region || true)
REPO_NAME="bingle-gateway"
COST_TAG="bingle_dev"
REDEPLOY_ONLY=0
NO_BUILD=0
TAG="latest"
YES=0
DRY_RUN=0
# Seconds verify_service_image waits for the ECS rollout to finish after CloudFormation does.
ROLLOUT_TIMEOUT=600

if [[ -f .build_number ]]; then
  TAG=$(cat .build_number)
fi

usage() {
  echo "Usage: $0 --relay-stack <name> --to <email> --from <address> [options]"
  echo "       $0 --relay-stack <name> --redeploy-only [options]"
  echo "Options:"
  echo "  --relay-stack <name>       (Required) The express relay stack whose task runs the gateway"
  echo "  --to <email>               Where the emails go (required for a new gateway; default: keep the current one)"
  echo "  --from <address>           The verified SES address they come from (required for a new gateway; default: keep the current one)"
  echo "  --handle <handle>          The account handle, with --passphrase-secret"
  echo "  --passphrase-secret <arn>  Secret holding the account's recovery phrase, for the first start (a new stack needs it)"
  echo "  --spam-limit <n>           Per-sender daily limit (default: keep the current one, or 20)"
  echo "  --poll-interval <secs>     Seconds between Sidewinder Mailbox reads (default: keep the current one, or 900; 0 only on start)"
  echo "  --node-file <path>         Algorand node file in the image (default: keep the current one, or the relay stack's)"
  echo "  --alarm-email <email>      Send the gateway alarms to this address through SNS (default: keep the stack's)"
  echo "  --no-alarms                Turn the gateway alarms off"
  echo "  --stack-name <name>        Gateway stack name (default: bingle-gateway-<relay stack>)"
  echo "  --region <region>          AWS region (default: $REGION)"
  echo "  --repo-name <name>         ECR repository name (default: $REPO_NAME)"
  echo "  --redeploy-only            Apply the checked-out relay template and the new gateway image to the relay stack, keeping every other parameter"
  echo "  --yes                      With --redeploy-only, execute the change set without asking, even outside the expected changes"
  echo "  --dry-run                  With --redeploy-only, print the change set and delete it; build, push and change nothing"
  echo "  --tag <tag>                Image tag (default: $TAG)"
  echo "  --no-build                 Deploy the local image <repo-name>:<tag> instead of building it"
  echo "  --cost-tag <tag>           Cost allocation tag (default: $COST_TAG)"
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --relay-stack) RELAY_STACK="$2"; shift 2 ;;
    --to) TO_EMAIL="$2"; shift 2 ;;
    --from) FROM_ADDRESS="$2"; shift 2 ;;
    --handle) HANDLE="$2"; shift 2 ;;
    --passphrase-secret) PASSPHRASE_SECRET="$2"; shift 2 ;;
    --spam-limit) SPAM_LIMIT="$2"; SPAM_LIMIT_SET=1; shift 2 ;;
    --poll-interval) POLL_INTERVAL="$2"; shift 2 ;;
    --node-file) NODE_FILE="$2"; shift 2 ;;
    --alarm-email) ALARM_EMAIL="$2"; shift 2 ;;
    --no-alarms) NO_ALARMS=1; shift ;;
    --stack-name) STACK_NAME="$2"; shift 2 ;;
    --region) REGION="$2"; shift 2 ;;
    --repo-name) REPO_NAME="$2"; shift 2 ;;
    --redeploy-only) REDEPLOY_ONLY=1; shift ;;
    --tag) TAG="$2"; shift 2 ;;
    --no-build) NO_BUILD=1; shift ;;
    --cost-tag) COST_TAG="$2"; shift 2 ;;
    --yes) YES=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "Unknown argument: $1"; usage ;;
  esac
done

fail() {
  echo "[gateway] ✗ $*" >&2
  exit 1
}

[[ -n "$RELAY_STACK" ]] || { echo "Error: --relay-stack is required."; usage; }
[[ -n "$REGION" ]] || fail "no region: pass --region or set one with aws configure"
if [[ $REDEPLOY_ONLY -eq 0 ]]; then
  [[ "$SPAM_LIMIT" =~ ^[0-9]*$ ]] || fail "--spam-limit must be a whole number, got '$SPAM_LIMIT'"
  [[ -z "$POLL_INTERVAL" || "$POLL_INTERVAL" =~ ^[0-9]+$ ]] || fail "--poll-interval must be a whole number of seconds, got '$POLL_INTERVAL'"
  if [[ -n "$PASSPHRASE_SECRET" && -z "$HANDLE" ]] || [[ -z "$PASSPHRASE_SECRET" && -n "$HANDLE" ]]; then
    fail "--handle and --passphrase-secret go together"
  fi
elif [[ -n "$TO_EMAIL$FROM_ADDRESS$HANDLE$PASSPHRASE_SECRET$POLL_INTERVAL$NODE_FILE$ALARM_EMAIL" || $NO_ALARMS -eq 1 || $SPAM_LIMIT_SET -eq 1 ]]; then
  fail "--redeploy-only keeps every setting but the image; drop the other settings or do a full deploy"
fi
if [[ -n "$ALARM_EMAIL" && $NO_ALARMS -eq 1 ]]; then
  fail "--alarm-email and --no-alarms go separately"
fi
if [[ -n "$ALARM_EMAIL" && ! "$ALARM_EMAIL" =~ ^[^[:space:]@]+@[^[:space:]@]+$ ]]; then
  fail "--alarm-email must be an address like ops@example.com, got '$ALARM_EMAIL'"
fi
if [[ $REDEPLOY_ONLY -eq 0 && ( $DRY_RUN -eq 1 || $YES -eq 1 ) ]]; then
  fail "--dry-run and --yes go with --redeploy-only"
fi

# shellcheck source=aws/lib/changeset.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/changeset.sh"
CS_PREFIX="[gateway]"
STACK_NAME="${STACK_NAME:-bingle-gateway-${RELAY_STACK}}"

relay_resource() {
  aws cloudformation describe-stack-resource --stack-name "$RELAY_STACK" --logical-resource-id "$1" --region "$REGION" --query "StackResourceDetail.PhysicalResourceId" --output text
}

stack_output() {
  aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Outputs[?OutputKey=='$1'] | [0].OutputValue" --output text
}

# param_of <stack> <key>: the stack's value for the parameter, or empty when it has none.
param_of() {
  local value
  value=$(aws cloudformation describe-stacks --stack-name "$1" --region "$REGION" --query "Stacks[0].Parameters[?ParameterKey=='$2'] | [0].ParameterValue" --output text 2>/dev/null) || value=""
  [[ "$value" == None ]] && value=""
  echo "$value"
}

# The relay stack's network, cluster, service and roles. The gateway runs in an express relay's
# Fargate task; an ec2 relay (aws/relay_stack.yaml, which has InstanceType) can't host it.
CLUSTER=$(relay_resource ECSCluster) || fail "relay stack '$RELAY_STACK' not found in $REGION"
[[ -z "$(param_of "$RELAY_STACK" InstanceType)" ]] || fail "relay stack '$RELAY_STACK' is an ec2 relay (aws/relay_stack.yaml); the gateway runs only in an express relay's task"
VPC_ID=$(relay_resource VPC)
SUBNET_ID=$(relay_resource Subnet)
SERVICE=$(relay_resource RelayService)
TASK_ROLE=$(relay_resource ECSTaskRole)
EXECUTION_ROLE=$(relay_resource ECSTaskExecutionRole)
# The gateway image the relay task runs now; empty when the relay has no gateway containers yet.
RELAY_GATEWAY_IMAGE=$(param_of "$RELAY_STACK" GatewayImageUri)

STACK_EXISTS=0
if STACK_STATUS=$(aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].StackStatus" --output text 2>/dev/null); then
  STACK_EXISTS=1
fi
# A first deploy that failed leaves a stack that can only be deleted. Its EFS volume is retained,
# and is empty unless logclient got as far as saving the state file.
if [[ "${STACK_STATUS:-}" == "ROLLBACK_COMPLETE" ]]; then
  fail "stack '$STACK_NAME' is ROLLBACK_COMPLETE from a failed first deploy; delete it (aws cloudformation delete-stack --stack-name $STACK_NAME --region $REGION) and the EFS volume it retained, named $STACK_NAME-data, then deploy again"
fi
if [[ $REDEPLOY_ONLY -eq 1 && $STACK_EXISTS -eq 0 ]]; then
  fail "--redeploy-only needs an existing stack, and '$STACK_NAME' does not exist"
fi
if [[ $REDEPLOY_ONLY -eq 1 && -z "$RELAY_GATEWAY_IMAGE" ]]; then
  fail "relay stack '$RELAY_STACK' does not run the gateway yet; a gateway deployed before #672 runs as its own service, and one full deploy (without --redeploy-only) moves it into the relay task, keeping its settings"
fi
# One relay task hosts one gateway: refuse to point it at another gateway stack's volume.
RELAY_GATEWAY_STACK=$(param_of "$RELAY_STACK" GatewayStackName)
if [[ -n "$RELAY_GATEWAY_IMAGE" && "$RELAY_GATEWAY_STACK" != "$STACK_NAME" ]]; then
  fail "relay stack '$RELAY_STACK' already runs the gateway of stack '$RELAY_GATEWAY_STACK', not '$STACK_NAME'"
fi
if [[ $STACK_EXISTS -eq 0 && -z "$PASSPHRASE_SECRET" ]]; then
  fail "a new gateway has an empty state file, so the first deploy needs --handle and --passphrase-secret"
fi

# A full deploy keeps each setting it isn't given: from the relay stack's Gateway* parameters once
# the gateway runs there, or from a pre-#672 gateway stack's own parameters, which the first full
# deploy moves across. A new gateway needs --to and --from.
# current_setting <relay stack parameter> <pre-#672 gateway stack parameter>
current_setting() {
  if [[ -n "$RELAY_GATEWAY_IMAGE" ]]; then
    param_of "$RELAY_STACK" "$1"
  elif [[ $STACK_EXISTS -eq 1 ]]; then
    param_of "$STACK_NAME" "$2"
  fi
}
if [[ $REDEPLOY_ONLY -eq 0 ]]; then
  [[ -n "$TO_EMAIL" ]] || TO_EMAIL=$(current_setting GatewayToEmail ToEmail)
  [[ -n "$FROM_ADDRESS" ]] || FROM_ADDRESS=$(current_setting GatewayFromAddress FromAddress)
  [[ -n "$TO_EMAIL" && -n "$FROM_ADDRESS" ]] || { echo "Error: a new gateway needs --to and --from."; usage; }
  if [[ $SPAM_LIMIT_SET -eq 0 && ( -n "$RELAY_GATEWAY_IMAGE" || $STACK_EXISTS -eq 1 ) ]]; then
    # an empty current value means no limit, so it is kept as it is
    SPAM_LIMIT=$(current_setting GatewaySpamLimit SpamLimit)
  elif [[ $SPAM_LIMIT_SET -eq 0 ]]; then
    SPAM_LIMIT=20
  fi
  [[ -n "$POLL_INTERVAL" ]] || POLL_INTERVAL=$(current_setting GatewayPollInterval PollInterval)
  [[ -n "$POLL_INTERVAL" ]] || POLL_INTERVAL=900
  [[ -n "$NODE_FILE" ]] || NODE_FILE=$(current_setting GatewayNodeFile NodeFile)
  if [[ -z "$NODE_FILE" ]]; then
    NODE_FILE=$(param_of "$RELAY_STACK" NodeFile)
  fi
  [[ "$NODE_FILE" == /app/* ]] || fail "could not read a node file (got '$NODE_FILE'); pass --node-file"
  echo "[gateway] Relay stack '$RELAY_STACK': cluster $CLUSTER, service $SERVICE, node file $NODE_FILE"
  if [[ -z "$RELAY_GATEWAY_IMAGE" && $STACK_EXISTS -eq 1 ]]; then
    echo "[gateway] Moving the gateway from its own service into the relay task (#672), keeping its settings"
  fi
else
  echo "[gateway] Relay stack '$RELAY_STACK': cluster $CLUSTER, service $SERVICE"
fi
# A full deploy keeps the stack's alarm address unless told otherwise, so redeploying with other
# settings never turns the alarms off unnoticed.
if [[ $REDEPLOY_ONLY -eq 0 && $STACK_EXISTS -eq 1 && -z "$ALARM_EMAIL" && $NO_ALARMS -eq 0 ]]; then
  ALARM_EMAIL=$(aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Parameters[?ParameterKey=='AlarmEmail'] | [0].ParameterValue" --output text)
  if [[ "$ALARM_EMAIL" == None ]]; then
    ALARM_EMAIL=""
  fi
  if [[ -n "$ALARM_EMAIL" ]]; then
    echo "[gateway] Keeping the alarms, sent to $ALARM_EMAIL (--no-alarms turns them off)"
  fi
fi

# 1) Build the image, unless the caller already built it
if [[ $DRY_RUN -eq 1 ]]; then
  echo "[gateway] Dry run: not building or pushing the image"
elif [[ $NO_BUILD -eq 1 ]]; then
  docker image inspect "$REPO_NAME:$TAG" >/dev/null 2>&1 || fail "--no-build needs the local image '$REPO_NAME:$TAG'; build it with scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag $REPO_NAME:$TAG"
  echo "[gateway] Using the local image $REPO_NAME:$TAG (--no-build)"
else
  echo "[gateway] Building the gateway image for linux/arm64..."
  bash scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag "$REPO_NAME:$TAG"
fi

# 2) Push it to ECR and pin it by digest, so any new image is a stack change (as for relays, #312)
ACCOUNT_ID=$(aws sts get-caller-identity --query Account --output text)
ECR_URL="${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com"
# A dry run pushes nothing: show the change set the redeploy would make, then stop.
if [[ $DRY_RUN -eq 1 ]]; then
  IMAGE_REF=$(changeset_preview_image_ref "$ECR_URL" "$REPO_NAME" "$TAG" "$REGION")
  echo "[gateway] Dry run: the change set uses image $IMAGE_REF"
  changeset_apply "$RELAY_STACK" "$REGION" aws/relay_express.yaml "$YES" 1 "GatewayImageUri=$IMAGE_REF" || exit 1
  exit 0
fi
echo "[gateway] Ensuring ECR repository '$REPO_NAME' exists..."
aws ecr describe-repositories --repository-names "$REPO_NAME" --region "$REGION" >/dev/null 2>&1 || aws ecr create-repository --repository-name "$REPO_NAME" --region "$REGION" >/dev/null
aws ecr get-login-password --region "$REGION" | docker login --username AWS --password-stdin "$ECR_URL"
docker tag "$REPO_NAME:$TAG" "${ECR_URL}/${REPO_NAME}:${TAG}"
docker push "${ECR_URL}/${REPO_NAME}:${TAG}"
IMAGE_DIGEST=$(aws ecr describe-images --repository-name "$REPO_NAME" --image-ids imageTag="$TAG" --region "$REGION" --query "imageDetails[0].imageDigest" --output text)
[[ "$IMAGE_DIGEST" == sha256:* ]] || fail "could not read the digest of the pushed image (got '$IMAGE_DIGEST')"
IMAGE_REF="${ECR_URL}/${REPO_NAME}@${IMAGE_DIGEST}"
echo "[gateway] Image pinned by digest: $IMAGE_REF"

# 3) Deploy
LOG_GROUP_NAME="/bingle/gateway/${STACK_NAME}"

# The last container log lines, for a failed deploy: the CloudFormation error is usually just the
# circuit breaker, and the cause is in the logs (the log group is retained through a rollback).
show_failure_logs() {
  local events
  echo "" >&2
  echo "[gateway] ✗ Deploy failed. Last container log lines from '$LOG_GROUP_NAME':" >&2
  events=$(aws logs filter-log-events --log-group-name "$LOG_GROUP_NAME" --region "$REGION" --start-time $(( ($(date +%s) - 900) * 1000 )) --query "events[].message" --output text 2>/dev/null || true)
  if [[ -z "$events" ]]; then
    echo "[gateway] None: the containers likely never started (an image, secret or EFS mount error). Check the service's events and the stopped task's reason:" >&2
    echo "         aws ecs describe-services --cluster $CLUSTER --services $SERVICE --region $REGION --query 'services[0].events[:5]'" >&2
    return
  fi
  tail -n 30 <<<"$events" >&2
}

# The log group is retained when a stack is deleted, so a fresh create would find it in the way.
if [[ $STACK_EXISTS -eq 0 ]] && aws logs describe-log-groups --log-group-name-prefix "$LOG_GROUP_NAME" --region "$REGION" --query "logGroups[?logGroupName=='${LOG_GROUP_NAME}'].logGroupName" --output text 2>/dev/null | grep -q .; then
  echo "[gateway] Removing the retained log group '$LOG_GROUP_NAME' from an earlier stack..."
  aws logs delete-log-group --log-group-name "$LOG_GROUP_NAME" --region "$REGION" || true
fi

primary_deployment_id() {
  aws ecs describe-services --cluster "$CLUSTER" --services "$SERVICE" --region "$REGION" --query "services[0].deployments[?status=='PRIMARY'] | [0].id" --output text
}

DEPLOYMENT_BEFORE=$(primary_deployment_id)

if [[ $REDEPLOY_ONLY -eq 1 ]]; then
  # Apply the checked-out relay template with the new gateway image through a change set, keeping
  # every other parameter (#528), the relay's image included. An empty change set leaves the
  # service as it is; the restart below covers it.
  if ! changeset_apply "$RELAY_STACK" "$REGION" aws/relay_express.yaml "$YES" 0 "GatewayImageUri=$IMAGE_REF"; then
    [[ "$CS_RESULT" == update-failed ]] && show_failure_logs
    exit 1
  fi
else
  # The gateway stack first: its storage, network rules, permissions on the relay's roles and
  # alarms. For a pre-#672 gateway this also removes its own service, whose logclient saves the
  # state file as it stops, before the relay task starts one on the same volume.
  echo "[gateway] Deploying CloudFormation stack '$STACK_NAME'..."
  aws cloudformation deploy --stack-name "$STACK_NAME" --template-file aws/gateway_stack.yaml --capabilities CAPABILITY_IAM --region "$REGION" --tags CostCenter="$COST_TAG" --parameter-overrides VpcId="$VPC_ID" SubnetId="$SUBNET_ID" RelayClusterName="$CLUSTER" RelayServiceName="$SERVICE" RelayTaskRoleName="$TASK_ROLE" RelayExecutionRoleName="$EXECUTION_ROLE" FromAddress="$FROM_ADDRESS" PassphraseSecretArn="$PASSPHRASE_SECRET" CostTag="$COST_TAG" AlarmEmail="$ALARM_EMAIL" || exit 1
  FILE_SYSTEM_ID=$(stack_output FileSystemId)
  ACCESS_POINT_ID=$(stack_output AccessPointId)
  SECURITY_GROUP_ID=$(stack_output SecurityGroupId)
  [[ "$FILE_SYSTEM_ID" == fs-* && "$ACCESS_POINT_ID" == fsap-* && "$SECURITY_GROUP_ID" == sg-* ]] || fail "could not read the gateway stack's outputs (file system '$FILE_SYSTEM_ID', access point '$ACCESS_POINT_ID', security group '$SECURITY_GROUP_ID')"

  # Then the relay stack's Gateway* parameters, which add the containers to its task. Every other
  # relay parameter keeps its value, and the checked-out relay template is applied, as a relay
  # deploy does.
  echo "[gateway] Adding the gateway containers to relay stack '$RELAY_STACK'..."
  aws cloudformation deploy --stack-name "$RELAY_STACK" --template-file aws/relay_express.yaml --capabilities CAPABILITY_IAM --region "$REGION" --parameter-overrides GatewayImageUri="$IMAGE_REF" GatewayStackName="$STACK_NAME" GatewayFileSystemId="$FILE_SYSTEM_ID" GatewayAccessPointId="$ACCESS_POINT_ID" GatewaySecurityGroupId="$SECURITY_GROUP_ID" GatewayToEmail="$TO_EMAIL" GatewayFromAddress="$FROM_ADDRESS" GatewaySpamLimit="$SPAM_LIMIT" GatewayPollInterval="$POLL_INTERVAL" GatewayHandle="$HANDLE" GatewayPassphraseSecretArn="$PASSPHRASE_SECRET" GatewayNodeFile="$NODE_FILE" || { show_failure_logs; exit 1; }
fi

# An unchanged task definition leaves the old task running; restart it so a rebuild still takes
# effect. This restarts the relay too, as every gateway deploy does.
if [[ "$(primary_deployment_id)" == "$DEPLOYMENT_BEFORE" ]]; then
  echo "[gateway] CloudFormation did not redeploy the relay service; restarting it."
  aws ecs update-service --cluster "$CLUSTER" --service "$SERVICE" --force-new-deployment --region "$REGION" >/dev/null
fi

# 4) Check the relay service runs the pushed gateway image in a steady state, with one completed
# deployment.
deadline=$(( $(date +%s) + ROLLOUT_TIMEOUT ))
while :; do
  read -r n_deployments rollout running desired task_def <<<"$(aws ecs describe-services --cluster "$CLUSTER" --services "$SERVICE" --region "$REGION" --query "services[0].[length(deployments), deployments[?status=='PRIMARY'] | [0].rolloutState, runningCount, desiredCount, taskDefinition]" --output text)"
  [[ "$rollout" == "IN_PROGRESS" || "$n_deployments" != "1" ]] && [[ $(date +%s) -lt $deadline ]] || break
  echo "[gateway] Rollout $rollout ($n_deployments deployments); checking again in 15s..."
  sleep 15
done
images=$(aws ecs describe-task-definition --task-definition "$task_def" --region "$REGION" --query "taskDefinition.containerDefinitions[?name=='logclient' || name=='mailer'].image" --output text | tr '\t' '\n' | sort -u)
if [[ "$n_deployments" != "1" || "$rollout" != "COMPLETED" || "$running" != "$desired" || "$images" != "$IMAGE_REF" ]]; then
  echo "[gateway] ✗ Service '$SERVICE' is not running the pushed gateway image in a steady state:" >&2
  echo "         deployments=$n_deployments rolloutState=$rollout running=$running/$desired" >&2
  echo "         images=$images" >&2
  echo "         expected=$IMAGE_REF" >&2
  show_failure_logs
  exit 1
fi

echo "[gateway] Success: the gateway containers in '$SERVICE' are running $IMAGE_REF."
if [[ -n "$PASSPHRASE_SECRET" ]]; then
  echo "[gateway] Once the logs show 'logclient: receiving as', the account is in the state file on EFS:"
  echo "          redeploy without --handle/--passphrase-secret, then delete the secret."
fi
if [[ $REDEPLOY_ONLY -eq 0 && -n "$ALARM_EMAIL" ]]; then
  echo "[gateway] Alarms go to $ALARM_EMAIL. On first turning them on, AWS emails it a confirmation link (from AWS Notifications): click it, or no alarm is delivered. To check:"
  echo "  aws sns list-subscriptions-by-topic --topic-arn \"$(aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Outputs[?OutputKey=='AlarmTopicArn'] | [0].OutputValue" --output text)\" --region $REGION --query 'Subscriptions[].SubscriptionArn'"
fi
echo "[gateway] To follow the logs:"
echo "  aws logs tail $LOG_GROUP_NAME --follow --region $REGION"
