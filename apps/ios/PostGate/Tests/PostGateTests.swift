import Foundation
import Network
import PostGateShared
import XCTest

@testable import PostGate

@MainActor
final class PostGateTests: XCTestCase {
    private func database() -> URL {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".db")
        addTeardownBlock { try? FileManager.default.removeItem(at: file) }
        return file
    }

    func testCaptureUpdateLazyDetailsAndClear() async throws {
        let file = database()
        let store = StorageService(databaseURL: file)
        do {
            try await store.clearCaptures()
            XCTFail("Uninitialized writes must fail")
        } catch StorageError.notInitialized {}
        try await store.initialize()
        try await store.saveCapturedRequest(CapturedRequest(id: "A", method: "POST", url: "https://example.test"))
        var done = CapturedRequest(
            id: "A", method: "POST", url: "https://example.test", statusCode: 201,
            duration: 0.5, requestSize: 1, responseSize: 2, processName: "HAR", processId: 25)
        done.requestHeaders = ["Content-Type": "text/plain"]
        done.responseHeaders = ["X-Result": "ok"]
        done.requestBody = Data([5])
        done.responseBody = Data([0, 255])
        try await store.saveCapturedRequest(done)
        let rows = try await store.loadCapturedRequests()
        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows.first?.statusCode, 201)
        XCTAssertNil(rows.first?.requestHeaders)
        XCTAssertNil(rows.first?.responseBody)
        let loaded = try await store.capture(id: "A")
        XCTAssertEqual(loaded?.requestBody, done.requestBody)
        XCTAssertEqual(loaded?.responseBody, done.responseBody)
        XCTAssertEqual(loaded?.responseHeaders, done.responseHeaders)
        XCTAssertEqual(loaded?.processId, 25)
        try await store.clearCaptures()
        let reopened = StorageService(databaseURL: file)
        try await reopened.initialize()
        let remaining = try await reopened.loadCapturedRequests()
        XCTAssertTrue(remaining.isEmpty)
    }

    func testHistoryAtCapacityAndRefresh() async throws {
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        let rows = (0..<1000).map { index in
            CapturedRequest(
                id: String(index), timestamp: Date(timeIntervalSince1970: Double(index)),
                method: "GET", url: "https://example.test/\(index)")
        }
        try await state.storage.saveCapturedRequests(rows)
        try await state.reload()
        XCTAssertEqual(state.captures.count, 1000)
        XCTAssertEqual(state.captures.first?.id, "999")
        try await state.storage.saveCapturedRequest(
            CapturedRequest(id: "new", method: "GET", url: "https://example.test/new"))
        try await state.reload()
        XCTAssertEqual(state.captures.count, 1000)
        XCTAssertEqual(state.captures.first?.id, "new")
        await state.changeCaptures(file: nil)
        XCTAssertTrue(state.captures.isEmpty)
        let remaining = try await state.storage.capture(id: "0")
        XCTAssertNil(remaining)
    }

    func testGroupOrderToggleDeleteAndRollback() async throws {
        let store = StorageService(databaseURL: database())
        try await store.initialize()
        let first = Rule(pattern: "*", action: .statusCode(401), isEnabled: false)
        let second = Rule(
            pattern: "example.test", patternType: .domain, action: .headers(["X-Test": "yes"]),
            filters: [RuleFilter(type: .method, value: "POST")])
        let enabled = RuleGroup(name: "B", rules: [first, second])
        let disabled = RuleGroup(name: "A", isEnabled: false, rules: [Rule(pattern: "*", action: .cors)])
        try await store.saveRuleGroups([disabled, enabled])
        let groups = try await store.loadRuleGroups()
        XCTAssertEqual(groups.map(\.name), ["A", "B"])
        XCTAssertFalse(groups[0].isEnabled)
        XCTAssertEqual(groups[1].rules.map(\.id), [first.id, second.id])
        XCTAssertEqual(
            try RustCore.matchRule(groups: groups, url: "https://example.test", method: "POST"), second.action)
        XCTAssertNil(try RustCore.matchRule(groups: groups, url: "https://example.test", method: "GET"))
        try await store.saveRuleGroups([enabled, disabled])
        let moved = try await store.loadRuleGroups()
        XCTAssertEqual(moved.map(\.name), ["B", "A"])
        do {
            try await store.saveRuleGroups([RuleGroup(name: "Invalid", rules: [first, first])])
            XCTFail("Duplicate rule identifiers must roll back")
        } catch {}
        let restored = try await store.loadRuleGroups()
        XCTAssertEqual(restored.map(\.name), ["B", "A"])
        try await store.saveRuleGroups([disabled])
        let remaining = try await store.loadRuleGroups()
        XCTAssertEqual(remaining.map(\.name), ["A"])
    }

    func testSwiftRustContractAndValidation() throws {
        let actions: [RuleAction] = [
            .body("你好"), .statusCode(404), .headers(["Test": "1"]), .delay(0.25),
            .host("preview.example.test:8443"), .speed(128), .cors, .intercept, .redirect("https://example.test"),
        ]
        for action in actions {
            let rule = Rule(pattern: "https://example.test/*", action: action)
            let checked = try RuleForm(rule).validated()
            XCTAssertEqual(
                try RustCore.matchRule(
                    groups: [RuleGroup(name: "match", rules: [checked])],
                    url: "https://example.test/a", method: "GET"), action)
        }
        var form = RuleForm(Rule(pattern: "*", action: .statusCode(200)))
        form.value = "oops"
        XCTAssertThrowsError(try form.validated())
        form.kind = .delay
        form.value = "nan"
        XCTAssertThrowsError(try form.validated())
        form.kind = .headers
        form.value = "Bad Header"
        XCTAssertThrowsError(try form.validated())
        form.value = "aUtHoRiZatIon: private"
        XCTAssertThrowsError(try form.validated())
        form.kind = .cors
        form.rule.patternType = .regex
        form.rule.pattern = "["
        XCTAssertThrowsError(try form.validated())
    }

    func testHARImportRedactsAndReplaysText() async throws {
        let archive = #"""
            {"log":{"entries":[{"startedDateTime":"2026-12-14T01:00:00.123Z","time":123,
            "request":{"method":"POST","url":"https://example.test/api","httpVersion":"HTTP/2","headers":[
            {"name":"Cookie","value":"secret"},{"name":"AUTHORIZATION","value":"secret"},{"name":"x-id","value":"A"}],
            "postData":{"mimeType":"application/json","text":"{}"}},
            "response":{"status":201,"headers":[{"name":"Set-Cookie","value":"secret"}],
            "content":{"size":2,"encoding":"base64","text":"AP8="}}}]}}
            """#
        let file = database().appendingPathExtension("har")
        defer { try? FileManager.default.removeItem(at: file) }
        try Data(archive.utf8).write(to: file)
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        await state.changeCaptures(file: file)
        XCTAssertNil(state.error)
        let row = try XCTUnwrap(state.captures.first)
        let record = try await state.storage.capture(id: row.id)
        let capture = try XCTUnwrap(record)
        XCTAssertEqual(capture.responseBody, Data([0, 255]))
        XCTAssertEqual(capture.duration, 0.123)
        XCTAssertEqual(capture.responseHeaders?["set-cookie"], "[redacted]")
        XCTAssertEqual(capture.requestHeaders?["authorization"], "[redacted]")
        let request = try ReplayDraft(capture: capture).request()
        XCTAssertNil(request.value(forHTTPHeaderField: "Cookie"))
        XCTAssertEqual(request.value(forHTTPHeaderField: "X-ID"), "A")
        XCTAssertEqual(request.httpBody, Data("{}".utf8))
        XCTAssertThrowsError(try HARImport.decode(Data("{}".utf8)))
        let embedded = archive.replacingOccurrences(
            of: "https://example.test", with: "https://user:secret@example.test")
        XCTAssertEqual(try HARImport.decode(Data(embedded.utf8)).first?.url, "https://example.test/api")
        var original = capture
        original.requestHeaders = ["Authorization": "secret", "X-Test": "OK"]
        original.responseHeaders = ["Set-Cookie": "secret"]
        let encoded = try HARExport(request: original)
        XCTAssertFalse(String(decoding: encoded.data, as: UTF8.self).contains("secret"))
        let imported = try XCTUnwrap(HARImport.decode(encoded.data).first)
        XCTAssertEqual(imported.requestBody, original.requestBody)
        XCTAssertEqual(imported.responseBody, original.responseBody)
        XCTAssertEqual(imported.requestHeaders?["x-test"], "OK")
        XCTAssertEqual(imported.statusCode, original.statusCode)
        XCTAssertEqual(imported.duration, original.duration)
    }

    func testBadInputIsRejected() throws {
        for url in [
            "file:///tmp/test", "https://user:password@example.test", "what", "https://", "http://example.test:70000",
        ] {
            XCTAssertThrowsError(try HTTPFields.url(url))
        }
        XCTAssertThrowsError(try HTTPFields.headers("Foo: a\nfoo: b"))
        XCTAssertThrowsError(try HTTPFields.headers("Content-Length: 4"))
        var draft = ReplayDraft()
        draft.url = "https://example.test"
        draft.body = "unexpected"
        XCTAssertThrowsError(try draft.request())
    }

    func testMockAndInterceptFlow() async throws {
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        XCTAssertTrue(state.ready)
        var draft = ReplayDraft()
        draft.url = "https://example.test/"
        try await state.updateGroups {
            $0 = [RuleGroup(name: "Review", rules: [Rule(pattern: "*", action: .intercept)])]
        }
        state.send(draft)
        await state.running?.value
        XCTAssertEqual(state.review, draft)
        XCTAssertTrue(state.captures.isEmpty)
        state.review = nil
        try await state.updateGroups { $0[0].rules[0].action = .body("Hello") }
        state.send(draft)
        await state.running?.value
        XCTAssertEqual(state.result?.responseBody, Data("Hello".utf8))
        XCTAssertEqual(state.captures.count, 1)
        try await state.updateGroups { $0[0].rules[0].action = .delay(30) }
        state.send(draft)
        state.running?.cancel()
        await state.running?.value
        XCTAssertNil(state.error)
        XCTAssertEqual(state.captures.count, 1)
    }

    func testSavedRequestsAreIndependentAndRedacted() async throws {
        let file = database()
        let store = StorageService(databaseURL: file)
        try await store.initialize()
        var draft = ReplayDraft()
        draft.url = "https://example.test"
        draft.headers = "Cookie: secret\nAuthorization: secret\nX-Api-Key: secret\nX-Request: test"
        let copy = try draft.savedCopy()
        XCTAssertEqual(copy.headers, "X-Request: test")
        let data = try JSONEncoder().encode(copy)
        for group in ["API", "api", "Debug"] {
            try await store.saveDraft(data, method: copy.method, name: "Demo", collection: group)
        }
        try await store.clearCaptures()
        let reopened = StorageService(databaseURL: file)
        try await reopened.initialize()
        let groups = try await reopened.collections()
        XCTAssertEqual(groups.map(\.name), ["API", "Debug"])
        XCTAssertEqual(groups.first?.requests.count, 2)
        let id = try XCTUnwrap(groups.first?.requests.first?.id)
        let payload = try await reopened.draft(id: id)
        XCTAssertEqual(payload, data)
        let api = try XCTUnwrap(groups.first?.id)
        do {
            try await reopened.renameCollection(id: api, name: "Debug")
            XCTFail("Duplicate names must be rejected")
        } catch StorageError.invalidName {}
        try await reopened.renameCollection(id: api, name: "Development")
        try await reopened.deleteCollection(id: api)
        let deleted = try await reopened.draft(id: id)
        XCTAssertNil(deleted)
        let last = try XCTUnwrap(groups.last?.requests.first?.id)
        try await reopened.deleteDraft(id: last)
        let remaining = try await reopened.collections()
        XCTAssertEqual(remaining.first?.requests.count, 0)
    }

    func testWorkspacePrivacyAndErase() async throws {
        let file = database()
        let key = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        defer { defaults.removePersistentDomain(forName: key) }
        let state = AppState(storage: StorageService(databaseURL: file), defaults: defaults)
        await state.initialize()
        XCTAssertTrue(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        state.draft.url = "https://example.test/"
        try await state.updateGroups {
            $0 = [RuleGroup(name: "Mock", rules: [Rule(pattern: "*", action: .body("OK"))])]
        }
        state.send(state.draft)
        await state.running?.value
        state.saveHistory = false
        state.send(state.draft)
        await state.running?.value
        XCTAssertEqual(state.result?.statusCode, 200)
        XCTAssertEqual(state.captures.count, 1)
        try await state.storage.saveDraft(Data(), method: "GET", name: "Draft", collection: "Test")
        await state.eraseWorkspace()
        XCTAssertEqual(state.draft, ReplayDraft())
        XCTAssertNil(state.result)
        let fresh = AppState(storage: StorageService(databaseURL: file), defaults: defaults)
        await fresh.initialize()
        XCTAssertTrue(fresh.ready)
        XCTAssertFalse(fresh.saveHistory)
        XCTAssertTrue(fresh.groups.isEmpty && fresh.captures.isEmpty)
        let groups = try await fresh.storage.collections()
        XCTAssertTrue(groups.isEmpty)
    }

    func testFileMockPersistsWithoutSourceAndRejectsLegacyPaths() async throws {
        let file = database().appendingPathExtension("json")
        defer { try? FileManager.default.removeItem(at: file) }
        try Data("{}".utf8).write(to: file)
        let value = try await MockFile.read(file)
        try Data(count: MockFile.limit + 1).write(to: file)
        do {
            _ = try await MockFile.read(file)
            XCTFail("File exceeds limit")
        } catch is InputError {}
        try FileManager.default.removeItem(at: file)
        let rule = try RuleForm(Rule(pattern: "*", action: .file(value))).validated()
        XCTAssertThrowsError(try RuleForm(Rule(pattern: "*", action: .file(file.path))).validated())
        let storage = StorageService(databaseURL: database())
        try await storage.initialize()
        try await storage.saveRuleGroups([RuleGroup(name: "Files", rules: [rule])])
        let groups = try await storage.loadRuleGroups()
        var draft = ReplayDraft()
        draft.url = "https://example.test/data"
        let action = try RustCore.matchRule(groups: groups, url: draft.url, method: "GET")
        XCTAssertEqual(action, rule.action)
        let result = try await ProxyService.execute(draft, action: action)
        XCTAssertEqual(result.responseBody, Data("{}".utf8))
        XCTAssertEqual(result.responseHeaders?["Content-Type"], "application/json")
        draft.method = "HEAD"
        let head = try await ProxyService.execute(draft, action: action)
        XCTAssertEqual(head.responseSize, 0)
    }

    func testHostRequiresReviewAndDropsCredentials() async throws {
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        state.draft.url = "https://example.test:123/path%20here?q=a%2Fb"
        state.draft.headers = "Authorization: secret\nX-Custom: secret\nAccept: application/json"
        try await state.updateGroups {
            $0 = [RuleGroup(name: "Staging", rules: [Rule(pattern: "*", action: .host("preview.test:8443"))])]
        }
        state.send(state.draft)
        await state.running?.value
        XCTAssertEqual(state.review?.url, "https://preview.test:8443/path%20here?q=a%2Fb")
        XCTAssertEqual(state.review?.headers, "Accept: application/json")
        XCTAssertTrue(state.captures.isEmpty)
        XCTAssertNil(state.result)
        for host in ["user@host", "a/b", "ftp://host", "host:", "host:0", "host:65536", "x#test", "x?query", "a b"] {
            XCTAssertThrowsError(try state.draft.changingHost(to: host))
        }
    }

    func testOfflineHelpAndManifest() throws {
        for file in ["Licenses", "Privacy", "Support"] {
            let url = try XCTUnwrap(Bundle.main.url(forResource: file, withExtension: "txt"))
            XCTAssertFalse(try Data(contentsOf: url).isEmpty)
        }
        let url = try XCTUnwrap(Bundle.main.url(forResource: "PrivacyInfo", withExtension: "xcprivacy"))
        let manifest =
            try PropertyListSerialization.propertyList(from: Data(contentsOf: url), format: nil) as? [String: Any]
        XCTAssertEqual(manifest?["NSPrivacyTracking"] as? Bool, false)
    }

    func testNetworkReplayWithLocalHTTPServer() async throws {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        let listener = try NWListener(using: parameters)
        defer { listener.cancel() }
        let queue = DispatchQueue(label: "PostGate.testHTTP")
        listener.newConnectionHandler = { connection in
            connection.start(queue: queue)
            connection.receive(minimumIncompleteLength: 1, maximumLength: 16384) { input, _, _, _ in
                let request = String(decoding: input ?? Data(), as: UTF8.self)
                let ok = request.hasPrefix("POST /echo ") && request.lowercased().contains("x-postgate: local")
                let reply =
                    request.hasPrefix("GET /redirect ")
                    ? "HTTP/1.1 302 Found\r\nLocation: /echo\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    : request.hasPrefix("GET /speed ")
                        ? "HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n"
                            + String(repeating: "a", count: 1024)
                        : "HTTP/1.1 \(ok ? 201 : 400) Test\r\nContent-Length: 2\r\nSet-Cookie: test\r\nConnection: close\r\n\r\nOK"
                connection.send(content: Data(reply.utf8), completion: .contentProcessed { _ in connection.cancel() })
            }
        }
        listener.start(queue: queue)
        for _ in 0..<100 {
            if (listener.port?.rawValue ?? 0) > 0 { break }
            try await Task.sleep(for: .milliseconds(20))
        }
        let port = try XCTUnwrap(listener.port).rawValue
        XCTAssertGreaterThan(port, 0)
        var draft = ReplayDraft()
        draft.url = "http://127.0.0.1:\(port)/echo"
        draft.method = "POST"
        draft.body = "test"
        let result = try await ProxyService.execute(draft, action: .headers(["X-PostGate": "local"]))
        XCTAssertEqual(result.statusCode, 201)
        XCTAssertEqual(result.requestBody, Data("test".utf8))
        XCTAssertEqual(result.responseBody, Data("OK".utf8))
        XCTAssertEqual(result.responseHeaders?.first { $0.key.lowercased() == "set-cookie" }?.value, "[redacted]")
        draft.url = "http://127.0.0.1:\(port)/redirect"
        draft.method = "GET"
        draft.body = ""
        let redirect = try await ProxyService.execute(draft, action: nil, reviewed: true)
        XCTAssertEqual(redirect.statusCode, 302)
        XCTAssertTrue(redirect.isIntercepted)
        draft.url = "http://127.0.0.1:\(port)/speed"
        let paced = try await ProxyService.execute(draft, action: .speed(4))
        XCTAssertEqual(paced.responseSize, 1024)
        XCTAssertGreaterThanOrEqual(paced.duration ?? 0, 0.24)
        let slow = Task { try await ProxyService.execute(draft, action: .speed(1)) }
        try await Task.sleep(for: .milliseconds(100))
        slow.cancel()
        do {
            _ = try await slow.value
            XCTFail("Cancelling a throttled request should interrupt delivery")
        } catch is CancellationError {}
    }
}
