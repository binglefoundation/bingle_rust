package com.bingle.jsi

import android.util.Log
import com.facebook.react.bridge.*
import uniffi.bingle_jsi.*

/**
 * React Native native module that bridges the uniffi-generated BingleJsi API to JavaScript.
 *
 * Registered under the name "BingleJsi". All methods are exposed as promise-based async calls.
 */
class BingleJsiModule(reactContext: ReactApplicationContext) :
    ReactContextBaseJavaModule(reactContext) {

    private var apiInstance: BingleJsiApi? = null

    override fun getName(): String = "BingleJsi"

    /**
     * React Native discards this module when it reloads the JavaScript (a Metro reload, or anything
     * else that rebuilds the bridge) and creates a new one, which the app initializes again. Stop
     * this module's engine, or it keeps running on the same account: it acknowledges incoming
     * messages and saves its own state over the new engine's, so those messages are lost (issue #455).
     */
    override fun invalidate() {
        val api = apiInstance
        apiInstance = null
        stopInBackground(api)
        super.invalidate()
    }

    /**
     * Stop an engine off the calling thread: stop signs off the DDB advert, bounded, and joins the
     * engine's threads, which the bridge teardown or a JS call must not wait for.
     */
    private fun stopInBackground(api: BingleJsiApi?) {
        if (api == null) return
        Thread {
            try {
                api.stop()
            } catch (e: Exception) {
                Log.w("BingleJsi", "stopping a replaced engine failed: ${e.message}", e)
            }
        }.start()
    }

    @ReactMethod
    fun initialize(config: ReadableMap, promise: Promise) {
        Thread {
            try {
                val jsiConfig = BingleJsiConfig(
                    handle = config.tryGetString("handle"),
                    passphrase = config.tryGetString("passphrase"),
                    relay = if (config.hasKey("relay")) config.getBoolean("relay") else false,
                    staticIp = config.tryGetString("static_ip"),
                    stunServers = config.tryGetString("stun_servers"),
                    stunServersFile = config.tryGetString("stun_servers_file"),
                    nodeFile = config.tryGetString("node_file"),
                    logLevel = config.tryGetString("log_level"),
                    appId = config.tryGetULong("app_id"),
                    assetId = config.tryGetULong("asset_id"),
                    handleCacheExpirySecs = config.tryGetULong("handle_cache_expiry_secs"),
                    debug = if (config.hasKey("debug")) config.getBoolean("debug") else false,
                    local = config.tryGetString("local"),
                    notifyGatewayUrl = config.tryGetString("notify_gateway_url"),
                    notifyOnGiveup = config.tryGetBoolean("notify_on_giveup"),
                    notifyEnv = config.tryGetString("notify_env"),
                    storeAndForwardSend = config.tryGetBoolean("store_and_forward_send"),
                    storeAndForwardReceive = config.tryGetBoolean("store_and_forward_receive"),
                    storeAndForwardPollIntervalSecs = config.tryGetULong("store_and_forward_poll_interval_secs"),
                    sendPendingMessages = config.tryGetBoolean("send_pending_messages"),
                    keyStorage = config.tryGetString("key_storage"),
                    encryptState = config.tryGetBoolean("encrypt_state"),
                    enableGlobalBlock = config.tryGetBoolean("enable_global_block"),
                    ipFamily = config.tryGetString("ip_family"),
                    ipv6TriangleTest = config.tryGetBoolean("ipv6_triangle_test"),
                    bestIpFamily = config.tryGetBoolean("best_ip_family"),
                    dtls13Accept = config.tryGetBoolean("dtls13_accept"),
                    dtls13Originate = config.tryGetBoolean("dtls13_originate")
                )
                // Initialize the platform TLS verifier before any HTTPS to an Algorand node (#135).
                BingleJsiTls.ensureInitialized(reactApplicationContext)
                val api = createBingleApi(jsiConfig)
                // A second initialize on this module replaces its engine: stop the old one (#455).
                val previous = apiInstance
                apiInstance = api
                stopInBackground(previous)
                promise.resolve(true)
            } catch (e: Exception) {
                rejectBingle(promise, e, code = "BINGLE_INIT_ERROR", messagePrefix = "Failed to initialize BingleJsi: ")
            }
        }.start()
    }

    @ReactMethod
    fun handleLookup(handle: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val result = api.handleLookup(handle)
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun handleLookupPartial(handle: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val result = api.handleLookupPartial(handle)
                val map = Arguments.createMap()
                map.putString("id", result.id)
                map.putString("canonical_handle", result.canonicalHandle)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }


    @ReactMethod
    fun handleLookupMatches(prefix: String, limit: Double, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val matches = api.handleLookupMatches(prefix, limit.toLong().toUInt())
                val array = Arguments.createArray()
                for (match in matches) {
                    val map = Arguments.createMap()
                    map.putString("id", match.id)
                    map.putString("canonical_handle", match.canonicalHandle)
                    map.putBoolean("exact", match.exact)
                    array.pushMap(map)
                }
                promise.resolve(array)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }
    @ReactMethod
    fun sendMessageToId(userId: String, message: ReadableMap, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val msg = mapToMessage(message)
                val result = api.sendMessageToId(userId, msg)
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun sendMessageToHandle(handle: String, message: ReadableMap, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val msg = mapToMessage(message)
                val result = api.sendMessageToHandle(handle, msg)
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun version(promise: Promise) {
        Thread {
            try {
                // version() works before init — it only reads compile-time constants. Delegate to the
                // instance if initialized, else use the free getVersion() (mirrors the iOS bridge).
                val info = apiInstance?.version() ?: getVersion()
                val map = Arguments.createMap()
                map.putString("version", info.version)
                if (info.gitSha != null) map.putString("git_sha", info.gitSha) else map.putNull("git_sha")
                map.putString("build_timestamp", info.buildTimestamp)
                map.putString("build_number", info.buildNumber)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // The version of every library module, keyed by module name (issue #144). Needs init, unlike
    // version().
    @ReactMethod
    fun getVersions(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val result = Arguments.createMap()
                for ((module, info) in api.getVersions()) {
                    val map = Arguments.createMap()
                    map.putString("version", info.version)
                    if (info.gitSha != null) map.putString("git_sha", info.gitSha) else map.putNull("git_sha")
                    map.putString("build_timestamp", info.buildTimestamp)
                    map.putString("build_number", info.buildNumber)
                    result.putMap(module, map)
                }
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun queued(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val messages = api.queued()
                val arr = Arguments.createArray()
                messages.forEach { arr.pushMap(messageToMap(it)) }
                promise.resolve(arr)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun getNatType(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val resp = api.getNatType()
                val map = Arguments.createMap()
                map.putString("nat_type", natTypeToString(resp.natType))
                map.putString("nat_type_v6", natTypeV6ToString(resp.natTypeV6))
                map.putString("ip_family_in_use", ipFamilyInUseToString(resp.ipFamilyInUse))
                map.putBoolean("ipv4_via_nat64", resp.ipv4ViaNat64)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun networkAvailable(forceRecheck: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val available = api.networkAvailable(forceRecheck)
                promise.resolve(available)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun generateKeypair(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val kp = api.generateKeypair()
                val map = Arguments.createMap()
                map.putString("id", kp.id)
                map.putString("passphrase", kp.passphrase)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun importKeypair(passphrase: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val kp = api.importKeypair(passphrase)
                val map = Arguments.createMap()
                map.putString("id", kp.id)
                map.putString("passphrase", kp.passphrase)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun generateKeypairReplacing(replaceSyncedKey: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.generateKeypairReplacing(replaceSyncedKey)))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun importKeypairReplacing(passphrase: String, replaceSyncedKey: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.importKeypairReplacing(passphrase, replaceSyncedKey)))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // Inspect the account a recovery phrase belongs to without importing it (issue #388).
    @ReactMethod
    fun inspectPassphrase(passphrase: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairStatusToMap(api.inspectPassphrase(passphrase)))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun buildNotifyRegisterRequest(
        token: String,
        env: String,
        topic: String?,
        promise: Promise,
    ) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val req = api.buildNotifyRegisterRequest(token, env, topic)
                val map = Arguments.createMap()
                map.putInt("v", req.v.toInt())
                map.putString("iss", req.iss)
                map.putString("token", req.token)
                map.putString("env", req.env)
                req.topic?.let { map.putString("topic", it) }
                map.putString("nonce", req.nonce)
                map.putDouble("exp", req.exp.toDouble())
                map.putString("sig", req.sig)
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // App-store registration groups (#344)

    private fun strings(array: ReadableArray): List<String> =
        (0 until array.size()).map { requireNotNull(array.getString(it)) { "transaction $it is not a string" } }

    private fun indexes(array: ReadableArray): List<UInt> =
        (0 until array.size()).map { array.getInt(it).toUInt() }

    private fun stringArray(values: List<String>): WritableArray {
        val arr = Arguments.createArray()
        values.forEach { arr.pushString(it) }
        return arr
    }

    private fun keypairMap(kp: Keypair): WritableMap {
        val map = Arguments.createMap()
        map.putString("id", kp.id)
        map.putString("passphrase", kp.passphrase)
        return map
    }

    @ReactMethod
    fun signRegistrationGroup(transactions: ReadableArray, signIndexes: ReadableArray, handle: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val signed = api.signRegistrationGroup(strings(transactions), indexes(signIndexes), handle)
                promise.resolve(stringArray(signed))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun beginRecoveryKeypair(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.beginRecoveryKeypair()))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun signRecoveryGroup(transactions: ReadableArray, signIndexes: ReadableArray, handle: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val signed = api.signRecoveryGroup(strings(transactions), indexes(signIndexes), handle)
                promise.resolve(stringArray(signed))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun completeRecoveryKeypair(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.completeRecoveryKeypair()))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // Key storage (bingle_rust #385). On Android the phrase stays in the state file, so every method
    // but keyStorageStatus rejects with KeyStorageUnavailable.
    @ReactMethod
    fun keyStorageStatus(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val status = api.keyStorageStatus()
                val map = Arguments.createMap()
                map.putString("backend", if (status.backend == KeyStorageBackend.KEYCHAIN) "keychain" else "file")
                map.putBoolean("device_only", status.deviceOnly)
                map.putBoolean("sync_choice_pending", status.syncChoicePending)
                map.putBoolean("phrase_backed_up", status.phraseBackedUp)
                map.putBoolean("reinstall_detected", status.reinstallDetected)
                if (status.storedAddress != null) map.putString("stored_address", status.storedAddress) else map.putNull("stored_address")
                map.putDouble("install_count", status.installCount.toDouble())
                val lastInstallAt = status.lastInstallAt
                if (lastInstallAt != null) map.putDouble("last_install_at", lastInstallAt.toDouble()) else map.putNull("last_install_at")
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun setDeviceOnly(enabled: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.setDeviceOnly(enabled)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun markPhraseBackedUp(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.markPhraseBackedUp()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun restoreStoredKey(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.restoreStoredKey()))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun removeKeyFromDevice(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.removeKeyFromDevice()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun stateFileStatus(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val status = when (api.stateFileStatus()) {
                    StateFileStatus.NOT_LOADED -> "not_loaded"
                    StateFileStatus.PLAIN -> "plain"
                    StateFileStatus.SEALED -> "sealed"
                    StateFileStatus.LOCKED -> "locked"
                    StateFileStatus.RECOVERY_PHRASE_REQUIRED -> "recovery_phrase_required"
                }
                promise.resolve(status)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun forgetStateKey(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.forgetStateKey()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun openStateWithRecoveryPhrase(phrase: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.openStateWithRecoveryPhrase(phrase)))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun exportKeypair(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairMap(api.exportKeypair()))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // One of the app's own records in the state file (issue #471): its JSON, or null.
    @ReactMethod
    fun appRecord(name: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(api.appRecord(name))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // Store an app record and save the state before resolving (issue #471).
    @ReactMethod
    fun setAppRecord(name: String, json: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.setAppRecord(name, json)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // Remove an app record and save the state (issue #471).
    @ReactMethod
    fun removeAppRecord(name: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.removeAppRecord(name)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun deleteAccount(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.deleteAccount()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun registerKeypair(handle: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                // registerKeypair returns Unit, which React Native can't convert (#690).
                api.registerKeypair(handle)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun addContact(handle: String, id: String, source: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val src = if (source == "Received") ContactSource.RECEIVED else ContactSource.MANUAL
                api.addContact(handle, id, src)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun blockContact(id: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.blockContact(id)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun unblockContact(id: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.unblockContact(id)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun removeContact(id: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.removeContact(id)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun isBlocked(id: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val result = api.isBlocked(id)
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun getContacts(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val contacts = api.getContacts()
                val arr = Arguments.createArray()
                contacts.forEach { c ->
                    val map = Arguments.createMap()
                    map.putString("handle", c.handle)
                    map.putString("id", c.id)
                    val fields = Arguments.createMap()
                    c.fields.forEach { (k, v) -> fields.putString(k, v) }
                    map.putMap("fields", fields)
                    arr.pushMap(map)
                }
                promise.resolve(arr)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun getBlockedContacts(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val contacts = api.getBlockedContacts()
                val arr = Arguments.createArray()
                contacts.forEach { c ->
                    val map = Arguments.createMap()
                    map.putString("handle", c.handle)
                    map.putString("id", c.id)
                    val fields = Arguments.createMap()
                    c.fields.forEach { (k, v) -> fields.putString(k, v) }
                    map.putMap("fields", fields)
                    arr.pushMap(map)
                }
                promise.resolve(arr)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    // Contacts a moderator has blocked on-chain (issue #533). May read the chain, so off the UI
    // thread.
    @ReactMethod
    fun getModeratorBlockedContacts(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val contacts = api.getModeratorBlockedContacts()
                val arr = Arguments.createArray()
                contacts.forEach { c ->
                    val map = Arguments.createMap()
                    map.putString("handle", c.handle)
                    map.putString("id", c.id)
                    val fields = Arguments.createMap()
                    c.fields.forEach { (k, v) -> fields.putString(k, v) }
                    map.putMap("fields", fields)
                    arr.pushMap(map)
                }
                promise.resolve(arr)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun addMessage(senderHandle: String, recipientHandles: ReadableArray, timestamp: Double, text: String, cipherSuite: String?, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val handles = mutableListOf<String>()
                for (i in 0 until recipientHandles.size()) {
                    recipientHandles.getString(i)?.let { handles.add(it) }
                }
                api.addMessage(senderHandle, handles, timestamp.toLong(), text, cipherSuite)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun getMessages(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val messages = api.getMessages()
                val arr = Arguments.createArray()
                messages.forEach { m ->
                    val map = Arguments.createMap()
                    // Stable identifier (issue #209), the key for updateMessageStatusById.
                    map.putString("id", m.id)
                    map.putString("sender_handle", m.senderHandle)
                    val handles = Arguments.createArray()
                    m.recipientHandles.forEach { handles.pushString(it) }
                    map.putArray("recipient_handles", handles)
                    map.putDouble("timestamp", m.timestamp.toDouble())
                    map.putString("text", m.text)
                    if (m.cipherSuite != null) map.putString("cipher_suite", m.cipherSuite) else map.putNull("cipher_suite")
                    // The live session's DTLS version and key exchange group (issue #773).
                    if (m.protocolVersion != null) map.putString("protocol_version", m.protocolVersion) else map.putNull("protocol_version")
                    if (m.keyExchangeGroup != null) map.putString("key_exchange_group", m.keyExchangeGroup) else map.putNull("key_exchange_group")
                    map.putDouble("progress", (m.progress ?: 0.0f).toDouble())
                    if (m.failureReason != null) map.putString("failure_reason", m.failureReason) else map.putNull("failure_reason")
                    // Typed failure cause (issue #99); without this the kind never reaches JS.
                    if (m.failureKind != null) map.putString("failure_kind", failureKindToString(m.failureKind!!)) else map.putNull("failure_kind")
                    // How the message was delivered (issue #291); null while pending or failed.
                    if (m.deliveryRoute != null) map.putString("delivery_route", deliveryRouteToString(m.deliveryRoute!!)) else map.putNull("delivery_route")
                    // Store-and-forward fields (issue #204), null for a live message (issue #210).
                    val sentTime = m.sentTime
                    if (sentTime != null) map.putDouble("sent_time", sentTime.toDouble()) else map.putNull("sent_time")
                    val deliveredTime = m.deliveredTime
                    if (deliveredTime != null) map.putDouble("delivered_time", deliveredTime.toDouble()) else map.putNull("delivered_time")
                    if (m.signature != null) map.putString("signature", m.signature) else map.putNull("signature")
                    arr.pushMap(map)
                }
                promise.resolve(arr)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun queueMessage(recipientHandles: ReadableArray, text: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val handles = mutableListOf<String>()
                for (i in 0 until recipientHandles.size()) {
                    recipientHandles.getString(i)?.let { handles.add(it) }
                }
                api.queueMessage(handles, text)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /** Update the status of the message with this id (issue #209). Replaces the deprecated timestamp-keyed updateMessageStatus. */
    @ReactMethod
    fun updateMessageStatusById(id: String, progress: Double, failureReason: String?, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.updateMessageStatusById(id, progress.toFloat(), failureReason)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun updateMessageStatus(timestamp: Double, progress: Double, failureReason: String?, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.updateMessageStatus(timestamp.toLong(), progress.toFloat(), failureReason)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /** Set the store-and-forward send/receive gates on the running session (issue #242, bridged in #301). */
    @ReactMethod
    fun setStoreAndForward(send: Boolean, receive: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.setStoreAndForward(send, receive)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /** Set the give-up notify nudge and its gateway URL on the running session (issue #242, bridged in #301). */
    @ReactMethod
    fun setNotify(enabled: Boolean, gatewayUrl: String?, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.setNotify(enabled, gatewayUrl)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /** Switch the moderator blocklist on or off on the running session (issue #531). */
    @ReactMethod
    fun setGlobalBlock(enabled: Boolean, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.setGlobalBlock(enabled)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /** The current effective messaging settings, for the Settings screen (issue #242, bridged in #301). */
    @ReactMethod
    fun messagingSettings(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val settings = api.messagingSettings()
                val map = Arguments.createMap()
                map.putBoolean("store_and_forward_send", settings.storeAndForwardSend)
                map.putBoolean("store_and_forward_receive", settings.storeAndForwardReceive)
                map.putBoolean("notify_on_giveup", settings.notifyOnGiveup)
                if (settings.notifyGatewayUrl != null) map.putString("notify_gateway_url", settings.notifyGatewayUrl) else map.putNull("notify_gateway_url")
                val globalBlock = settings.globalBlock
                if (globalBlock != null) map.putBoolean("global_block", globalBlock) else map.putNull("global_block")
                promise.resolve(map)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun keypairStatus(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                promise.resolve(keypairStatusToMap(api.keypairStatus()))
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun save(path: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.save(path)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun load(path: String, promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.load(path)
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun start(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                api.start()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /**
     * App lifecycle: the host app calls this when it comes to the foreground. Refreshes the relay
     * registration (issue #50) and polls the store-and-forward Mailbox, then keeps a backstop poll
     * running while foregrounded (issue #215). Not previously bridged to JS (issue #210).
     */
    @ReactMethod
    fun foregrounding(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.resolve(null)
            return
        }
        Thread {
            try {
                api.foregrounding()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /**
     * App lifecycle: the host app calls this when it goes to the background. Stops the backstop poll
     * and hands undelivered messages to the Mailbox (issue #352); resolves when that is done.
     */
    @ReactMethod
    fun backgrounding(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.resolve(null)
            return
        }
        Thread {
            try {
                api.backgrounding()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    /**
     * The host app calls this when the device's network changes (issue #526). The engine
     * rediscovers the NAT64 prefix and re-resolves the STUN servers in the background; a burst of
     * calls is debounced on the Rust side. Resolves when not initialized.
     */
    @ReactMethod
    fun networkChange(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.resolve(null)
            return
        }
        Thread {
            try {
                api.networkChange()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun stop(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.resolve(null)
            return
        }
        Thread {
            try {
                api.stop()
                promise.resolve(null)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun isStarted(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        Thread {
            try {
                val result = api.isStarted()
                promise.resolve(result)
            } catch (e: Exception) {
                rejectBingle(promise, e)
            }
        }.start()
    }

    @ReactMethod
    fun setMessageCallback(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        val bridge = MessageCallbackBridge(reactApplicationContext)
        api.setMessageCallback(bridge)
        promise.resolve(null)
    }

    @ReactMethod
    fun setListeningCallback(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        val bridge = ListeningCallbackBridge(reactApplicationContext)
        api.setListeningCallback(bridge)
        promise.resolve(null)
    }

    @ReactMethod
    fun setMailboxCheckCallback(promise: Promise) {
        val api = apiInstance
        if (api == null) {
            promise.reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.")
            return
        }
        val bridge = MailboxCheckCallbackBridge(reactApplicationContext)
        api.setMailboxCheckCallback(bridge)
        promise.resolve(null)
    }

    // Route engine logs into "onLog" events. Works before init: if the API is initialized, register
    // on the instance; otherwise set the global log callback so logs during init are captured
    // (mirrors the iOS bridge).
    @ReactMethod
    fun setLogCallback(logLevel: String?, promise: Promise) {
        val bridge = LogCallbackBridge(reactApplicationContext)
        val api = apiInstance
        if (api != null) {
            api.setLogCallback(bridge)
        } else {
            setLogCallbackGlobal(bridge, logLevel)
        }
        promise.resolve(null)
    }

    // Required by React Native's NativeEventEmitter on Android. RCTDeviceEventEmitter needs no
    // per-listener bookkeeping here, so these are no-ops that simply satisfy the interface.
    @ReactMethod
    fun addListener(eventName: String) {
    }

    @ReactMethod
    fun removeListeners(count: Int) {
    }

    // -- Helper conversions --

    private fun ReadableMap.tryGetString(key: String): String? =
        if (hasKey(key) && !isNull(key)) getString(key) else null

    private fun ReadableMap.tryGetULong(key: String): ULong? =
        if (hasKey(key) && !isNull(key)) getDouble(key).toULong() else null

    private fun ReadableMap.tryGetBoolean(key: String): Boolean? =
        if (hasKey(key) && !isNull(key)) getBoolean(key) else null

    private fun mapToMessage(map: ReadableMap): BingleMessage = BingleMessage(
        app = map.tryGetString("app"),
        type = map.tryGetString("type"),
        tag = map.tryGetString("tag"),
        responseTag = map.tryGetString("response_tag"),
        text = map.tryGetString("text"),
        data = map.tryGetString("data"),
        cipherSuite = map.tryGetString("cipher_suite")
    )

    private fun messageToMap(msg: BingleMessage): WritableMap {
        val map = Arguments.createMap()
        if (msg.app != null) map.putString("app", msg.app) else map.putNull("app")
        if (msg.type != null) map.putString("type", msg.type) else map.putNull("type")
        if (msg.tag != null) map.putString("tag", msg.tag) else map.putNull("tag")
        if (msg.responseTag != null) map.putString("response_tag", msg.responseTag) else map.putNull("response_tag")
        if (msg.text != null) map.putString("text", msg.text) else map.putNull("text")
        if (msg.data != null) map.putString("data", msg.data) else map.putNull("data")
        if (msg.cipherSuite != null) map.putString("cipher_suite", msg.cipherSuite) else map.putNull("cipher_suite")
        return map
    }

    private fun natTypeToString(natType: NatType): String = when (natType) {
        NatType.UNKNOWN -> "Unknown"
        NatType.NO_CONNECTION -> "NoConnection"
        NatType.SYMMETRIC -> "Symmetric"
        NatType.RESTRICTED -> "Restricted"
        NatType.FULL_CONE -> "FullCone"
    }

    // IPv6 reachability, reported beside the IPv4 NAT type (bingle_rust #498).
    private fun natTypeV6ToString(natTypeV6: NatTypeV6): String = when (natTypeV6) {
        NatTypeV6.UNKNOWN -> "Unknown"
        NatTypeV6.NONE -> "None"
        NatTypeV6.NO_CONNECTION -> "NoConnection"
        NatTypeV6.OPEN_FIREWALLED -> "OpenFirewalled"
        NatTypeV6.OPEN -> "Open"
    }

    // The IP families the node can be reached over now (bingle_rust #601).
    private fun ipFamilyInUseToString(family: IpFamilyInUse): String = when (family) {
        IpFamilyInUse.NONE -> "None"
        IpFamilyInUse.V4 -> "V4"
        IpFamilyInUse.V6 -> "V6"
        IpFamilyInUse.BOTH -> "Both"
    }

    // The map keypairStatus and inspectPassphrase resolve with (KeypairStatusResponse in
    // ts/NativeBingleJsi.ts).
    private fun keypairStatusToMap(status: KeypairStatusResponse): WritableMap {
        val map = Arguments.createMap()
        map.putString("status", keypairStatusToString(status.status))
        if (status.id != null) map.putString("id", status.id) else map.putNull("id")
        if (status.handle != null) map.putString("handle", status.handle) else map.putNull("handle")
        if (status.requiredAlgo != null) map.putDouble("required_algo", status.requiredAlgo!!) else map.putNull("required_algo")
        map.putBoolean("stale", status.stale)
        return map
    }

    private fun keypairStatusToString(status: KeypairStatus): String = when (status) {
        KeypairStatus.NONE -> "None"
        KeypairStatus.UNFUNDED -> "Unfunded"
        KeypairStatus.FUNDED -> "Funded"
        KeypairStatus.ACTIVE -> "Active"
        KeypairStatus.UPGRADE_REQUIRED -> "UpgradeRequired"
    }

    private fun failureKindToString(kind: FailureKind): String = BingleJsiErrors.failureKindName(kind)

    /**
     * Reject a promise for a failed call (bingle_rust #464, #470). `code` is unchanged. The message
     * names the error variant in the iOS form, and `userInfo` carries `{ kind, ...fields }`, which
     * React Native exposes as `error.userInfo`.
     */
    private fun rejectBingle(
        promise: Promise,
        e: Throwable,
        code: String = "BINGLE_ERROR",
        messagePrefix: String = ""
    ) {
        val info = BingleJsiErrors.info(e)
        val userInfo = Arguments.createMap()
        userInfo.putString("kind", info.kind)
        for ((name, value) in info.fields) userInfo.putString(name, value)
        promise.reject(code, messagePrefix + BingleJsiErrors.message(e), e, userInfo)
    }
}

/** Serialize a [DeliveryRoute] to the string the TypeScript `DeliveryRoute` union expects (issue #291). */
private fun deliveryRouteToString(route: DeliveryRoute): String = when (route) {
    DeliveryRoute.DIRECT -> "Direct"
    DeliveryRoute.STORE_AND_FORWARD -> "StoreAndForward"
}

/**
 * Bridges uniffi's MessageCallback to React Native event emitter events.
 *
 * Each [onMessage] invocation sends an "onMessage" event with senderId,
 * senderHandle, and the message fields to the JS layer via React Native's
 * event emitter infrastructure.
 */
class MessageCallbackBridge(private val reactContext: ReactApplicationContext) : MessageCallback {
    override fun onMessage(senderId: String, senderHandle: String, message: BingleMessage) {
        val msgMap = Arguments.createMap()
        if (message.app != null) msgMap.putString("app", message.app) else msgMap.putNull("app")
        if (message.type != null) msgMap.putString("type", message.type) else msgMap.putNull("type")
        if (message.tag != null) msgMap.putString("tag", message.tag) else msgMap.putNull("tag")
        if (message.responseTag != null) msgMap.putString("response_tag", message.responseTag) else msgMap.putNull("response_tag")
        if (message.text != null) msgMap.putString("text", message.text) else msgMap.putNull("text")
        if (message.data != null) msgMap.putString("data", message.data) else msgMap.putNull("data")
        if (message.cipherSuite != null) msgMap.putString("cipher_suite", message.cipherSuite) else msgMap.putNull("cipher_suite")
        // The live session's DTLS version and key exchange group (issue #773).
        if (message.protocolVersion != null) msgMap.putString("protocol_version", message.protocolVersion) else msgMap.putNull("protocol_version")
        if (message.keyExchangeGroup != null) msgMap.putString("key_exchange_group", message.keyExchangeGroup) else msgMap.putNull("key_exchange_group")
        // Stored id, route and Mailbox read time (issue #307); set for a store-and-forward message
        // read by the Mailbox poller, route `Direct` for a live delivery.
        if (message.id != null) msgMap.putString("id", message.id) else msgMap.putNull("id")
        val route = message.deliveryRoute
        if (route != null) msgMap.putString("delivery_route", deliveryRouteToString(route)) else msgMap.putNull("delivery_route")
        val deliveredTime = message.deliveredTime
        if (deliveredTime != null) msgMap.putDouble("delivered_time", deliveredTime.toDouble()) else msgMap.putNull("delivered_time")

        val body = Arguments.createMap()
        body.putString("sender_id", senderId)
        body.putString("sender_handle", senderHandle)
        body.putMap("message", msgMap)

        reactContext
            .getJSModule(com.facebook.react.modules.core.DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
            .emit("onMessage", body)
    }
}

/**
 * Bridges uniffi's ListeningCallback to React Native event emitter events.
 *
 * Each [onListening] invocation sends an "onListening" event with listening
 * state, the IPv4 NAT type, the IPv6 reachability (bingle_rust #498), the IP
 * families in use and whether IPv4 goes through NAT64 (bingle_rust #601) to the
 * JS layer via React Native's event emitter infrastructure.
 */
class ListeningCallbackBridge(private val reactContext: ReactApplicationContext) : ListeningCallback {
    override fun onListening(
        listening: Boolean,
        natType: String,
        natTypeV6: String,
        ipFamilyInUse: String,
        ipv4ViaNat64: Boolean,
    ) {
        val body = Arguments.createMap()
        body.putBoolean("listening", listening)
        body.putString("nat_type", natType)
        body.putString("nat_type_v6", natTypeV6)
        body.putString("ip_family_in_use", ipFamilyInUse)
        body.putBoolean("ipv4_via_nat64", ipv4ViaNat64)

        reactContext
            .getJSModule(com.facebook.react.modules.core.DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
            .emit("onListening", body)
    }
}

/**
 * Bridges uniffi's MailboxCheckCallback to React Native "onMailboxChecked" events (issue #358).
 *
 * Each [onMailboxChecked] invocation sends an "onMailboxChecked" event with the number of
 * messages the store-and-forward Mailbox check read. Each [onMailboxProgress] invocation sends an
 * "onMailboxProgress" event with the check's stage ("connecting", "reading" or "unreachable"), the
 * messages read so far, and for "unreachable" the seconds until the retry (bingle_rust #447).
 */
class MailboxCheckCallbackBridge(private val reactContext: ReactApplicationContext) : MailboxCheckCallback {
    override fun onMailboxChecked(read: UInt) {
        val body = Arguments.createMap()
        body.putInt("read", read.toInt())

        reactContext
            .getJSModule(com.facebook.react.modules.core.DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
            .emit("onMailboxChecked", body)
    }

    override fun onMailboxProgress(stage: MailboxCheckStage, read: UInt, retryInSecs: UInt?) {
        val body = Arguments.createMap()
        body.putString(
            "stage",
            when (stage) {
                MailboxCheckStage.CONNECTING -> "connecting"
                MailboxCheckStage.READING -> "reading"
                MailboxCheckStage.UNREACHABLE -> "unreachable"
            },
        )
        body.putInt("read", read.toInt())
        if (retryInSecs != null) {
            body.putInt("retry_in_secs", retryInSecs.toInt())
        }

        reactContext
            .getJSModule(com.facebook.react.modules.core.DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
            .emit("onMailboxProgress", body)
    }
}

/**
 * Bridges uniffi's LogCallback to React Native "onLog" events, so engine logs surface in JS
 * (mirrors the iOS bridge).
 */
class LogCallbackBridge(private val reactContext: ReactApplicationContext) : LogCallback {
    override fun onLog(timestamp: Long, level: String, message: String) {
        val body = Arguments.createMap()
        body.putDouble("timestamp", timestamp.toDouble())
        body.putString("level", level)
        body.putString("message", message)

        reactContext
            .getJSModule(com.facebook.react.modules.core.DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
            .emit("onLog", body)
    }
}
