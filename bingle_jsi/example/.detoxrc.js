/**
 * Detox configuration for the bingle_jsi example harness (issue #109; Android added in #130).
 *
 * iOS needs no native project changes — Detox is configured entirely here; just run
 * `cd ios && pod install` before the first build. Android needs the Detox instrumentation wired into
 * `android/app` (androidTest deps + a DetoxTest runner + a test-runner override in build.gradle).
 * The app is driven through the command-dispatcher screen in App.tsx (see e2e/*.test.ts), so the
 * same config exercises the whole BingleJsi surface on both platforms.
 */
/** @type {Detox.DetoxConfig} */
module.exports = {
  testRunner: {
    args: {
      $0: 'jest',
      config: 'e2e/jest.config.js',
    },
    jest: {
      setupTimeout: 120000,
    },
  },
  apps: {
    'ios.debug': {
      type: 'ios.app',
      binaryPath:
        'ios/build/Build/Products/Debug-iphonesimulator/BingleJsiExample.app',
      // ARCHS=arm64 restricts the build to the Apple-silicon simulator arch, matching the fast
      // sim-only xcframework (BINGLE_IOS_SIM_ONLY=1 build_ios.sh, which omits the x86_64 slice).
      // For an Intel host or CI, build the full xcframework (default build_ios.sh) and drop ARCHS.
      build:
        'xcodebuild -workspace ios/BingleJsiExample.xcworkspace -scheme BingleJsiExample -configuration Debug -sdk iphonesimulator -derivedDataPath ios/build ARCHS=arm64 ONLY_ACTIVE_ARCH=YES',
    },
    'android.debug': {
      type: 'android.apk',
      binaryPath: 'android/app/build/outputs/apk/debug/app-debug.apk',
      testBinaryPath:
        'android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk',
      // Build both the app and the androidTest (Detox instrumentation) APKs.
      build:
        'cd android && ./gradlew :app:assembleDebug :app:assembleAndroidTest -DtestBuildType=debug && cd ..',
      // 8081 = Metro. 4001/8980 = algod/indexer: the Android emulator's localhost is the emulator,
      // not the host, so adb-reverse the localnet ports the app connects to (localhost:4001/8980).
      // 18443 = the untrusted HTTPS server in tls_https.test.ts (#687).
      reversePorts: [8081, 4001, 8980, 18443],
    },
    // A minified (R8) release build, for tls_https.test.ts (#687): `run_e2e_android.sh --release`.
    // Its JavaScript is bundled into the APK, so it needs no Metro.
    'android.release': {
      type: 'android.apk',
      binaryPath: 'android/app/build/outputs/apk/release/app-release.apk',
      testBinaryPath:
        'android/app/build/outputs/apk/androidTest/release/app-release-androidTest.apk',
      build:
        'cd android && ./gradlew :app:assembleRelease :app:assembleAndroidTest -DtestBuildType=release -PbingleE2eRelease && cd ..',
      reversePorts: [4001, 8980, 18443],
    },
  },
  devices: {
    simulator: {
      type: 'ios.simulator',
      // A simulator reserved for e2e by name, never a development one: suites reset its Keychain
      // (`device.clearKeychain()`, issue #478) and install the harness app. run_e2e_ios.sh creates
      // it if it is missing; BINGLE_E2E_SIMULATOR picks another reserved simulator.
      device: {
        name: process.env.BINGLE_E2E_SIMULATOR || 'Bingle E2E',
      },
    },
    emulator: {
      type: 'android.emulator',
      device: {
        // Adjust to any installed AVD (`emulator -list-avds`). CI (#132) sets BINGLE_E2E_AVD to the
        // AVD the emulator-runner boots, and Detox reuses that already-running emulator.
        avdName:
          process.env.BINGLE_E2E_AVD ||
          'Pixel_3a_API_34_extension_level_7_arm64-v8a',
      },
      // The emulator's default (qemu-proxied) DNS can fail ("res_stats_usable_server: too many
      // resolution errors"), which hangs engine start() when the node endpoint is a hostname
      // (testnet). Pin a working resolver so hostname lookups succeed. (localnet uses adb-reversed
      // localhost IPs and needs no DNS.)
      bootArgs: '-dns-server 8.8.8.8',
    },
  },
  configurations: {
    'ios.sim.debug': {
      device: 'simulator',
      app: 'ios.debug',
    },
    'android.emu.debug': {
      device: 'emulator',
      app: 'android.debug',
    },
    'android.emu.release': {
      device: 'emulator',
      app: 'android.release',
    },
  },
};
