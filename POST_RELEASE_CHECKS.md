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

### #587 the IPv6 triangle test runs without being turned on

- **Merged in:** the PR for the default; first ships in `react-native-bingle-jsi` 0.4.1.
- **Needs:** a Debug build of the app on an iPhone, run from Xcode, from a flavour that doesn't set `ipv6_triangle_test` (the TestNet Bingler flavour sets it, so use the generic flavour); a network with native IPv6.
- **Steps:**
  1. Start the app signed in and watch the log for about two minutes, filtering on `IPv6 triangle`.
- **Passes when:** the log shows `IPv6 triangle: TriangleTest1 for [<its IPv6 address>]:<port> sent`, then an `IPv6 triangle result:` line (`Succeeded` or `Failed`, depending on the router's firewall), with no `no corner node available` line.

### #551 a client registers over IPv6 when IPv4 is missing or lost

- **Merged in:** #597, #599 and #607, first shipped in `react-native-bingle-jsi` 0.4.0. The 0.4.0 device check failed on IPv4 loss (#624) and on IPv4 coming back (#625), so run this check on 0.4.1, which has both fixes.
- **Needs:**
  - a TestNet Debug build of the app (Bingler) with 0.4.1 on an iPhone, run from Xcode, since the engine's `info` lines appear only in a Debug build's log;
  - a dual-stack Wi-Fi network whose router does no NAT64 or DNS64 and advertises an IPv6 DNS server;
  - a second account on another device;
  - at least one TestNet relay publishing an IPv6 endpoint (`bingle_cli checkrelays` shows `ipv6=`).
- **Before starting:** check that the Algorand indexer and node hosts in the node file have IPv6 (AAAA) addresses: `dig AAAA testnet-idx.4160.nodely.dev`. Without them, relay discovery fails before registration runs once IPv4 is gone.
- **Steps:** run these together with the #624 and #625 checks below, in one session on the same build.
  1. Start the app signed in on the dual-stack Wi-Fi and wait until it shows it is connected.
  2. IPv4 lost: in the iPhone's Wi-Fi settings, set IPv4 to a manual address with no router, and save. This is the #624 check. Within a minute, send a message each way.
  3. IPv4 never there: with IPv4 still manual, force-quit the app and start it again. With no IPv4 route and no NAT64, the phone is IPv6-only for the engine. Wait about a minute (the engine waits 30 seconds for IPv4 first), then send a message each way.
  4. IPv4 back: set IPv4 back to automatic (DHCP), keeping the app in the foreground. This is the #625 check. After two minutes, send a message each way.
- **Passes when:**
  - step 2 logs `moving registration to IPv6`, then `registration moved to IPv6`, and the indicator never shows no connection;
  - step 3 logs `IPv4 STUN never settled; registering through a relay over IPv6`, then `registered over IPv6`;
  - step 4 logs `reaching relays over IPv4 again and re-registering`, and the node registers over IPv4;
  - every message in steps 2, 3 and 4 is delivered.

### #624 a client that loses IPv4 with a network change registers over IPv6

- **Merged in:** #633; first ships in the next `react-native-bingle-jsi` release (0.4.1).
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

- **Merged in:** #634; first ships in the next `react-native-bingle-jsi` release (0.4.1).
- **Needs:** the same build, phone and network as the #624 entry above. Run it straight after that check, or after step 3 of the #551 check, which leaves the app registered over IPv6.
- **Steps:** this is the restore half of check a5 in the 0.4.0 rollout.
  1. With the app registered over IPv6 after the #624 check (or #551 step 3), keep the app in the foreground the whole time.
  2. Set IPv4 back to automatic (DHCP) in the iPhone's Wi-Fi settings.
  3. After two minutes, send a message to the other account, then one back.
- **Passes when:**
  - within two minutes of step 2, without the app going to the background, the log shows `[STUN] state change: V4 Consistent`, then `reaching relays over IPv4 again and re-registering`;
  - both messages in step 3 are delivered.

### #626 leaving a NAT64 network drops its prefix and synthesised STUN servers

- **Merged in:** #637; first ships in the next `react-native-bingle-jsi` release (0.4.1).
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

### #526 the app's networkChange reaches the engine on iOS

- **Merged in:** #526's bridge shipped in `react-native-bingle-jsi` 0.4.0, and the app calls `networkChange()` from its connectivity listener (bingle_ux_device #18). The iOS check passed on 0.4.0 for Wi-Fi to Wi-Fi switches; Wi-Fi to cellular wasn't tried, as the phone had no mobile data. Run it again on 0.4.1. Android isn't supported, so it has no hand check: the Android Detox test `bingle_jsi/example/e2e/network_change.test.ts` covers the bridge into the engine in CI.
- **Needs:** a TestNet Debug build of the app (Bingler) on an iPhone, run from Xcode, since the engine's `info` lines appear only in a Debug build's log; a second account on another device. For Wi-Fi to cellular, a SIM with mobile data; without one, turning Wi-Fi off and on still checks the call.
- **Steps:**
  1. Start the app signed in, so the engine runs, and wait until it shows it is connected.
  2. Turn Wi-Fi off, wait 10 seconds, then turn it back on. With mobile data, the phone moves to cellular while Wi-Fi is off.
  3. Send a message to the other account after each switch.
- **Passes when:**
  - each switch logs `[BingleJsiApiImpl] network_change(): rediscovering NAT64 and STUN` once, plus at most one `... (end of burst)` line about 2 seconds later when the connectivity listener reports several events for it, each followed by `[Engine::network_change] rediscovering NAT64 and re-resolving STUN servers`;
  - the app stays responsive during the switch (the call returns at once), and no `networkChange` rejection is logged;
  - the messages in step 3 are delivered.

### #657 the app reconnects by itself after Wi-Fi off and on

- **Merged in:** #657's PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). On 0.4.1 the phone stayed at no connection after this step until the app was restarted.
- **Needs:** a TestNet Debug build of the app on an iPhone with no mobile data (or with mobile data turned off for the app), run from Xcode so the engine's `info` lines show; `bingle_cli chat` on a Mac as the other end.
- **Steps:**
  1. Start the app signed in and wait until it shows it is connected.
  2. Turn Wi-Fi off and wait until the indicator shows no connection and the log shows `no relay accepted the registration over IPv6; resetting` (about 10 seconds after the app tries to send or comes to the foreground).
  3. Turn Wi-Fi back on. Don't restart the app.
  4. Within a minute, send a message each way.
- **Passes when:**
  - after step 3, the log shows `[STUN] state change: V4 Consistent`, then `on_stun_consistent` and `StunIdentify -> TrianglePing`, then `listening=true`, all within a minute and without an app restart;
  - the indicator shows connected again;
  - both messages in step 4 arrive.

### #601 the app is told which IP family carries its traffic

- **Merged in:** #601's reporting PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). Only the reporting: which family registers is unchanged until #601's second PR.
- **Needs:** a TestNet Debug build of the app on an iPhone, run from Xcode; the dual-stack Wi-Fi with no NAT64; the Mac's NAT64 share; the IPv6-only setup from #551's check (Configure IP Manual `10.99.99.99`, mask `255.255.255.0`, Router empty).
- **Steps:**
  1. On the dual-stack Wi-Fi, start the app and wait until it's connected.
  2. Set IPv4 to Manual with no router, and wait until the registration moves to IPv6.
  3. Set Configure IP back to Automatic, then join the Mac's NAT64 share, and wait until it's connected.
- **Passes when:**
  - step 1 logs `on_listening: listening=true … ip_family_in_use=V4 ipv4_via_nat64=false` (or `Both` when IPv6 is `Open`);
  - step 2 logs `ip_family_in_use=V6` with `listening=true` throughout;
  - step 3 logs `ip_family_in_use=V4 ipv4_via_nat64=true` once a send to an IPv4 relay has gone through the NAT64 prefix;
  - `getNatType()` returns the same values as the last `onListening` event.

### #656 a device registered over IPv6 only can send

- **Merged in:** #656's PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). On 0.4.1 the phone received messages in this state but its own stayed pending.
- **Needs:** a TestNet Debug build of the app on an iPhone, run from Xcode; a dual-stack Wi-Fi with no NAT64; `bingle_cli chat` on a Mac as the other end. To take IPv4 away, set the Wi-Fi's Configure IP to Manual on another subnet (`10.99.99.99`, mask `255.255.255.0`, Router empty), as in #551's check. iOS can revert it to Automatic, so check it before each step.
- **Steps:**
  1. With IPv4 on Manual, start the app from the home screen (Xcode can't install without IPv4; attach to `bingle_ux` instead) and wait about a minute.
  2. Send a message from the Mac to the phone, then one from the phone to the Mac.
- **Passes when:**
  - the log shows `registered over IPv6` and `on_listening: listening=true nat_type=NoConnection nat_type_v6=OpenFirewalled ip_family_in_use=V6` (`nat_type_v6` may be `Open`);
  - both messages arrive, and the phone's message doesn't stay pending.

### #601 with `best_ip_family` on, a client registers over the best family; relay keep-alives are short through a NAT or firewall (#658)

- **Merged in:** #601's registration PR, first shipped in bingle_rust 0.4.2. `best_ip_family` is off by default; this check turns it on, on TestNet only, before it becomes the default. The short keep-alive applies with the option off too.
- **Needs:** the 0.4.2 CLI on the dual-stack Mac (home router: IPv4 behind a cone NAT, IPv6 behind a firewall), and the Mac's NAT64 share for a phone or a second machine; `bingle_cli chat` as a second account; TestNet relays with IPv6 endpoints (`checkrelays` shows `ipv6=`). The app can take part once bingle_ux_device passes `best_ip_family` from its environment file.
- **Steps:**
  1. `bingle_cli run --handle prepaid11 --best-ip-family --info --node-file nodely_staging_testnet_node.json` on the dual-stack Mac (with the passphrase as in the rollout's chat command), and leave it for two minutes.
  2. Leave it idle for three minutes, then send it a message from the second account.
  3. Repeat step 1 without `--best-ip-family`.
- **Passes when:**
  - step 1 logs `best IP family for the relay registration is V6`, the Listen goes to the relay's IPv6 address, `on_listening` reports `ip_family_in_use=V6` and the IPv4 NAT type it found (not `NoConnection`), and `keep-alive to relay … every 20s`;
  - in step 2, the message arrives at once, with no lost first message;
  - step 3 registers over IPv4 as before, with `keep-alive … every 20s` (a cone NAT).

### #659 with no IPv4 route, the engine stops trying IPv4 and doesn't blame relays for it

- **Merged in:** #659's PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2).
- **Needs:** a TestNet Debug build of the app on an iPhone, attached from Xcode (Xcode can't install without IPv4); the dual-stack Wi-Fi with Configure IP set to Manual on another subnet (`10.99.99.99`, mask `255.255.255.0`, Router empty), as in #551's check; `bingle_cli chat` on the Mac.
- **Steps:**
  1. With IPv4 on Manual, start the app from the home screen.
  2. Watch the log until it registers, then send a message each way.
- **Passes when:**
  - the log shows `no IPv4 route and no NAT64; registering over IPv6 without waiting`, and `registered over IPv6` within about 5 seconds of the first IPv6 STUN answer, instead of after the 30-second wait;
  - the IPv6 triangle test goes to the relay's IPv6 address (`IPv6 triangle: TriangleTest1 … sent to relay [<IPv6>]`), with no `os error 51`;
  - no relay is put on backoff or reported for a local failure: any `no local route to …; not counted against it` line is followed by no `unreachable (LocalBackoff)` or failure report for that relay;
  - both messages arrive.

### #658 behind a Symmetric NAT, a relayed message after a long idle still arrives

- **Merged in:** the short keep-alive in #664 and its simulated-NAT test in #658's PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). On 0.4.1 the echo of the first message after about 3 minutes idle was lost (`sender returned false when sending RelayCalled` at the relay).
- **Needs:** a TestNet Debug build of the app on an iPhone, on the Mac's NAT64 Wi-Fi share (whose NAT is Symmetric); the TestNet echo peer `echo-testnet-1`.
- **Steps:**
  1. Start the app on the NAT64 share and wait until it shows it's connected.
  2. Leave the app idle in the foreground for 3 minutes.
  3. Send one message to `echo-testnet-1`.
- **Passes when:**
  - the log shows `keep-alive to relay … every 20s`, and `sent KeepAlive to relay` about every 20 seconds while idle;
  - the echo arrives within a few seconds, without sending a second message.

### #585 relays refuse legacy-dated adverts

- **Merged in:** #585's PR; takes effect at the next relay roll, TestNet then MainNet. Before it, a day of relay logs (to 14 Dec) showed no legacy-dated advert on any relay: the App Store app is 0.4.0 (build 1026), and every earlier build has expired.
- **Needs:** the roll of each network; the relays' CloudWatch logs (`/bingle/relay/<stack>`); a current app or `bingle_cli chat` on that network.
- **Steps:**
  1. After the roll, check each relay's start line in its log has `--reject-legacy-advert-dates`.
  2. Send a message each way between the app and `bingle_cli chat`.
  3. A day later, search each relay's log for `rejecting advert` and `accepting legacy advert date`.
- **Passes when:**
  - the messages arrive;
  - no relay logs `accepting legacy advert date`, and any `rejecting advert … legacy date no longer accepted` line is from a node no supported app runs.
- **If a supported node is rejected:** add `ACCEPT_LEGACY_ADVERT_DATES=1` to the environment of each relay's task definition (a new revision, then a new deployment of the service). No new image is needed, but the stack templates don't set it, so the next roll removes it again.
