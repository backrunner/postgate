import Foundation
import PostGateShared
import SwiftUI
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

        XCTAssertNil(try CURL.draft(from: "wget https://example.test"))
        XCTAssertNil(try CURL.draft(from: "curl -s"))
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
        XCTAssertEqual(try CURL.draft(from: command), draft)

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
            CURL.draft(from: "curl --cacert ca.pem --future-opt tokenValue https://api.example.test/v1")
        )
        XCTAssertEqual(unknownFlag.url, "https://api.example.test/v1")

        // Pasting a shorter cURL command over a longer existing URL still imports the cURL draft
        let longExistingURL =
            "https://staging-environment.internal.example.test:8443/api/v2/organizations/123456789/members?page=1&per_page=100"
        let shortCurl = "curl https://example.test/ping"
        XCTAssertLessThan(shortCurl.count, longExistingURL.count)
        let pasted = try XCTUnwrap(CURL.importedDraft(replacing: longExistingURL, with: shortCurl))
        XCTAssertEqual(pasted.url, "https://example.test/ping")
        XCTAssertNil(try CURL.importedDraft(replacing: shortCurl, with: "curl https://example.test/pong"))
    }

    func testCURLImportShortOptionsKeepTheRequest() throws {
        func imported(_ command: String) throws -> ReplayDraft { try XCTUnwrap(CURL.draft(from: command)) }

        let delete = try imported("curl -sX DELETE https://example.test/items/1")
        XCTAssertEqual(delete.method, "DELETE")
        XCTAssertEqual(delete.url, "https://example.test/items/1")
        XCTAssertEqual(try imported("curl -sSLX PUT example.test -d x=1").method, "PUT")
        XCTAssertEqual(try imported("curl -sXPATCH example.test").method, "PATCH")

        let attached = try imported(#"curl -d'{"a":1}' -HX-Id:7 -uuser:pass https://example.test"#)
        XCTAssertEqual(attached.method, "POST")
        XCTAssertEqual(attached.body, #"{"a":1}"#)
        XCTAssertEqual(attached.headers, "X-Id: 7\nAuthorization: Basic dXNlcjpwYXNz")

        // The value of a skipped option is never mistaken for the URL or another option.
        XCTAssertEqual(try imported("curl -so out.json example.test/a").url, "http://example.test/a")
        XCTAssertEqual(try imported("curl -d '' https://example.test").method, "POST")
        XCTAssertEqual(try imported("curl https://example.test | grep -F x -r 5").headers, "")

        // An explicit header replaces the one an option implies.
        let json = try imported(#"curl --json '{}' -H 'Accept: text/plain' https://example.test"#)
        XCTAssertEqual(json.headers, "Accept: text/plain\nContent-Type: application/json")
        XCTAssertEqual(
            try imported("curl -r 0-99 --oauth2-bearer t -b a=1 -b b=2 https://example.test").headers,
            "Cookie: a=1; b=2\nRange: bytes=0-99\nAuthorization: Bearer t")

        // Browsers escape brackets for cURL’s globbing.
        XCTAssertEqual(
            try imported(#"curl 'https://example.test/?f\[a\]=1'"#).url, "https://example.test/?f[a]=1")
        XCTAssertEqual(
            try imported("curl -H 'Host: example.test' https://example.test/a").headers, "")
    }

    func testCURLImportRejectsWhatItCannotRepresent() {
        for command in [
            "curl -F a=b https://example.test", "curl -sF a=b https://example.test",
            "curl -T file https://example.test", "curl -d @body.json https://example.test",
            "curl -d@body.json https://example.test", "curl --data-binary @- https://example.test",
            "curl --json @body.json https://example.test", "curl --data-urlencode name@file https://example.test",
            "curl -H @headers.txt https://example.test", "curl -b cookies.txt https://example.test",
            "curl -X PROPFIND https://example.test", "curl -K config https://example.test",
            "curl --aws-sigv4 aws:amz https://example.test", "curl --digest -u a:b https://example.test",
            "curl -H 'Host: other.test' https://example.test", "curl https://a.test --next https://b.test",
            #"curl ^"https://example.test^""#,
        ] {
            XCTAssertThrowsError(try CURL.draft(from: command), command) { error in
                XCTAssertTrue(error is InputError, command)
            }
        }
        // Text that only looks like a file reference is still sent literally.
        XCTAssertEqual(try CURL.draft(from: "curl --data-raw @x https://example.test")?.body, "@x")
        XCTAssertEqual(
            try CURL.draft(from: "curl --data-urlencode a@b=c https://example.test")?.body, "a@b=c")
    }

    func testCURLExportEncodingsAndBinaryBodies() throws {
        var capture = CapturedRequest(method: "POST", url: "https://example.test/?f[a]=1", requestSize: 3)
        capture.requestHeaders = ["accept-encoding": "gzip, br", "content-type": "image/png"]
        capture.requestBody = Data([0, 255, 1])
        XCTAssertEqual(
            CURL.command(for: capture),
            """
            echo 'AP8B' | base64 --decode | \\
            curl \\
              -X 'POST' \\
              --globoff \\
              'https://example.test/?f[a]=1' \\
              --compressed \\
              -H 'content-type: image/png' \\
              --data-binary @-
            """)
        // Bytes that aren’t UTF-8 are binary even without a NUL.
        capture.requestBody = Data([0xE9])
        XCTAssertTrue(CURL.command(for: capture).contains("--data-binary @-"))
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

    func testBodyRenderingUsesDeclaredCharset() throws {
        func text(_ data: Data, _ type: String) -> String? {
            switch RenderedBody.make(data, contentType: type).kind {
            case .text(let text), .json(_, let text): text
            default: nil
            }
        }
        XCTAssertEqual(text(Data([0x63, 0x61, 0x66, 0xE9]), "text/plain; charset=ISO-8859-1"), "café")
        XCTAssertEqual(text(Data([0xC4, 0xE3, 0xBA, 0xC3]), "text/html; charset=\"gbk\""), "你好")
        XCTAssertEqual(text(Data([0x93, 0xFA, 0x96, 0x7B]), "text/html;charset=Shift_JIS"), "日本")
        let utf16 = try XCTUnwrap(#"{"a":"é"}"#.data(using: .utf16))
        XCTAssertEqual(text(utf16, "application/json; charset=utf-16"), #"{"a":"é"}"#)
        // UTF-8 with the wrong declaration still reads correctly.
        XCTAssertEqual(text(Data("café".utf8), "text/plain; charset=iso-8859-1"), "café")
        let undeclared = Data([0xE9, 0x74, 0x61, 0x67, 0x65])
        XCTAssertNil(text(undeclared, "text/plain"))
        XCTAssertNil(text(undeclared, "text/plain; charset=unknown"))
    }

    func testRequestInputsKeepStraightQuotes() async throws {
        struct Editor: View {
            @State var draft: ReplayDraft
            @FocusState var focus: EditorFocus?
            var body: some View { Form { RequestEditorSections(draft: $draft, focus: $focus) } }
        }
        var draft = ReplayDraft()
        draft.method = "POST"
        draft.headers = "X-Id: 1"
        draft.body = "{}"
        let state = AppState(storage: StorageService(databaseURL: FileManager.default.temporaryDirectory))
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: Editor(draft: draft).environment(state))
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        try await Task.sleep(for: .milliseconds(500))
        func inputs(_ view: UIView) -> [UIView & UITextInputTraits] {
            ((view as? UITextField).map { [$0] } ?? (view as? UITextView).map { [$0] } ?? [])
                + view.subviews.flatMap(inputs)
        }
        let found = inputs(window)
        XCTAssertGreaterThanOrEqual(found.count, 4)
        for input in found {
            XCTAssertTrue(input.becomeFirstResponder())
            XCTAssertEqual(input.smartQuotesType, .no)
            XCTAssertEqual(input.smartDashesType, .no)
            XCTAssertEqual(input.autocorrectionType, .no)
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
