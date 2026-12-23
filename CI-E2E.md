# CI: bingle_jsi end-to-end (e2e)

The `bingle_jsi` Detox e2e runs in CI on **Android**, on a Linux runner. It is separate from the
pull-request checks (`CI-UNIT-TESTS.md`) because it needs an emulator and is heavier.

| Workflow | Job | What it does |
| --- | --- | --- |
| `.github/workflows/e2e-android.yml` | `android-e2e` | builds the native lib + app, runs the Detox suites on a KVM Android emulator (issue #132) |

## Why Android on Linux (and not iOS)

The iOS simulator forces a macOS runner, and GitHub-hosted macOS runners have **no nested
virtualization** — so no Docker/localnet and no accelerated emulator (see #110). iOS e2e is therefore
run **manually before release** (it is green locally on testnet and localnet).

Linux runners (`ubuntu-latest`) have **KVM** (accelerated Android emulator) and **native Docker**
(`algokit localnet`), so the Android e2e runs hermetically in CI.

## What runs, and when

| Trigger | Event |
| --- | --- |
| Push to `staging` | `push` (post-merge smoke run) |
| Manual | `workflow_dispatch` |
| Release (`deploy.yml`, on a push to `deployed`) | `workflow_call`: the same gate re-run on the release commit (`RELEASING.md`) |

Not on pull requests: emulator runs are heavy, so this is a post-merge check on `staging`. A
`concurrency` group with `cancel-in-progress` means a newer push cancels the older in-flight run
("heap not queue").

## What the job does

1. Installs JDK 17, the Rust toolchain + Android targets, Node, the Android SDK/NDK, and `ktlint`.
2. Starts `algokit localnet` (native Docker) — the smoke suite's default `init` queries the chain at
   `localhost:4001`, which Detox adb-reverses to the runner host.
3. Installs the pinned `sidewinder-node` crate's `sw-node` binary (`SW_NODE_VERSION`, cached by version) and starts the localnet
   provisioner in emulator mode with `BINGLE_E2E_SIDEWINDER=1`. Besides the app, relays, STUN, echo
   peer and fixtures, it starts a one-node Sidewinder Mailbox (`scripts/e2e_sidewinder_localnet.sh`)
   in `on-chain-identity` mode on the deployed app: the node account is enrolled with
   `allow_sw_node`, and the node publishes its client API endpoint (`10.0.2.2:1080`) on-chain. The
   sender, echo and `e2e-offline` accounts are its clients because registering a handle grants
   `allow_sw_client`. The app reaches the node by app id only, over mutual TLS (#246). The
   provisioner writes `BINGLE_E2E_STORE_FORWARD=1` to its env file once the node is reachable
   (issue #284).
4. Builds the Android native library (`build_android.sh`) and the Detox app + `androidTest` APKs.
5. Boots a KVM-accelerated x86_64 emulator (`reactivecircus/android-emulator-runner`; Android 15
   with 16 KB memory pages, issue #735) and runs
   `bingle_jsi/example/scripts/ci_run_android_e2e.sh`: harden the emulator, prepare the screen
   (below), stage the localnet backend, Metro headless + pre-warm, then `detox test --headless`.
6. Uploads Detox artifacts, and the provisioner and Sidewinder node logs, on failure.

### Preparing the emulator screen (issue #414)

Without this preparation about half of runs failed: the first suite (or every suite) failed with
`has-window-focus=false` or `No views in hierarchy found`, then passed on a re-run. With it, 18 of 20
soak runs passed (one runner fault, one mid-suite activity recreation). The cause is not confirmed:
in every soak run the launcher already held focus after boot, and no configuration change followed
the snapshot restore. The diagnostics below run on every run, so the next failure records it
(issue #431). Before the tests, `ci_run_android_e2e.sh`:

1. logs the focused window (`dumpsys window`, `mCurrentFocus`);
2. dismisses the keyguard, closes system dialogs (`CLOSE_SYSTEM_DIALOGS`) and presses Home;
3. waits up to a minute for the launcher to hold focus, and logs it again;
4. records the system's activity, configuration and focus events in `artifacts/device_events.log`
   (the `configuration_changed`, `wm_relaunch_*`, `wm_destroy_activity` and `input_focus` lines),
   and the activity and overlay managers' messages in `device_system.log`. Every run prints the
   configuration changes and the app's activity relaunches (from boot), and a failing run also
   prints the focus changes (`input_focus`).

A failing test also keeps a screenshot and the device log (`--take-screenshots failing
--record-logs failing`). All of these are in the `detox-artifacts` upload.

A 60-minute `timeout-minutes` bounds the run.

## Caching

To cut wall-clock time the job caches build inputs across runs (issue #146). Because e2e-android
runs only on `staging` pushes + manual dispatch, and `staging` is the repo's default branch, these
caches are populated by staging runs and reused by the next one.

- **Rust** (`Swatinem/rust-cache`, step "Cache cargo build") — caches the cargo registry and the
  compiled dependencies of both target directories: `./target` (the localnet provisioner) and
  `/var/tmp/bingle_native_target`, where `build_android.sh` builds the native library outside the
  checkout so build paths don't leak into it. Only `bingle_core`, `bingle_local` and `bingle_jsi`
  then recompile: the native library step drops from ~500 s to ~70 s, plus ~35 s to restore the
  ~1.2 GB entry (issue #151). `rust-cache` joins a target to its workspace even when it is absolute,
  so the step "Locate the native target directory" passes it relative to the checkout. **Busts** on a
  `Cargo.lock`, `Cargo.toml`, `.cargo/config.toml` or Rust toolchain change (all in the key). The
  workspace list is not in the key: after changing it, bump `prefix-key`, or the old entry keeps
  matching exactly and is never re-saved.
  sccache was measured and rejected: the Actions cache backend refused most of its writes, and a
  warm run was slower than a cold one (#151).
- **Gradle** (`gradle/actions/setup-gradle`, step "Cache Gradle") — caches the Gradle User Home
  (`~/.gradle/caches`, wrapper, configuration cache) so the "Build the app + androidTest APKs"
  step doesn't redownload dependencies or re-run configuration. `cache-read-only: false` is set so
  staging runs write the cache. **Busts** automatically on Gradle wrapper / build-file changes
  (the action keys on those); to force a miss, bump the Gradle wrapper version or clear the repo's
  Actions caches (Settings → Actions → Caches, or `gh cache delete`).
- **Android Virtual Device (AVD) + snapshot** (`actions/cache`, step "Cache the AVD + snapshot") —
  caches `~/.android/avd/*` + `~/.android/adb*` so the emulator boots from a warm snapshot instead
  of a cold create. On a cache miss the "Create AVD and generate snapshot" step builds the AVD and
  saves a boot snapshot; the run step loads it with `-no-snapshot-save` (leaving the cached copy
  pristine). Key: `avd-v1-api35-google_apis_ps16k-x86_64`. **Busts** when the api-level / target / arch
  changes (they're in the key); to force a rebuild after an emulator-config change, bump the `v<N>`
  prefix in `e2e-android.yml` or clear the cache.
- **npm** (`actions/setup-node` with `cache: npm`, step "Install Node") — caches the npm download
  cache (`~/.npm`) so "Install JS dependencies" doesn't refetch the dependency tree every run. Keyed
  on `bingle_jsi/example/package.json`, **not** the lockfile: `package-lock.json` is gitignored (so
  absent on a clean checkout — pointing the cache at it fails with "paths were not resolved").
  **Busts** on a `package.json` change. (The same cache is set on the `typecheck-example` job in
  `quality-checks.yml` — see CI-UNIT-TESTS.md.)

The **Android native development kit (NDK)** is deliberately **not** cached: the whole "Install
Android SDK packages" step (platform + build-tools + NDK + cmake) is only ~16s, and the NDK alone is
~2.3 GB — a poor trade against the 10 GB/repo cache budget (issue #150). Revisit only if that step
grows materially.

## Suites

- **smoke** runs in CI (launch, `version()`, keypair round-trip against the in-CI localnet reached
  via adb-reverse).
- **messaging** and **failure_causes** do **not** run in CI. They need a real network, and the CI
  Android emulator has **no outbound internet** (verified: no route to `8.8.8.8`), so the testnet
  path is impossible here. Hermetic network coverage requires the localnet emulator-mode provisioner
  (host services over `10.0.2.2`, no internet) — follow-up **#37**. Run them **locally** instead
  (`run_e2e_android.sh` on an emulator with internet; the Android HTTPS fix is #135):

      BINGLE_E2E_PASSPHRASE="word word … word" BINGLE_E2E_HANDLE=my-handle bash bingle_jsi/example/scripts/run_e2e_android.sh

### Pending-message sender (issue #283)

- **pending_sender** always inits with `send_pending_messages: true`, so it exercises the shared
  `bingle_local` sender: delivery with the echo, a message to `BINGLE_E2E_OFFLINE_HANDLE` staying
  pending with a retryable cause, and the local store staying responsive while that send is in
  flight. The offline cases skip when `BINGLE_E2E_OFFLINE_HANDLE` is unset. `BINGLE_E2E_STORE_FORWARD=1`
  also turns on store-and-forward (the Mailbox is discovered from the app id) and runs the
  offline-window case: a message to the offline peer is
  handed off to its Mailbox, and a second one sent straight after is handed off promptly (#278). On
  localnet, including this CI job, the provisioner sets it once its Sidewinder node is up (#284).
- `BINGLE_E2E_SEND_PENDING_MESSAGES=1` runs **messaging**, **send_variants** and **failure_causes**
  against the shared sender too (`withSenderSelection` in `e2e/harness.ts`). Unset, they use the
  legacy loop, which is the default until the app switches over.

### Network changes (issue #526)

- **network_change** calls `networkChange` through the bridge. With no engine running it resolves
  and does nothing (both platforms). With the engine listening on the localnet echo peer, it checks
  that one call logs the bridge's and the engine's rediscovery lines once, that a burst of three
  calls (the harness's `repeat` command) rediscovers once at once and once at the end of the 2 s
  window, and that the echo still comes back afterwards.
- The engine logs those lines at `info`, and the harness runs it at `warn`. The suite launches the
  app with the launch arguments `logLevel: 'info'` and `logMatch: 'network_change'`. On Android,
  `MainActivity` hands Detox's `launchArgs` to the root component as initial props, and the feed
  keeps only `info` lines containing the match, so the log flood of issue #131 doesn't return.
  Launch arguments don't reach the props on iOS, so the log checks skip there.

### HTTPS through the platform verifier (issue #687)

- **tls_https** is Android only; it skips on iOS, which verifies certificates through the Security
  framework. Algorand HTTPS goes through rustls and `rustls-platform-verifier`, which calls its
  Kotlin classes (`org.rustls.platformverifier.*`) through the Java Native Interface (JNI).
- **In CI (no internet):** the suite starts an HTTPS server on the host with a self-signed
  certificate, on port 18443 (adb-reversed, so the app reaches it at `localhost`). The app's
  `handleLookup` against it must fail, without sending an HTTP request, and the server must see the
  app's TLS client reject the certificate with an alert. Only a verifier that ran and consulted
  Android's trust store does that. If the classes are missing, `init` fails first, naming the class.
- **On the testnet backend (local runs):** it also reads a handle from TestNet over HTTPS.
- **Minified, local only:** `run_e2e_android.sh --release` builds the app as a minified (R8)
  release APK (the `android.emu.release` configuration, debuggable so the suite can use `run-as`)
  and runs this suite against it. That checks the library's consumer rules keep the verifier's
  classes. CI doesn't build it, to keep the lane's run time down.
  - The build allows cleartext to `localhost` only (`src/e2eRelease`), which Detox's WebSocket
    needs, and keeps the release policy for every other host. It also keeps Kotlin and AndroidX,
    which the test APK shares with the app; R8 shrinks everything else.
  - Until #701 is fixed, the TestNet case is expected to fail on this build (`it.failing`), as a
    release build's cleartext policy breaks HTTPS to TestNet. When it starts to pass, Jest reports
    a failure: remove the expectation then.

      bash bingle_jsi/example/scripts/run_e2e_android.sh --release

### Sealed state file (issue #478)

- **sealed_state** is iOS-simulator only, and local only like every iOS suite. It skips on Android,
  which keeps a plain state file. It needs no network, so it runs without the backend variables:

      bash bingle_jsi/example/scripts/run_e2e_ios.sh e2e/sealed_state.test.ts

  It runs the sealed state file (#459) through the real Keychain store, the Swift bridge and the
  engine:
  - the file holds no readable account data;
  - a file without its device secret opens only with the recovery phrase, and a wrong phrase leaves
    it intact. `device.clearKeychain()` stands in for a restore to another device, since iOS never
    restores the `ThisDeviceOnly` device secret elsewhere;
  - a plain file is sealed on first load without losing anything;
  - after a reinstall, the key the Keychain kept brings the account back;
  - removing the key deletes the device secret, so a copy of the file needs the phrase.
- **A reserved simulator:** the iOS suites run on a simulator named "Bingle E2E" (or
  `BINGLE_E2E_SIMULATOR`), never a development one, because this suite resets the simulator's whole
  Keychain. `run_e2e_ios.sh` creates it on first use on the newest iOS 18 runtime: Detox drives an
  iOS 26 simulator about 2.5 times slower (the engine itself is not slower).
- **Still manual, on a device**, because a simulator can't show them:
  - Data Protection while the phone is locked: a save in the period after the lock, then the key
    wiped (`forgetStateKey`), and a prewarmed launch while locked;
  - iCloud Keychain sync between two devices;
  - Apple's backup restore itself;
  - delete account's on-chain opt-out; the suite covers its Keychain clean-up, which
    `removeKeyFromDevice` shares.

## Run it manually

Dispatch on any branch that has the workflow (add the branch to the `push` trigger, or use the
Actions UI / `gh workflow run e2e-android.yml --ref <branch>` once it is on the default branch).

## Reproduce locally

With an Android emulator + JDK 17:

    BINGLE_E2E_PASSPHRASE="word word … word" BINGLE_E2E_HANDLE=my-handle bash bingle_jsi/example/scripts/run_e2e_android.sh

The smoke suite needs only a running `algokit localnet` (Detox adb-reverses `4001`/`8980`); the
network suites need the testnet sender above. iOS uses `run_e2e_ios.sh` (see `bingle_jsi/README.md`).

## Follow-ups

- Hermetic **localnet** for the Android network suites (#37): the emulator reaches the host only over
  `10.0.2.2` and Bingle's transport is UDP (adb-reverse is TCP-only), so it needs an "emulator mode"
  provisioner that advertises `10.0.2.2` and forces relay use.
