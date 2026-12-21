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
- **Choosing a relay for a second account:** an account's relay follows its Algorand address, so restarting `bingle_cli chat` doesn't move it. For a cross-relay check, use another account that maps to the other relay (compare the `registered relay` lines), or make one with a vanity address.

## Waiting for a release

Every check for 0.4.6 and earlier has run. #687's minified release build check moved to #701, whose fix adds its own entry.
