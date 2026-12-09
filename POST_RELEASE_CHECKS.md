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

### #624 a client that loses IPv4 with a network change registers over IPv6

- **Merged in:** the PR for #624; first ships in the next `react-native-bingle-jsi` release (0.4.1).
- **Needs:** a TestNet Debug build of the app (Bingler) on an iPhone, run from Xcode, since the engine's `info` lines appear only in a Debug build's log; a dual-stack Wi-Fi network; a second account on another device; at least one TestNet relay publishing an IPv6 endpoint (`bingle_cli checkrelays` shows `ipv6=`).
- **Steps:** this is check a5 in the 0.4.0 rollout.
  1. Start the app signed in on the dual-stack Wi-Fi and wait until it shows it is connected.
  2. In the iPhone's Wi-Fi settings, set IPv4 to a manual address with no router, and save. This takes IPv4 away and raises a network change.
  3. Within a minute, send a message to the other account, then one back.
- **Passes when:**
  - step 2 logs `[STUN] closing the confirmation round after a restart`, then `moving registration to IPv6` and `registration moved to IPv6`, and the indicator never shows no connection;
  - no `no available relay` is logged after step 2;
  - both messages in step 3 are delivered.

### #625 IPv4 coming back is noticed without a network change

- **Merged in:** the PR for #625; first ships in the next `react-native-bingle-jsi` release (0.4.1).
- **Needs:** the same build, phone and network as the #624 entry above. Run it straight after that check.
- **Steps:** this is the restore half of check a5 in the 0.4.0 rollout.
  1. With the app registered over IPv6 after the #624 check, keep the app in the foreground the whole time.
  2. Set IPv4 back to automatic (DHCP) in the iPhone's Wi-Fi settings.
  3. After two minutes, send a message to the other account, then one back.
- **Passes when:**
  - within two minutes of step 2, without the app going to the background, the log shows `[STUN] state change: V4 Consistent`, then `reaching relays over IPv4 again and re-registering`;
  - both messages in step 3 are delivered.

### #626 leaving a NAT64 network drops its prefix and synthesised STUN servers

- **Merged in:** the PR for #626; first ships in the next `react-native-bingle-jsi` release (0.4.1).
- **Needs:** a TestNet Debug build of the app (Bingler) on an iPhone, run from Xcode (the engine's `info` lines appear only in a Debug build's log); a dual-stack Wi-Fi network (Starlink was used in the 0.4.0 check); a Mac sharing a NAT64 network (Internet Sharing with "Create NAT64 Network"); a second account on another device.
- **Steps:** this is the network-switch check from the 0.4.0 rollout.
  1. Start the app signed in on the dual-stack Wi-Fi and wait until it shows it is connected.
  2. Join the Mac's NAT64 share, wait a minute, and send a message each way.
  3. Rejoin the dual-stack Wi-Fi, wait a minute, and send a message each way.
- **Passes when:**
  - within a minute of step 3, the log shows `[nat64] prefixes changed: [...] -> []` (from the first discovery, the re-check about 10 seconds later, or `dropping it as stale`), followed by `refreshing STUN servers (NAT64 prefixes changed)`;
  - after that, no `via NAT64` send fails, and the polled STUN servers include plain IPv4 addresses;
  - the NAT type indicator shows the dual-stack network's type (not Symmetric);
  - every message in steps 2 and 3 is delivered.

### #628 relays, the gateway and webservers get the account phrase from a file, not their arguments

- **Merged in:** the PR for #628; first ships in the relay, gateway and webserver images of the next roll.
- **Needs:** the next `scripts/roll_relays.sh` roll of a network (TestNet first); an EC2-mode relay instance reachable with `aws ssm send-command`; a gateway first start (a new gateway, or one redeployed with `--passphrase-secret`) if one is planned; any deployed webserver.
- **Steps:**
  1. After the roll, on an EC2-mode relay instance, list the relay's arguments: `aws ssm send-command --instance-ids <instance> --document-name AWS-RunShellScript --parameters 'commands=["ps -eo args | grep [b]ingle_cli"]' --region <region>`, then read the output with `aws ssm get-command-invocation --command-id <command id> --instance-id <instance> --region <region>`.
  2. In the relay's log, find the `Starting:` line.
  3. Check the relay registered and relays messages as before: `bingle_cli checkrelays --passphrase-file tmp/phrase --node-file nodely_staging_testnet_node.json --once` lists it as reachable.
  4. For a gateway first start, read its log for `docker_gateway_start: importing the account for <handle> (first start)` and then `logclient: receiving as '<handle>'`. For a webserver, find its `Starting webserver:` log line and check it serves its account.
- **Passes when:**
  - step 1 shows `--passphrase-file /dev/shm/bingle-passphrase.<suffix> --remove-passphrase-file` and no `--passphrase` argument or phrase;
  - the `Starting:` and `Starting webserver:` lines show `--passphrase-file` and no phrase;
  - every relay passes step 3, and the gateway (both lines in step 4) and any webserver start with their account.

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
