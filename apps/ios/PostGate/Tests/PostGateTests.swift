import Foundation
import Network
import PostGateShared
import SQLite3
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

    func testURLsWithEncodableCharacters() async throws {
        for (url, sent) in [
            ("https://example.test/?filter[name]=foo", "https://example.test/?filter%5Bname%5D=foo"),
            ("https://example.test/a%2Fb?q=a%20b|c", "https://example.test/a%2Fb?q=a%20b%7Cc"),
            ("https://example.test/?q=100%&r=%zz", "https://example.test/?q=100%25&r=%25zz"),
            ("https://münchen.test/ü%20[1]", "https://xn--mnchen-3ya.test/%C3%BC%20%5B1%5D"),
            ("https://[::1]:8080/?a[b]=1", "https://[::1]:8080/?a%5Bb%5D=1"),
            ("https://example.test/?q=日本", "https://example.test/?q=%E6%97%A5%E6%9C%AC"),
        ] {
            XCTAssertEqual(try HTTPFields.url(url).absoluteString, sent)
            var capture = CapturedRequest(method: "GET", url: url, statusCode: 200)
            capture.responseBody = Data("OK".utf8)
            let draft = try ReplayDraft(capture: capture)
            XCTAssertEqual(draft.url, url)
            XCTAssertEqual(try draft.request().url?.absoluteString, sent)
            XCTAssertEqual(try HARImport.decode(HARExport(request: capture).data).first?.url, url)
        }
        // Rules match the URL as entered, as Try It does.
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        let url = "https://example.test/?filter[name]=foo"
        let rule = Rule(pattern: url, patternType: .exact, action: .statusCode(204))
        let checked = try RuleForm(rule).validated()
        try await state.updateGroups { $0 = [RuleGroup(name: "Mock", rules: [checked])] }
        var draft = ReplayDraft()
        draft.url = url
        state.send(draft)
        await state.running?.value
        XCTAssertEqual(state.result?.statusCode, 204)
    }

    func testWildcardMatchesBareHost() throws {
        let groups = [RuleGroup(name: "Mock", rules: [Rule(pattern: "https://example.test/*", action: .cors)])]
        for url in ["https://example.test", "https://Example.TEST/a", "https://example.test?q=1"] {
            XCTAssertEqual(try RustCore.matchRule(groups: groups, url: url, method: "GET"), .cors, url)
        }
        XCTAssertNil(try RustCore.matchRule(groups: groups, url: "https://example.test.other", method: "GET"))
    }

    func testPlainHTTPToPublicHostIsExplained() async throws {
        var draft = ReplayDraft()
        draft.url = "http://example.test/"
        do {
            _ = try await ProxyService.execute(draft, action: nil)
            XCTFail("App Transport Security should block this request")
        } catch let error as InputError {
            XCTAssertTrue(error.message.hasPrefix("iOS blocks plain HTTP"))
        }
    }

    func testImportSaysWhenRequestsAreNotListed() async throws {
        let state = AppState(storage: StorageService(databaseURL: database()))
        await state.initialize()
        try await state.storage.saveCapturedRequests(
            (0..<1000).map { CapturedRequest(id: String($0), method: "GET", url: "https://example.test/\($0)") })
        try await state.reload()
        let file = database().appendingPathExtension("har")
        defer { try? FileManager.default.removeItem(at: file) }
        let old = CapturedRequest(
            timestamp: Date(timeIntervalSince1970: 0), method: "GET", url: "https://example.test/old", statusCode: 200)
        try HARExport(request: old).data.write(to: file)
        await state.changeCaptures(file: file)
        XCTAssertNil(state.error)
        XCTAssertEqual(
            state.toast?.message, "Imported 1 request. 1 not shown: Capture lists only the latest 1,000 by date.")
        await state.changeCaptures(file: nil)
        await state.changeCaptures(file: file)
        XCTAssertEqual(state.toast?.message, "Imported 1 request")
    }

    func testCopyCURLSaysWhenTheBodyIsMissing() {
        let state = AppState(storage: StorageService(databaseURL: database()))
        state.copyCURL(CapturedRequest(method: "POST", url: "https://example.test", requestSize: 4))
        XCTAssertEqual(state.toast?.message, "Copied cURL Command without its body, which wasn’t recorded")
        state.copyCURL(CapturedRequest(method: "GET", url: "https://example.test"))
        XCTAssertEqual(state.toast?.message, "Copied cURL Command")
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
        // IPv6 literal Change-Host rules must succeed
        let ipv6Changed = try state.draft.changingHost(to: "[::1]:8080")
        XCTAssertEqual(ipv6Changed.url, "https://[::1]:8080/path%20here?q=a%2Fb")
        let ipv6Doc = try state.draft.changingHost(to: "[2001:db8::1]:8443")
        XCTAssertEqual(ipv6Doc.url, "https://[2001:db8::1]:8443/path%20here?q=a%2Fb")
        XCTAssertThrowsError(try state.draft.changingHost(to: "[not-an-ipv6]:8080"))
    }

    func testStorageConcurrencyProtectionCorruptedRuleRecoveryAndDatabaseReset() async throws {
        let file = database()
        let store = StorageService(databaseURL: file)

        // 16 concurrent callers racing initialize() must all succeed without duplicate queues or notInitialized
        try await withThrowingTaskGroup(of: [RuleGroup].self) { group in
            for _ in 0..<16 {
                group.addTask {
                    try await store.initialize()
                    return try await store.loadRuleGroups()
                }
            }
            for try await loaded in group {
                XCTAssertTrue(loaded.isEmpty)
            }
        }

        // File protection must be completeUntilFirstUserAuthentication (Simulator host APFS omits .protectionKey)
        XCTAssertEqual(StorageService.databaseFileProtection, .completeUntilFirstUserAuthentication)
        let attrs = try FileManager.default.attributesOfItem(atPath: file.path)
        if let protection = attrs[.protectionKey] as? FileProtectionType {
            XCTAssertEqual(protection, .completeUntilFirstUserAuthentication)
        }

        // Save valid rule, then inject a corrupted rule row directly via SQLite and verify loadRuleGroups skips it gracefully
        let validRule = Rule(pattern: "münchen.de", patternType: .domain, action: .cors)
        let group = RuleGroup(id: "g1", name: "Resilient", rules: [validRule])
        try await store.saveRuleGroups([group])

        // Verify IDN domain rule matching across FFI + embedded NUL rejection
        let loadedGroups = try await store.loadRuleGroups()
        XCTAssertEqual(
            try RustCore.matchRule(groups: loadedGroups, url: "https://münchen.de/stadt", method: "GET"),
            .cors
        )
        XCTAssertNil(
            try RustCore.matchRule(groups: loadedGroups, url: "https://münchen.de/\0evil", method: "GET")
        )
        XCTAssertNil(
            try RustCore.matchRule(groups: loadedGroups, url: "https://münchen.de/", method: "GET\0POST")
        )

        // Verify WAL journal mode and inject a corrupted rule row directly into SQLite
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(file.path, &db), SQLITE_OK)
        defer { sqlite3_close(db) }
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, "PRAGMA journal_mode;", -1, &stmt, nil), SQLITE_OK)
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_ROW)
        let journalMode = String(cString: sqlite3_column_text(stmt, 0))
        sqlite3_finalize(stmt)
        XCTAssertEqual(journalMode.lowercased(), "wal")

        let badInsert = """
            INSERT INTO rules (id, group_id, pattern, pattern_type, action_type, action_value, filters, is_enabled, "order")
            VALUES ('bad-rule', 'g1', '*', 'wildcard', 'unknownCorruptedAction', NULL, '{bad json', 1, 99);
            """
        XCTAssertEqual(sqlite3_exec(db, badInsert, nil, nil, nil), SQLITE_OK)

        // loadRuleGroups must skip 'bad-rule' gracefully and return the valid rule
        let resilientGroups = try await store.loadRuleGroups()
        XCTAssertEqual(resilientGroups.count, 1)
        XCTAssertEqual(resilientGroups[0].rules.map(\.id), [validRule.id])

        // Test corrupted non-SQLite DB file startup failure & recovery
        let corruptFile = database()
        try Data("not a valid sqlite database file!".utf8).write(to: corruptFile)
        let brokenState = AppState(storage: StorageService(databaseURL: corruptFile))
        await brokenState.initialize()
        XCTAssertFalse(brokenState.ready)
        XCTAssertNotNil(brokenState.startupError)

        // Startup recovery resets corrupted workspace and makes AppState ready
        await brokenState.resetCorruptedWorkspace()
        XCTAssertTrue(brokenState.ready)
        XCTAssertNil(brokenState.startupError)
    }

    func testHARImportJoinsRepeatedHeaders() throws {
        let archive = #"""
            {"log":{"entries":[{"startedDateTime":"2026-12-14T01:00:00Z",
            "request":{"method":"GET","url":"https://example.test/","headers":[]},
            "response":{"status":200,"headers":[{"name":"Vary","value":"Origin"},{"name":"vary","value":"Accept"},
            {"name":"Set-Cookie","value":"a"},{"name":"Set-Cookie","value":"b"},
            {"name":"Content-Type","value":"text/html"},{"name":"Content-Type","value":"text/plain"}]}}]}}
            """#
        let headers = try HARImport.decode(Data(archive.utf8)).first?.responseHeaders
        XCTAssertEqual(
            headers, ["vary": "Origin, Accept", "set-cookie": "[redacted]", "content-type": "text/plain"])
    }

    func testHAREdgeCasesAndFFIPacketRoundTrip() async throws {
        // Fragment stripping, line-wrapped base64, no fabricated response content-type, valid HTTP version
        let harWithFragmentAndWrappedBase64 = #"""
            {"log":{"entries":[{"startedDateTime":"2026-12-14T01:00:00Z","time":12.5,
            "request":{"method":"GET","url":"https://example.test/page?a=1#section-2","headers":[]},
            "response":{"status":204,"headers":[],"content":{"mimeType":"application/octet-stream","encoding":"base64","text":"SGVs\r\nbG8="}}}]}}
            """#
        let decoded = try HARImport.decode(Data(harWithFragmentAndWrappedBase64.utf8))
        let item = try XCTUnwrap(decoded.first)
        XCTAssertEqual(item.url, "https://example.test/page?a=1")
        XCTAssertEqual(item.protocolVersion, "HTTP/1.1")
        XCTAssertEqual(item.responseBody, Data("Hello".utf8))
        XCTAssertNil(item.responseHeaders?["content-type"])

        // Export and Replay both succeed because #fragment was stripped
        XCTAssertNoThrow(try ReplayDraft(capture: item))
        var nonFinite = item
        nonFinite = CapturedRequest(
            id: item.id, timestamp: item.timestamp, method: item.method, url: item.url,
            statusCode: 200, duration: .infinity, protocolVersion: "Local")
        let exported = try HARExport(request: nonFinite)
        let exportedText = String(decoding: exported.data, as: UTF8.self)
        XCTAssertTrue(exportedText.contains("\"httpVersion\":\"HTTP/1.1\""))
        XCTAssertFalse(exportedText.contains("\"Local\""))

        // Invalid HTTP method token in HAR is rejected
        let badMethodHAR = harWithFragmentAndWrappedBase64.replacingOccurrences(
            of: "\"method\":\"GET\"", with: "\"method\":\"GET; rm -rf /\"")
        XCTAssertThrowsError(try HARImport.decode(Data(badMethodHAR.utf8)))

        // Mock ProxyService execution records HTTP/1.1 protocolVersion instead of "Local"
        var mockDraft = ReplayDraft()
        mockDraft.url = "https://example.test/mock"
        let mockResult = try await ProxyService.execute(mockDraft, action: .statusCode(200))
        XCTAssertEqual(mockResult.protocolVersion, "HTTP/1.1")

        // FFI L3/L4/L7 packet builder & parser round-trip
        let rawHTTP = Data("GET /test HTTP/1.1\r\nHost: example.test\r\n\r\n".utf8)
        let tcp = try XCTUnwrap(
            RustCore.buildTCPPacket(
                sourceIP: "10.0.0.1", destIP: "10.0.0.2", sourcePort: 51234, destPort: 80,
                seqNumber: 10, ackNumber: 20, flagPsh: true, payload: rawHTTP
            ))
        let ip = try XCTUnwrap(
            RustCore.buildIPPacket(version: 4, protocol: 6, sourceIP: "10.0.0.1", destIP: "10.0.0.2", payload: tcp))
        let parsedIP = try XCTUnwrap(RustCore.parseIPPacket(data: ip))
        XCTAssertEqual(parsedIP.sourceIP, "10.0.0.1")
        XCTAssertEqual(parsedIP.destIP, "10.0.0.2")
        let parsedTCP = try XCTUnwrap(RustCore.parseTCPPacket(data: parsedIP.payload))
        XCTAssertEqual(parsedTCP.destPort, 80)
        let parsedHTTP = try XCTUnwrap(RustCore.parseHTTPRequest(data: parsedTCP.payload))
        XCTAssertEqual(parsedHTTP.method, "GET")
        XCTAssertEqual(parsedHTTP.url, "/test")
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
        // The negotiated version is known as soon as the body ends.
        for _ in 0..<10 {
            let delegate = ReplayDelegate()
            let (bytes, _) = try await URLSession.shared.bytes(for: draft.request(), delegate: delegate)
            for try await _ in bytes {}
            XCTAssertEqual(delegate.protocolVersion, "HTTP/1.1")
        }
        XCTAssertEqual(ReplayDelegate.version("h2"), "HTTP/2")
        XCTAssertEqual(ReplayDelegate.version("h3"), "HTTP/3")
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
