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

### #587 a client with the IPv6 triangle test on gets an IPv6 result on TestNet

- **Merged in:** the PR adding the `ipv6_triangle_test` app bridge key; first ships in the next release. The client code is in staging since #589, and the TestNet relays already run the relay side (#569) and publish IPv6 records (#500), so no relay roll is needed.
- **Needs:** a `bingle_cli` built from the release, and a funded, registered TestNet account file (for example `SIDEWINDER_E2E_A.json`); one machine on a network with native IPv6 and no IPv6 NAT (most home broadband and mobile hotspots), and one on an IPv4-only network. A router that filters inbound IPv6 makes the test fail correctly; for the success case without such a network, use the TestNet test peer (`aws/test_peer.sh`, see `DEVELOPER.md`). The app check also needs an app build with `ipv6_triangle_test: true` in its bridge configuration.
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

### #501 a peer reaches an IPv6 `Open` peer directly, and a firewalled one through its relay

- **Merged in:** #610, #612, #613, #614 and the slice 4 PR; first ships in 0.4.0. The localnet tests cover this on loopback; this check runs it across real networks.
- **Needs:**
  - two machines with a `bingle_cli` built from the release, each with a funded, registered TestNet account file (for example `SIDEWINDER_E2E_A.json` and `SIDEWINDER_E2E_B.json`);
  - machine A on a network with native IPv6 and the router's IPv6 firewall off, so the IPv6 triangle test passes (`Open`). The TestNet test peer (`aws/test_peer.sh`, see `DEVELOPER.md`) is one;
  - machine B on an ordinary home network with native IPv6 and the router's IPv6 firewall on (`OpenFirewalled`);
  - at least two TestNet relays publishing an IPv6 endpoint (`bingle_cli checkrelays` shows `ipv6=`), so the triangle test has a corner.
- **Steps:**
  1. On A, start a chat to B's handle with the IPv6 triangle test on:

         bingle_cli chat --node-file nodely_staging_testnet_node.json --passphrase "<A passphrase>" --handle <A handle> --to <B handle> --state_file tmp/a_state.json --ipv6-triangle-test --info 2>&1 | tee tmp/direct6_a.log

  2. On B, start a chat to A's handle the same way, logging to `tmp/direct6_b.log`.
  3. Wait until A's log shows `advert re-published with endpoint6`, about two minutes.
  4. Send a message from B to A, then one from A to B.
  5. On each machine, look for the path chosen: `grep -E "endpoint6|direct IPv6|IPv6 triangle" tmp/direct6_*.log`
- **Passes when:**
  - A's log shows the IPv6 triangle test `Succeeded` and `advert re-published with endpoint6 Some([<A's IPv6 address>]:<port>)`; B's shows it failed, with no `endpoint6` published;
  - B's log shows `direct IPv6 to <A's id> works`: the firewalled sender reached the `Open` peer directly;
  - A's log shows no `direct IPv6 to <B's id>` line: B has no `endpoint6`, so A sent through B's relay;
  - both messages arrive live, not through store-and-forward.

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
