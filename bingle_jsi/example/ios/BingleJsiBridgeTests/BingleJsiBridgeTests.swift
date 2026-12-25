import XCTest
@testable import bingle_jsiFFI

/// A spy subclass of BingleJsiBridge that captures sendEvent calls for testing.
final class SpyBingleJsiBridge: BingleJsiBridge {
    var capturedEvents: [(name: String, body: Any?)] = []

    override func sendEvent(withName name: String!, body: Any!) {
        capturedEvents.append((name: name, body: body))
    }
}

/// XCTests for BingleJsiBridge, exercising the Swift bridge logic using a MockBingleJsiApi.
/// These tests verify that each bridge method correctly delegates to the API, maps parameters,
/// and resolves/rejects promises appropriately — without requiring a running React Native app.
final class BingleJsiBridgeTests: XCTestCase {

    var bridge: SpyBingleJsiBridge!
    var mockApi: MockBingleJsiApi!

    override func setUp() {
        super.setUp()
        bridge = SpyBingleJsiBridge()
        mockApi = MockBingleJsiApi()
        bridge.injectApi(mockApi)
    }

    override func tearDown() {
        bridge = nil
        mockApi = nil
        super.tearDown()
    }

    // MARK: - handleLookup

    func testHandleLookup_resolvesWithExpectedUserId() {
        mockApi.handleLookupResult = "user-abc-123"
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.handleLookup(
            "alice",
            resolver: { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? String, "user-abc-123")
        XCTAssertEqual(mockApi.handleLookupCalls, ["alice"])
    }

    func testHandleLookup_rejectsOnApiError() {
        mockApi.handleLookupError = NSError(domain: "test", code: 42, userInfo: [NSLocalizedDescriptionKey: "lookup failed"])
        let expectation = self.expectation(description: "reject called")
        var rejectedCode: String?

        bridge.handleLookup(
            "bob",
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                rejectedCode = code
                expectation.fulfill()
            }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(rejectedCode, "BINGLE_ERROR")
    }

    func testHandleLookup_notInitialized_rejectsWithCorrectCode() {
        let uninitBridge = BingleJsiBridge()
        let expectation = self.expectation(description: "reject called")
        var rejectedCode: String?

        uninitBridge.handleLookup(
            "carol",
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                rejectedCode = code
                expectation.fulfill()
            }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(rejectedCode, "BINGLE_NOT_INITIALIZED")
    }

    // MARK: - sendMessageToId

    func testSendMessageToId_resolvesAndRecordsCall() {
        mockApi.sendMessageToIdResult = true
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.sendMessageToId(
            "user-xyz",
            message: ["text": "hello", "app": "testapp"] as NSDictionary,
            resolver: { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? Bool, true)
        XCTAssertEqual(mockApi.sendMessageToIdCalls.count, 1)
        let call = mockApi.sendMessageToIdCalls[0]
        XCTAssertEqual(call.userId, "user-xyz")
        XCTAssertEqual(call.message.text, "hello")
        XCTAssertEqual(call.message.app, "testapp")
    }

    func testSendMessageToId_mapsAllMessageFields() {
        let expectation = self.expectation(description: "resolve called")

        bridge.sendMessageToId(
            "user-xyz",
            message: [
                "text": "body",
                "app": "myapp",
                "type": "chat",
                "tag": "t1",
                "response_tag": "rt1",
                "data": "base64data",
                "cipher_suite": "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            ] as NSDictionary,
            resolver: { _ in expectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.sendMessageToIdCalls.count, 1)
        let msg = mockApi.sendMessageToIdCalls[0].message
        XCTAssertEqual(msg.text, "body")
        XCTAssertEqual(msg.app, "myapp")
        XCTAssertEqual(msg.type, "chat")
        XCTAssertEqual(msg.tag, "t1")
        XCTAssertEqual(msg.responseTag, "rt1")
        XCTAssertEqual(msg.data, "base64data")
        XCTAssertEqual(msg.cipherSuite, "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256")
    }

    func testSendMessageToId_rejectsOnApiError() {
        mockApi.sendMessageToIdError = NSError(domain: "test", code: 1, userInfo: [NSLocalizedDescriptionKey: "send failed"])
        let expectation = self.expectation(description: "reject called")
        var rejectedCode: String?

        bridge.sendMessageToId(
            "user-xyz",
            message: ["text": "hi"] as NSDictionary,
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                rejectedCode = code
                expectation.fulfill()
            }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(rejectedCode, "BINGLE_ERROR")
    }

    func testSendMessageToId_notInitialized_rejectsWithCorrectCode() {
        let uninitBridge = BingleJsiBridge()
        let expectation = self.expectation(description: "reject called")
        var rejectedCode: String?

        uninitBridge.sendMessageToId(
            "user-xyz",
            message: [:] as NSDictionary,
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                rejectedCode = code
                expectation.fulfill()
            }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(rejectedCode, "BINGLE_NOT_INITIALIZED")
    }

    // MARK: - sendMessageToHandle

    func testSendMessageToHandle_resolvesAndRecordsCall() {
        mockApi.sendMessageToHandleResult = true
        let expectation = self.expectation(description: "resolve called")

        bridge.sendMessageToHandle(
            "alice",
            message: ["text": "hey alice"] as NSDictionary,
            resolver: { _ in expectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.sendMessageToHandleCalls.count, 1)
        XCTAssertEqual(mockApi.sendMessageToHandleCalls[0].handle, "alice")
        XCTAssertEqual(mockApi.sendMessageToHandleCalls[0].message.text, "hey alice")
    }

    // MARK: - version

    func testVersion_resolvesWithVersionInfo() {
        mockApi.versionResult = VersionInfo(
            version: "1.2.3",
            gitSha: "deadbeef",
            buildTimestamp: "2024-06-01T12:00:00Z",
            buildNumber: "42"
        )
        let expectation = self.expectation(description: "resolve called")
        var resolvedDict: [String: Any]?

        bridge.version(
            { value in
                resolvedDict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        let dict = resolvedDict
        XCTAssertNotNil(dict)
        XCTAssertEqual(dict?["version"] as? String, "1.2.3")
        XCTAssertEqual(dict?["git_sha"] as? String, "deadbeef")
        XCTAssertEqual(dict?["build_number"] as? String, "42")
        XCTAssertEqual(dict?["build_timestamp"] as? String, "2024-06-01T12:00:00Z")
    }

    // MARK: - isStarted

    func testIsStarted_resolvesWithTrueWhenStarted() {
        mockApi.isStartedResult = true
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.isStarted(
            { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? Bool, true)
        XCTAssertTrue(mockApi.isStartedCalled)
    }

    func testIsStarted_resolvesWithFalseWhenNotStarted() {
        mockApi.isStartedResult = false
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.isStarted(
            { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? Bool, false)
    }

    // MARK: - start

    func testStart_callsApiStart() {
        let expectation = self.expectation(description: "resolve called")

        bridge.start(
            { _ in expectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertTrue(mockApi.startCalled)
    }

    // MARK: - setMessageCallback

    func testSetMessageCallback_registersCallback() {
        let expectation = self.expectation(description: "resolve called")

        bridge.setMessageCallback(
            { _ in expectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertNotNil(mockApi.messageCallback)
    }

    func testSetMessageCallback_deliversMessageToEventEmitter() {
        let callbackExpectation = self.expectation(description: "setMessageCallback resolved")

        bridge.setMessageCallback(
            { _ in callbackExpectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        guard let callback = mockApi.messageCallback else {
            XCTFail("messageCallback was not registered")
            return
        }

        let inboundMessage = BingleMessage(
            app: "chat",
            type: "text",
            tag: "tag1",
            responseTag: nil,
            text: "Hello from peer",
            data: nil,
            cipherSuite: "TLS_AES_256_GCM_SHA384"
        )
        callback.onMessage(senderId: "peer-user-id", senderHandle: "peer-handle", message: inboundMessage)

        XCTAssertEqual(bridge.capturedEvents.count, 1)
        let event = bridge.capturedEvents[0]
        XCTAssertEqual(event.name, "onMessage")
        let body = event.body as? [String: Any]
        XCTAssertNotNil(body)
        XCTAssertEqual(body?["sender_id"] as? String, "peer-user-id")
        XCTAssertEqual(body?["sender_handle"] as? String, "peer-handle")
        let msg = body?["message"] as? [String: Any]
        XCTAssertNotNil(msg)
        XCTAssertEqual(msg?["text"] as? String, "Hello from peer")
        XCTAssertEqual(msg?["app"] as? String, "chat")
        XCTAssertEqual(msg?["cipher_suite"] as? String, "TLS_AES_256_GCM_SHA384")
    }

    /// A store-and-forward message from the Mailbox poller carries its stored id, route and read
    /// time through the `onMessage` event (issue #307).
    func testMessageCallback_carriesMailboxFields() {
        let callbackExpectation = self.expectation(description: "setMessageCallback resolved")
        bridge.setMessageCallback(
            { _ in callbackExpectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        guard let callback = mockApi.messageCallback else {
            XCTFail("messageCallback was not registered")
            return
        }

        let mailboxMessage = BingleMessage(
            app: nil,
            type: nil,
            tag: nil,
            responseTag: nil,
            text: "Held for you",
            data: nil,
            cipherSuite: nil,
            id: "0042",
            deliveryRoute: .storeAndForward,
            deliveredTime: 1_700_000_050_000
        )
        callback.onMessage(senderId: "", senderHandle: "alice", message: mailboxMessage)

        let msg = (bridge.capturedEvents.last?.body as? [String: Any])?["message"] as? [String: Any]
        XCTAssertEqual(msg?["id"] as? String, "0042")
        XCTAssertEqual(msg?["delivery_route"] as? String, "StoreAndForward")
        XCTAssertEqual(msg?["delivered_time"] as? Int64, 1_700_000_050_000)
    }

    // MARK: - keypairStatus

    func testKeypairStatus_resolvesWithExpectedFields() {
        mockApi.keypairStatusResult = KeypairStatusResponse(
            status: .active, id: "test-id", handle: "test-handle", requiredAlgo: nil, stale: false
        )
        let expectation = self.expectation(description: "resolve called")
        var resolvedDict: [String: Any]?

        bridge.keypairStatus(
            { value in
                resolvedDict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        let dict = resolvedDict
        XCTAssertNotNil(dict)
        XCTAssertEqual(dict?["status"] as? String, "Active")
        XCTAssertEqual(dict?["id"] as? String, "test-id")
        XCTAssertEqual(dict?["handle"] as? String, "test-handle")
    }

    // MARK: - Mailbox check callback (issues #358, bingle_rust #447)

    /// Register the Mailbox check callback through the bridge and return what the mock received.
    private func registeredMailboxCheckCallback() -> MailboxCheckCallback? {
        let registered = self.expectation(description: "setMailboxCheckCallback resolved")
        bridge.setMailboxCheckCallback(
            { _ in registered.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        return mockApi.mailboxCheckCallback
    }

    func testMailboxCheckCallback_emitsOnMailboxChecked() {
        guard let callback = registeredMailboxCheckCallback() else {
            XCTFail("mailboxCheckCallback was not registered")
            return
        }

        callback.onMailboxChecked(read: 2)

        XCTAssertEqual(bridge.capturedEvents.count, 1)
        XCTAssertEqual(bridge.capturedEvents[0].name, "onMailboxChecked")
        let body = bridge.capturedEvents[0].body as? [String: Any]
        XCTAssertEqual(body?["read"] as? UInt32, 2)
    }

    /// Each stage is sent as a lower-case name with the messages read so far; only "unreachable"
    /// carries the retry delay (bingle_rust #447).
    func testMailboxCheckCallback_emitsOnMailboxProgress() {
        guard let callback = registeredMailboxCheckCallback() else {
            XCTFail("mailboxCheckCallback was not registered")
            return
        }

        callback.onMailboxProgress(stage: .connecting, read: 0, retryInSecs: nil)
        callback.onMailboxProgress(stage: .reading, read: 1, retryInSecs: nil)
        callback.onMailboxProgress(stage: .unreachable, read: 1, retryInSecs: 10)

        XCTAssertEqual(bridge.capturedEvents.map { $0.name }, Array(repeating: "onMailboxProgress", count: 3))
        let bodies = bridge.capturedEvents.map { $0.body as? [String: Any] }
        XCTAssertEqual(bodies[0]?["stage"] as? String, "connecting")
        XCTAssertEqual(bodies[0]?["read"] as? UInt32, 0)
        XCTAssertNil(bodies[0]?["retry_in_secs"])
        XCTAssertEqual(bodies[1]?["stage"] as? String, "reading")
        XCTAssertEqual(bodies[1]?["read"] as? UInt32, 1)
        XCTAssertNil(bodies[1]?["retry_in_secs"])
        XCTAssertEqual(bodies[2]?["stage"] as? String, "unreachable")
        XCTAssertEqual(bodies[2]?["retry_in_secs"] as? UInt32, 10)
    }

    func testSupportedEvents_includesOnMailboxProgress() {
        XCTAssertTrue(bridge.supportedEvents().contains("onMailboxProgress"))
    }

    // MARK: - inspectPassphrase

    func testInspectPassphrase_resolvesWithStatusFields() {
        mockApi.keypairStatusResult = KeypairStatusResponse(
            status: .unfunded, id: "inspected-id", handle: nil, requiredAlgo: 0.5, stale: false
        )
        let expectation = self.expectation(description: "resolve called")
        var resolvedDict: [String: Any]?

        bridge.inspectPassphrase(
            "a recovery phrase",
            resolver: { value in
                resolvedDict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedDict?["status"] as? String, "Unfunded")
        XCTAssertEqual(resolvedDict?["id"] as? String, "inspected-id")
        XCTAssertEqual(resolvedDict?["stale"] as? Bool, false)
    }

    // MARK: - getNatType

    func testGetNatType_resolvesWithNatTypeString() {
        mockApi.natTypeResult = NatTypeResponse(natType: .symmetric, natTypeV6: NatTypeV6.openFirewalled, ipFamilyInUse: IpFamilyInUse.v6, ipv4ViaNat64: true)
        let expectation = self.expectation(description: "resolve called")
        var resolvedDict: [String: Any]?

        bridge.getNatType(
            { value in
                resolvedDict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedDict?["nat_type"] as? String, "Symmetric")
        XCTAssertEqual(resolvedDict?["nat_type_v6"] as? String, "OpenFirewalled")
        XCTAssertEqual(resolvedDict?["ip_family_in_use"] as? String, "V6")
        XCTAssertEqual(resolvedDict?["ipv4_via_nat64"] as? Bool, true)
    }

    // MARK: - generateKeypair

    func testGenerateKeypair_resolvesWithKeypairFields() {
        mockApi.keypairResult = Keypair(id: "gen-id-42", passphrase: "gen-passphrase-42")
        let expectation = self.expectation(description: "resolve called")
        var resolvedDict: [String: Any]?

        bridge.generateKeypair(
            { value in
                resolvedDict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedDict?["id"] as? String, "gen-id-42")
        XCTAssertEqual(resolvedDict?["passphrase"] as? String, "gen-passphrase-42")
    }

    func testReplacingVariants_passTheArgument() {
        let generated = self.expectation(description: "generateKeypairReplacing resolved")
        bridge.generateKeypairReplacing(
            true,
            resolver: { _ in generated.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        let imported = self.expectation(description: "importKeypairReplacing resolved")
        bridge.importKeypairReplacing(
            "twenty five words",
            replaceSyncedKey: false,
            resolver: { _ in imported.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.generateReplaceSyncedKeyArgs, [true])
        XCTAssertEqual(mockApi.importReplaceSyncedKeyArgs, [false])
    }

    func testReplacing_rejectionNamesTheSyncedKeyAndItsAddress() {
        mockApi.replacingError = BingleJsiError.SyncedKeyWouldBeReplaced(storedAddress: "STORED_ADDR")
        let rejected = self.expectation(description: "generateKeypairReplacing rejected")
        bridge.generateKeypairReplacing(
            false,
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, message, _ in
                XCTAssertEqual(code, "BINGLE_ERROR")
                XCTAssertTrue(message?.contains("SyncedKeyWouldBeReplaced") ?? false)
                XCTAssertTrue(message?.contains("STORED_ADDR") ?? false)
                rejected.fulfill()
            }
        )
        waitForExpectations(timeout: 2.0)
    }

    // MARK: - isBlocked

    func testIsBlocked_resolvesWithFalseByDefault() {
        mockApi.isBlockedResult = false
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.isBlocked(
            "some-user-id",
            resolver: { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? Bool, false)
    }

    func testIsBlocked_resolvesWithTrueForBlockedContact() {
        mockApi.isBlockedResult = true
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.isBlocked(
            "blocked-user-id",
            resolver: { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedValue as? Bool, true)
    }

    // MARK: - queueMessage

    func testQueueMessage_callsApiWithCorrectArgs() {
        let expectation = self.expectation(description: "resolve called")
        var resolvedValue: Any?

        bridge.queueMessage(
            ["alice", "bob"],
            text: "hello queue",
            resolver: { value in
                resolvedValue = value
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertNil(resolvedValue)
        XCTAssertEqual(mockApi.queueMessageCalls.count, 1)
        XCTAssertEqual(mockApi.queueMessageCalls[0].recipientHandles, ["alice", "bob"])
        XCTAssertEqual(mockApi.queueMessageCalls[0].text, "hello queue")
    }

    func testQueueMessage_appearsInGetMessagesWithZeroProgress() {
        mockApi.nextQueueTimestamp = 1700001000

        let queueExp = expectation(description: "queueMessage resolves")
        bridge.queueMessage(
            ["alice"],
            text: "outbound",
            resolver: { _ in queueExp.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        let getExp = expectation(description: "getMessages resolves")
        var messages: [[String: Any]]?
        bridge.getMessages(
            { value in
                messages = value as? [[String: Any]]
                getExp.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        XCTAssertEqual(messages?.count, 1)
        let msg = messages?[0]
        XCTAssertEqual(msg?["recipient_handles"] as? [String], ["alice"])
        XCTAssertEqual(msg?["text"] as? String, "outbound")
        XCTAssertEqual(msg?["progress"] as? Float, 0.0)
        XCTAssertNil(msg?["failure_reason"] as? String)
    }

    func testProcessSendQueue_callsSendMessageToHandleAndUpdatesProgress() {
        mockApi.nextQueueTimestamp = 1700003000

        let queueExp = expectation(description: "queueMessage resolves")
        bridge.queueMessage(
            ["alice"],
            text: "queued text",
            resolver: { _ in queueExp.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        let sendExp = expectation(description: "processSendQueue resolves")
        var processedCount: Any?
        bridge.processSendQueue(
            { value in
                processedCount = value
                sendExp.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        XCTAssertEqual(processedCount as? Int, 1)
        XCTAssertEqual(mockApi.sendMessageToHandleCalls.count, 1)
        XCTAssertEqual(mockApi.sendMessageToHandleCalls[0].handle, "alice")
        XCTAssertEqual(mockApi.sendMessageToHandleCalls[0].message.text, "queued text")
        XCTAssertEqual(mockApi.updateMessageStatusCalls.count, 1)
        XCTAssertEqual(mockApi.updateMessageStatusCalls[0].timestamp, mockApi.nextQueueTimestamp)
        XCTAssertEqual(mockApi.updateMessageStatusCalls[0].progress, 1.0)
        XCTAssertNil(mockApi.updateMessageStatusCalls[0].failureReason)
    }

    func testSendingLoop_updatesProgressAndSuccessInQueue() {
        mockApi.nextQueueTimestamp = 1700002000

        let queueExp = expectation(description: "queueMessage resolves")
        bridge.queueMessage(
            ["bob"],
            text: "test message",
            resolver: { _ in queueExp.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        // simulate the background sender completing successfully
        let updateExp = expectation(description: "updateMessageStatus resolves")
        bridge.updateMessageStatus(
            Double(mockApi.nextQueueTimestamp),
            progress: 1.0,
            failureReason: nil,
            resolver: { _ in updateExp.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        let getExp = expectation(description: "getMessages resolves")
        var messages: [[String: Any]]?
        bridge.getMessages(
            { value in
                messages = value as? [[String: Any]]
                getExp.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        XCTAssertEqual(messages?.count, 1)
        let msg = messages?[0]
        XCTAssertEqual(msg?["text"] as? String, "test message")
        XCTAssertEqual(msg?["progress"] as? Float, 1.0)
        XCTAssertNil(msg?["failure_reason"] as? String)
        XCTAssertEqual(mockApi.updateMessageStatusCalls.count, 1)
        XCTAssertEqual(mockApi.updateMessageStatusCalls[0].timestamp, mockApi.nextQueueTimestamp)
        XCTAssertEqual(mockApi.updateMessageStatusCalls[0].progress, 1.0)
        XCTAssertNil(mockApi.updateMessageStatusCalls[0].failureReason)
    }

    // MARK: - getMessages

    func testGetMessages_includesCipherSuite() {
        mockApi.messagesResult = [
            Message(
                id: "msg-1",
                senderHandle: "alice",
                recipientHandles: ["bob"],
                timestamp: 1700000000,
                text: "hi",
                cipherSuite: "TLS_AES_256_GCM_SHA384",
                progress: 1.0,
                failureReason: nil,
                failureKind: nil,
                sentTime: nil,
                deliveredTime: nil,
                signature: nil,
                deliveryRoute: nil
            ),
            Message(
                id: "msg-2",
                senderHandle: "carol",
                recipientHandles: ["bob"],
                timestamp: 1700000001,
                text: "hey",
                cipherSuite: nil,
                progress: 1.0,
                failureReason: nil,
                failureKind: nil,
                sentTime: nil,
                deliveredTime: nil,
                signature: nil,
                deliveryRoute: nil
            ),
        ]
        let expectation = self.expectation(description: "resolve called")
        var resolvedArray: [[String: Any]]?

        bridge.getMessages(
            { value in
                resolvedArray = value as? [[String: Any]]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertNotNil(resolvedArray)
        XCTAssertEqual(resolvedArray?.count, 2)

        let first = resolvedArray?[0]
        XCTAssertEqual(first?["sender_handle"] as? String, "alice")
        XCTAssertEqual(first?["text"] as? String, "hi")
        XCTAssertEqual(first?["cipher_suite"] as? String, "TLS_AES_256_GCM_SHA384")

        let second = resolvedArray?[1]
        XCTAssertEqual(second?["sender_handle"] as? String, "carol")
        // nil cipher_suite is mapped to NSNull/nil, not a String
        XCTAssertNil(second?["cipher_suite"] as? String)
    }

    // The session's DTLS version and key exchange group reach JS from getMessages (issue #773).
    func testGetMessages_includesProtocolVersionAndKeyExchangeGroup() {
        mockApi.messagesResult = [
            Message(
                id: "msg-1",
                senderHandle: "alice",
                recipientHandles: ["bob"],
                timestamp: 1700000000,
                text: "hi",
                cipherSuite: "TLS_AES_256_GCM_SHA384",
                protocolVersion: "DTLSv1.3",
                keyExchangeGroup: "X25519MLKEM768",
                progress: 1.0,
                failureReason: nil,
                failureKind: nil,
                sentTime: nil,
                deliveredTime: nil,
                signature: nil,
                deliveryRoute: nil
            ),
        ]
        let expectation = self.expectation(description: "resolve called")
        var resolvedArray: [[String: Any]]?

        bridge.getMessages(
            { value in
                resolvedArray = value as? [[String: Any]]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        let first = resolvedArray?[0]
        XCTAssertEqual(first?["protocol_version"] as? String, "DTLSv1.3")
        XCTAssertEqual(first?["key_exchange_group"] as? String, "X25519MLKEM768")
    }

    // MARK: - Message id (issue #209)

    func testUpdateMessageStatusById_reachesTheApi() {
        let done = expectation(description: "updateMessageStatusById resolves")
        bridge.updateMessageStatusById("abc123", progress: 0.5, failureReason: "retrying",
                                       resolver: { _ in done.fulfill() },
                                       rejecter: { _, _, _ in XCTFail("unexpected rejection") })
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.updateMessageStatusByIdCalls.count, 1)
        XCTAssertEqual(mockApi.updateMessageStatusByIdCalls.first?.id, "abc123")
        XCTAssertEqual(mockApi.updateMessageStatusByIdCalls.first?.progress, 0.5)
        XCTAssertEqual(mockApi.updateMessageStatusByIdCalls.first?.failureReason, "retrying")
    }

    // MARK: - Lifecycle

    func testNetworkChange_reachesTheApi() {
        let done = expectation(description: "networkChange resolves")
        bridge.networkChange({ _ in done.fulfill() }, rejecter: { _, _, _ in XCTFail("unexpected rejection") })
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.networkChangeCalls, 1)
    }

    func testForegroundingAndBackgrounding_reachTheApi() {
        let fg = expectation(description: "foregrounding resolves")
        bridge.foregrounding({ _ in fg.fulfill() }, rejecter: { _, _, _ in XCTFail("unexpected rejection") })
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.foregroundingCalls, 1)

        let bg = expectation(description: "backgrounding resolves")
        bridge.backgrounding({ _ in bg.fulfill() }, rejecter: { _, _, _ in XCTFail("unexpected rejection") })
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.backgroundingCalls, 1)
    }

    func testGetMessages_includesStoreAndForwardFields() {
        mockApi.messagesResult = [
            Message(
                id: "msg-3",
                senderHandle: "alice",
                recipientHandles: ["bob"],
                timestamp: 1700000050000,
                text: "from the mailbox",
                cipherSuite: "HPKE[DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305]",
                progress: 1.0,
                failureReason: nil,
                failureKind: nil,
                sentTime: 1700000000123,
                deliveredTime: 1700000050000,
                signature: "AwMDAw==",
                deliveryRoute: .storeAndForward
            ),
            Message(
                id: "msg-4",
                senderHandle: "carol",
                recipientHandles: ["bob"],
                timestamp: 1700000060000,
                text: "live",
                cipherSuite: nil,
                progress: 1.0,
                failureReason: nil,
                failureKind: nil,
                sentTime: nil,
                deliveredTime: nil,
                signature: nil,
                deliveryRoute: .direct
            ),
        ]
        let expectation = self.expectation(description: "resolve called")
        var resolvedArray: [[String: Any]]?

        bridge.getMessages(
            { value in
                resolvedArray = value as? [[String: Any]]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )

        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(resolvedArray?.count, 2)

        // A Mailbox message carries the store-and-forward fields through to JS (issue #210).
        let mailbox = resolvedArray?[0]
        XCTAssertNotNil(mailbox?["id"] as? String, "every message carries its id (issue #209)")
        XCTAssertEqual(mailbox?["sent_time"] as? Int64, 1700000000123)
        XCTAssertEqual(mailbox?["delivered_time"] as? Int64, 1700000050000)
        XCTAssertEqual(mailbox?["signature"] as? String, "AwMDAw==")
        XCTAssertEqual(mailbox?["delivery_route"] as? String, "StoreAndForward")

        // A live message has the keys, with no values.
        let live = resolvedArray?[1]
        for key in ["sent_time", "delivered_time", "signature"] {
            XCTAssertNotNil(live?.index(forKey: key), "\(key) should be present")
            XCTAssertNil(live?[key] as? Int64)
            XCTAssertNil(live?[key] as? String)
        }
    }
}

// MARK: - Key storage through the bridge (bingle_rust #385)

/// The key storage bridge methods against the mock: parameter mapping and the resolved shape.
final class KeyStorageBridgeTests: XCTestCase {

    var bridge: SpyBingleJsiBridge!
    var mockApi: MockBingleJsiApi!

    override func setUp() {
        super.setUp()
        bridge = SpyBingleJsiBridge()
        mockApi = MockBingleJsiApi()
        bridge.injectApi(mockApi)
    }

    func testKeyStorageStatus_resolvesWithSnakeCaseFields() {
        mockApi.keyStorageStatusResult = KeyStorageStatus(
            backend: .keychain, deviceOnly: false, syncChoicePending: false, phraseBackedUp: true,
            reinstallDetected: true, storedAddress: "ADDR", installCount: 2, lastInstallAt: 1_700_000_000
        )
        let expectation = self.expectation(description: "resolve called")
        var dict: [String: Any]?
        bridge.keyStorageStatus(
            { value in
                dict = value as? [String: Any]
                expectation.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(dict?["backend"] as? String, "keychain")
        XCTAssertEqual(dict?["device_only"] as? Bool, false)
        XCTAssertEqual(dict?["sync_choice_pending"] as? Bool, false)
        XCTAssertEqual(dict?["phrase_backed_up"] as? Bool, true)
        XCTAssertEqual(dict?["reinstall_detected"] as? Bool, true)
        XCTAssertEqual(dict?["stored_address"] as? String, "ADDR")
        XCTAssertEqual((dict?["install_count"] as? NSNumber)?.intValue, 2)
        XCTAssertEqual((dict?["last_install_at"] as? NSNumber)?.int64Value, 1_700_000_000)
    }

    func testSetDeviceOnly_passesTheChoice() {
        let expectation = self.expectation(description: "resolve called")
        bridge.setDeviceOnly(
            false,
            resolver: { _ in expectation.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.setDeviceOnlyCalls, [false])
    }

    func testMarkPhraseBackedUpAndRemove_reachTheApi() {
        let marked = self.expectation(description: "markPhraseBackedUp resolved")
        bridge.markPhraseBackedUp(
            { _ in marked.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        let removed = self.expectation(description: "removeKeyFromDevice resolved")
        bridge.removeKeyFromDevice(
            { _ in removed.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertTrue(mockApi.markPhraseBackedUpCalled)
        XCTAssertTrue(mockApi.removeKeyFromDeviceCalled)
    }

    func testDeleteAccount_reachesTheApi() {
        let deleted = self.expectation(description: "deleteAccount resolved")
        bridge.deleteAccount(
            { _ in deleted.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertTrue(mockApi.deleteAccountCalled)
    }

    func testStateFileStatus_resolvesItsName() {
        mockApi.stateFileStatusResult = .recoveryPhraseRequired
        let resolved = self.expectation(description: "stateFileStatus resolved")
        bridge.stateFileStatus(
            { value in
                XCTAssertEqual(value as? String, "recovery_phrase_required")
                resolved.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
    }

    func testForgetStateKeyAndOpenWithPhrase_reachTheApi() {
        let forgot = self.expectation(description: "forgetStateKey resolved")
        bridge.forgetStateKey(
            { _ in forgot.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        let opened = self.expectation(description: "openStateWithRecoveryPhrase resolved")
        bridge.openStateWithRecoveryPhrase(
            "twenty five words",
            resolver: { value in
                let kp = value as? [String: Any]
                XCTAssertEqual(kp?["id"] as? String, self.mockApi.keypairResult.id)
                opened.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertTrue(mockApi.forgetStateKeyCalled)
        XCTAssertEqual(mockApi.openStatePhrases, ["twenty five words"])
    }

    func testExportKeypair_resolvesWithThePhrase() {
        mockApi.keypairResult = Keypair(id: "export-id", passphrase: "export-passphrase")
        let resolved = self.expectation(description: "exportKeypair resolved")
        bridge.exportKeypair(
            { value in
                let kp = value as? [String: Any]
                XCTAssertEqual(kp?["id"] as? String, "export-id")
                XCTAssertEqual(kp?["passphrase"] as? String, "export-passphrase")
                resolved.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
    }

    func testExportKeypair_rejectsWhenThereIsNoKeypair() {
        mockApi.exportKeypairError = NSError(domain: "test", code: 1)
        let rejected = self.expectation(description: "exportKeypair rejected")
        bridge.exportKeypair(
            { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                XCTAssertEqual(code, "BINGLE_ERROR")
                rejected.fulfill()
            }
        )
        waitForExpectations(timeout: 2.0)
    }

    func testAppRecords_setReadAndRemove() {
        let set = self.expectation(description: "setAppRecord resolved")
        bridge.setAppRecord(
            "read_state", json: "{\"since\":1}",
            resolver: { _ in set.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertEqual(mockApi.appRecords["read_state"], "{\"since\":1}")

        let read = self.expectation(description: "appRecord resolved")
        bridge.appRecord(
            "read_state",
            resolver: { value in
                XCTAssertEqual(value as? String, "{\"since\":1}")
                read.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)

        let removed = self.expectation(description: "removeAppRecord resolved")
        bridge.removeAppRecord(
            "read_state",
            resolver: { _ in removed.fulfill() },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
        XCTAssertNil(mockApi.appRecords["read_state"])

        let missing = self.expectation(description: "appRecord resolved with nothing")
        bridge.appRecord(
            "read_state",
            resolver: { value in
                XCTAssertNil(value)
                missing.fulfill()
            },
            rejecter: { _, _, _ in XCTFail("unexpected rejection") }
        )
        waitForExpectations(timeout: 2.0)
    }

    func testSetAppRecord_rejectsWhenTheApiFails() {
        mockApi.appRecordError = NSError(domain: "test", code: 1)
        let rejected = self.expectation(description: "setAppRecord rejected")
        bridge.setAppRecord(
            "Bad Name", json: "{}",
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                XCTAssertEqual(code, "BINGLE_ERROR")
                rejected.fulfill()
            }
        )
        waitForExpectations(timeout: 2.0)
    }

    func testDeleteAccount_rejectsWhenTheApiFails() {
        mockApi.deleteAccountError = NSError(domain: "test", code: 1)
        let rejected = self.expectation(description: "deleteAccount rejected")
        bridge.deleteAccount(
            { _ in XCTFail("unexpected resolve") },
            rejecter: { code, _, _ in
                XCTAssertEqual(code, "BINGLE_ERROR")
                rejected.fulfill()
            }
        )
        waitForExpectations(timeout: 2.0)
    }
}

// MARK: - Structured errors (bingle_rust #470)

/// A rejected call carries `{ kind, ...fields }` as the error's userInfo, which React Native exposes
/// as `error.userInfo`; the code and message are as before.
final class StructuredErrorBridgeTests: XCTestCase {

    var bridge: SpyBingleJsiBridge!
    var mockApi: MockBingleJsiApi!

    override func setUp() {
        super.setUp()
        bridge = SpyBingleJsiBridge()
        mockApi = MockBingleJsiApi()
        bridge.injectApi(mockApi)
    }

    override func tearDown() {
        bridge = nil
        mockApi = nil
        super.tearDown()
    }

    /// Reject handleLookup with `error` and return what the rejecter received.
    private func rejection(for error: Error) -> (code: String?, message: String?, userInfo: [String: Any]) {
        mockApi.handleLookupError = error
        let rejected = self.expectation(description: "reject called")
        var code: String?
        var message: String?
        var userInfo: [String: Any] = [:]
        bridge.handleLookup(
            "alice",
            resolver: { _ in XCTFail("unexpected resolve") },
            rejecter: { rejectedCode, rejectedMessage, rejectedError in
                code = rejectedCode
                message = rejectedMessage
                userInfo = (rejectedError as NSError?)?.userInfo as? [String: Any] ?? [:]
                rejected.fulfill()
            }
        )
        waitForExpectations(timeout: 2.0)
        return (code, message, userInfo)
    }

    func testSyncedKeyWouldBeReplaced_carriesKindAndStoredAddress() {
        let error = BingleJsiError.SyncedKeyWouldBeReplaced(storedAddress: "STOREDADDRESSEXAMPLE")
        let result = rejection(for: error)
        XCTAssertEqual(result.code, "BINGLE_ERROR")
        XCTAssertEqual(result.message, "\(error)", "the message is unchanged")
        XCTAssertEqual(result.userInfo["kind"] as? String, "SyncedKeyWouldBeReplaced")
        XCTAssertEqual(result.userInfo["storedAddress"] as? String, "STOREDADDRESSEXAMPLE")
    }

    func testNoBlockchain_carriesKindAndReason() {
        let result = rejection(for: BingleJsiError.NoBlockchain(reason: "node timed out"))
        XCTAssertEqual(result.code, "BINGLE_ERROR")
        XCTAssertEqual(result.message, "NoBlockchain(reason: \"node timed out\")")
        XCTAssertEqual(result.userInfo["kind"] as? String, "NoBlockchain")
        XCTAssertEqual(result.userInfo["reason"] as? String, "node timed out")
    }

    func testSendFailed_carriesTheFailureKind() {
        let result = rejection(for: BingleJsiError.SendFailed(failureKind: .sendBackoff, reason: "Sending is failing"))
        XCTAssertEqual(result.userInfo["kind"] as? String, "SendFailed")
        XCTAssertEqual(result.userInfo["failureKind"] as? String, "SendBackoff")
        XCTAssertEqual(result.userInfo["reason"] as? String, "Sending is failing")
    }

    func testNonEngineError_isUnknown() {
        let error = NSError(domain: "test", code: 42, userInfo: [NSLocalizedDescriptionKey: "lookup failed"])
        let result = rejection(for: error)
        XCTAssertEqual(result.code, "BINGLE_ERROR")
        XCTAssertEqual(result.message, "\(error)", "the message is unchanged")
        XCTAssertEqual(result.userInfo["kind"] as? String, "Unknown")
        XCTAssertEqual(result.userInfo.count, 1, "an unknown error has no fields")
    }
}
