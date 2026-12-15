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

### #601 the app is told which IP family carries its traffic

- **Merged in:** #601's reporting PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). Only the reporting: which family registers is unchanged until #601's second PR. On 0.4.2, steps 1 and 2 passed; on the Mac's NAT64 share `ipv4_via_nat64` stayed false and IPv6 stayed `Unknown` (#676). Run step 3 again on 0.4.3, which ships #676's fix: the engine reads the device's IPv4 address, and the iPhone's own IPv4 translator address (`192.0.0.0/29`, `192.0.0.2` on iOS) means IPv4 goes through NAT64; a STUN round that closes with no IPv6 answer settles IPv6 as `NoConnection`. Part of #676 too: post the result on both issues.
- **Needs:** a TestNet Debug build of the app on an iPhone, run from Xcode, with `best_ip_family` on; the dual-stack Wi-Fi with no NAT64; the Mac's NAT64 share (Internet Sharing with "Create NAT64 Network"); IPv4 taken away (Configure IP Manual `10.99.99.99`, mask `255.255.255.0`, Router empty); `bingle_cli chat` on the Mac (or a second device).
- **Steps:**
  1. On the dual-stack Wi-Fi, start the app and wait until it's connected.
  2. Set IPv4 to Manual with no router, and wait until the registration moves to IPv6.
  3. Set Configure IP back to Automatic, then join the Mac's NAT64 share. Wait about a minute, open the popover, then send a message each way.
- **Passes when:**
  - step 1 logs `on_listening: listening=true … ip_family_in_use=V4 ipv4_via_nat64=false` (or `Both` when IPv6 is `Open`);
  - step 2 logs `ip_family_in_use=V6` with `listening=true` throughout;
  - step 3, within about a minute of joining the share: the popover reads IPv4 Through NAT64 and IPv6 No connection (the app's label for `NoConnection`), "In use" reads IPv4, and the badge is 4; the log has `[nat64] local IPv4 Some(192.0.0.2): the device's own translator`, `on_listening: listening=true … nat_type_v6=NoConnection ip_family_in_use=V4 ipv4_via_nat64=true`, and no `[nat64] IPv4 peers unreachable`; both messages arrive;
  - `getNatType()` returns the same values as the last `onListening` event.

### #659 with no IPv4 route, the engine stops trying IPv4 and doesn't blame relays for it

- **Merged in:** #659's PR, first shipped in bingle_rust 0.4.2 (`react-native-bingle-jsi` 0.4.2). On 0.4.2 no relay was blamed and the triangle test used IPv6, but a cold start still waited 30 seconds before registering over IPv6 (#674). Run it again on 0.4.3, which ships #674's fix: a STUN name lookup that returns IPv6 addresses only, with no NAT64, now marks IPv4 unreachable, so the cold start takes the fast path. Part of #674 too: post the result on both issues.
- **Needs:** a TestNet Debug build of the app on an iPhone, attached from Xcode (Xcode can't install without IPv4); the dual-stack Wi-Fi with Configure IP set to Manual on another subnet (`10.99.99.99`, mask `255.255.255.0`, Router empty); `bingle_cli chat` on the Mac.
- **Steps:**
  1. With IPv4 on Manual, start the app from the home screen.
  2. Watch the log until it registers, then send a message each way.
- **Passes when:**
  - the log shows `[nat64] IPv4 peers unreachable` soon after `[nat64] prefixes: []`, then `no IPv4 route and no NAT64; registering over IPv6 without waiting`, and `registered over IPv6` within about 5 seconds of the first IPv6 STUN answer, instead of after the 30-second wait;
  - the connection indicator shows IPv6 within a few seconds, not a question mark for 30;
  - the IPv6 triangle test goes to the relay's IPv6 address (`IPv6 triangle: TriangleTest1 … sent to relay [<IPv6>]`), with no `os error 51`;
  - no relay is put on backoff or reported for a local failure: any `no local route to …; not counted against it` line is followed by no `unreachable (LocalBackoff)` or failure report for that relay;
  - both messages arrive.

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

### #675 a relay's reply always carries the request's tag

- **Merged in:** #675's PR; takes effect at the next relay roll (TestNet first), which runs the fixed relay code. The app needs no update.
- **Needs:** the TestNet relay roll that ships the fix; a TestNet build of the app on a phone registered through a relay (for example on mobile data, or Wi-Fi with a NAT that needs one); the echo peer `echo-testnet-1`; the relays' CloudWatch logs (`/bingle/relay/<stack>`).
- **Steps:**
  1. After the roll, check the phone has registered through a relay.
  2. Send an echo to `echo-testnet-1` from the phone ten times, a minute apart.
  3. Search the relays' and the echo peer's logs over that period for `on_unimplemented] Relay(` and `relay Call failed`.
- **Passes when:**
  - every echo comes back on the first try, with no retry or delay of about 10 seconds;
  - no relay sends a `RelayResponse` without a `responseTag`, and the echo peer logs no `relay Call failed: Send failed (NoResponse)`.

### #677 a pending message doesn't rewrite the state file on every retry

- **Merged in:** #680; first ships in `react-native-bingle-jsi` 0.4.3.
- **Needs:** a TestNet Debug build of the app with 0.4.3 on an iPhone, run from Xcode, since the engine's `info` lines (including `Saving state to`) appear only in a Debug build's log; a second account on another device that can be taken offline. This is check d7b in the device run.
- **Steps:**
  1. Take the other account offline (close its app, or turn off its network).
  2. Send it a message from the iPhone and leave the message pending for a minute, watching the Xcode console for `[BingleLocalApi] Saving state to:` and `[PendingSender] <handle> is unreachable`.
  3. Bring the other account back online.
- **Passes when:**
  - during the minute the message is pending, the log has at most one or two `Saving state to` lines (the first failure, and any new failure reason or Mailbox hand-off), not a burst every retry;
  - `is unreachable` is logged once for the other account, or at most about once a minute with store-and-forward on (each time the 60 s offline window lapses), not on every retry (about every 10 s);
  - the message is delivered when the other account comes back, and that logs one more save.

### #673 losing IPv4 while registered over IPv6 shows IPv4 as no connection

- **Merged in:** #673's PR; first ships in bingle_rust 0.4.3 (`react-native-bingle-jsi` 0.4.3).
- **Needs:** a TestNet build of the app with 0.4.3 on an iPhone, with `best_ip_family` on; the dual-stack Wi-Fi with no NAT64; `bingle_cli chat` on the Mac (or a second device). The popover shows the result, so a Release build will do. This is check d3 in the device run.
- **Steps:**
  1. On the dual-stack Wi-Fi, start the app and wait until the popover shows it registered over IPv6 (the "In use" row reads IPv6), with IPv4 classified (for example Restricted cone).
  2. Set the iPhone's IPv4 to Manual: Configure IP Manual `10.99.99.99`, mask `255.255.255.0`, Router empty. Don't restart the app.
  3. Wait about a minute, then open the popover.
  4. Send a message each way.
- **Passes when:**
  - the popover's IPv4 row reads "No connection" within about a minute of step 2, with no restart, and the app still shows it is connected;
  - both messages arrive.

### #689 losing IPv6 while registered over it moves the registration to IPv4

- **Merged in:** #689's PR; first ships in bingle_rust 0.4.3 (`react-native-bingle-jsi` 0.4.3).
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
