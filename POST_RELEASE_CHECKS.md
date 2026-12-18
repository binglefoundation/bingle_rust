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
- **CloudFormation template changes** need no entry of their own: each roll applies the checked-out relay templates to every relay stack in the inventory, gateway containers included, showing each change set first (#528, `RELEASING.md`). Add an entry only for a behaviour to check once the change runs. The gateway stack (`aws/gateway_stack.yaml`) changes only on a full `aws/deploy_gateway.sh` deploy (#672), so a change to it needs an entry saying to run one.
- **App log lines:** a Release build of the app (bingle_ux_rn) passes only errors from the engine to the device log. A check that relies on an `info` line needs a Debug build run from Xcode or Metro, so say so under **Needs**, or give another way to tell the result.

## Waiting for a release

### #687 HTTPS works on Android with the published package

- **Merged in:** the #687/#690 PR; first in 0.4.5.
- **Needs:** bingle_ux_rn taking up `react-native-bingle-jsi` 0.4.5 with no Gradle changes of its own, an Android emulator or device with internet, and a TestNet account.
- **Steps:**
  1. Run the app on TestNet: `npm run run:android -- --testnet`, then import or create an account.
  2. Build a minified release: set `enableProguardInReleaseBuilds = true` in `android/app/build.gradle` (locally, not committed), then `cd android && ./gradlew installRelease`, and open the app. Until #701 is fixed, release builds fail HTTPS for a separate reason, so run this step once a release with #701's fix is available, or with `android:usesCleartextTraffic="true"` hard-coded in the app's manifest (locally).
- **Passes when:** both builds read the account's balance from TestNet with no blockchain connection error, and `adb logcat` shows no `ClassNotFoundException` for `org.rustls.platformverifier`.
- **Already covered before release:** the e2e-android lane's `tls_https` suite checks, on every staging push, that the verifier's classes are in the app and that it verifies certificates. `bingle_jsi/example/scripts/run_e2e_android.sh --release` checks that the classes survive a minified build and still verify certificates (`CI-E2E.md`); its TestNet case is expected to fail until #701 is fixed. What's left here is the published package in bingle_ux_rn's own build.

### #672 the MainNet email gateway runs in the relay-prod-1 task

- **Merged in:** the #672 PR; first in the release after 0.4.1. The next MainNet roll refuses the gateway until this is done, so do it **before** that roll.
- **Needs:** the MainNet AWS account (SSO profile with the Deployer role), a checkout of the release tag, Docker for the gateway image, and an app or `bingle_cli` account on MainNet to send from.
- **Steps:**
  1. Preview the move, which changes nothing: `aws/deploy_gateway.sh --relay-stack relay-prod-1 --region ca-central-1 --redeploy-only --dry-run` refuses with "does not run the gateway yet", which confirms that the gateway still runs as its own service.
  2. Move it, keeping its settings (`SUPPORT_EMAIL.md`, "Moving a gateway into its relay's task"): `aws/deploy_gateway.sh --relay-stack relay-prod-1 --region ca-central-1`
  3. Follow the logs until `logclient: receiving as`: `aws logs tail /bingle/gateway/bingle-gateway-relay-prod-1 --follow --region ca-central-1`
  4. Send the gateway account a message, and check it arrives at the inbox.
  5. Check the relay: `bingle_cli checkrelays --passphrase "<any funded MainNet account's 25 words>" --node-file nodely_deployed_mainnet_node.json --stun-servers-file stunservers.txt --once`
  6. Check that `relay-prod-1-Cluster` has one service and one running task: `aws ecs describe-clusters --clusters relay-prod-1-Cluster --region ca-central-1 --query 'clusters[0].[activeServicesCount,runningTasksCount]'`
- **Passes when:**
  - step 3 shows the account as before, with no new import, and no `<stack>-no-heartbeat` alarm fires;
  - step 4's email arrives;
  - step 5 lists `relay-prod-1` as reachable;
  - step 6 prints `1` and `1`;
  - the next MainNet roll deploys the gateway with `--redeploy-only` without a prompt.

### #585 relays refuse legacy-dated adverts

- **Merged in:** #585's PR; takes effect at the next relay roll, TestNet then MainNet. Before it, a day of relay logs (to 14 Dec) showed no legacy-dated advert on any relay: the App Store app is 0.4.0 (build 1026), and every earlier build has expired. Passed on TestNet after the 0.4.3 roll; MainNet waits for the next MainNet roll (0.4.3 skipped one).
- **Needs:** the roll of each network; the relays' CloudWatch logs (`/bingle/relay/<stack>`); a current app or `bingle_cli chat` on that network.
- **Steps:**
  1. After the roll, check each relay's start line in its log has `--reject-legacy-advert-dates`.
  2. Send a message each way between the app and `bingle_cli chat`.
  3. A day later, search each relay's log for `rejecting advert` and `accepting legacy advert date`.
- **Passes when:**
  - the messages arrive;
  - no relay logs `accepting legacy advert date`, and any `rejecting advert … legacy date no longer accepted` line is from a node no supported app runs.
- **If a supported node is rejected:** add `ACCEPT_LEGACY_ADVERT_DATES=1` to the environment of each relay's task definition (a new revision, then a new deployment of the service). No new image is needed, but the stack templates don't set it, so the next roll removes it again.

### #675 a relay's reply always carries the request's tag

- **Merged in:** #675's PR; takes effect at the next relay roll (TestNet first), which runs the fixed relay code. The app needs no update. Passed on TestNet after the 0.4.3 roll; MainNet's relays get it at the next MainNet roll (0.4.3 skipped one), so run it there then.
- **Needs:** the TestNet relay roll that ships the fix; a TestNet build of the app on a phone registered through a relay (for example on mobile data, or Wi-Fi with a NAT that needs one); the echo peer `echo-testnet-1`; the relays' CloudWatch logs (`/bingle/relay/<stack>`).
- **Steps:**
  1. After the roll, check the phone has registered through a relay.
  2. Send an echo to `echo-testnet-1` from the phone ten times, a minute apart.
  3. Search the relays' and the echo peer's logs over that period for `on_unimplemented] Relay(` and `relay Call failed`.
- **Passes when:**
  - every echo comes back on the first try, with no retry or delay of about 10 seconds;
  - no relay sends a `RelayResponse` without a `responseTag`, and the echo peer logs no `relay Call failed: Send failed (NoResponse)`.

### #677 a pending message doesn't rewrite the state file on every retry

- **Merged in:** #680; first ships in `react-native-bingle-jsi` 0.4.3. On 0.4.3 the `is unreachable` line and delivery passed, but each retry still saved twice: the send path reports 100 when a failing step ends, which was recorded as a delivery and saved, then the failure was saved. The follow-up PR caps a step's progress below 100, so only the outcome is recorded; it first ships in 0.4.4. Run the check again on 0.4.4.
- **Needs:** a TestNet Debug build of the app with 0.4.3 on an iPhone, run from Xcode, since the engine's `info` lines (including `Saving state to`) appear only in a Debug build's log; a second account on another device that can be taken offline. This is check d7b in the device run.
- **Steps:**
  1. Take the other account offline (close its app, or turn off its network).
  2. Send it a message from the iPhone and leave the message pending for a minute, watching the Xcode console for `[BingleLocalApi] Saving state to:` and `[PendingSender] <handle> is unreachable`.
  3. Bring the other account back online.
- **Passes when:**
  - during the minute the message is pending, the log has at most one or two `Saving state to` lines (the first failure, and any new failure reason or Mailbox hand-off), not a burst every retry;
  - `is unreachable` is logged once for the other account, or at most about once a minute with store-and-forward on (each time the 60 s offline window lapses), not on every retry (about every 10 s);
  - the message is delivered when the other account comes back, and that logs one more save.

### #689 losing IPv6 while registered over it moves the registration to IPv4

- **Merged in:** #689's PR; first ships in bingle_rust 0.4.3 (`react-native-bingle-jsi` 0.4.3). Not run on 0.4.3: the test network had no way to turn IPv6 off on its own.
- **Needs:** a TestNet build of the app with 0.4.3 on an iPhone, with `best_ip_family` on; a dual-stack network whose IPv6 can be turned off without touching IPv4 (IPv6 off on the router, or on the Mac's Internet Sharing upstream); `bingle_cli chat` on the Mac (or a second device). The popover shows the result, so a Release build will do; a Debug build run from Xcode also shows the log lines below.
- **Steps:**
  1. On the dual-stack network, start the app and wait until the popover shows it registered over IPv6 (the "In use" row reads IPv6), with IPv4 classified (for example Restricted cone).
  2. Take IPv6 away (turn off IPv6 on the router or on the Mac's share). Don't restart the app.
  3. Watch the connection indicator for about a minute, then open the popover.
  4. Send a message each way.
- **Passes when:**
  - the indicator never shows no connection, and within about a minute the popover's "In use" row reads IPv4 and its IPv6 row reads "No connection";
  - in a Debug build, the log has `IPv6 STUN stopped answering while registered over IPv6; IPv4 … answers, moving the registration to IPv4`, then `registration moved to V4` and `on_listening: listening=true … nat_type_v6=NoConnection ip_family_in_use=V4`, with no `listening=false` between them;
  - both messages arrive.

### #601 IP family ranking is on by default

- **Merged in:** #601's default-on PR; first ships in bingle_rust 0.4.4 (`react-native-bingle-jsi` 0.4.4). Before it, the app turned ranking on with the `best_ip_family` key in its TestNet environment file only.
- **Needs:** a MainNet-like Debug build of the app with 0.4.4 on an iPhone, run from Xcode: its environment file has no `best_ip_family` key, so the engine's default applies (the `[Engine::new]` line is `info`, which a Release build doesn't log). The dual-stack Wi-Fi with no NAT64, whose IPv4 is behind a cone or symmetric NAT and whose IPv6 is native; `bingle_cli chat` on the Mac (or a second device) on the same network as the build.
- **Steps:**
  1. Check the build's environment file has no `best_ip_family` key.
  2. On the dual-stack Wi-Fi, start the app from Xcode and wait until it's connected.
  3. Open the popover, then send a message each way.
- **Passes when:**
  - the log has `[Engine::new] options=StartOptions { … best_ip_family: true }`;
  - the registration goes over IPv6: `on_listening: listening=true … ip_family_in_use=V6`, and the popover's "In use" row reads IPv6;
  - both messages arrive.

### #695 the built-in STUN list has no IPv4-only server

- **Merged in:** #695's PR; first ships in bingle_rust 0.4.4 (`react-native-bingle-jsi` 0.4.4).
- **Needs:** a TestNet Debug build of the app with 0.4.4 on an iPhone, attached from Xcode after it starts (Xcode can't install without IPv4); the dual-stack Wi-Fi with Configure IP set to Manual on another subnet (`10.99.99.99`, mask `255.255.255.0`, Router empty). It fits into the device run's cold start with no IPv4.
- **Steps:**
  1. With IPv4 on Manual, start the app from the home screen, then attach Xcode.
  2. Wait for a `[STUN] polling servers:` line, then search the console for `could not resolve STUN server`.
- **Passes when:**
  - there is no `could not resolve STUN server` warning;
  - `[STUN] polling servers:` lists three IPv6 addresses, and each answers.

### #694 the IPv6 triangle test passes only on its own corner's test 3

- **Merged in:** #694's PR; first ships in bingle_rust 0.4.4. The relays echo the tag, so roll them (TestNet, then MainNet) before an app with 0.4.4 runs the test: against an older relay every test 3 is untagged, and IPv6 can never read `Open`.
- **Needs:** the 0.4.4 relay roll; a TestNet Debug build of the app with 0.4.4 on an iPhone, attached from Xcode after it starts; the dual-stack Wi-Fi whose router blocks unsolicited inbound IPv6 (as in the 0.4.3 device run).
- **Steps:**
  1. On that Wi-Fi, start the app and wait until it's connected.
  2. Force-quit it and start it again, three times, opening the popover each time and searching the console for `IPv6 triangle`.
  3. Search the relay's log over that time for `TriangleTest3` and `testTag`.
- **Passes when:**
  - every start reads IPv6 Direct out only (firewall), never Direct (open);
  - each start's console ends its test with `no TriangleTest3 for … by the deadline; Failed`, or ignores a test 3 with `which this node has sent to` or `matches no IPv6 test waiting`;
  - the relay's `TriangleTest2` and `TriangleTest3` carry a `testTag`.

### #703 a relay roll checks the relay container by name, so it gets through relay-prod-1

- **Merged in:** #703's PR; first in the release after 0.4.4. MainNet rolls from `deployed`, so the 0.4.4 MainNet roll still has the old check: it stopped at relay-prod-1 and was finished by hand.
- **Needs:** the next MainNet roll (`scripts/roll_relays.sh` from a checkout of `deployed`), with relay-prod-1 still carrying the email gateway.
- **Steps:**
  1. Roll MainNet as `RELEASING.md` says.
  2. Read relay-prod-1's lines in the roll's output.
- **Passes when:**
  - relay-prod-1's deploy ends `[deploy] Service '…' is running <the pushed image> (1/1 tasks).`, not `is not running the pushed image in a steady state`;
  - the roll goes on to relay-prod-2 and the gateway, and ends `rolled 2 mainnet relay(s) and … onto …`.

### #707 IPv4 coming back is reported, and the node registers over IPv4 again

- **Merged in:** #706 and #707's PR; first ships in bingle_rust 0.4.5 (`react-native-bingle-jsi` 0.4.5). Seen on 0.4.4 in the bingle_ux_device post-release run: after IPv4 came back, the popover's IPv4 row read "No connection" while traffic went over IPv4, and nothing re-registered until the app came to the foreground.
- **Needs:** a TestNet Debug build of the app (generic flavour) with 0.4.5, run from Xcode or with Metro, on an iPhone; a dual-stack Wi-Fi network; `bingle_cli chat` on the Mac or a second device.
- **Steps:**
  1. On the dual-stack Wi-Fi, start the app and wait until the indicator shows the shield with a "6".
  2. In the iPhone's Wi-Fi settings, set IPv4 to a manual address with no router, and save. Return to the app and wait about a minute.
  3. Set IPv4 back to automatic. Return to the app and leave it in the foreground for about a minute. Don't background it again.
  4. Open the popover, then send a message each way.
- **Passes when:**
  - after step 2, the popover's IPv4 row reads "No connection" and the indicator stays the shield with a "6";
  - within about a minute of step 3, the log has `IPv4 back; re-registering over IPv4 with home relay`, then `the home relay answered over IPv4; IPv4 type NoConnection -> Restricted`, and the popover's IPv4 row reads a NAT type (for example "Restricted cone"), never "No connection";
  - the indicator is never the red "No connection" while messages go through, and both messages arrive.

### #706 losing every network is reported within a keep-alive

- **Merged in:** #706 and #707's PR; first ships in bingle_rust 0.4.5 (`react-native-bingle-jsi` 0.4.5). On 0.4.4 the indicator kept the orange "Relayed connections" shield for about 100 s after Wi-Fi was turned off.
- **Needs:** the same build; an iPhone with no cellular data (or mobile data off), on a Wi-Fi network that is registered over IPv4 (an IPv4-only network shows it most simply).
- **Steps:**
  1. Start the app on the Wi-Fi and wait until the indicator shows it is connected.
  2. Turn Wi-Fi off from Control Center, and keep the app in the foreground.
  3. After about 30 s, turn Wi-Fi back on.
- **Passes when:**
  - within about 20 s of step 2 (one keep-alive interval), the indicator turns the red "No connection", and the log has `no route to the home relay over IPv4; IPv4 type … -> NoConnection`;
  - after step 3, the indicator returns to its connected state, and the log has `the home relay answered over IPv4; IPv4 type NoConnection -> Restricted`.
