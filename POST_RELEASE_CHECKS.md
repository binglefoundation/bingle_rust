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

### #738 OpenSSL 4 clients hold live sessions with OpenSSL 3 clients

- **Merged in:** the PR for #738, first released in 0.4.7.
- **Needs:** the 0.4.7 release run (`deploy.yml`); the app (bingle_ux_rn) on 0.4.7 on an iPhone with an account; a second account on 0.4.6 (OpenSSL 3), run with `bingle_cli chat` from the `v0.4.6` tag, first on the phone's relay and then on a different one (compare the `registered relay` lines).
- **Steps:**
  1. Check the release run's native build steps logged "Native library leak scan passed" for iOS and Android, and "npm package leak scan passed".
  2. With each second account, send three messages each way while both are online.
- **Passes when:** the leak scans pass, and every message arrives promptly with none shown as failed, on the same relay and across relays.

### #778 The iPhone app's socket works on IPv6-only and NAT64 networks

- **Merged in:** the PR for #778, first released in 0.4.7 if it merges before that release.
- **Why:** on Apple platforms the app's UDP socket now claims the IPv4 side of its port (a placeholder on `0.0.0.0`) while it binds dual-stack, and falls back to a plain dual-stack bind when the device has no IPv4 to claim. Linux doesn't run this code, so neither CI's unit tests nor the natlab matrix (`bingle_cli` on the Pi) exercise it.
- **Needs:** the app (bingle_ux_rn) on that release on an iPhone with an account, joined to the natlab lab Wi-Fi; a second account in `bingle_cli chat` on the home network; the phone's mobile data, for a carrier network (often NAT64).
- **Steps:** on the Pi, pick each preset in turn, and for each one restart the app (so it binds a new socket), wait for it to come online, then send three messages each way with the second account:
  1. `sudo natlab preset dual`
  2. `sudo natlab preset nat64`
  3. `sudo natlab preset v6only`
  4. Leave the lab Wi-Fi and repeat on mobile data.
- **Passes when:** the app comes online on every network, and every message arrives promptly with none shown as failed.

### #773 Received messages report their DTLS version and key exchange group in the app

- **Merged in:** the PR for #773, first released in 0.4.7 if it merges before that release.
- **Needs:** a Debug build of the app (bingle_ux_rn) on that release, on an iPhone and on an Android device, each with an account; React Native DevTools; a second account in `bingle_cli chat`, run once as is and once with `--dtls13-originate`, for the DTLS 1.3 run, the app started with `dtls13_accept: true` in its config so it answers DTLS 1.3.
- **Steps:** on each device, with each run of the second account:
  1. Send a message from `bingle_cli chat` to the phone's account.
  2. In DevTools, read the `onMessage` event's `message`, and the message `getMessages` returns for it.
- **Passes when:** both carry `protocol_version` and `key_exchange_group` beside `cipher_suite`: `DTLSv1.3` and `X25519MLKEM768` when the session negotiated DTLS 1.3, and `DTLSv1.2` with a classical group otherwise.

### #735 Android native libraries load with 16 KB memory pages

- **Merged in:** #769, first released in 0.4.7.
- **Needs:** the 0.4.7 release run (`deploy.yml`), whose Android build runs on macOS, which CI doesn't cover; bingle_ux_device on `react-native-bingle-jsi` 0.4.7, built for release; the Android SDK build tools.
- **Steps:**
  1. Check the release run's Android native build step logged "16 KB alignment check passed: 3 native libraries." and "Native library leak scan passed".
  2. In bingle_ux_device, build the release APK: `cd android && ./gradlew assembleRelease`
  3. Check its alignment: `"$ANDROID_HOME/build-tools/36.0.0/zipalign" -c -P 16 -v 4 app/build/outputs/apk/release/app-release.apk`
- **Passes when:** the release run's alignment check passes, and `zipalign` ends with "Verification successful", reporting `libbingle_jsi.so` and `libjnidispatch.so` as aligned for every ABI.
