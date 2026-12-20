import Foundation
import PostGateShared
import XCTest

@testable import PostGate

/// Covers the parsing and formatting that backs the Capture, Replay and Rules screens.
@MainActor
final class InterfaceLogicTests: XCTestCase {
    func testCURLImportFromBrowserCommand() throws {
        let command = #"""
            curl 'https://api.example.test/v1/items?limit=2' \
              -H 'accept: application/json' \
              -H 'accept-encoding: gzip, deflate, br' \
              -H 'content-type: application/json' \
              -H 'x-trace: it'\''s' \
              --data-raw $'{"name":"Line\nTwo"}' \
              --compressed
            """#
        let draft = try XCTUnwrap(CURL.draft(from: command))
        XCTAssertEqual(draft.method, "POST")
        XCTAssertEqual(draft.url, "https://api.example.test/v1/items?limit=2")
        XCTAssertEqual(draft.body, "{\"name\":\"Line\nTwo\"}")
        // Managed headers such as Accept-Encoding are dropped so the draft validates.
        XCTAssertEqual(
            draft.headers, "accept: application/json\ncontent-type: application/json\nx-trace: it's")
        XCTAssertNoThrow(try draft.request())
    }

    func testCURLImportOptions() throws {
        let head = try XCTUnwrap(CURL.draft(from: "curl -I example.test"))
        XCTAssertEqual(head.method, "HEAD")
        XCTAssertEqual(head.url, "http://example.test")

        let put = try XCTUnwrap(CURL.draft(from: #"curl -XPUT "https://example.test/a" -d "x=1" -d "y=2""#))
        XCTAssertEqual(put.method, "PUT")
        XCTAssertEqual(put.body, "x=1&y=2")

        let query = try XCTUnwrap(CURL.draft(from: "curl -G https://example.test/search -d q=swift"))
        XCTAssertEqual(query.method, "GET")
        XCTAssertEqual(query.url, "https://example.test/search?q=swift")
        XCTAssertEqual(query.body, "")

        let auth = try XCTUnwrap(CURL.draft(from: "curl -u user:pass -o out.json https://example.test"))
        XCTAssertEqual(auth.headers, "Authorization: Basic dXNlcjpwYXNz")
        XCTAssertEqual(auth.url, "https://example.test")

        XCTAssertNil(CURL.draft(from: "wget https://example.test"))
        XCTAssertNil(CURL.draft(from: "curl -s"))
        XCTAssertFalse(CURL.looksLikeCommand("https://example.test/curl"))
    }

    func testCURLExportRoundTrips() throws {
        var draft = ReplayDraft()
        draft.method = "PATCH"
        draft.url = "https://example.test/it's"
        draft.headers = "Content-Type: application/json\nX-Note: a 'quoted' value"
        draft.body = "{\"ok\": true}"
        let command = CURL.command(for: draft)
        XCTAssertTrue(command.hasPrefix("curl \\\n  -X 'PATCH'"))
        XCTAssertEqual(CURL.draft(from: command), draft)

        var capture = CapturedRequest(method: "GET", url: "https://example.test/")
        capture.requestHeaders = [
            "Authorization": "[redacted]",
            "Accept": "*/*",
            ":authority": "example.test",
            ":method": "GET",
            ":path": "/",
            ":scheme": "https",
            "Content-Length": "0",
        ]
        let exported = CURL.command(for: capture)
        XCTAssertFalse(exported.contains("redacted"))
        XCTAssertFalse(exported.contains("-X"))
        XCTAssertFalse(exported.contains(":authority"))
        XCTAssertFalse(exported.contains(":method"))
        XCTAssertFalse(exported.lowercased().contains("content-length"))
        XCTAssertTrue(exported.contains("-H 'Accept: */*'"))
    }

    func testCURLSecurityQuotingEscapesAndPasteOverLongURL() throws {
        // Shell-quote method to prevent command injection
        let injected = CURL.command(
            method: "POST'$(whoami)'", url: "https://example.test", headers: [], body: nil)
        XCTAssertTrue(injected.contains("-X 'POST'\\''$(whoami)'\\'''"))

        // GET with body emits -X 'GET' and round-trips with explicit -X GET
        let getWithBody = CURL.command(
            method: "GET", url: "https://example.test/query", headers: [], body: Data("{\"a\":1}".utf8))
        XCTAssertTrue(getWithBody.contains("-X 'GET'"))
        let parsedGetBody = try XCTUnwrap(CURL.draft(from: getWithBody))
        XCTAssertEqual(parsedGetBody.method, "GET")
        XCTAssertEqual(parsedGetBody.body, "{\"a\":1}")

        // --data-urlencode with -G percent-encodes values safely
        let urlEncoded = try XCTUnwrap(
            CURL.draft(
                from: #"curl -G "https://example.test/search" --data-urlencode "q=hello world&x=1" --data-urlencode "=a+b""#
            ))
        XCTAssertEqual(urlEncoded.method, "GET")
        XCTAssertEqual(urlEncoded.url, "https://example.test/search?q=hello%20world%26x%3D1&a%2Bb")
        XCTAssertNoThrow(try HTTPFields.url(urlEncoded.url))

        // ANSI-C $'...' escapes: \xHH (including UTF-8 multi-byte), \uXXXX, \\, \', \"
        let ansi = try XCTUnwrap(
            CURL.draft(
                from: #"curl https://example.test/ansi --data-raw $'it\'s \"quoted\" \\ \x41 \xc3\xa9 \u2603 \ud83d\ude80'"#
            ))
        XCTAssertEqual(ansi.body, "it's \"quoted\" \\ A é ☃ 🚀")

        // Unknown flags with non-scheme values do not steal a scheme-bearing URL
        let unknownFlag = try XCTUnwrap(
            CURL.draft(from: "curl --aws-sigv4 aws:amz:us-east-1:s3 --future-opt tokenValue https://api.example.test/v1")
        )
        XCTAssertEqual(unknownFlag.url, "https://api.example.test/v1")

        // Pasting a shorter cURL command over a longer existing URL still imports the cURL draft
        let longExistingURL =
            "https://staging-environment.internal.example.test:8443/api/v2/organizations/123456789/members?page=1&per_page=100"
        let shortCurl = "curl https://example.test/ping"
        XCTAssertLessThan(shortCurl.count, longExistingURL.count)
        let pasted = try XCTUnwrap(CURL.importedDraft(replacing: longExistingURL, with: shortCurl))
        XCTAssertEqual(pasted.url, "https://example.test/ping")
        XCTAssertNil(CURL.importedDraft(replacing: shortCurl, with: "curl https://example.test/pong"))
    }

    func testHeaderRowsRoundTrip() {
        let fields = HeaderText.parse("Accept: application/json\n\nX-Empty:\nNoColon\nAuthorization: Bearer a:b")
        XCTAssertEqual(fields.map(\.name), ["Accept", "X-Empty", "NoColon", "Authorization"])
        XCTAssertEqual(fields.map(\.value), ["application/json", "", "", "Bearer a:b"])
        var edited = fields
        edited.append(HeaderText.Field())
        XCTAssertEqual(
            HeaderText.serialize(edited),
            "Accept: application/json\nX-Empty: \nNoColon: \nAuthorization: Bearer a:b")
        XCTAssertEqual(HeaderText.serialize([HeaderText.Field(), HeaderText.Field(name: " ")]), "")
    }

    func testJSONPrinterKeepsKeyOrder() {
        let source = #"{"zeta":1,"alpha":[true,null,{"k":"v, \"q\""}],"empty":{},"list":[],"n":-1.5e3}"#
        let (segments, truncated) = JSONPrinter.format([UInt8](source.utf8), limit: .max)
        XCTAssertFalse(truncated)
        XCTAssertEqual(
            segments.map(\.1).joined(),
            """
            {
              "zeta": 1,
              "alpha": [
                true,
                null,
                {
                  "k": "v, \\"q\\""
                }
              ],
              "empty": {},
              "list": [],
              "n": -1.5e3
            }
            """)
        let keys = segments.filter { if case .key = $0.0 { true } else { false } }.map(\.1)
        XCTAssertEqual(keys, [#""zeta""#, #""alpha""#, #""k""#, #""empty""#, #""list""#, #""n""#])
        XCTAssertTrue(JSONPrinter.format([UInt8](source.utf8), limit: 10).truncated)
    }

    func testBodyRendering() {
        if case .json = RenderedBody.make(Data(#"[1, 2]"#.utf8), contentType: "").kind {
        } else {
            XCTFail("JSON arrays should be formatted")
        }
        if case .text(let text) = RenderedBody.make(Data("{not json".utf8), contentType: "text/plain").kind {
            XCTAssertEqual(text, "{not json")
        } else {
            XCTFail("Invalid JSON should fall back to text")
        }
        if case .binary(let hex) = RenderedBody.make(Data([0x89, 0x50, 0, 0x47]), contentType: "").kind {
            XCTAssertTrue(hex.hasPrefix("0000  89 50 00 47"))
        } else {
            XCTFail("Bytes with NUL should render as binary")
        }
        if case .empty = RenderedBody.make(Data(), contentType: "").kind {} else { XCTFail("Empty body") }

        // Large heavily-indented JSON (>64 KB raw) that compacts under 64 KB when formatted must still report truncated=true
        let paddedJSON = "[" + String(repeating: "        1,\n", count: 6500) + "1]"
        XCTAssertGreaterThan(paddedJSON.utf8.count, RenderedBody.previewLimit)
        let renderedJSON = RenderedBody.make(Data(paddedJSON.utf8), contentType: "application/json")
        if case .json = renderedJSON.kind {
            XCTAssertTrue(renderedJSON.truncated)
        } else {
            XCTFail("Expected JSON kind")
        }
    }

    func testFormatting() {
        XCTAssertEqual(Format.duration(0.0004), "<1 ms")
        XCTAssertEqual(Format.duration(0.082), "82 ms")
        XCTAssertEqual(Format.duration(1.5), "1.50 s")
        XCTAssertNil(Format.duration(nil))
        XCTAssertEqual(Format.reason(200), "OK")
        XCTAssertEqual(Format.reason(404), "Not Found")
        XCTAssertEqual(Format.reason(nil), "No Response")
        let parts = URLParts("https://api.example.test:8443/v1/a%20b?q=1")
        XCTAssertEqual(parts.host, "api.example.test:8443")
        XCTAssertEqual(parts.path, "/v1/a%20b?q=1")
        XCTAssertEqual(URLParts("https://example.test").path, "/")
    }

    func testCaptureFilters() {
        let item = CapturedRequest(
            method: "POST", url: "https://api.example.test/v1", statusCode: 404, processName: "HAR")
        XCTAssertTrue(
            CaptureFilters(method: "POST", status: 4, source: "HAR", host: "api.example.test")
                .matches(item, search: "v1"))
        XCTAssertFalse(CaptureFilters(host: "example.test").matches(item, search: ""))
        XCTAssertTrue(CaptureFilters().matches(item, search: "40"))
        XCTAssertFalse(CaptureFilters().matches(item, search: "04"))
        XCTAssertEqual(CaptureFilters(method: "GET", status: 2).summary, "GET · 2xx")
    }

    func testDeleteSingleCaptureAndSavedURL() async throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".db")
        addTeardownBlock { try? FileManager.default.removeItem(at: file) }
        let state = AppState(storage: StorageService(databaseURL: file))
        await state.initialize()
        try await state.storage.saveCapturedRequests([
            CapturedRequest(id: "a", method: "GET", url: "https://example.test/a"),
            CapturedRequest(id: "b", method: "GET", url: "https://example.test/b"),
        ])
        try await state.reload()
        await state.deleteCaptures(["a"])
        XCTAssertEqual(state.captures.map(\.id), ["b"])
        XCTAssertNil(state.error)

        var draft = ReplayDraft()
        draft.url = "https://example.test/saved"
        try await state.storage.saveDraft(
            JSONEncoder().encode(draft), method: "GET", name: "Saved", collection: "Favorites")
        let saved = try await state.storage.collections().first?.requests.first
        XCTAssertEqual(saved?.url, "https://example.test/saved")
    }

    func testRuleSummaries() {
        XCTAssertEqual(RuleForm(Rule(pattern: "*", action: .statusCode(404))).summary, "Mock 404 Not Found")
        XCTAssertEqual(RuleForm(Rule(pattern: "*", action: .headers(["A": "1", "B": "2"]))).summary, "Add 2 headers")
        XCTAssertEqual(RuleForm(Rule(pattern: "*", action: .speed(50))).summary, "Throttle to 50 KB/s")
        XCTAssertEqual(RuleForm.Kind.allCases.count, RuleForm.Category.allCases.flatMap(\.kinds).count)
    }
}
