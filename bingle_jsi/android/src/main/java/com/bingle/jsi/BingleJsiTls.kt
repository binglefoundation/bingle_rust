package com.bingle.jsi

import android.content.Context
import android.util.Log

/**
 * Android TLS bootstrap (issue #135).
 *
 * Algorand HTTPS goes through rustls, whose certificate verification uses rustls-platform-verifier;
 * on Android that verifier must be initialized with the app [Context] before the first HTTPS request
 * or it panics. The native module is otherwise loaded via JNA (uniffi), which does not run
 * `JNI_OnLoad`, so we force JNI symbol resolution with `System.loadLibrary` and call an exported
 * native init method. Initialization is idempotent (the Rust side is backed by a `OnceCell`).
 */
object BingleJsiTls {
    @Volatile
    private var initialized = false

    init {
        // JNA (uniffi) already loads libbingle_jsi.so, but System.loadLibrary makes the JVM resolve
        // the exported nativeInitTls JNI symbol below.
        System.loadLibrary("bingle_jsi")
    }

    /** Native impl in src/android_tls.rs; forwards to rustls_platform_verifier::android. */
    external fun nativeInitTls(context: Context): Boolean

    /** The verifier's Kotlin class that Rust calls through JNI to check a certificate. */
    const val VERIFIER_CLASS = "org.rustls.platformverifier.CertificateVerifier"

    /**
     * Initialize the platform TLS verifier once. Safe to call repeatedly.
     *
     * Throws [IllegalStateException] if the verifier's Kotlin classes are missing from the app
     * (#687): every HTTPS request would fail, so `init` reports it instead. They ship in this
     * library's libs/rustls-platform-verifier.jar, and a minified build keeps them through
     * consumer-rules.pro.
     */
    @Synchronized
    fun ensureInitialized(context: Context) {
        if (initialized) return
        try {
            Class.forName(VERIFIER_CLASS, false, context.applicationContext.classLoader)
        } catch (e: ClassNotFoundException) {
            throw IllegalStateException(
                "rustls-platform-verifier's Android classes are missing ($VERIFIER_CLASS), so HTTPS can't work",
                e
            )
        }
        try {
            nativeInitTls(context.applicationContext)
            initialized = true
        } catch (t: Throwable) {
            // Non-fatal here; a later HTTPS call would surface the underlying problem.
            Log.e("BingleJsiTls", "rustls-platform-verifier init failed", t)
        }
    }
}
