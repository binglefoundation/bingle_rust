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

### #587 a client with the IPv6 triangle test on gets an IPv6 result on TestNet

- **Merged in:** the PR adding the `ipv6_triangle_test` app bridge key; first ships in the next release. The client code is in staging since #589, and the TestNet relays already run the relay side (#569) and publish IPv6 records (#500), so no relay roll is needed.
- **Needs:** a `bingle_cli` built from the release, and a funded, registered TestNet account file (for example `SIDEWINDER_E2E_A.json`); one machine on a network with native IPv6 and no IPv6 NAT (most home broadband and mobile hotspots), and one on an IPv4-only network. The app check also needs an app build with `ipv6_triangle_test: true` in its bridge configuration.
- **Steps:**
  1. On the native IPv6 network, run the client for two minutes with the test on:

         bingle_cli run --handle <handle> --passphrase "<account passphrase>" --node-file nodely_staging_testnet_node.json --ipv6-triangle-test --log-info 2>&1 | tee tmp/ipv6_triangle.log

  2. Look for the IPv6 test's result and the advert re-publish:

         grep -E "IPv6 triangle|endpoint6" tmp/ipv6_triangle.log

  3. Repeat steps 1 and 2 on the IPv4-only network.
  4. In the app build, repeat step 1's check on a native IPv6 network using a Debug build's log (Xcode or Metro).
- **Passes when:**
  - on the native IPv6 network, the log shows `IPv6 triangle: TriangleTest1 for [<its IPv6 address>]:<port> sent`, then `TriangleTest3 from [<corner IPv6>]:<port> reached ...; Succeeded`, then `advert re-published with endpoint6 Some([<its IPv6 address>]:<port>)`;
  - on the IPv4-only network, no `TriangleTest1` is sent over IPv6 and no `endpoint6` is published;
  - neither run shows `invalid responseTag`, and the IPv4 result (`FullCone`, `Restricted` and so on) is the same as without the flag;
  - the app shows the same lines as step 2 on the native IPv6 network.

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

### #600 a client behind a symmetric NAT gets messages live through a relay

- **Merged in:** the PR for #600; first ships in `react-native-bingle-jsi` 0.4.0. The app must also have bingle_ux_rn #251 (the indicator shows `Symmetric` as connected through relays) in the same build.
- **Needs:** a TestNet build of the app (bingle_ux_rn or Bingler) with 0.4.0 on an iPhone; a Mac with Internet Sharing and "Create NAT64 Network" turned on, the iPhone on that Wi-Fi with mobile data off; a second account on another device or a simulator on ordinary Wi-Fi. This is also bingle_ux_rn #205's device run.
- **Steps:**
  1. Open the app on the iPhone and wait until the indicator settles.
  2. Send a message from the iPhone to the other account, then one back.
  3. Restart the app, then repeat step 2.
- **Passes when:**
  - the indicator shows Symmetric NAT with the orange shield, not the red no-connection icon;
  - every message in steps 2 and 3 arrives live, not through store-and-forward, in both directions;
  - with a Debug build, the log has no `[Engine][TURN] no last_public_addr_shared` or `No public address available to register TURN mapping` lines.

### #551 a client registers over IPv6 when IPv4 is missing or lost

- **Merged in:** #597, #599 and the slice 3 PR; first ships in `react-native-bingle-jsi` 0.4.0.
- **Needs:**
  - a TestNet build of the app (bingle_ux_rn or Bingler) with 0.4.0, as a Debug build, since the engine's `info` lines appear only in a Debug build's log;
  - an IPv6-only network without NAT64, for example a router with IPv4 turned off and no NAT64 or DNS64;
  - a dual-stack network where IPv4 can be turned off and on while IPv6 stays up;
  - a second account on another device;
  - at least one TestNet relay publishing an IPv6 endpoint (`bingle_cli checkrelays` shows `ipv6=`).
- **Before starting:** on the IPv6-only network, check that the Algorand indexer and node hosts in the node file have IPv6 (AAAA) addresses: `dig AAAA testnet-idx.4160.nodely.dev`. Without them, relay discovery fails before registration runs.
- **Steps:**
  1. IPv6-only: start the app signed in and wait about a minute (the engine waits 30 seconds for IPv4 first).
  2. Send a message to the other account, then one back.
  3. Dual-stack: start the app, wait until it is connected, then turn IPv4 off and leave IPv6 on.
  4. After a minute, send a message each way again.
  5. Turn IPv4 back on, wait a minute, and send a message each way.
- **Passes when:**
  - step 1 logs `IPv4 STUN never settled; registering through a relay over IPv6`, then `registered over IPv6`;
  - step 3 logs `moving registration to IPv6`, then `registration moved to IPv6`, and the indicator never shows no connection;
  - step 5 logs `reaching relays over IPv4 again and re-registering`, and the node registers over IPv4;
  - every message in steps 2, 4 and 5 is delivered.

### #526 the app's networkChange reaches the engine on iOS and Android

- **Merged in:** the PR for #526; first ships in the next `react-native-bingle-jsi` release. The check runs once the app calls `networkChange()` from its connectivity listener (bingle_ux_rn #211).
- **Needs:** a Debug build of the app (bingle_ux_rn) with that change, run from Xcode on an iPhone and from Android Studio or Metro on an Android phone, each with Wi-Fi and cellular data; the engine's `info` lines appear only in a Debug build's log.
- **Steps:**
  1. Start the app signed in, so the engine runs, and wait until it shows it is connected.
  2. Turn Wi-Fi off, so the phone moves to cellular, wait 10 seconds, then turn it back on.
  3. Send a message to another account after each switch.
  4. Repeat on the other platform.
- **Passes when:**
  - each switch logs `[BingleJsiApiImpl] network_change(): rediscovering NAT64 and STUN` once, plus at most one `... (end of burst)` line about 2 seconds later when the connectivity listener reports several events for it, each followed by `[Engine::network_change] rediscovering NAT64 and re-resolving STUN servers`;
  - the app stays responsive during the switch (the call returns at once), and no `networkChange` rejection is logged;
  - the messages in step 3 are delivered.
