import Foundation
import React
import UIKit
import UserNotifications

/// React Native native module that bridges the uniffi-generated BingleJsi API to JavaScript.
///
/// This module is registered under the name "BingleJsi" and exposes the uniffi-generated
/// `init(config:)` function plus all BingleJsiApi methods to the React Native JS runtime.
@objc(BingleJsi)
class BingleJsiBridge: RCTEventEmitter {

    private var apiInstance: (any BingleJsiApiProtocol)?

    override init() {
        super.init()
        // The app's AppDelegate posts the raw APNs token / failure as Notifications (so it needs no
        // reference to this module and stays a pure conduit). Observe them and forward to Rust.
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleApnsToken(_:)),
            name: Notification.Name("BingleApnsToken"),
            object: nil
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleApnsRegistrationFailed(_:)),
            name: Notification.Name("BingleApnsRegistrationFailed"),
            object: nil
        )
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    /// React Native discards this module when it reloads the JavaScript (a Metro reload, or
    /// anything else that rebuilds the bridge) and creates a new one, which the app initializes
    /// again. Stop this module's engine, or it keeps running on the same account: it acknowledges
    /// incoming messages and saves its own state over the new engine's, so those messages are lost
    /// (issue #455).
    override func invalidate() {
        NotificationCenter.default.removeObserver(self)
        let api = apiInstance
        apiInstance = nil
        BingleJsiBridge.stopInBackground(api)
        super.invalidate()
    }

    /// Stop an engine off the calling thread: stop signs off the DDB advert, bounded, and joins
    /// the engine's threads, which the bridge teardown or a JS call must not wait for.
    private static func stopInBackground(_ api: (any BingleJsiApiProtocol)?) {
        guard let api = api else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.stop()
            } catch {
                NSLog("[BingleJsi] stopping a replaced engine failed: \(error)")
            }
        }
    }

    /// Inject a mock or alternative API instance for testing.
    /// Call this before any bridge methods that require initialization.
    func injectApi(_ api: any BingleJsiApiProtocol) {
        self.apiInstance = api
    }

    /// Forwards the raw APNs token bytes the AppDelegate captured straight to Rust (which
    /// hex-encodes, signs, and POSTs /register). No logic here — pure conduit.
    @objc private func handleApnsToken(_ note: Notification) {
        guard let api = apiInstance, let data = note.userInfo?["token"] as? Data else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                _ = try api.registerApnsToken(token: data)
            } catch {
                NSLog("[BingleJsi] registerApnsToken failed: \(error)")
            }
        }
    }

    @objc private func handleApnsRegistrationFailed(_ note: Notification) {
        guard let api = apiInstance else { return }
        let reason = (note.userInfo?["reason"] as? String) ?? "unknown"
        api.apnsRegistrationFailed(reason: reason)
    }

    override static func requiresMainQueueSetup() -> Bool {
        return false
    }

    override func supportedEvents() -> [String] {
        return ["onMessage", "onLog", "onListening", "onMailboxChecked", "onMailboxProgress"]
    }

    @objc
    func initialize(_ config: NSDictionary, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let jsiConfig = BingleJsiConfig(
                    handle: config["handle"] as? String,
                    passphrase: config["passphrase"] as? String,
                    relay: config["relay"] as? Bool ?? false,
                    staticIp: config["static_ip"] as? String,
                    stunServers: config["stun_servers"] as? String,
                    stunServersFile: config["stun_servers_file"] as? String,
                    nodeFile: config["node_file"] as? String,
                    logLevel: config["log_level"] as? String,
                    appId: (config["app_id"] as? NSNumber)?.uint64Value,
                    assetId: (config["asset_id"] as? NSNumber)?.uint64Value,
                    handleCacheExpirySecs: (config["handle_cache_expiry_secs"] as? NSNumber)?.uint64Value,
                    debug: config["debug"] as? Bool ?? false,
                    local: config["local"] as? String,
                    notifyGatewayUrl: config["notify_gateway_url"] as? String,
                    notifyOnGiveup: config["notify_on_giveup"] as? Bool,
                    notifyEnv: config["notify_env"] as? String,
                    storeAndForwardSend: config["store_and_forward_send"] as? Bool,
                    storeAndForwardReceive: config["store_and_forward_receive"] as? Bool,
                    storeAndForwardPollIntervalSecs: (config["store_and_forward_poll_interval_secs"] as? NSNumber)?.uint64Value,
                    sendPendingMessages: config["send_pending_messages"] as? Bool,
                    keyStorage: config["key_storage"] as? String,
                    encryptState: config["encrypt_state"] as? Bool,
                    enableGlobalBlock: config["enable_global_block"] as? Bool,
                    ipFamily: config["ip_family"] as? String,
                    ipv6TriangleTest: config["ipv6_triangle_test"] as? Bool,
                    bestIpFamily: config["best_ip_family"] as? Bool,
                    dtls13Accept: config["dtls13_accept"] as? Bool,
                    dtls13Originate: config["dtls13_originate"] as? Bool
                )
                let api = try createBingleApi(config: jsiConfig)
                // A second initialize on this module replaces its engine: stop the old one (#455).
                let previous = self.apiInstance
                self.apiInstance = api
                BingleJsiBridge.stopInBackground(previous)
                resolve(true)
            } catch {
                self.rejectBingle(error, reject, code: "BINGLE_INIT_ERROR", messagePrefix: "Failed to initialize BingleJsi: ")
            }
        }
    }

    @objc
    func handleLookup(_ handle: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let result = try api.handleLookup(handle: handle)
                resolve(result)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func handleLookupPartial(_ handle: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let result = try api.handleLookupPartial(handle: handle)
                resolve([
                    "id": result.id,
                    "canonical_handle": result.canonicalHandle,
                ])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func handleLookupMatches(_ prefix: String, limit: NSNumber, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let matches = try api.handleLookupMatches(prefix: prefix, limit: limit.uint32Value)
                resolve(matches.map { match in
                    [
                        "id": match.id,
                        "canonical_handle": match.canonicalHandle,
                        "exact": match.exact,
                    ] as [String: Any]
                })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func sendMessageToId(_ userId: String, message: NSDictionary, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let msg = self.dictToMessage(message)
                let result = try api.sendMessageToId(userId: userId, message: msg)
                resolve(result)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func sendMessageToHandle(_ handle: String, message: NSDictionary, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let msg = self.dictToMessage(message)
                let result = try api.sendMessageToHandle(handle: handle, message: msg)
                resolve(result)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func version(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        DispatchQueue.global(qos: .userInitiated).async {
            // version() works before init — it only reads compile-time constants.
            // If the API is initialized, delegate to it; otherwise call the
            // free function directly.
            if let api = self.apiInstance {
                do {
                    let info = try api.version()
                    resolve([
                        "version": info.version,
                        "git_sha": info.gitSha as Any,
                        "build_timestamp": info.buildTimestamp,
                        "build_number": info.buildNumber,
                    ])
                } catch {
                    self.rejectBingle(error, reject)
                }
            } else {
                let info = getVersion()
                resolve([
                    "version": info.version,
                    "git_sha": info.gitSha as Any,
                    "build_timestamp": info.buildTimestamp,
                    "build_number": info.buildNumber,
                ])
            }
        }
    }

    // The version of every library module, keyed by module name (issue #144). Needs init, unlike
    // version().
    @objc
    func getVersions(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let versions = try api.getVersions()
                resolve(versions.mapValues { info in
                    [
                        "version": info.version,
                        "git_sha": info.gitSha as Any,
                        "build_timestamp": info.buildTimestamp,
                        "build_number": info.buildNumber,
                    ]
                })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func queued(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let messages = try api.queued()
                resolve(messages.map { self.messageToDict($0) })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func getNatType(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let resp = try api.getNatType()
                resolve([
                    "nat_type": self.natTypeToString(resp.natType),
                    "nat_type_v6": self.natTypeV6ToString(resp.natTypeV6),
                    "ip_family_in_use": self.ipFamilyInUseToString(resp.ipFamilyInUse),
                    "ipv4_via_nat64": resp.ipv4ViaNat64,
                ])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func networkAvailable(_ forceRecheck: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let available = try api.networkAvailable(forceRecheck: forceRecheck)
                resolve(available)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func generateKeypair(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.generateKeypair()
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func importKeypair(_ passphrase: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.importKeypair(passphrase: passphrase)
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// generateKeypair, replacing a different key synced through iCloud Keychain when
    /// replaceSyncedKey is set, once the user agrees (issue #452).
    @objc
    func generateKeypairReplacing(_ replaceSyncedKey: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.generateKeypairReplacing(replaceSyncedKey: replaceSyncedKey)
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// importKeypair, replacing a different synced key when replaceSyncedKey is set (issue #452).
    @objc
    func importKeypairReplacing(_ passphrase: String, replaceSyncedKey: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.importKeypairReplacing(passphrase: passphrase, replaceSyncedKey: replaceSyncedKey)
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Inspect the account a recovery phrase belongs to without importing it (issue #388).
    @objc
    func inspectPassphrase(_ passphrase: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let status = try api.inspectPassphrase(passphrase: passphrase)
                resolve(self.keypairStatusToDict(status))
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func buildNotifyRegisterRequest(_ token: String, env: String, topic: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let req = try api.buildNotifyRegisterRequest(token: token, env: env, topic: topic)
                var body: [String: Any] = [
                    "v": NSNumber(value: req.v),
                    "iss": req.iss,
                    "token": req.token,
                    "env": req.env,
                    "nonce": req.nonce,
                    "exp": NSNumber(value: req.exp),
                    "sig": req.sig,
                ]
                if let topic = req.topic {
                    body["topic"] = topic
                }
                resolve(body)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    // MARK: - App-store registration groups (#344)

    @objc
    func signRegistrationGroup(_ transactions: [String], signIndexes: [NSNumber], handle: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let indexes = signIndexes.map { $0.uint32Value }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let signed = try api.signRegistrationGroup(transactions: transactions, signIndexes: indexes, handle: handle)
                resolve(signed)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func beginRecoveryKeypair(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.beginRecoveryKeypair()
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func signRecoveryGroup(_ transactions: [String], signIndexes: [NSNumber], handle: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let indexes = signIndexes.map { $0.uint32Value }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let signed = try api.signRecoveryGroup(transactions: transactions, signIndexes: indexes, handle: handle)
                resolve(signed)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func completeRecoveryKeypair(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.completeRecoveryKeypair()
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    // MARK: - Key storage (bingle_rust #385)

    @objc
    func keyStorageStatus(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let status = try api.keyStorageStatus()
                resolve([
                    "backend": status.backend == .keychain ? "keychain" : "file",
                    "device_only": status.deviceOnly,
                    "sync_choice_pending": status.syncChoicePending,
                    "phrase_backed_up": status.phraseBackedUp,
                    "reinstall_detected": status.reinstallDetected,
                    "stored_address": status.storedAddress as Any,
                    "install_count": status.installCount,
                    "last_install_at": status.lastInstallAt.map { NSNumber(value: $0) } as Any,
                ])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func setDeviceOnly(_ enabled: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.setDeviceOnly(enabled: enabled)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func markPhraseBackedUp(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.markPhraseBackedUp()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func restoreStoredKey(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.restoreStoredKey()
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func removeKeyFromDevice(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.removeKeyFromDevice()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    // MARK: - Sealed state file (#459)

    @objc
    func stateFileStatus(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                switch try api.stateFileStatus() {
                case .notLoaded: resolve("not_loaded")
                case .plain: resolve("plain")
                case .sealed: resolve("sealed")
                case .locked: resolve("locked")
                case .recoveryPhraseRequired: resolve("recovery_phrase_required")
                }
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func forgetStateKey(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.forgetStateKey()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func openStateWithRecoveryPhrase(_ phrase: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.openStateWithRecoveryPhrase(phrase: phrase)
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func exportKeypair(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let kp = try api.exportKeypair()
                resolve(["id": kp.id, "passphrase": kp.passphrase])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// One of the app's own records in the state file (issue #471): its JSON, or null when there is none.
    @objc
    func appRecord(_ name: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                resolve(try api.appRecord(name: name))
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Store an app record and save the state before resolving (issue #471).
    @objc
    func setAppRecord(_ name: String, json: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.setAppRecord(name: name, json: json)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Remove an app record and save the state (issue #471).
    @objc
    func removeAppRecord(_ name: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.removeAppRecord(name: name)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func deleteAccount(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.deleteAccount()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    // MARK: - iOS push registration (bingle_notify #i)
    //
    // Pure bridge: the raw APNs token bytes cross to Rust untouched (hex-encoding, envelope
    // building, signing, and the POST all live in Rust). The only native work here is the
    // irreducible UIKit platform calls, driven from the PushRegistrationCallback bridge below.

    @objc(requestPushRegistration:rejecter:)
    func requestPushRegistration(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        do {
            try api.requestPushRegistration()
            resolve(nil)
        } catch {
            self.rejectBingle(error, reject)
        }
    }

    @objc(registerApnsToken:resolver:rejecter:)
    func registerApnsToken(_ token: NSArray, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        // The token arrives from JS as an array of byte values (the raw Data iOS delivered). Forward
        // the bytes verbatim — no hex-encoding here. uniffi maps Rust `Vec<u8>` to Swift `Data`.
        let bytes: [UInt8] = token.compactMap { ($0 as? NSNumber)?.uint8Value }
        let data = Data(bytes)
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let accepted = try api.registerApnsToken(token: data)
                resolve(accepted)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc(apnsRegistrationFailed:resolver:rejecter:)
    func apnsRegistrationFailed(_ reason: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        api.apnsRegistrationFailed(reason: reason)
        resolve(nil)
    }

    @objc(setPushRegistrationCallback:rejecter:)
    func setPushRegistrationCallback(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let bridge = PushRegistrationCallbackBridge()
        api.setPushRegistrationCallback(callback: bridge)
        resolve(nil)
    }

    @objc
    func registerKeypair(_ handle: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.registerKeypair(handle: handle)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func addContact(_ handle: String, id: String, source: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let src: ContactSource = source == "Received" ? .received : .manual
                try api.addContact(handle: handle, id: id, source: src)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func blockContact(_ id: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.blockContact(id: id)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func unblockContact(_ id: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.unblockContact(id: id)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func removeContact(_ id: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.removeContact(id: id)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func isBlocked(_ id: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let result = try api.isBlocked(id: id)
                resolve(result)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func getContacts(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let contacts = try api.getContacts()
                resolve(contacts.map { ["handle": $0.handle, "id": $0.id, "fields": $0.fields] })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func getBlockedContacts(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let contacts = try api.getBlockedContacts()
                resolve(contacts.map { ["handle": $0.handle, "id": $0.id, "fields": $0.fields] })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    // Contacts a moderator has blocked on-chain (issue #533). May read the chain, so off the main
    // queue.
    @objc
    func getModeratorBlockedContacts(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let contacts = try api.getModeratorBlockedContacts()
                resolve(contacts.map { ["handle": $0.handle, "id": $0.id, "fields": $0.fields] })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func addMessage(_ senderHandle: String, recipientHandles: [String], timestamp: Double, text: String, cipherSuite: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.addMessage(
                    senderHandle: senderHandle,
                    recipientHandles: recipientHandles,
                    timestamp: Int64(timestamp),
                    text: text,
                    cipherSuite: cipherSuite
                )
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func getMessages(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let messages = try api.getMessages()
                resolve(messages.map {
                    [
                        // Stable identifier (issue #209), the key for updateMessageStatusById.
                        "id": $0.id,
                        "sender_handle": $0.senderHandle,
                        "recipient_handles": $0.recipientHandles,
                        "timestamp": $0.timestamp,
                        "text": $0.text,
                        "cipher_suite": $0.cipherSuite as Any,
                        // The live session's DTLS version and key exchange group (issue #773).
                        "protocol_version": $0.protocolVersion as Any,
                        "key_exchange_group": $0.keyExchangeGroup as Any,
                        "progress": $0.progress as Any,
                        "failure_reason": $0.failureReason as Any,
                        // Typed failure cause (issue #99). Without this the kind is plumbed through
                        // Rust/uniffi but never reaches JS. Serialized as the FailureKind string
                        // (null while pending/delivered); derive retryability with failureKindIsRetryable.
                        "failure_kind": $0.failureKind.map { self.failureKindToString($0) } as Any,
                        // How the message was delivered (issue #291), as the DeliveryRoute string
                        // (null while pending or failed).
                        "delivery_route": $0.deliveryRoute.map { BingleJsiBridge.deliveryRouteToString($0) } as Any,
                        // Store-and-forward fields (issue #204), null for a live message (issue #210).
                        "sent_time": $0.sentTime as Any,
                        "delivered_time": $0.deliveredTime as Any,
                        "signature": $0.signature as Any,
                    ] as [String: Any]
                })
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func queueMessage(_ recipientHandles: [String], text: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.queueMessage(recipientHandles: recipientHandles, text: text)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func updateMessageStatus(_ timestamp: Double, progress: Double, failureReason: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.updateMessageStatus(timestamp: Int64(timestamp), progress: Float(progress), failureReason: failureReason)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Update the status of the message with this id (issue #209). Replaces the deprecated
    /// timestamp-keyed updateMessageStatus.
    @objc
    func updateMessageStatusById(_ id: String, progress: Double, failureReason: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.updateMessageStatusById(id: id, progress: Float(progress), failureReason: failureReason)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func processSendQueue(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let messages = try api.getMessages()
                var processed = 0
                for msg in messages where (msg.progress ?? 1.0) < 1.0 {
                    let bingleMsg = BingleMessage(
                        app: nil, type: nil, tag: nil, responseTag: nil,
                        text: msg.text, data: nil, cipherSuite: nil
                    )
                    var allSuccess = true
                    var lastError: String? = nil
                    for handle in msg.recipientHandles {
                        do {
                            _ = try api.sendMessageToHandle(handle: handle, message: bingleMsg)
                        } catch {
                            allSuccess = false
                            lastError = "\(error)"
                            break
                        }
                    }
                    if allSuccess {
                        try api.updateMessageStatus(timestamp: msg.timestamp, progress: 1.0, failureReason: nil)
                    } else if let err = lastError {
                        try api.updateMessageStatus(timestamp: msg.timestamp, progress: 1.0, failureReason: err)
                    }
                    processed += 1
                }
                resolve(processed)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Set the store-and-forward send/receive gates on the running session (Settings screen, issue
    /// #242). Bridged to JS in issue #301.
    @objc
    func setStoreAndForward(_ send: Bool, receive: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.setStoreAndForward(send: send, receive: receive)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Set the give-up notify nudge and its gateway URL on the running session (issue #242).
    /// Bridged to JS in issue #301.
    @objc
    func setNotify(_ enabled: Bool, gatewayUrl: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.setNotify(enabled: enabled, gatewayUrl: gatewayUrl)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// Switch the moderator blocklist on or off on the running session (issue #531).
    @objc
    func setGlobalBlock(_ enabled: Bool, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.setGlobalBlock(enabled: enabled)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// The current effective messaging settings, for the Settings screen to render live state
    /// (issue #242). Bridged to JS in issue #301.
    @objc
    func messagingSettings(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let settings = try api.messagingSettings()
                resolve([
                    "store_and_forward_send": settings.storeAndForwardSend,
                    "store_and_forward_receive": settings.storeAndForwardReceive,
                    "notify_on_giveup": settings.notifyOnGiveup,
                    "notify_gateway_url": settings.notifyGatewayUrl as Any,
                    "global_block": settings.globalBlock as Any,
                ])
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func keypairStatus(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let status = try api.keypairStatus()
                resolve(self.keypairStatusToDict(status))
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func save(_ path: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.save(path: path)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func load(_ path: String, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.load(path: path)
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func start(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.start()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    /// App lifecycle: the host app calls this when it comes to the foreground. Refreshes the relay
    /// registration (issue #50) and polls the store-and-forward Mailbox, then keeps a backstop poll
    /// running while foregrounded (issue #215). Not previously bridged to JS (issue #210).
    @objc
    func foregrounding(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            resolve(nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            api.foregrounding()
            resolve(nil)
        }
    }

    /// App lifecycle: the host app calls this when it goes to the background. Stops the backstop
    /// Mailbox poll (issue #215) and hands undelivered messages to the Mailbox (issue #352). iOS
    /// suspends a backgrounded app within seconds, so this holds a background task until the
    /// hand-off returns (bounded on the Rust side), or until iOS says the time is up.
    @objc
    func backgrounding(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            resolve(nil)
            return
        }
        let task = BackgroundTask.begin(name: "bingle.backgrounding")
        DispatchQueue.global(qos: .userInitiated).async {
            api.backgrounding()
            task.end()
            resolve(nil)
        }
    }

    /// The host app calls this when the device's network changes (issue #526). The engine
    /// rediscovers the NAT64 prefix and re-resolves the STUN servers in the background; a burst of
    /// calls is debounced on the Rust side. Resolves when not initialized, as there is nothing to
    /// rediscover.
    @objc
    func networkChange(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            resolve(nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.networkChange()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func stop(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            resolve(nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                try api.stop()
                resolve(nil)
            } catch {
                self.rejectBingle(error, reject)
            }
        }
    }

    @objc
    func isStarted(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            let result = api.isStarted()
            resolve(result)
        }
    }

    @objc(setLogCallback:resolver:rejecter:)
    func setLogCallback(_ logLevel: String?, resolver resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        let bridge = LogCallbackBridge(emitter: self)
        // setLogCallback works before init — it sets a global log callback.
        // If the API is already initialized, also register on the instance;
        // otherwise use the free function so logs during init are captured.
        if let api = apiInstance {
            api.setLogCallback(callback: bridge)
        } else {
            setLogCallbackGlobal(callback: bridge, logLevel: logLevel)
        }
        resolve(nil)
    }

    @objc(setMessageCallback:rejecter:)
    func setMessageCallback(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let bridge = MessageCallbackBridge(emitter: self)
        api.setMessageCallback(callback: bridge)
        resolve(nil)
    }

    @objc(setListeningCallback:rejecter:)
    func setListeningCallback(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let bridge = ListeningCallbackBridge(emitter: self)
        api.setListeningCallback(callback: bridge)
        resolve(nil)
    }

    @objc(setMailboxCheckCallback:rejecter:)
    func setMailboxCheckCallback(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let api = apiInstance else {
            reject("BINGLE_NOT_INITIALIZED", "BingleJsi not initialized. Call init first.", nil)
            return
        }
        let bridge = MailboxCheckCallbackBridge(emitter: self)
        api.setMailboxCheckCallback(callback: bridge)
        resolve(nil)
    }

    // MARK: - Helper conversions

    private func dictToMessage(_ dict: NSDictionary) -> BingleMessage {
        return BingleMessage(
            app: dict["app"] as? String,
            type: dict["type"] as? String,
            tag: dict["tag"] as? String,
            responseTag: dict["response_tag"] as? String,
            text: dict["text"] as? String,
            data: dict["data"] as? String,
            cipherSuite: dict["cipher_suite"] as? String
        )
    }

    private func messageToDict(_ msg: BingleMessage) -> [String: Any?] {
        return [
            "app": msg.app,
            "type": msg.type,
            "tag": msg.tag,
            "response_tag": msg.responseTag,
            "text": msg.text,
            "data": msg.data,
            "cipher_suite": msg.cipherSuite,
        ]
    }

    private func natTypeToString(_ natType: NatType) -> String {
        switch natType {
        case .unknown: return "Unknown"
        case .noConnection: return "NoConnection"
        case .symmetric: return "Symmetric"
        case .restricted: return "Restricted"
        case .fullCone: return "FullCone"
        }
    }

    /// IPv6 reachability, reported beside the IPv4 NAT type (bingle_rust #498).
    private func natTypeV6ToString(_ natTypeV6: NatTypeV6) -> String {
        switch natTypeV6 {
        case NatTypeV6.unknown: return "Unknown"
        case NatTypeV6.none: return "None"
        case NatTypeV6.noConnection: return "NoConnection"
        case NatTypeV6.openFirewalled: return "OpenFirewalled"
        case NatTypeV6.open: return "Open"
        }
    }

    /// The IP families the node can be reached over now (bingle_rust #601).
    private func ipFamilyInUseToString(_ family: IpFamilyInUse) -> String {
        switch family {
        case IpFamilyInUse.none: return "None"
        case IpFamilyInUse.v4: return "V4"
        case IpFamilyInUse.v6: return "V6"
        case IpFamilyInUse.both: return "Both"
        }
    }

    /// The dictionary `keypairStatus` and `inspectPassphrase` resolve with (KeypairStatusResponse in
    /// ts/NativeBingleJsi.ts).
    private func keypairStatusToDict(_ status: KeypairStatusResponse) -> [String: Any] {
        return [
            "status": keypairStatusToString(status.status),
            "id": status.id as Any,
            "handle": status.handle as Any,
            "required_algo": status.requiredAlgo as Any,
            "stale": status.stale,
        ]
    }

    private func keypairStatusToString(_ status: KeypairStatus) -> String {
        switch status {
        case .none: return "None"
        case .unfunded: return "Unfunded"
        case .funded: return "Funded"
        case .active: return "Active"
        case .upgradeRequired: return "UpgradeRequired"
        }
    }

    // MARK: - Errors (bingle_rust #470)

    /// The structured form of an error, sent to JavaScript as `error.userInfo`: `kind` is the
    /// `BingleJsiError` variant name, plus that variant's fields under their camelCase names. Any
    /// other error is `kind: "Unknown"`. Matches `BingleJsiErrorInfo` in ts/index.ts and the Android
    /// bridge's `BingleJsiErrors.info`.
    func bingleErrorInfo(_ error: Error) -> [String: Any] {
        guard let engineError = error as? BingleJsiError else {
            return ["kind": "Unknown"]
        }
        // bingle-error-kinds:begin
        switch engineError {
        case let .NotFound(reason): return ["kind": "NotFound", "reason": reason]
        case let .InvalidRequest(reason): return ["kind": "InvalidRequest", "reason": reason]
        case let .NotImplemented(reason): return ["kind": "NotImplemented", "reason": reason]
        case let .InternalError(reason): return ["kind": "InternalError", "reason": reason]
        case let .NoBlockchain(reason): return ["kind": "NoBlockchain", "reason": reason]
        case let .Retryable(reason): return ["kind": "Retryable", "reason": reason]
        case let .HandleTaken(reason): return ["kind": "HandleTaken", "reason": reason]
        case let .KeyStorageUnavailable(reason): return ["kind": "KeyStorageUnavailable", "reason": reason]
        case let .StateLocked(reason): return ["kind": "StateLocked", "reason": reason]
        case let .RecoveryPhraseRequired(reason): return ["kind": "RecoveryPhraseRequired", "reason": reason]
        case let .SyncedKeyWouldBeReplaced(storedAddress):
            return ["kind": "SyncedKeyWouldBeReplaced", "storedAddress": storedAddress]
        case let .SendFailed(failureKind, reason):
            return ["kind": "SendFailed", "failureKind": failureKindToString(failureKind), "reason": reason]
        }
        // bingle-error-kinds:end
    }

    /// Reject a promise for a failed call. `code` and the message are as before (the message is
    /// Swift's description of the error); the error passed on carries `bingleErrorInfo` as its
    /// `userInfo`, which React Native exposes as `error.userInfo` (bingle_rust #470).
    func rejectBingle(
        _ error: Error,
        _ reject: RCTPromiseRejectBlock,
        code: String = "BINGLE_ERROR",
        messagePrefix: String = ""
    ) {
        let structured = NSError(domain: "BingleJsi", code: 0, userInfo: bingleErrorInfo(error))
        reject(code, messagePrefix + "\(error)", structured)
    }

    /// Map the typed send-failure cause (issue #99) to the FailureKind string the TypeScript layer
    /// expects (matches the `FailureKind` union in ts/NativeBingleJsi.ts).
    private func failureKindToString(_ kind: FailureKind) -> String {
        switch kind {
        case .handleNotFound: return "HandleNotFound"
        case .handleLookupFailed: return "HandleLookupFailed"
        case .recipientNotAdvertised: return "RecipientNotAdvertised"
        case .invalidRecipientId: return "InvalidRecipientId"
        case .noRelayAvailable: return "NoRelayAvailable"
        case .relayAllocationFailed: return "RelayAllocationFailed"
        case .peerUnreachable: return "PeerUnreachable"
        case .sendBackoff: return "SendBackoff"
        case .noResponse: return "NoResponse"
        case .malformedAdvert: return "MalformedAdvert"
        case .protocolError: return "ProtocolError"
        case .notReady: return "NotReady"
        case .unknown: return "Unknown"
        }
    }

    /// Serialize a `DeliveryRoute` to the string the TypeScript `DeliveryRoute` union expects
    /// (issue #291). Internal so the `onMessage` bridge can use it too (issue #307).
    static func deliveryRouteToString(_ route: DeliveryRoute) -> String {
        switch route {
        case .direct: return "Direct"
        case .storeAndForward: return "StoreAndForward"
        }
    }
}

/// Bridges uniffi's LogCallback to RCTEventEmitter events.
///
/// Each `onLog` invocation sends an "onLog" event with timestamp, level, and message
/// to the JS layer via React Native's event emitter infrastructure.
class LogCallbackBridge: LogCallback {
    private weak var emitter: RCTEventEmitter?

    init(emitter: RCTEventEmitter) {
        self.emitter = emitter
    }

    func onLog(timestamp: Int64, level: String, message: String) {
        emitter?.sendEvent(withName: "onLog", body: [
            "timestamp": timestamp,
            "level": level,
            "message": message,
        ])
    }
}

/// Bridges uniffi's MessageCallback to RCTEventEmitter events.
///
/// Each `onMessage` invocation sends an "onMessage" event with senderId,
/// senderHandle, and the message fields to the JS layer via React Native's
/// event emitter infrastructure.
class MessageCallbackBridge: MessageCallback {
    private weak var emitter: RCTEventEmitter?

    init(emitter: RCTEventEmitter) {
        self.emitter = emitter
    }

    func onMessage(senderId: String, senderHandle: String, message: BingleMessage) {
        emitter?.sendEvent(withName: "onMessage", body: [
            "sender_id": senderId,
            "sender_handle": senderHandle,
            "message": [
                "app": message.app as Any,
                "type": message.type as Any,
                "tag": message.tag as Any,
                "response_tag": message.responseTag as Any,
                "text": message.text as Any,
                "data": message.data as Any,
                "cipher_suite": message.cipherSuite as Any,
                // The live session's DTLS version and key exchange group (issue #773).
                "protocol_version": message.protocolVersion as Any,
                "key_exchange_group": message.keyExchangeGroup as Any,
                // Stored id, route and Mailbox read time (issue #307); set for a store-and-forward
                // message read by the Mailbox poller, route `Direct` for a live delivery.
                "id": message.id as Any,
                "delivery_route": message.deliveryRoute.map { BingleJsiBridge.deliveryRouteToString($0) } as Any,
                "delivered_time": message.deliveredTime as Any,
            ],
        ])
    }
}

/// Bridges uniffi's ListeningCallback to RCTEventEmitter events.
///
/// Each `onListening` invocation sends an "onListening" event with listening
/// state, the IPv4 NAT type, the IPv6 reachability (bingle_rust #498), the IP
/// families in use and whether IPv4 goes through NAT64 (bingle_rust #601) to the
/// JS layer via React Native's event emitter infrastructure.
class ListeningCallbackBridge: ListeningCallback {
    private weak var emitter: RCTEventEmitter?

    init(emitter: RCTEventEmitter) {
        self.emitter = emitter
    }

    func onListening(listening: Bool, natType: String, natTypeV6: String, ipFamilyInUse: String, ipv4ViaNat64: Bool) {
        emitter?.sendEvent(withName: "onListening", body: [
            "listening": listening,
            "nat_type": natType,
            "nat_type_v6": natTypeV6,
            "ip_family_in_use": ipFamilyInUse,
            "ipv4_via_nat64": ipv4ViaNat64,
        ])
    }
}

/// Bridges uniffi's MailboxCheckCallback to RCTEventEmitter events (issue #358).
///
/// Each `onMailboxChecked` invocation sends an "onMailboxChecked" event with the
/// number of messages the store-and-forward Mailbox check read. Each
/// `onMailboxProgress` invocation sends an "onMailboxProgress" event with the
/// check's stage ("connecting", "reading" or "unreachable"), the messages read so
/// far, and for "unreachable" the seconds until the retry (bingle_rust #447).
class MailboxCheckCallbackBridge: MailboxCheckCallback {
    private weak var emitter: RCTEventEmitter?

    init(emitter: RCTEventEmitter) {
        self.emitter = emitter
    }

    func onMailboxChecked(read: UInt32) {
        emitter?.sendEvent(withName: "onMailboxChecked", body: [
            "read": read,
        ])
    }

    func onMailboxProgress(stage: MailboxCheckStage, read: UInt32, retryInSecs: UInt32?) {
        let stageName: String
        switch stage {
        case .connecting: stageName = "connecting"
        case .reading: stageName = "reading"
        case .unreachable: stageName = "unreachable"
        }
        var body: [String: Any] = [
            "stage": stageName,
            "read": read,
        ]
        if let retryInSecs = retryInSecs {
            body["retry_in_secs"] = retryInSecs
        }
        emitter?.sendEvent(withName: "onMailboxProgress", body: body)
    }
}

/// Bridges uniffi's PushRegistrationCallback to the iOS platform registration calls.
///
/// When Rust asks the host to register (via `requestPushRegistration`), this performs the only two
/// UIKit calls that cannot live in Rust: request notification permission, then
/// `registerForRemoteNotifications()`. The resulting token is delivered by iOS to the app's
/// AppDelegate, which forwards the raw bytes back through `registerApnsToken` — there is no other
/// logic here.
class PushRegistrationCallbackBridge: PushRegistrationCallback {
    func onRequestRegistration() {
        DispatchQueue.main.async {
            UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { granted, _ in
                guard granted else { return }
                DispatchQueue.main.async {
                    UIApplication.shared.registerForRemoteNotifications()
                }
            }
        }
    }
}

/// A UIKit background task that is ended exactly once: by `end()` when the work finishes, or by
/// the expiration handler when iOS runs out of background time first (issue #352).
///
/// How long iOS lets the task run is not guaranteed or documented as a fixed number. Since iOS 13
/// it is about 30 seconds after the app enters the background (it was up to about 3 minutes
/// before then), and iOS may give less under load. The time left is reported by
/// `UIApplication.shared.backgroundTimeRemaining`. iOS calls the expiration handler shortly before
/// the time runs out; a task still open after that gets the app killed, which is why the handler
/// ends it. The Rust side bounds the hand-off at `BACKGROUND_FLUSH_TIMEOUT` (20 seconds) to finish
/// inside that window.
final class BackgroundTask {
    private let lock = NSLock()
    private var identifier: UIBackgroundTaskIdentifier = .invalid

    static func begin(name: String) -> BackgroundTask {
        let task = BackgroundTask()
        let identifier = UIApplication.shared.beginBackgroundTask(withName: name) { [weak task] in
            task?.end()
        }
        task.lock.lock()
        task.identifier = identifier
        task.lock.unlock()
        return task
    }

    func end() {
        lock.lock()
        let identifier = self.identifier
        self.identifier = .invalid
        lock.unlock()
        if identifier != .invalid {
            UIApplication.shared.endBackgroundTask(identifier)
        }
    }
}
