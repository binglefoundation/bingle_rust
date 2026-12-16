# R8 rules for an app that uses react-native-bingle-jsi and minifies its release build (#687).
# R8 can't see calls made from native code, so it would remove or rename these classes.

# rustls-platform-verifier's Android component, called from Rust through JNI to check certificates.
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

# The UniFFI bindings and JNA, which find classes, fields and callbacks by name at run time.
-keep class uniffi.bingle_jsi.** { *; }
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**

# The JNI entry point Rust exports for TLS set-up (Java_com_bingle_jsi_BingleJsiTls_nativeInitTls).
-keep class com.bingle.jsi.BingleJsiTls { *; }
