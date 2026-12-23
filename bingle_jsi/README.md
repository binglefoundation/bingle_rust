# bingle_jsi <img src="https://raw.githubusercontent.com/binglefoundation/bingle_rust/staging/docs/assets/bingle_logo.png" alt="Bingle logo" height="36" align="right" />

Bingle is a decentralized, peer-to-peer messaging protocol that lets users communicate securely and privately
— so your conversations stay yours, with nobody able to read or shut them down.

Bingle runs with no centralized server and uses end-to-end encryption, so there is no central infrastructure for third parties to compromise.
Key management uses the Algorand blockchain to prevent impersonation, while messaging runs over the established
DTLS (Datagram Transport Layer Security) protocol.
A low-cost funding mechanism incentivizes the provision of relay nodes, keeping the network robust and resilient.

## Role in Bingle

`bingle_jsi` is the React Native JSI bridge for Bingle. It generates iOS (Swift) and Android
(Kotlin) bindings from the Rust API via [uniffi](https://mozilla.github.io/uniffi-rs/) so mobile
apps can call the Bingle engine in
[`bingle_core`](https://github.com/binglefoundation/bingle_rust) directly.

It is part of [`bingle_rust`](https://github.com/binglefoundation/bingle_rust), the Rust reference implementation of
the Bingle protocol.

> **Android is under development.** The iOS bridge is the primary supported target. The Android
> bridge now builds and links, and the example app runs the Detox e2e harness on an emulator (issue
> #130); messaging/failure-cause coverage and a CI lane are in progress (issues #131, #132). Treat
> Android as not yet production-ready.

## Installing

`bingle_jsi` is a React Native bridge crate and is not published to crates.io — it is consumed from
a clone of the repository, cross-compiled into native libraries by the platform build scripts, and
added to a React Native app as a local package. This requires the Rust stable toolchain (2024
edition, Rust 1.85 or newer) via [rustup](https://rustup.rs):

```bash
git clone https://github.com/binglefoundation/bingle_rust.git
```

See [Using in a React Native Application](#using-in-a-react-native-application) below for the full
setup. The rest of this document is the detailed module reference.

---

### Bingle JSI — React Native Module

React Native native module for Bingle peer-to-peer messaging, built with
Rust and [uniffi](https://mozilla.github.io/uniffi-rs/) proc macros.

The Rust crate (`bingle_jsi`) exposes the full Bingle API over uniffi.
Platform-specific build scripts cross-compile the crate and generate
native bindings (Swift for iOS, Kotlin for Android). A TypeScript layer
provides type definitions for the React Native side.

---

### Directory Layout

```
bingle_jsi/
├── src/                          # Rust source (uniffi crate)
│   ├── lib.rs
│   └── api/
│       ├── mod.rs
│       ├── types.rs              # uniffi Records & Enums
│       ├── error.rs              # BingleJsiError
│       ├── callback.rs           # MessageCallback trait
│       ├── bingle_jsi_api.rs     # BingleJsiApi trait (20 methods)
│       └── bingle_jsi_api_impl.rs# Concrete implementation + create_bingle_api()
├── scripts/
│   ├── build_ios.sh              # iOS cross-compile + XCFramework
│   ├── build_android.sh          # Android cross-compile + jniLibs
│   ├── run_ios_bridge_tests.sh   # run Layer 2 Swift XCTests headlessly
│   ├── add_swift_test_target.rb  # one-time: add BingleJsiBridgeTests Xcode target
│   ├── add_keychain_test_target.rb # one-time: add the hosted BingleJsiKeychainTests target
│   └── fix_test_target_settings.rb # one-time: configure test target build settings
├── ios/
│   ├── generated/                # (created by build_ios.sh) Swift + C headers
│   ├── BingleJsi.xcframework/    # (created by build_ios.sh)
│   ├── BingleJsiBridge.swift     # React Native ↔ uniffi bridge
│   └── BingleJsiBridge.m         # Objective-C bridge method declarations
├── example/
│   └── ios/
│       ├── BingleJsiBridgeTests/ # Swift XCTest target (Layer 2 tests)
│       │   ├── MockBingleJsiApi.swift     # mock BingleJsiApiProtocol
│       │   └── BingleJsiBridgeTests.swift # bridge test cases
│       └── BingleJsiKeychainTests/ # hosted XCTest target: the real Keychain key store
├── android/
│   ├── build.gradle              # Android library configuration
│   ├── consumer-rules.pro        # R8 rules applied to an app that minifies
│   ├── generated/                # (created by build_android.sh) Kotlin bindings
│   ├── libs/                     # (created by build_android.sh) rustls-platform-verifier classes
│   └── src/main/jniLibs/        # (created by build_android.sh) .so files
├── ts/
│   ├── NativeBingleJsi.ts        # TypeScript type definitions
│   └── index.ts                  # Module entry point (re-exports)
├── cpp/                          # (reserved for C++ JSI bridge if needed)
├── tests/                        # Rust tests
├── Cargo.toml                    # Rust crate configuration
├── package.json                  # NPM package configuration
├── bingle_jsi.podspec            # CocoaPods spec for iOS
└── README.md                     # This file
```

---

### Prerequisites

#### Common

- **Rust** (via [rustup](https://rustup.rs/)) — stable toolchain
- **uniffi-bindgen** — provided as a binary target in the `bingle_jsi` crate
  (`src/bin/uniffi-bindgen.rs`). No separate install is needed; the build
  scripts invoke it automatically via `cargo run -p bingle_jsi --bin uniffi-bindgen`.

#### iOS

- **macOS** with **Xcode** (command-line tools installed)
- **swiftformat** (installed via Homebrew) — used by `uniffi-bindgen` to auto-format
  generated Swift bindings. Install with: `brew install swiftformat`
- Rust iOS targets (installed automatically by the build script):
  - `aarch64-apple-ios` (device)
  - `aarch64-apple-ios-sim` (Apple Silicon simulator)
  - `x86_64-apple-ios` (Intel simulator, optional)

#### Android

- **ktlint** (installed via Homebrew) — used by `uniffi-bindgen` to auto-format
  generated Kotlin bindings. Install with: `brew install ktlint`
- **Android NDK** — set `ANDROID_NDK_HOME` or install via Android Studio
  SDK Manager (the script auto-detects from `ANDROID_HOME` or
  `~/Library/Android/sdk/ndk/`)
- Rust Android targets (installed automatically by the build script):
  - `aarch64-linux-android` (arm64-v8a)
  - `armv7-linux-androideabi` (armeabi-v7a)
  - `x86_64-linux-android` (x86_64)

---

### Building

#### iOS

From the project root:

```bash
bash bingle_jsi/scripts/build_ios.sh
```

This will:
1. Cross-compile the `bingle_jsi` crate for iOS device and simulator targets
2. Generate Swift bindings and a C header via `uniffi-bindgen`
3. Create a universal simulator library (lipo) if x86_64 target is available
4. Package everything into `bingle_jsi/ios/BingleJsi.xcframework`

**Output:**
- `bingle_jsi/ios/BingleJsi.xcframework` — static library XCFramework
- `bingle_jsi/ios/generated/` — Swift bindings (`.swift`) and C header (`.h`)

#### Android

> **Under development and unsupported.** The Android build is not currently supported and may be
> incomplete or broken. The steps below are for development only.

From the project root:

```bash
bash bingle_jsi/scripts/build_android.sh
```

This will:
1. Cross-compile the `bingle_jsi` crate for arm64-v8a, armeabi-v7a, and x86_64
2. Copy the shared libraries (`.so`) into `android/src/main/jniLibs/`
3. Generate Kotlin bindings via `uniffi-bindgen`
4. Copy the Android classes of `rustls-platform-verifier` (from the `rustls-platform-verifier-android` crate in `Cargo.lock`) into `android/libs/`
5. Check that no build path leaked into the libraries, and that they are aligned for devices with 16 KB memory pages (`scripts/check_elf_alignment.sh`)

**Output:**
- `bingle_jsi/android/src/main/jniLibs/{arm64-v8a,armeabi-v7a,x86_64}/libbingle_jsi.so`
- `bingle_jsi/android/generated/` — Kotlin bindings
- `bingle_jsi/android/libs/rustls-platform-verifier.jar` — the Kotlin classes the certificate verifier calls through the Java Native Interface (JNI). Without them every HTTPS request fails, so `init` rejects with an error naming the missing class.

#### Both Platforms

```bash
cd bingle_jsi
npm run build
```

Or individually:
```bash
npm run build:ios
npm run build:android
```

---

### Using in a React Native Application

#### Step 1: Add the Module

Add `react-native-bingle-jsi` as a dependency. For a local development
setup, use a file reference in your React Native app's `package.json`:

```json
{
  "dependencies": {
    "react-native-bingle-jsi": "file:../path/to/bingle_jsi"
  }
}
```

Then run:
```bash
npm install
```

#### Step 2: Build Native Libraries

Before the first build (and after any Rust code changes), run the
platform build scripts:

```bash
# From the bingle_jsi directory (or project root)
bash bingle_jsi/scripts/build_ios.sh      # for iOS
bash bingle_jsi/scripts/build_android.sh   # for Android
```

#### Step 3: iOS — Pod Install

```bash
cd ios
pod install
cd ..
```

The `bingle_jsi.podspec` links the XCFramework and Swift bindings
automatically.

#### Step 4: Android — Register the Package

The `android/build.gradle` in the module configures jniLibs, Kotlin
bindings and the certificate verifier's classes, and gives a minified
release build the R8 rules it needs (`consumer-rules.pro`), so the app
needs no Gradle changes of its own. You must register `BingleJsiPackage` in your app's
`MainApplication.java` (or `.kt`):

```kotlin
import com.bingle.jsi.BingleJsiPackage

// In getPackages():
packages.add(BingleJsiPackage())
```

Then sync your Gradle project in Android Studio or run:

```bash
cd android
./gradlew sync
cd ..
```

#### Step 5: Use in TypeScript

All native methods are **async** (Promise-based) because they cross the
React Native bridge.

```typescript
import {
  BingleJsi,
  initBingleJsi,
  BingleJsiConfig,
  BingleMessage,
  ContactSource,
} from 'react-native-bingle-jsi';

// Initialize — must be called before any other method
const config: BingleJsiConfig = {
  handle: 'alice',
  passphrase: null,
  relay: false,
  static_ip: null,
  stun_servers: null,
  stun_servers_file: null,
  node_file: '/path/to/node.json',
  log_level: 'info',
  app_id: 12345,
  asset_id: 67890,
  handle_cache_expiry_secs: 300,
  debug: false,
  local: '/path/to/local_state.json',
  key_storage: null, // the recovery phrase: "keychain" on iOS by default, "file" elsewhere (#385)
  encrypt_state: null, // seal the state file at rest; needs key_storage "keychain"; default false (#459)
};

await initBingleJsi(config);

// Get version info
const version = await BingleJsi.version();
console.log(`Bingle v${version.version}`);

// Send a message
const msg: BingleMessage = {
  app: null,
  type: null,
  tag: null,
  response_tag: null,
  text: 'Hello from React Native!',
  data: null,
};
await BingleJsi.sendMessageToHandle('bob', msg);

// Local API (when `local` is set in config)
const keypair = await BingleJsi.generateKeypair();
console.log(`Generated keypair: ${keypair.id}`);
await BingleJsi.addContact('bob', 'BOB_ALGO_ADDRESS', ContactSource.Manual);
const contacts = await BingleJsi.getContacts();
```

---

### Native Module Architecture

The module uses a two-layer architecture:

1. **Rust → uniffi bindings**: The `bingle_jsi` Rust crate is compiled to
   a static library (iOS) or shared library (Android). `uniffi-bindgen`
   generates Swift and Kotlin bindings that call the Rust FFI layer.

2. **uniffi bindings → React Native bridge**: Platform-specific bridge
   classes wrap the uniffi-generated API and register it as a React Native
   native module named `"BingleJsi"`:
   - **iOS**: `ios/BingleJsiBridge.swift` + `ios/BingleJsiBridge.m`
     (extends `RCTEventEmitter`, registered via `RCT_EXTERN_MODULE`)
   - **Android**: `android/src/main/java/com/bingle/jsi/BingleJsiModule.kt`
     + `BingleJsiPackage.kt` (extends `ReactContextBaseJavaModule`,
     registered via `ReactPackage`)

3. **TypeScript**: `ts/index.ts` acquires the native module via
   `NativeModules.BingleJsi` and exports `initBingleJsi()` plus the
   typed `BingleJsi` proxy object.

All bridge methods are **Promise-based** — they dispatch work to a
background thread and resolve/reject via the React Native bridge.

---

### Running Rust Tests

The Rust crate has its own test suite:

```bash
# Run bingle_jsi tests only
cargo test -p bingle_jsi

# Run all workspace tests
cargo test
```

---

### iOS Bridge Tests (Layer 2 — Swift XCTest)

The Swift bridge (`BingleJsiBridge.swift`) is tested independently of the
real Bingle engine using a mock implementation of `BingleJsiApiProtocol`.
This lets the full call path through the bridge be exercised — including
Promise resolution, error propagation, and the "not initialized" rejection
path — without a passphrase, a live network, or a running Bingle node.

#### How it works

`BingleJsiBridge.swift` holds its API instance as `(any BingleJsiApiProtocol)?`
rather than the concrete `BingleJsiApi` type. A package-internal
`injectApi(_ api:)` method allows a test-supplied mock to be injected
before any test case runs.

The test target (`BingleJsiBridgeTests`) lives in:

```
bingle_jsi/example/ios/BingleJsiBridgeTests/
├── MockBingleJsiApi.swift      # mock implementing all protocol methods
└── BingleJsiBridgeTests.swift  # XCTest cases
```

A second target, `BingleJsiKeychainTests`, runs the Keychain key store (bingle_rust #385) through
the real Rust library: device-only creation, the sync choice, the backup check, reinstall restore,
removal and migration. The simulator Keychain refuses a hostless test bundle
(`errSecMissingEntitlement`, -34018), so this target is hosted in the example app, and its scheme
builds the app too:

```
bingle_jsi/example/ios/BingleJsiKeychainTests/
└── KeychainKeyStorageTests.swift
```

The mock records every call, exposes configurable return values, and can
be made to throw on demand — enabling both happy-path and error-path
coverage.

A `SpyBingleJsiBridge` subclass overrides `sendEvent(withName:body:)` to
capture React Native events in memory, allowing tests to assert the exact
event name and payload delivered to the JS layer.

Tests covered:

| Test | What it exercises |
|------|-------------------|
| `testHandleLookup_resolvesWithExpectedUserId` | successful handle → user-id lookup |
| `testHandleLookup_rejectsOnApiError` | bridge rejects when mock throws |
| `testHandleLookup_notInitialized_rejectsWithCorrectCode` | rejection before `initialize` |
| `testSendMessageToId_resolvesAndRecordsCall` | message forwarded to mock, bool result resolved |
| `testSendMessageToId_mapsAllMessageFields` | all message fields (including `cipher_suite`) mapped correctly |
| `testSendMessageToId_rejectsOnApiError` | bridge rejects when mock throws |
| `testSendMessageToId_notInitialized_rejectsWithCorrectCode` | rejection before `initialize` |
| `testSendMessageToHandle_resolvesAndRecordsCall` | handle-based send forwarded to mock |
| `testVersion_resolvesWithVersionInfo` | `VersionInfo` fields returned via Promise |
| `testIsStarted_resolvesWithTrueWhenStarted` | `true` resolved when mock returns started |
| `testIsStarted_resolvesWithFalseWhenNotStarted` | `false` resolved when mock returns not started |
| `testStart_callsApiStart` | `start()` forwarded and resolved |
| `testSetMessageCallback_registersCallback` | callback registered on mock |
| `testSetMessageCallback_deliversMessageToEventEmitter` | inbound message fires `onMessage` event with correct payload |
| `testKeypairStatus_resolvesWithExpectedFields` | `KeypairStatusResponse` fields resolved |
| `testGetNatType_resolvesWithNatTypeString` | `NatTypeResponse` nat type string resolved |
| `testGenerateKeypair_resolvesWithKeypairFields` | `Keypair` id and passphrase resolved |
| `testIsBlocked_resolvesWithFalseByDefault` | `false` resolved for unblocked contact |
| `testIsBlocked_resolvesWithTrueForBlockedContact` | `true` resolved for blocked contact |
| `testGetMessages_includesCipherSuite` | `cipher_suite` present (or nil) for each returned message |
| `testGetMessages_includesStoreAndForwardFields` | `sent_time`, `delivered_time`, `signature` and `delivery_route` reach JS; keys present and null on a live message |
| `testForegroundingAndBackgrounding_reachTheApi` | the lifecycle methods are bridged and call the API |
| `testNetworkChange_reachesTheApi` | `networkChange` is bridged and calls the API |

(Not an exhaustive list; see the test file.)

#### Prerequisites

These tests run on a local Mac only; iOS tests do not run in CI.

- macOS with Xcode installed and an iPhone simulator available (`xcrun simctl list devices available`)
- CocoaPods (`brew install cocoapods`)
- The XCFramework and Swift bindings built for the current Rust code. Rebuild after any change to
  the `bingle_jsi` FFI types, or the tests compile against stale bindings:
  ```bash
  BINGLE_IOS_SIM_ONLY=1 bash bingle_jsi/scripts/build_ios.sh
  ```
- The example workspace pod-installed (the test targets are in the Podfile). Run this after
  `build_ios.sh`: the pod's source globs pick up `ios/generated` only if it exists at install time.
  ```bash
  cd bingle_jsi/example/ios && pod install
  ```

#### Running the tests

Use the provided script from the project root:

```bash
./bingle_jsi/scripts/run_ios_bridge_tests.sh
```

The script will:
1. Pick a simulator: `BINGLE_IOS_TEST_DEVICE` (a UDID) if set, else an already booted iPhone,
   else the first available iPhone; and boot it if needed
2. Run `xcodebuild test` against the shared `BingleJsiBridgeTests` and `BingleJsiKeychainTests`
   schemes (set `BINGLE_IOS_TEST_SCHEMES` to run a subset, for example
   `BINGLE_IOS_TEST_SCHEMES=BingleJsiBridgeTests` to skip building the example app)
3. Write the full `xcodebuild` log to `tmp/ios_bridge_tests.log`
4. Print a pass/fail summary and exit with code 0 (pass) or 1 (fail)

To run directly with `xcodebuild` (from `bingle_jsi/example/ios`):

```bash
xcodebuild test -workspace BingleJsiExample.xcworkspace -scheme BingleJsiBridgeTests -destination 'platform=iOS Simulator,id=<simulator UDID>' -sdk iphonesimulator -quiet
```

The simulator runs headlessly; no display or UI interaction is required.

#### Project setup scripts

The test targets, their shared schemes (`xcshareddata/xcschemes/BingleJsiBridgeTests.xcscheme` and
`BingleJsiKeychainTests.xcscheme`) and their Podfile entries are committed, so a fresh checkout needs
only `pod install`. The targets were originally added with these Ruby scripts, which only need
re-running if the project file is regenerated:

| Script | Purpose |
|--------|---------|
| `bingle_jsi/scripts/add_swift_test_target.rb` | Adds the `BingleJsiBridgeTests` target and registers source files |
| `bingle_jsi/scripts/fix_test_target_settings.rb` | Configures `PRODUCT_NAME`, deployment target, and standalone bundle settings (`TEST_HOST = ''`) |
| `bingle_jsi/scripts/add_keychain_test_target.rb` | Adds the hosted `BingleJsiKeychainTests` target, its source files and its shared scheme |

Both scripts use the `xcodeproj` gem bundled with CocoaPods and are
invoked with:

```bash
GEM_HOME=/opt/homebrew/Cellar/cocoapods/1.16.2_1/libexec ruby bingle_jsi/scripts/<script>.rb
```

---

### End-to-end tests (Detox — Layer 3)

Layer 3 drives the **real TypeScript → native → Rust path** in an iOS simulator
via [Detox](https://wix.github.io/Detox/), through the example app's
command-dispatcher harness (issue #109/#116). Unlike the Layer 2 Swift tests
(Swift bridge → Rust), these exercise the shipped `ts/` interface exactly as a
React Native app calls it.

One-time prerequisite (a newer Homebrew needs the third-party tap trusted):

```bash
brew tap wix/brew && brew trust wix/brew && brew install applesimutils
```

Then run the whole suite from a clean checkout with a single command:

```bash
bash bingle_jsi/example/scripts/run_e2e_ios.sh
```

That builds the simulator xcframework, installs JS + pods, builds the app with
Detox, opens Metro in its own Terminal window (like `react-native run-ios`, left
running), and runs the e2e. To iterate on the tests without rebuilding (app
already built, faster):

```bash
bash bingle_jsi/example/scripts/run_e2e_ios.sh --test-only
```

The smoke suite (`bingle_jsi/example/e2e/smoke.test.ts`) launches the app, calls
`version()` before init, then inits (enabling the `bingle_local` API via a
state-file path) and round-trips a generated keypair. Add coverage by dropping a
new `e2e/*.test.ts` that uses the `call({ method, args })` helper in
`e2e/harness.ts` — no per-method UI. Notes and gotchas are documented in
`bingle_jsi/example/README.md` and inline in those files.

#### Network e2e — send + echo (issue #111)

`e2e/messaging.test.ts` drives the full send/receive path against a real network:
it sends a message to a live echo peer and asserts both delivery and the echoed
reply. It **skips cleanly** unless a backend and a funded, already-registered
sender are provided via the environment (so the default run stays offline):

| Env var | Meaning |
| --- | --- |
| `BINGLE_E2E_BACKEND` | `testnet` (default) or `localnet` (self-provisioning, #123) |
| `BINGLE_E2E_PASSPHRASE` | mnemonic of a funded, registered sender account (testnet) |
| `BINGLE_E2E_HANDLE` | that account's registered handle (testnet) |
| `BINGLE_E2E_ECHO_TO` | echo peer handle; defaults to `echo-testnet-1` on testnet |
| `BINGLE_E2E_OFFLINE_HANDLE` | optional; a handle registered but offline, for the `RecipientNotAdvertised` failure-cause case (#112) |

`run_e2e_ios.sh` stages the node-file (`nodely_staging_testnet_node.json` for
testnet) and `stunservers.txt` to `/tmp` and passes the env through. On testnet
`BINGLE_E2E_ECHO_TO` defaults to the always-live `echo-testnet-1`, so you only
supply the funded sender:

```bash
BINGLE_E2E_PASSPHRASE="word word … word" \
BINGLE_E2E_HANDLE=my-testnet-handle \
  bash bingle_jsi/example/scripts/run_e2e_ios.sh --test-only
```

`e2e/messaging.test.ts` (#111) covers send + echo; `e2e/failure_causes.test.ts`
(#112, validates #99) covers typed failure causes — an unregistered handle →
`HandleNotFound` (permanent), and, when `BINGLE_E2E_OFFLINE_HANDLE` is set, a
registered-but-offline recipient → `RecipientNotAdvertised` (retryable) — read
via `getMessages().failure_kind` and the `failureKindIsRetryable` helper.

##### localnet backend (issue #123)

For CI and offline runs, `BINGLE_E2E_BACKEND=localnet` needs no credentials: the
script ensures `algokit localnet` is running, builds and launches the Rust
provisioner (`bingle_test`'s `localnet_e2e_provisioner`), and waits for it to
come up. The provisioner deploys the Bingle app + asset, stands up two root
relays and STUN servers, registers and starts an in-process echo peer
(`echo-localnet-1`, the counterpart of testnet's `echo-testnet-1`), and registers
a funded sender plus a registered-but-offline fixture. It writes the node-file,
STUN list and a `BINGLE_E2E_*` env file (`/tmp/bingle_e2e_localnet.env`, its
readiness signal) that the script sources, so all credentials are derived
automatically. The provisioner is killed on exit. Requires `algokit` +
`algokit localnet` and the `goal` CLI on `PATH`.

On localnet the provisioner registers the offline fixture and exports
`BINGLE_E2E_OFFLINE_HANDLE` automatically, so the failure suite's
`RecipientNotAdvertised` case runs too.

```bash
BINGLE_E2E_BACKEND=localnet \
  bash bingle_jsi/example/scripts/run_e2e_ios.sh
```

---

### API Reference

The full API is defined in `src/api/bingle_jsi_api.rs`. Key methods:

| Method | Description |
|--------|-------------|
| `createBingleApi(config)` | Initialize the API with a `BingleJsiConfig` |
| `handleLookup(handle)` | Look up a user ID by handle |
| `sendMessageToId(userId, message)` | Send a message to a user ID |
| `sendMessageToHandle(handle, message)` | Send a message to a handle |
| `sendMessageToNetwork(nsk, userId, message)` | Send via network endpoint |
| `sendMessageTo*WithResponse(...)` | Send and wait for response |
| `queued()` | Get all queued received messages |
| `version()` | Get version info |
| `getVersions()` | Get the version of every library module, keyed by module name (needs init) |
| `getNatType()` | Get detected NAT type |
| `generateKeypair()` | Generate a new Algorand keypair and make it current. With the Keychain store, a different key synced through iCloud Keychain isn't replaced, since that removes it from every device on the Apple Account: it rejects with `SyncedKeyWouldBeReplaced(storedAddress: …)` and changes nothing (#452) |
| `generateKeypairReplacing(replaceSyncedKey)` | `generateKeypair`, replacing a different synced key when `replaceSyncedKey` is true, once the user agrees (#452) |
| `importKeypairReplacing(passphrase, replaceSyncedKey)` | `importKeypair`, replacing a different synced key when `replaceSyncedKey` is true (#452) |
| `registerKeypair(handle)` | Register keypair on-chain |
| `signRegistrationGroup(transactions, signIndexes, handle)` | Check and sign the client's transactions in the registration service's registration group |
| `beginRecoveryKeypair()` | Start or resume a handle clash recovery: the pending new keypair, saved beside the current one |
| `signRecoveryGroup(transactions, signIndexes, handle)` | Check and sign a handle clash recovery group with the current and pending keypairs |
| `completeRecoveryKeypair()` | Make the pending recovery keypair current once the recovery is registered |
| `keyStorageStatus()` | Where the recovery phrase is kept (`keychain` on iOS, `file` elsewhere), the sync choice (`sync_choice_pending`, `device_only`), `phrase_backed_up`, and reinstall detection (`reinstall_detected`, `stored_address`) (#385) |
| `setDeviceOnly(enabled)` | Keep the phrase on this device only (`true`) or sync it through iCloud Keychain (`false`), recording the user's choice. A new key is device-only until this is called; turning a synced key device-only needs `markPhraseBackedUp` first. Keychain store only |
| `markPhraseBackedUp()` | Record that the user confirmed the phrase is backed up. Keychain store only |
| `restoreStoredKey()` | After a reinstall, make the key the Keychain still holds current, without entering the phrase. Keychain store only |
| `removeKeyFromDevice()` | Delete this device's stored keys and the state file; a synced key goes from every device on the Apple Account. Re-initialise afterwards. Keychain store only |
| `deleteAccount()` | Delete the account (#100): opt it out of the Bingle DApp on chain (its handle is free at once), delete its stored keys, contacts and messages, stop the engine and delete the state file. The Algorand account, its ALGO and its Bingle$ stay. A synced key goes from every device on the Apple Account. On failure the message names `NoBlockchain` (node unreachable) or `Retryable` (opt-out failed), when nothing on the device has changed, or `InternalError` (keys or state file not deleted after the opt-out); all are safe to retry. Re-initialise afterwards. Either key store |
| `stateFileStatus()` | What the last state file load found (#459): `not_loaded`, `plain`, `sealed`, `locked` (the device was locked: load again after the unlock) or `recovery_phrase_required` (a restored file: ask for the phrase). Check it at start-up before treating an empty state as a new user; a `locked` or `recovery_phrase_required` file isn't saved over until it opens |
| `forgetStateKey()` | Save, then wipe the sealed state file's key from memory (#459). Call on `protectedDataWillBecomeUnavailable`; saves then fail with `StateLocked` until the unlock, and the next save writes everything |
| `openStateWithRecoveryPhrase(phrase)` | Open a sealed state file restored from a backup with the recovery phrase (#459). A wrong phrase changes nothing (`RecoveryPhraseRequired`); on success the file opens on this device from now on, and resolves with the now-current keypair |
| `appRecord(name)` | One of the app's own records in the state file (#471): its JSON, or `null`. Kept with the state, sealed when it is sealed, never read by the engine, deleted with the account. A name is 1 to 64 characters from `a-z`, `0-9`, `_`, `.`, `-` |
| `setAppRecord(name, json)` | Store an app record, replacing any with that name, and save before resolving (#471). At most 256 KiB, not parsed. An invalid name or size rejects with `InvalidRequest` |
| `removeAppRecord(name)` | Remove an app record and save (#471) |
| `exportKeypair()` | The current keypair with its recovery phrase (#466), for Export Key and the backup step. Read from memory, so it works with either key store and a sealed state file; with the Keychain store the state file doesn't hold the phrase. Rejects with `InvalidRequest` when there is no keypair |
| `addContact(handle, id, source)` | Add a contact |
| `blockContact(id)` | Block a contact; its live and Mailbox messages are dropped on receipt |
| `unblockContact(id)` | Unblock a contact |
| `removeContact(id)` | Remove a contact |
| `isBlocked(id)` | Check if contact is blocked |
| `getContacts()` | List unblocked contacts |
| `getBlockedContacts()` | List blocked contacts |
| `addMessage(sender, recipients, ts, text)` | Store a message locally |
| `getMessages()` | List stored messages, ordered by send time (`sent_time`, else `delivered_time`, else `timestamp`). Each has a `delivery_route`: `"Direct"` (sent or received over a live session), `"StoreAndForward"` (posted to, or read from, a Sidewinder Mailbox), or `null` while a send is pending or after it failed |
| `keypairStatus()` | Check keypair funding status |
| `save(path)` / `load(path)` | Persist/restore local state |
| `setMessageCallback(callback)` | Register incoming message callback |
| `networkChange()` | Tell the engine the device's network changed, from the app's connectivity listener (for example React Native's NetInfo) (#526). The engine rediscovers the Network Address Translation from IPv6 to IPv4 (NAT64) prefix and re-resolves the Session Traversal Utilities for NAT (STUN) servers in the background, so it resolves at once. One switch fires several events, so the first call acts at once and further calls within about 2 seconds act once more at the end of that window, picking up the network the device settled on; with no engine running it does nothing |

### Errors

A failed call rejects its promise with:

- **`code`:** `"BINGLE_ERROR"`, or `"BINGLE_INIT_ERROR"` from `initBingleJsi` and `"BINGLE_NOT_INITIALIZED"` before it.
- **`message`:** the engine error's variant and fields, for logs, in the same form on iOS and Android (bingle_rust #464). For example `NoBlockchain(reason: "node timed out")` or `SyncedKeyWouldBeReplaced(storedAddress: "…")`.
- **`userInfo`:** `{ kind, ...fields }` (bingle_rust #470). `kind` is the `BingleJsiError` variant name, and the fields are that variant's, under camelCase names. An error that didn't come from the engine has `kind: "Unknown"`. On Android, Kotlin names a variant differently (`InternalException`), but `kind` and the message use the Rust and Swift name (`InternalError`), so one check works on both platforms.

Read it with `bingleErrorInfo` instead of matching the message text:

```ts
import { BingleJsi, bingleErrorInfo } from "react-native-bingle-jsi";

try {
  await BingleJsi.generateKeypair();
} catch (e) {
  const info = bingleErrorInfo(e);
  if (info?.kind === "SyncedKeyWouldBeReplaced") {
    askBeforeReplacing(info.storedAddress);
  }
}
```

`bingleErrorInfo(error)` returns a `BingleJsiErrorInfo`, or `null` when the error has no structured info: it isn't a bridge rejection, it came from an older native module, or its kind is one this version doesn't know. `BingleJsiErrorKind` is the union of the kinds:

| `kind` | Fields | Meaning |
|--------|--------|---------|
| `NotFound` | `reason` | The thing asked for doesn't exist |
| `InvalidRequest` | `reason` | A bad argument, or a call not allowed in this state |
| `NotImplemented` | `reason` | Not available in this build |
| `InternalError` | `reason` | Anything else the engine reports |
| `NoBlockchain` | `reason` | The Algorand node couldn't be reached |
| `Retryable` | `reason` | A transient failure; try again |
| `HandleTaken` | `reason` | The handle belongs to another account |
| `KeyStorageUnavailable` | `reason` | A Keychain-only call on the file key store (#385) |
| `StateLocked` | `reason` | The sealed state file can't be used while the device is locked (#459) |
| `RecoveryPhraseRequired` | `reason` | The state file needs the account's recovery phrase (#459) |
| `SyncedKeyWouldBeReplaced` | `storedAddress` | The call would replace a different key synced through iCloud Keychain (#452) |
| `SendFailed` | `failureKind`, `reason` | A send failed. `failureKind` is a `FailureKind`, the same cause a stored message's `failure_kind` carries (#554) |
| `Unknown` | none | Not an engine error |

`FailureKind` includes `SendBackoff`: a recent send to that peer failed, so this one was refused on the device without sending, and it is tried again once the engine's 30-second send backoff ends (#554). Like `PeerUnreachable`, it's retryable.

A new `BingleJsiError` variant has to be added to both bridges (`bingleErrorInfo` in `ios/BingleJsiBridge.swift`, `BingleJsiErrors.info` in `android/.../BingleJsiErrors.kt`) and to `BingleJsiErrorInfo` in `ts/index.ts`. `tests/api/bridge_coverage_tests.rs` fails until it is, and checks the `FailureKind` mappings the same way.
