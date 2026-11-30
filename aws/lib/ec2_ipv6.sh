# aws/lib/ec2_ipv6.sh: give an ec2-mode relay's instance an IPv6 address (issue #502). Sourced by
# aws/deploy_relay.sh, so every deploy and roll (scripts/roll_relays.sh) of an existing ec2 stack
# runs it before the relay task is replaced.
#
# The ec2 template (aws/relay_stack.yaml) has been dual stack since #520: its subnet has an IPv6
# block and AssignIpv6AddressOnCreation. AWS assigns IPv6 only to network interfaces created after
# that, and the Auto Scaling group has no UpdatePolicy, so a stack update never replaces an
# instance launched earlier: its interface stays IPv4-only, and the relay (docker_start.sh, #576)
# finds no IPv6 address to publish. This step gives such an interface one address.
#
# The instance comes from the stack's own Auto Scaling group (logical id ECSAutoScalingGroup), and
# its primary interface (device index 0) is the one host networking shares with the relay. Only when
# the subnet has an associated IPv6 block and the interface has no IPv6 address does it run
# `aws ec2 assign-ipv6-addresses ... --ipv6-address-count 1`; otherwise it logs one line and changes
# nothing. A failed lookup or assignment is a warning, not an error: the relay keeps running over
# IPv4, as before.
#
# The instance's operating system (Amazon Linux 2023, the ECS-optimised AMI) configures the new
# address through systemd-networkd's DHCPv6 client, which renews the lease every 70 seconds (half
# the 140-second preferred lifetime AWS gives). docker_start.sh reads the address once, at start,
# so after an assignment ec2_ipv6_settle waits IPV6_SETTLE_SECONDS (default 150) from the
# assignment before the caller replaces the task.
#
# Needs aws. Callers set CS_PREFIX (the log prefix, e.g. "[deploy]") before calling.
# Bash 3.2 compatible.

IPV6_SETTLE_SECONDS=${IPV6_SETTLE_SECONDS:-150}
# When ec2_ensure_ipv6 last assigned an address (seconds since the epoch), or empty.
EC2_IPV6_ASSIGNED_AT=""

# ec2_ensure_ipv6 <stack> <region> <dry run 0|1>
# Returns 0 whatever it finds; it warns when it cannot tell or cannot assign.
ec2_ensure_ipv6() {
  local stack=$1 region=$2 dry_run=$3 asg instances instance eni_info eni subnet n_ipv6 block
  asg=$(aws cloudformation describe-stack-resource --stack-name "$stack" --logical-resource-id ECSAutoScalingGroup --region "$region" --query "StackResourceDetail.PhysicalResourceId" --output text 2>/dev/null) || asg=""
  if [[ -z "$asg" || "$asg" == None ]]; then
    echo "$CS_PREFIX ⚠ IPv6: stack '$stack' has no ECSAutoScalingGroup; not checking its instance's IPv6 address" >&2
    return 0
  fi
  instances=$(aws autoscaling describe-auto-scaling-groups --auto-scaling-group-names "$asg" --region "$region" --query "AutoScalingGroups[0].Instances[?LifecycleState=='InService'].InstanceId" --output text 2>/dev/null) || instances=""
  if [[ -z "$instances" || "$instances" == None ]]; then
    echo "$CS_PREFIX ⚠ IPv6: Auto Scaling group '$asg' has no instance in service; not checking IPv6" >&2
    return 0
  fi
  for instance in $instances; do
    eni_info=$(aws ec2 describe-instances --instance-ids "$instance" --region "$region" --query "Reservations[0].Instances[0].NetworkInterfaces[?Attachment.DeviceIndex==\`0\`] | [0].[NetworkInterfaceId, SubnetId, length(Ipv6Addresses)]" --output text 2>/dev/null) || eni_info=""
    read -r eni subnet n_ipv6 <<<"$eni_info"
    if [[ "$eni" != eni-* || "$subnet" != subnet-* ]]; then
      echo "$CS_PREFIX ⚠ IPv6: could not read instance $instance's primary network interface; not checking IPv6" >&2
      continue
    fi
    block=$(aws ec2 describe-subnets --subnet-ids "$subnet" --region "$region" --query "Subnets[0].Ipv6CidrBlockAssociationSet[?Ipv6CidrBlockState.State=='associated'].Ipv6CidrBlock | [0]" --output text 2>/dev/null) || block=""
    if [[ -z "$block" || "$block" == None ]]; then
      echo "$CS_PREFIX IPv6: subnet $subnet has no IPv6 block; instance $instance stays IPv4-only"
      continue
    fi
    if [[ "$n_ipv6" =~ ^[0-9]+$ && "$n_ipv6" -gt 0 ]]; then
      echo "$CS_PREFIX IPv6: instance $instance's network interface $eni already has an IPv6 address"
      continue
    fi
    if [[ $dry_run -eq 1 ]]; then
      echo "$CS_PREFIX Dry run: would assign an IPv6 address to $eni (instance $instance, subnet $subnet, $block): aws ec2 assign-ipv6-addresses --network-interface-id $eni --ipv6-address-count 1 --region $region"
      continue
    fi
    echo "$CS_PREFIX IPv6: instance $instance's network interface $eni has no IPv6 address on subnet $subnet ($block); assigning one"
    if aws ec2 assign-ipv6-addresses --network-interface-id "$eni" --ipv6-address-count 1 --region "$region" >/dev/null; then
      EC2_IPV6_ASSIGNED_AT=$(date +%s)
    else
      echo "$CS_PREFIX ⚠ IPv6: could not assign an IPv6 address to $eni; the relay stays IPv4-only" >&2
    fi
  done
  return 0
}

# ec2_ipv6_settle: after an assignment, wait until IPV6_SETTLE_SECONDS have passed since it, so the
# instance has configured the address before the relay task (re)starts and looks for it.
ec2_ipv6_settle() {
  local left
  [[ -n "$EC2_IPV6_ASSIGNED_AT" ]] || return 0
  left=$(( EC2_IPV6_ASSIGNED_AT + IPV6_SETTLE_SECONDS - $(date +%s) ))
  if [[ $left -gt 0 ]]; then
    echo "$CS_PREFIX IPv6: waiting ${left}s for the instance to configure its new address before the relay restarts..."
    sleep "$left"
  fi
}
