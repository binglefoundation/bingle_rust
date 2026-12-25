#!/usr/bin/env bash
# aws/deploy_relay.sh
#
# Purpose: Build and deploy the Bingle Relay server to AWS ECS.
#
# Usage:
#   aws/deploy_relay.sh --handle <handle> --passphrase <passphrase> [options]
#
# Options:
#   --stack-name <name>    CloudFormation stack name (default: derived from the handle,
#                          'bingle-relay-<handle>' — see stack_name_for_handle)
#   --instance-type <type> EC2 instance type (default: t4g.nano, ignored in --express)
#   --port <port>          UDP port (default: 12121)
#   --nat-mode <mode>      Direct|Full|Restricted (default: Direct)
#   --region <region>      AWS region (default: from aws configure)
#   --repo-name <name>     ECR repository name (default: bingle-relay)
#   --redeploy-only        Apply the checked-out template and the new image to the existing stack,
#                          keeping every other parameter's value, instead of a full deploy. It goes
#                          through a change set (aws/lib/changeset.sh, #528): printed, then executed
#                          without asking when it only replaces the task definition and updates the
#                          service, and otherwise only after a y/N prompt
#   --yes                  With --redeploy-only, execute the change set without asking
#   --dry-run              With --redeploy-only, create and print the change set, then delete it:
#                          nothing is built, pushed or changed
#   --tag <tag>            Image tag (default: latest, or from .build_number if exists)
#   --no-build             Deploy the local image <repo-name>:<tag> as built, instead of building it
#                          (scripts/roll_relays.sh builds once and deploys to every relay)
#   --express              Use simplified Fargate-based deployment (faster, cheaper for small loads).
#                          With --redeploy-only the template is chosen from the stack (an ec2 stack
#                          has an InstanceType parameter), and --express must agree with it
#   --auto-migrate         At start, migrate the relay account from a blessed ancestor app when it
#                          is not yet registered on the configured app (no manual `bingle_cli migrate`)
#   --dtls13-accept <0|1>  1 starts the relay with --dtls13-accept, so it answers DTLS 1.3 as well
#                          as 1.2 (#770); 0 turns that off. Left out, an existing stack keeps its
#                          Dtls13Accept value and a new one gets 0. 1 is refused for a relay
#                          whose node file is a MainNet one (TestNet field tests only, #762)
#   --gateway-tag <tag>    With --redeploy-only, on an express relay stack that runs the email gateway
#                          (#672): also push the gateway image <gateway-repo-name>:<tag> and change
#                          the stack's GatewayImageUri in the same change set as ImageUri, so the
#                          service rolls once for both (#718). Built here unless --no-build. The
#                          check afterwards covers the relay and both gateway containers.
#                          scripts/roll_relays.sh passes it; aws/deploy_gateway.sh --redeploy-only
#                          is for redeploying the gateway alone
#   --gateway-repo-name <name>  ECR repository of the gateway image (default: bingle-gateway)
#
# Deploying an existing ec2 stack (either way) first gives its instance's network interface an
# IPv6 address when the subnet has IPv6 and the interface has none (#502, aws/lib/ec2_ipv6.sh),
# before the relay task is replaced. A --dry-run only prints it.

set -euo pipefail

# Derive the CloudFormation stack name from a relay handle: 'bingle-relay-<handle>', with any
# character that is not a letter or digit collapsed to a single hyphen (CFN stack names allow only
# [A-Za-z0-9-] and must start with a letter — the 'bingle-relay-' prefix guarantees that). Making
# the stack name a deterministic function of the handle means redeploying a handle updates its one
# stack in place, instead of spawning a parallel stack — and a fresh VPC each time — under an
# ad-hoc name (which is how we exhausted the region's VPC limit).
stack_name_for_handle() {
  local h
  h=$(printf '%s' "$1" | tr -c 'A-Za-z0-9' '-' | tr -s '-' | sed 's/^-//; s/-$//')
  printf 'bingle-relay-%s' "$h"
}

# Default values
# STACK_NAME left empty: derived from --handle after parsing, unless --stack-name overrides it.
STACK_NAME=""
INSTANCE_TYPE="t4g.micro"
PORT="12121"
NAT_MODE="Direct"
NODE_FILE="/app/nodely_staging_testnet_node.json"
REPO_NAME="bingle-relay"
REGION=$(aws configure get region)
COST_TAG="bingle_dev"
HANDLE=""
PASSPHRASE=""
REDEPLOY_ONLY=0
# Seconds verify_service_image waits for the ECS rollout to finish after CloudFormation does.
ROLLOUT_TIMEOUT=600
TAG="latest"
EXPRESS=0
AUTO_MIGRATE=0
DTLS13_ACCEPT=""
NO_BUILD=0
YES=0
DRY_RUN=0
# The gateway image to change with the relay's (#718); empty: the relay image only.
GATEWAY_TAG=""
GATEWAY_REPO_NAME="bingle-gateway"

if [[ -f .build_number ]]; then
  TAG=$(cat .build_number)
fi

usage() {
  echo "Usage: $0 --handle <handle> --passphrase <passphrase> [options]"
  echo "Options:"
  echo "  --handle <handle>      (Required) Relay handle"
  echo "  --passphrase <pass>    Relay passphrase (required, except with --redeploy-only)"
  echo "  --stack-name <name>    CloudFormation stack name (default: derived from handle, 'bingle-relay-<handle>')"
  echo "  --instance-type <type> EC2 instance type (default: $INSTANCE_TYPE)"
  echo "  --port <port>          UDP port (default: $PORT)"
  echo "  --nat-mode <mode>      Direct|Full|Restricted (default: $NAT_MODE)"
  echo "  --node-file <path>     Path to node configuration file (default: $NODE_FILE)"
  echo "  --region <region>      AWS region (default: $REGION)"
  echo "  --repo-name <name>     ECR repository name (default: $REPO_NAME)"
  echo "  --redeploy-only        Apply the checked-out template and the new image to the existing stack, keeping its other parameters"
  echo "  --yes                  With --redeploy-only, execute the change set without asking, even outside the expected changes"
  echo "  --dry-run              With --redeploy-only, print the change set and delete it; build, push and change nothing"
  echo "  --tag <tag>            Image tag (default: $TAG)"
  echo "  --no-build             Deploy the local image <repo-name>:<tag> instead of building it"
  echo "  --express              Use simplified Fargate-based deployment (faster)"
  echo "  --auto-migrate         At start, migrate the relay account from a blessed ancestor app if needed"
  echo "  --dtls13-accept <0|1>  1 answers DTLS 1.3 as well as 1.2; left out, an existing stack keeps its value"
  echo "  --cost-tag <tag>       Cost allocation tag (default: $COST_TAG)"
  echo "  --gateway-tag <tag>    With --redeploy-only, also change the email gateway's image, in the same change set"
  echo "  --gateway-repo-name <name>  ECR repository of the gateway image (default: $GATEWAY_REPO_NAME)"
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --handle) HANDLE="$2"; shift 2 ;;
    --passphrase) PASSPHRASE="$2"; shift 2 ;;
    --stack-name) STACK_NAME="$2"; shift 2 ;;
    --instance-type) INSTANCE_TYPE="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --nat-mode) NAT_MODE="$2"; shift 2 ;;
    --node-file) NODE_FILE="$2"; shift 2 ;;
    --region) REGION="$2"; shift 2 ;;
    --repo-name) REPO_NAME="$2"; shift 2 ;;
    --redeploy-only) REDEPLOY_ONLY=1; shift ;;
    --tag) TAG="$2"; shift 2 ;;
    --no-build) NO_BUILD=1; shift ;;
    --express) EXPRESS=1; shift ;;
    --auto-migrate) AUTO_MIGRATE=1; shift ;;
    --dtls13-accept) DTLS13_ACCEPT="${2:-}"; shift 2 ;;
    --cost-tag) COST_TAG="$2"; shift 2 ;;
    --yes) YES=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --gateway-tag) GATEWAY_TAG="$2"; shift 2 ;;
    --gateway-repo-name) GATEWAY_REPO_NAME="$2"; shift 2 ;;
    *) echo "Unknown argument: $1"; usage ;;
  esac
done

# --redeploy-only keeps every stack parameter but the image, and the passphrase already lives in the
# stack's Secrets Manager secret, so only a full deploy needs it (scripts/roll_relays.sh rolls
# without one).
if [[ -z "$HANDLE" ]] || [[ -z "$PASSPHRASE" && $REDEPLOY_ONLY -eq 0 ]]; then
  echo "Error: --handle is required, and --passphrase unless --redeploy-only."
  usage
fi
if [[ -n "$DTLS13_ACCEPT" && "$DTLS13_ACCEPT" != 0 && "$DTLS13_ACCEPT" != 1 ]]; then
  echo "Error: --dtls13-accept takes 0 or 1."
  usage
fi
if [[ $REDEPLOY_ONLY -eq 0 && ( $DRY_RUN -eq 1 || $YES -eq 1 || -n "$GATEWAY_TAG" ) ]]; then
  echo "Error: --dry-run, --yes and --gateway-tag go with --redeploy-only."
  usage
fi

# shellcheck source=aws/lib/changeset.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/changeset.sh"
# shellcheck source=aws/lib/ec2_ipv6.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/ec2_ipv6.sh"
CS_PREFIX="[deploy]"

# Derive the stack name from the handle unless the caller pinned one with --stack-name. Same handle
# => same stack => in-place update rather than a new parallel stack (and VPC) each deploy.
if [[ -z "$STACK_NAME" ]]; then
  STACK_NAME=$(stack_name_for_handle "$HANDLE")
  echo "[deploy] Stack name derived from handle '$HANDLE': $STACK_NAME"
fi

# Whether the stack exists decides how to treat its log group and whether a deploy may be a no-op.
STACK_EXISTS=0
if aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" >/dev/null 2>&1; then
  STACK_EXISTS=1
fi
if [[ $REDEPLOY_ONLY -eq 1 && $STACK_EXISTS -eq 0 ]]; then
  echo "[deploy] ✗ --redeploy-only needs an existing stack, and '$STACK_NAME' does not exist." >&2
  exit 1
fi

# A redeploy applies the template the stack was created from, which its parameters tell apart: only
# the ec2 template (aws/relay_stack.yaml) has InstanceType.
if [[ $REDEPLOY_ONLY -eq 1 ]]; then
  STACK_INSTANCE_TYPE=$(aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Parameters[?ParameterKey=='InstanceType'] | [0].ParameterValue" --output text)
  if [[ "$STACK_INSTANCE_TYPE" == "None" || -z "$STACK_INSTANCE_TYPE" ]]; then
    REDEPLOY_TEMPLATE="aws/relay_express.yaml"
  elif [[ $EXPRESS -eq 1 ]]; then
    echo "[deploy] ✗ --express was given, but stack '$STACK_NAME' is an ec2 stack (aws/relay_stack.yaml)." >&2
    exit 1
  else
    REDEPLOY_TEMPLATE="aws/relay_stack.yaml"
  fi
  echo "[deploy] Stack '$STACK_NAME' was made from $REDEPLOY_TEMPLATE"
fi

# A full deploy names every parameter, so it keeps the stack's Dtls13Accept unless --dtls13-accept
# changes it (a stack from before the parameter reads as None, which is 0). A redeploy left without
# the option keeps the stack's value through the change set.
stack_parameter() { # <key>: the stack's value of that parameter, or None
  aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Parameters[?ParameterKey=='$1'] | [0].ParameterValue" --output text
}
if [[ $REDEPLOY_ONLY -eq 0 && -z "$DTLS13_ACCEPT" ]]; then
  DTLS13_ACCEPT=0
  if [[ $STACK_EXISTS -eq 1 && "$(stack_parameter Dtls13Accept)" == 1 ]]; then
    DTLS13_ACCEPT=1
  fi
fi
# DTLS 1.3 is for field tests on TestNet until #762 turns it on, so refuse to turn it on for a
# MainNet relay, which runs a MainNet node file. Turning it off is always allowed.
if [[ "$DTLS13_ACCEPT" == 1 ]]; then
  RELAY_NODE_FILE=$NODE_FILE
  [[ $REDEPLOY_ONLY -eq 1 ]] && RELAY_NODE_FILE=$(stack_parameter NodeFile)
  if [[ "$RELAY_NODE_FILE" == *mainnet* ]]; then
    echo "[deploy] ✗ --dtls13-accept 1 is for TestNet relays only, and '$STACK_NAME' runs the MainNet node file $RELAY_NODE_FILE (#762)." >&2
    exit 1
  fi
fi

# --gateway-tag changes the gateway image of a relay stack that already runs it: only an express
# stack can (#672), and the gateway's first deploy is aws/deploy_gateway.sh in full.
if [[ -n "$GATEWAY_TAG" ]]; then
  if [[ "$REDEPLOY_TEMPLATE" != aws/relay_express.yaml ]]; then
    echo "[deploy] ✗ --gateway-tag: stack '$STACK_NAME' is an ec2 relay, which can't run the email gateway." >&2
    exit 1
  fi
  STACK_GATEWAY_IMAGE=$(aws cloudformation describe-stacks --stack-name "$STACK_NAME" --region "$REGION" --query "Stacks[0].Parameters[?ParameterKey=='GatewayImageUri'] | [0].ParameterValue" --output text)
  if [[ -z "$STACK_GATEWAY_IMAGE" || "$STACK_GATEWAY_IMAGE" == None ]]; then
    echo "[deploy] ✗ --gateway-tag: stack '$STACK_NAME' doesn't run the email gateway; deploy it first with aws/deploy_gateway.sh (SUPPORT_EMAIL.md)." >&2
    exit 1
  fi
  echo "[deploy] Stack '$STACK_NAME' runs the email gateway: its image changes in the same change set"
fi

# An ec2 relay's instance may predate its subnet's IPv6 block (#502): give its network interface an
# IPv6 address now, before the task is replaced below, so the new relay finds and publishes it.
# A dry run only says what it would assign. aws/lib/ec2_ipv6.sh has the details.
if [[ ( $REDEPLOY_ONLY -eq 1 && "$REDEPLOY_TEMPLATE" == aws/relay_stack.yaml ) || ( $REDEPLOY_ONLY -eq 0 && $STACK_EXISTS -eq 1 && $EXPRESS -eq 0 ) ]]; then
  ec2_ensure_ipv6 "$STACK_NAME" "$REGION" "$DRY_RUN"
fi

# 1) Build the Docker image, unless the caller already built it
if [[ $DRY_RUN -eq 1 ]]; then
  echo "[deploy] Dry run: not building or pushing the image"
elif [[ $NO_BUILD -eq 1 ]]; then
  if ! docker image inspect "$REPO_NAME:$TAG" >/dev/null 2>&1; then
    echo "[deploy] ✗ --no-build needs the local image '$REPO_NAME:$TAG'; build it with scripts/build_cli_image.sh --platform linux/arm64 --tag $REPO_NAME:$TAG" >&2
    exit 1
  fi
  echo "[deploy] Using the local image $REPO_NAME:$TAG (--no-build)"
  if [[ -n "$GATEWAY_TAG" ]]; then
    if ! docker image inspect "$GATEWAY_REPO_NAME:$GATEWAY_TAG" >/dev/null 2>&1; then
      echo "[deploy] ✗ --no-build needs the local image '$GATEWAY_REPO_NAME:$GATEWAY_TAG'; build it with scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag $GATEWAY_REPO_NAME:$GATEWAY_TAG" >&2
      exit 1
    fi
    echo "[deploy] Using the local image $GATEWAY_REPO_NAME:$GATEWAY_TAG (--no-build)"
  fi
else
  echo "[deploy] Building Docker image for linux/arm64..."
  # We use the existing build script to ensure consistency
  # It builds target/aarch64-unknown-linux-musl/debug/bingle_cli
  bash scripts/build_cli_image.sh --platform linux/arm64 --tag "$REPO_NAME:$TAG"
  if [[ -n "$GATEWAY_TAG" ]]; then
    echo "[deploy] Building the gateway image for linux/arm64..."
    bash scripts/build_cli_image.sh --stage gateway --platform linux/arm64 --tag "$GATEWAY_REPO_NAME:$GATEWAY_TAG"
  fi
fi

# 2) Prepare ECR
ACCOUNT_ID=$(aws sts get-caller-identity --query Account --output text)
ECR_URL="${ACCOUNT_ID}.dkr.ecr.${REGION}.amazonaws.com"
FULL_IMAGE_URI="${ECR_URL}/${REPO_NAME}:${TAG}"

# A dry run pushes nothing: show the change set the redeploy would make, then stop.
if [[ $DRY_RUN -eq 1 ]]; then
  IMAGE_REF=$(changeset_preview_image_ref "$ECR_URL" "$REPO_NAME" "$TAG" "$REGION")
  echo "[deploy] Dry run: the change set uses image $IMAGE_REF"
  IMAGE_PARAMS=("ImageUri=$IMAGE_REF")
  if [[ -n "$GATEWAY_TAG" ]]; then
    GATEWAY_IMAGE_REF=$(changeset_preview_image_ref "$ECR_URL" "$GATEWAY_REPO_NAME" "$GATEWAY_TAG" "$REGION")
    echo "[deploy] Dry run: and gateway image $GATEWAY_IMAGE_REF"
    IMAGE_PARAMS+=("GatewayImageUri=$GATEWAY_IMAGE_REF")
  fi
  [[ -n "$DTLS13_ACCEPT" ]] && IMAGE_PARAMS+=("Dtls13Accept=$DTLS13_ACCEPT")
  changeset_apply "$STACK_NAME" "$REGION" "$REDEPLOY_TEMPLATE" "$YES" 1 "${IMAGE_PARAMS[@]}" || exit 1
  exit 0
fi

echo "[deploy] Ensuring ECR repository '$REPO_NAME' exists..."
aws ecr describe-repositories --repository-names "$REPO_NAME" --region "$REGION" >/dev/null 2>&1 || \
  aws ecr create-repository --repository-name "$REPO_NAME" --region "$REGION"

echo "[deploy] Logging into ECR..."
aws ecr get-login-password --region "$REGION" | docker login --username AWS --password-stdin "$ECR_URL"

echo "[deploy] Pushing image to $FULL_IMAGE_URI..."
docker tag "$REPO_NAME:$TAG" "$FULL_IMAGE_URI"
docker push "$FULL_IMAGE_URI"

# Also tag as latest
LATEST_IMAGE_URI="${ECR_URL}/${REPO_NAME}:latest"
docker tag "$REPO_NAME:$TAG" "$LATEST_IMAGE_URI"
docker push "$LATEST_IMAGE_URI"

# Pin the task definition to the pushed image's digest, not its tag. Rebuilding under an unchanged
# .build_number re-pushes the same tag, so a tag reference leaves every stack parameter identical:
# CloudFormation reports "No changes to deploy" and the service keeps running the old image (#312).
# A digest reference makes any new image a parameter change, and so a new deployment.
IMAGE_DIGEST=$(aws ecr describe-images --repository-name "$REPO_NAME" --image-ids imageTag="$TAG" --region "$REGION" --query "imageDetails[0].imageDigest" --output text)
if [[ "$IMAGE_DIGEST" != sha256:* ]]; then
  echo "[deploy] ✗ Could not read the digest of the pushed image '$FULL_IMAGE_URI' (got '$IMAGE_DIGEST')." >&2
  exit 1
fi
IMAGE_REF="${ECR_URL}/${REPO_NAME}@${IMAGE_DIGEST}"
echo "[deploy] Image pinned by digest: $IMAGE_REF"

# The gateway image, pushed and pinned the same way, as aws/deploy_gateway.sh does.
GATEWAY_IMAGE_REF=""
if [[ -n "$GATEWAY_TAG" ]]; then
  echo "[deploy] Ensuring ECR repository '$GATEWAY_REPO_NAME' exists..."
  aws ecr describe-repositories --repository-names "$GATEWAY_REPO_NAME" --region "$REGION" >/dev/null 2>&1 || \
    aws ecr create-repository --repository-name "$GATEWAY_REPO_NAME" --region "$REGION" >/dev/null
  echo "[deploy] Pushing image to ${ECR_URL}/${GATEWAY_REPO_NAME}:${GATEWAY_TAG}..."
  docker tag "$GATEWAY_REPO_NAME:$GATEWAY_TAG" "${ECR_URL}/${GATEWAY_REPO_NAME}:${GATEWAY_TAG}"
  docker push "${ECR_URL}/${GATEWAY_REPO_NAME}:${GATEWAY_TAG}"
  GATEWAY_DIGEST=$(aws ecr describe-images --repository-name "$GATEWAY_REPO_NAME" --image-ids imageTag="$GATEWAY_TAG" --region "$REGION" --query "imageDetails[0].imageDigest" --output text)
  if [[ "$GATEWAY_DIGEST" != sha256:* ]]; then
    echo "[deploy] ✗ Could not read the digest of the pushed gateway image (got '$GATEWAY_DIGEST')." >&2
    exit 1
  fi
  GATEWAY_IMAGE_REF="${ECR_URL}/${GATEWAY_REPO_NAME}@${GATEWAY_DIGEST}"
  echo "[deploy] Gateway image pinned by digest: $GATEWAY_IMAGE_REF"
fi

# 3) Deploy/Update

# The relay task restarts below: first let the instance configure an IPv6 address assigned above.
ec2_ipv6_settle

# The log group is DeletionPolicy: Retain, so after destroy_relay.sh it outlives its stack and a
# fresh create would fail with "already exists". Remove it only in that case — when the stack does
# not exist. On an update the group belongs to the running relay and must be left alone.
LOG_GROUP_NAME="/bingle/relay/${STACK_NAME}"
if [[ $STACK_EXISTS -eq 0 ]] && aws logs describe-log-groups --log-group-name-prefix "$LOG_GROUP_NAME" --region "$REGION" \
    --query "logGroups[?logGroupName=='${LOG_GROUP_NAME}']" --output text 2>/dev/null | grep -q "$LOG_GROUP_NAME"; then
  echo "[deploy] Removing retained log group '$LOG_GROUP_NAME' from previous deployment..."
  aws logs delete-log-group --log-group-name "$LOG_GROUP_NAME" --region "$REGION" || true
fi

# On a failed deploy the CloudFormation error is just the symptom (typically the opaque "ECS
# Deployment Circuit Breaker was triggered"). The real cause is usually in the relay container's
# own logs, which survive the circuit-breaker rollback because the log group is DeletionPolicy:
# Retain. Pull them and surface the prominent `RELAY STARTUP ABORTED` banner (or a tail + hint when
# the container never wrote a line, e.g. it was never placed on an instance) so the operator sees
# the cause without going digging in CloudWatch.
show_relay_failure_logs() {
  echo "" >&2
  echo "[deploy] ✗ Deploy failed. Fetching relay container logs from '$LOG_GROUP_NAME'..." >&2
  local start_ms events
  start_ms=$(( ($(date +%s) - 900) * 1000 ))
  events=$(aws logs filter-log-events \
    --log-group-name "$LOG_GROUP_NAME" \
    --region "$REGION" \
    --start-time "$start_ms" \
    --query "events[].message" --output text 2>/dev/null || true)
  if [[ -z "$events" ]]; then
    echo "[deploy] No container logs found — the task likely never started (no container instance" >&2
    echo "         registered, or an image/secret pull error), so nothing was written. Inspect the" >&2
    echo "         ECS service events and stopped-task reasons:" >&2
    echo "         aws ecs describe-services --cluster ${STACK_NAME}-Cluster --services <svc> --region ${REGION} --query 'services[0].events'" >&2
    return
  fi
  if grep -q "RELAY STARTUP ABORTED" <<<"$events"; then
    echo "" >&2
    echo "[deploy] The relay started but refused to run — cause below (from the container logs):" >&2
    echo "" >&2
    grep -A 8 "RELAY STARTUP ABORTED" <<<"$events" | tail -n +1 | head -n 20 >&2
    echo "" >&2
  else
    echo "[deploy] Last relay container log lines:" >&2
    tail -n 30 <<<"$events" >&2
  fi
}

stack_resource_id() {
  aws cloudformation describe-stack-resource --stack-name "$STACK_NAME" --logical-resource-id "$1" --region "$REGION" --query "StackResourceDetail.PhysicalResourceId" --output text
}

# The id of the service's PRIMARY deployment. If it is the same after a stack deploy as before, the
# deploy did not restart the relay.
primary_deployment_id() {
  aws ecs describe-services --cluster "$(stack_resource_id ECSCluster)" --services "$(stack_resource_id RelayService)" --region "$REGION" --query "services[0].deployments[?status=='PRIMARY'] | [0].id" --output text
}

# Restart the service on its current task definition and wait for the new deployment to reach a
# steady state. Used when the stack update was a no-op, so a rebuild still ends with a fresh task.
force_new_deployment() {
  local cluster service deployment_id rollout
  service=$(stack_resource_id RelayService)
  cluster=$(stack_resource_id ECSCluster)
  echo "[deploy] Forcing new deployment for service '$service' in cluster '$cluster'..."
  deployment_id=$(aws ecs update-service --cluster "$cluster" --service "$service" --force-new-deployment --region "$REGION" --query "service.deployments[?status=='PRIMARY'] | [0].id" --output text)
  echo "[deploy] Waiting for deployment '$deployment_id' to reach a steady state..."
  if ! aws ecs wait services-stable --cluster "$cluster" --services "$service" --region "$REGION"; then
    show_relay_failure_logs
    exit 1
  fi
  # services-stable is also satisfied after the circuit breaker rolls back to the old deployment,
  # so check that the deployment we started is the one that completed.
  rollout=$(aws ecs describe-services --cluster "$cluster" --services "$service" --region "$REGION" --query "services[0].deployments[?id=='${deployment_id}'] | [0].rolloutState" --output text)
  if [[ "$rollout" != "COMPLETED" ]]; then
    echo "[deploy] ✗ Deployment '$deployment_id' did not complete (rolloutState: $rollout)." >&2
    show_relay_failure_logs
    exit 1
  fi
}

# Final check before reporting success: the service has a single, completed deployment whose task
# definition runs the image just pushed, with its desired task count running. CloudFormation can
# report the stack updated while ECS still has the rollout IN_PROGRESS (about a minute more), so
# wait for the rollout to leave IN_PROGRESS first.
verify_service_image() {
  local cluster service state task_def running_image n_deployments rollout running desired deadline
  service=$(stack_resource_id RelayService)
  cluster=$(stack_resource_id ECSCluster)
  deadline=$(( $(date +%s) + ROLLOUT_TIMEOUT ))
  while :; do
    state=$(aws ecs describe-services --cluster "$cluster" --services "$service" --region "$REGION" --query "services[0].[length(deployments), deployments[?status=='PRIMARY'] | [0].rolloutState, runningCount, desiredCount, taskDefinition]" --output text)
    read -r n_deployments rollout running desired task_def <<<"$state"
    [[ "$rollout" == "IN_PROGRESS" && $(date +%s) -lt $deadline ]] || break
    echo "[deploy] Rollout still IN_PROGRESS; checking again in 15s..."
    sleep 15
  done
  # Find the relay container by name: ECS doesn't keep the template's container order, and a relay
  # stack with the email gateway (#672) also runs the logclient and mailer containers (#703).
  running_image=$(aws ecs describe-task-definition --task-definition "$task_def" --region "$REGION" --query "taskDefinition.containerDefinitions[?name=='relay'] | [0].image" --output text)
  if [[ -z "$running_image" || "$running_image" == "None" ]]; then
    echo "[deploy] ✗ Task definition '$task_def' of service '$service' has no container named 'relay'." >&2
    exit 1
  fi
  if [[ "$n_deployments" != "1" || "$rollout" != "COMPLETED" || "$running" != "$desired" || "$running_image" != "$IMAGE_REF" ]]; then
    echo "[deploy] ✗ Service '$service' is not running the pushed image in a steady state:" >&2
    echo "         deployments=$n_deployments rolloutState=$rollout running=$running/$desired" >&2
    echo "         image=$running_image" >&2
    echo "         expected=$IMAGE_REF" >&2
    exit 1
  fi
  echo "[deploy] Service '$service' is running $IMAGE_REF ($running/$desired tasks)."
  # With --gateway-tag, the gateway's logclient and mailer containers must run the pushed gateway
  # image too, the check aws/deploy_gateway.sh makes.
  if [[ -n "$GATEWAY_IMAGE_REF" ]]; then
    local gateway_images
    gateway_images=$(aws ecs describe-task-definition --task-definition "$task_def" --region "$REGION" --query "taskDefinition.containerDefinitions[?name=='logclient' || name=='mailer'].image" --output text | tr '\t' '\n' | sort -u)
    if [[ "$gateway_images" != "$GATEWAY_IMAGE_REF" ]]; then
      echo "[deploy] ✗ The gateway containers of service '$service' are not running the pushed gateway image:" >&2
      echo "         images=$(tr '\n' ' ' <<<"$gateway_images")" >&2
      echo "         expected=$GATEWAY_IMAGE_REF" >&2
      exit 1
    fi
    echo "[deploy] Its logclient and mailer containers are running $GATEWAY_IMAGE_REF."
  fi
}

if [[ $REDEPLOY_ONLY -eq 1 ]]; then
  # Apply the checked-out template with the new image through a change set, keeping every other
  # parameter (#528). The task definition is pinned to an image digest, so a new image replaces it
  # and the service redeploys once. When nothing changes (same image, same template), or the change
  # does not touch the task definition, restart the service so the relay still restarts once. With
  # --gateway-tag the gateway image changes in the same change set, so that is still the only
  # restart (#718).
  DEPLOYMENT_BEFORE=$(primary_deployment_id)
  IMAGE_PARAMS=("ImageUri=$IMAGE_REF")
  [[ -n "$GATEWAY_IMAGE_REF" ]] && IMAGE_PARAMS+=("GatewayImageUri=$GATEWAY_IMAGE_REF")
  [[ -n "$DTLS13_ACCEPT" ]] && IMAGE_PARAMS+=("Dtls13Accept=$DTLS13_ACCEPT")
  if ! changeset_apply "$STACK_NAME" "$REGION" "$REDEPLOY_TEMPLATE" "$YES" 0 "${IMAGE_PARAMS[@]}"; then
    [[ "$CS_RESULT" == update-failed ]] && show_relay_failure_logs
    exit 1
  fi
  if [[ "$(primary_deployment_id)" == "$DEPLOYMENT_BEFORE" ]]; then
    echo "[deploy] The update did not redeploy the service; restarting it on $IMAGE_REF."
    force_new_deployment
  fi
else
  DEPLOYMENT_BEFORE=""
  if [[ $STACK_EXISTS -eq 1 ]]; then
    DEPLOYMENT_BEFORE=$(primary_deployment_id)
  fi
  if [[ $EXPRESS -eq 1 ]]; then
    TEMPLATE_FILE="aws/relay_express.yaml"
    echo "[deploy] Deploying CloudFormation stack '$STACK_NAME' (EXPRESS MODE)..."
    if ! aws cloudformation deploy \
      --stack-name "$STACK_NAME" \
      --template-file "$TEMPLATE_FILE" \
      --capabilities CAPABILITY_IAM \
      --region "$REGION" \
      --parameter-overrides \
        RelayPort="$PORT" \
        ImageUri="$IMAGE_REF" \
        Handle="$HANDLE" \
        Passphrase="$PASSPHRASE" \
        NatMode="$NAT_MODE" \
        NodeFile="$NODE_FILE" \
        CostTag="$COST_TAG" \
        AutoMigrate="$AUTO_MIGRATE" \
        Dtls13Accept="$DTLS13_ACCEPT"; then
      show_relay_failure_logs
      exit 1
    fi
  else
    TEMPLATE_FILE="aws/relay_stack.yaml"
    echo "[deploy] Deploying CloudFormation stack '$STACK_NAME'..."
    if ! aws cloudformation deploy \
      --stack-name "$STACK_NAME" \
      --template-file "$TEMPLATE_FILE" \
      --capabilities CAPABILITY_IAM \
      --region "$REGION" \
      --parameter-overrides \
        InstanceType="$INSTANCE_TYPE" \
        RelayPort="$PORT" \
        ImageUri="$IMAGE_REF" \
        Handle="$HANDLE" \
        Passphrase="$PASSPHRASE" \
        NatMode="$NAT_MODE" \
        NodeFile="$NODE_FILE" \
        CostTag="$COST_TAG" \
        AutoMigrate="$AUTO_MIGRATE" \
        Dtls13Accept="$DTLS13_ACCEPT"; then
      show_relay_failure_logs
      exit 1
    fi
  fi
  # `cloudformation deploy` exits 0 on an empty change set ("No changes to deploy"), and a change
  # that does not touch the task definition leaves the old task running too. Either way the
  # service's PRIMARY deployment is unchanged: restart it so the rebuild still takes effect.
  if [[ $STACK_EXISTS -eq 1 && "$(primary_deployment_id)" == "$DEPLOYMENT_BEFORE" ]]; then
    echo "[deploy] CloudFormation did not redeploy the service; restarting it."
    force_new_deployment
  fi
fi

verify_service_image

echo "[deploy] Success! Relay server deployed."
echo "[deploy] You can check the logs in CloudWatch Logs under group: /bingle/relay/${STACK_NAME}"
echo ""
echo "[deploy] To tail live task logs (run in another terminal after deploy):"
echo "  aws logs tail /bingle/relay/${STACK_NAME} --follow --region ${REGION}"
echo ""
echo "[deploy] To fetch logs from stopped/crashed tasks (useful when circuit breaker fires):"
echo "  aws logs filter-log-events --log-group-name /bingle/relay/${STACK_NAME} --region ${REGION} --start-time \$(date -d '1 hour ago' +%s000 2>/dev/null || date -v-1H +%s000) --output text | tail -100"
