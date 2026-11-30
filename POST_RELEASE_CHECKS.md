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
