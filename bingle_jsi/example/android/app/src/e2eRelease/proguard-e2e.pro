# The minified e2e build only (-PbingleE2eRelease, #687). The Detox test APK runs in the app's
# process and links against the app's copies of the Kotlin standard library and AndroidX, so R8
# must not strip or rename them (it would, as the app alone doesn't need all of them). Everything
# else is minified as in a release build: in particular, only the library's consumer rules keep
# rustls-platform-verifier's classes (org.rustls.platformverifier.**), which is what the e2e checks.
-keep class kotlin.** { *; }
-keep class androidx.** { *; }
-dontwarn kotlin.**
-dontwarn androidx.**
