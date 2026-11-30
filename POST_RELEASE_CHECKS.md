# Post-release checks

Checks that can only run once a change is released: on a device, in the app (bingle_ux_rn) after it picks up the new `react-native-bingle-jsi`, or on MainNet. CI can't cover them, so the issue stays open until someone runs the check.

When a release finishes, `scripts/release.sh` lists the checks below for changes that release ships.

## How to use this list

- **Adding a check:** a PR that leaves a check for after release adds an entry here, in the same PR. Write it in the PR description as "Part of #N" so the issue stays open.
- **Running a check:** after a release that includes the change, follow the entry's steps.
  - If it passes, post the result on the issue and close it, then remove the entry in a PR.
  - If it fails, post what happened on the issue and keep the entry.
- **Entry format:** `### #N short title`, then:
  - **Merged in:** the PR, and the first release version that ships it;
  - **Needs:** the builds, devices or networks;
  - **Steps:** single-line commands where possible;
  - **Passes when:** the expected result.
- **CloudFormation template changes** need no entry of their own: each roll applies the checked-out relay and gateway templates to every stack in the inventory, showing each change set first (#528, `RELEASING.md`). Add an entry only for a behaviour to check once the change runs.
- **App log lines:** a Release build of the app (bingle_ux_rn) passes only errors from the engine to the device log. A check that relies on an `info` line needs a Debug build run from Xcode or Metro, so say so under **Needs**, or give another way to tell the result.

## Waiting for a release

### #567 restarting a quiet session to a relay no longer fails its sends

- **Merged in:** #570; first ships in the next release. The check runs on TestNet, after the release is rolled to both TestNet relays. Its result also decides #564.
- **Needs:** both TestNet relays, signed in to the TestNet Amazon Web Services (AWS) account. No app build. Relay log groups are `/bingle/relay/<stack>`. Below, relay A is testnet-1 and relay B is testnet-2.
- **Steps:**
  1. Wait at least an hour after the roll, so that relay B has replaced its quiet session to relay A many times (about every 3 minutes, `silent for ... (limit 60s); starting a new one`).
  2. Count relay B's session restarts to relay A in that hour, and its handshake and ripple failures:

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<relay B stack> --start-time <start ms> --filter-pattern '?"starting a new one" ?"verified as" ?"unexpected EOF" ?"ripple to relay"' --query 'events[].message' --output text

  3. Check relay A for failed handshakes from relay B in the same hour:

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<relay A stack> --start-time <start ms> --filter-pattern '"accept handshake timeout"' --query 'events[].message' --output text

- **Passes when:**
  - step 2 shows session restarts to relay A, and no `verified as ''`, no `unexpected EOF`, and no `ripple to relay ... failed` for relay A;
  - step 3 shows no `accept handshake timeout` from relay B.
- **Then, for #564:** if it passes, close #564, or narrow it to fewer re-handshakes between servers if the MainNet gateway's handshake rate matters. If ripple failures to relay A remain, do #564's retry (part 3).

### #487 the gateway alarms fire when emails stop, and clear

- **Merged in:** the PR for #487; first ships in the next release. There is no TestNet gateway, so the check runs on the MainNet gateway (`bingle-gateway-relay-prod-1`, ca-central-1), after a roll has deployed the release to it. It stops the gateway for a few hours: messages sent meanwhile wait in the Sidewinder Mailbox and are emailed when it restarts.
- **Needs:** signed in to the MainNet AWS account; an alarm address you can read; the gateway's cluster and service names (`aws cloudformation describe-stack-resource --stack-name bingle-gateway-relay-prod-1 --logical-resource-id Service --region ca-central-1`).
- **Steps:**
  1. Turn the alarms on with a full deploy (`SUPPORT_EMAIL.md`, *Alarms*), keeping the current `--to` and `--from`:

         aws/deploy_gateway.sh --relay-stack relay-prod-1 --to <inbox> --from <verified address> --alarm-email <alarm address>

  2. Click the confirmation link AWS Notifications sends to the alarm address. Then check the heartbeat is logged, within an hour of the deploy:

         aws logs filter-log-events --log-group-name /bingle/gateway/bingle-gateway-relay-prod-1 --filter-pattern '"logclient: heartbeat"' --region ca-central-1 --query 'events[-3:].message' --output text

  3. Stop the service, wait for the `no-heartbeat` alarm (2 to 3 hours after the last heartbeat), then start it again:

         aws ecs update-service --cluster <cluster> --service <service> --desired-count 0 --region ca-central-1

         aws ecs update-service --cluster <cluster> --service <service> --desired-count 1 --region ca-central-1

  4. Pause SES sending for the account (it pauses every SES sender in the account's ca-central-1, so check nothing else sends from there first), send the gateway account a message from the app, and wait about 35 minutes; then resume sending:

         aws sesv2 put-account-sending-attributes --no-sending-enabled --region ca-central-1

         aws sesv2 put-account-sending-attributes --sending-enabled --region ca-central-1

- **Passes when:**
  - step 2 shows `logclient: heartbeat: listening, N message(s) delivered`;
  - in step 3 the alarm address gets an ALARM email for `bingle-gateway-relay-prod-1-no-heartbeat`, and an OK email within about an hour of the restart;
  - in step 4 it gets an ALARM email for `bingle-gateway-relay-prod-1-send-failing` about 30 minutes after the first `mailer: warning: could not send`, an OK email after sending resumes, and the queued message arrives in the inbox;
  - no `mailer-error` or `restarting` alarm fires during the check.

### #434 relays check advert dates, and nodes on this release date their adverts

- **Merged in:** the PR for #434; first ships in the next release. The check runs on TestNet, after the release is rolled to both TestNet relays.
- **Needs:** both TestNet relays, signed in to the TestNet AWS account; the TestNet app on a phone, on any version (apps before this release still send the legacy date). Relay log groups are `/bingle/relay/<stack>`.
- **Steps:**
  1. Wait at least 30 minutes after the roll, so every live node has refreshed its advert (every 200 seconds).
  2. Look for refused adverts on each relay:

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<relay stack> --start-time <start ms> --filter-pattern '"rejecting advert"' --query 'events[].message' --output text

  3. List which nodes still send the legacy date, on each relay:

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<relay stack> --start-time <start ms> --filter-pattern '"accepting legacy advert date"' --query 'events[].message' --output text

  4. On the phone, send a message to a second TestNet account and check it arrives and a reply comes back.
- **Passes when:**
  - step 2 shows no refusals, or only ones explained by a node whose clock is wrong (the line gives the record's date);
  - step 3 lists only nodes on earlier releases, such as the app before it picks up this release; neither relay, nor anything else rolled with them, appears;
  - step 4's message and reply both arrive.
- **Later:** once the minimum supported app version includes this change, add `--reject-legacy-advert-dates` to the relays' start command in a separate change. Step 3 shows when no legacy adverts remain.

### #502 the roll gives an older ec2 relay instance its IPv6 address

- **Merged in:** the PR for #502 slice 4; first ships in the next release. The check runs on TestNet, on the next roll from `staging` after it merges, and again on MainNet's first roll of the release that ships it. Together with the #500 check below it is #502's second acceptance criterion: a TestNet relay publishes an IPv6 endpoint on chain.
- **Needs:** signed in to the TestNet AWS account; the ec2 relay testnet-1 (its stack and region are in the TestNet inventory). Its instance was launched before the stack became dual stack, so its network interface has no IPv6 address yet.
- **Steps:**
  1. Before the roll, note the instance's primary interface and its IPv6 addresses (expect none):

         aws ec2 describe-instances --region <region> --filters Name=tag:aws:cloudformation:stack-name,Values=<stack> Name=instance-state-name,Values=running --query 'Reservations[].Instances[].[InstanceId, NetworkInterfaces[0].NetworkInterfaceId, NetworkInterfaces[0].Ipv6Addresses]' --output json

  2. Run the dry run and check it prints `Dry run: would assign an IPv6 address to <eni>` for testnet-1 and no assignment for an express relay:

         scripts/roll_relays.sh --dry-run

  3. Roll (`scripts/roll_relays.sh`) and check its output for testnet-1 shows `assigning one` before `Executing change set`, then run step 1 again.
  4. Check the new relay task found the address:

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<stack> --start-time <roll start ms> --filter-pattern '?"Detected external IPv6 address" ?"No external IPv6 address"' --query 'events[].message' --output text

  5. Check the on-chain record carries it: steps 1 to 3 of the #500 check below, for testnet-1.
  6. Roll again (`scripts/roll_relays.sh --force`) and check testnet-1's output says `already has an IPv6 address` and assigns nothing.
- **Passes when:**
  - step 3's second describe shows one IPv6 address on the interface, from the subnet's block;
  - step 4 shows `Detected external IPv6 address <that address>` and no `No external IPv6 address` after the roll;
  - step 5 passes for testnet-1 with that address;
  - step 6 assigns nothing.
- **If step 4 shows `No external IPv6 address`:** the instance had not configured the address when the task started. Follow `DEVELOPER.md`, "IPv6 (dual stack)", EC2 mode: check the address with `aws ssm send-command`, restart the relay with `--force-new-deployment`, and report the timing on #502 (`IPV6_SETTLE_SECONDS` may need raising).
- **MainNet:** on the first MainNet roll of the release, check each ec2 relay's output the same way (step 3) and its log (step 4). MainNet app 3739092853 needs `register_endpoint6` first (see #500 below), or the relay registers its IPv4 endpoint alone.

### #500 a relay publishes and clears its IPv6 static endpoint

- **Merged in:** #576 (slice 3); first ships in the next release. The check runs on TestNet, after the release is rolled to the TestNet relays.
- **Needs:** a TestNet relay on a dual-stack subnet (one whose `docker_start.sh` log shows `Detected external IPv6 address`), signed in to the TestNet Amazon Web Services (AWS) account; `curl`, `jq`, `base64` and `xxd`; a funded TestNet account file for `bingle_cli checkrelays`. TestNet app 771828003 already has the `register_endpoint6` contract method.
- **Before MainNet:** MainNet app 3739092853 must get the contract update that adds `register_endpoint6` before this release is rolled to MainNet. Until then a MainNet relay with an IPv6 address fails its grouped registration, falls back to registering its IPv4 endpoint alone, and logs a warning, so it stays discoverable over IPv4 only.
- **Steps:**
  1. After the roll, find the relay's registration line in its log (log group `/bingle/relay/<stack>`):

         aws logs filter-log-events --region <region> --log-group-name /bingle/relay/<stack> --start-time <roll start ms> --filter-pattern '"Registered static endpoints"' --query 'events[].message' --output text

  2. Read the relay account's IPv6 record (`rsvd_l_b0`, base64 key `cnN2ZF9sX2Iw`) from the indexer:

         curl -s "https://testnet-idx.4160.nodely.dev/v2/accounts/<relay address>?include-all=false" | jq -r '.account["apps-local-state"][] | select(.id==771828003) | .["key-value"][] | select(.key=="cnN2ZF9sX2Iw") | .value.bytes' | base64 -d | xxd | head -2

  3. Check discovery reports it:

         bingle_cli checkrelays --passphrase "<account passphrase>" --node-file nodely_staging_testnet_node.json --once

  4. Stop the relay (scale its service to 0), wait a minute, run step 2 again, then scale it back to 1:

         aws ecs update-service --region <region> --cluster <cluster> --service <service> --desired-count 0

- **Passes when:**
  - step 1 logs `Registered static endpoints` with the relay's IPv6 address and no `retrying with the IPv4 record alone`;
  - step 2 prints a 91-byte record starting `81`, followed by the 16 bytes of the relay's IPv6 address and its port;
  - step 3 shows the relay with `ipv6=[<its IPv6 address>]:<port>`;
  - after the stop, step 2 prints nothing (the record is cleared), and the relay's log shows `Cleared static endpoints` with `IPv6 true`.
