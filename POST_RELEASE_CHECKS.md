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
- **App log lines:** a Release build of the app (bingle_ux_rn) passes only errors from the engine to the device log. A check that relies on an `info` line needs a Debug build, so say so under **Needs**, or give another way to tell the result. The app is on React Native 0.87, which doesn't show `console.log` in Metro's terminal: read a Debug build's log from React Native DevTools, or from Metro's debugger connection.
- **Network changes:** the natlab network lab can take an address family away, block both, or make a network IPv6-only or full cone (with its AWS entry node), and `scripts/natlab_matrix.sh` checks the engine through each of those with `bingle_cli`. Prefer it to router or Settings changes. The engine side of a network check is often covered there, leaving only what the app shows for the device run.

## Waiting for a release

Every check for 0.4.5 and earlier has run. #687's minified release build check moved to #701, whose fix adds its own entry.

### #718 A MainNet roll restarts the gateway's relay once

- **Merged in:** the PR for #718, first used by the MainNet roll of 0.4.6.
- **Needs:** that roll, from the release tag (`RELEASING.md`), and read access to the MainNet AWS account.
- **Steps:**
  1. Run the roll's dry run, and check the relay stack that carries the gateway shows one change set, with `--gateway-tag` on its `deploy_relay.sh` line and no separate `deploy_gateway.sh` step.
  2. Run the roll, and note its start time.
  3. List the relay stack's updates since then: `aws cloudformation describe-stack-events --stack-name <relay stack> --region <region> --query "StackEvents[?ResourceType=='AWS::CloudFormation::Stack' && ResourceStatus=='UPDATE_COMPLETE'].Timestamp"`
  4. List its service's deployments: `aws ecs describe-services --cluster <relay stack>-Cluster --services <relay service> --region <region> --query 'services[0].events[:6].[createdAt,message]'`
- **Passes when:** the roll logs "gateway <stack> is running <commit>" right after its relay, the relay stack has one update since the roll started, and the service started one deployment for it, not two.

### #724 Gateway keeps only a message's ID once it has emailed it

- **Merged in:** the PR for #724, first released in 0.4.6.
- **Needs:** the MainNet roll that deploys the email gateways (support and report accounts) onto the release; a MainNet test account (richtest5) to send one message to each; access to the gateway log group and to the moderators' inbox.
- **Steps:**
  1. After the roll, check each gateway's log for the upgrade line: `aws logs filter-log-events --log-group-name /bingle/gateway/<stack> --filter-pattern '"handed on before this version"' --region <region> --query 'events[].message'`
  2. Send one test message to each gateway account with `bingle_cli chat`, and check it arrives by email.
  3. Read each gateway's `/data/state.json` (an ECS Exec session into the `logclient` container, or a copy of the EFS file), and look for the test message's text and for `logclient.delivered`.
- **Passes when:** the upgrade line is logged once per gateway (or no line, when its history was already empty), the test emails arrive, and each `state.json` has an empty `messages` array, a `logclient.delivered` entry for the test message, and no message text. Then the Bingler privacy policy change that depends on #724 can be published.

### #723 Cross-relay sends over IPv6, and NAT64 shown at once

- **Merged in:** the PR for #723, first released in 0.4.6.
- **Needs:** a Debug build of the app (bingle_ux_rn) on 0.4.6 on an iPhone with an account, mobile data off; the natlab lab Wi-Fi presets `dual`, `nat64` and `v4only` (Wi-Fi off and on after each); a second account on a different relay from the phone, run with `bingle_cli chat` (compare its `registered relay` line with the phone's).
- **Steps:** on each preset, wait for the connection indicator to settle, tap it, then send three messages each way with the second account.
- **Passes when:** no message shows as failed and each arrives promptly (no 3-minute IPv6 cross-relay failure, and no `has no IPv6 endpoint` in the app's log), and on `nat64` the IPv4 row reads "Through NAT64 (IPv6-only network)" within a few seconds of settling, not a minute later.

### #720 No connection shown at once when every network goes while registered over IPv6

- **Merged in:** the PR for #720, first released in 0.4.6. The natlab matrix's `network-gone-v6` scenario covers the engine side; this is the app's side.
- **Needs:** a build of the app (bingle_ux_rn) on 0.4.6 on an iPhone with an account, mobile data off; the natlab lab Wi-Fi on `dual`. Can share the device run for #723.
- **Steps:** join `dual`, wait for the connection indicator to settle, and tap it to check the registration is over IPv6 (IPv6 in use). Turn Wi-Fi off and time how long the indicator takes to turn red. Turn Wi-Fi on again.
- **Passes when:** the indicator turns red within about 20 s of Wi-Fi going off (it took 57 s on 0.4.5), and returns to its earlier reading after Wi-Fi comes back.

### #721 A device that moves networks is classified again without a restart

- **Merged in:** the PR for #721, first released in 0.4.6. The natlab matrix's `move-to-aws-open` scenario (`scripts/natlab_matrix.sh --aws`) covers the engine side; this is the app's side.
- **Needs:** a build of the app (bingle_ux_rn) on 0.4.6 on an iPhone with an account, mobile data off; the natlab lab Wi-Fi with its AWS entry node up (`aws/natlab_aws.sh up` in the natlab checkout), and the home Wi-Fi. Can share the device run for #720 and #723.
- **Steps:** start the app on the home Wi-Fi and let the connection indicator settle. Switch natlab to `aws-open` and join its Wi-Fi without restarting the app. Watch the popover.
- **Passes when:** within about 4 minutes, without restarting the app, the popover's IPv4 row reads restricted or full cone (not "No connection") and its IPv6 row reads Direct, and the TestNet relays' logs show a `TriangleTest1` from the phone after the move. Full cone isn't expected yet: with two relays the phone has probed both from the new network by the time of the test, so the test has no corner (#730).
