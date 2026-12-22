import Foundation
import PostGateShared
import os

struct InputError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

enum HTTPFields {
    static let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]
    static let managed: Set<String> = [
        "host", "content-length", "connection", "proxy-connection", "transfer-encoding",
        "upgrade", "keep-alive", "te", "trailer", "proxy-authorization", "accept-encoding",
    ]

    static func isSensitive(_ name: String) -> Bool {
        [
            "authorization", "cookie", "set-cookie", "proxy-authorization", "x-api-key", "x-auth-token",
            "api-key", "x-access-token", "x-csrf-token", "x-xsrf-token", "x-amz-security-token",
        ]
        .contains(name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }

    static func redacted(_ headers: [String: String]) -> [String: String] {
        var result = headers
        for key in headers.keys where isSensitive(key) { result[key] = "[redacted]" }
        return result
    }

    /// Percent-encodes characters a path or query can’t contain, such as [ and |, and keeps existing
    /// escapes. Foundation’s own encoding escapes them twice when a URL has both.
    private static func encoded(_ text: String) -> String {
        guard let scheme = text.range(of: "://"),
            let start = text[scheme.upperBound...].firstIndex(where: { "/?#".contains($0) })
        else { return text }
        let bytes = Array(text[start...].utf8)
        var result = String(text[..<start])
        for (index, byte) in bytes.enumerated() {
            let isEscape =
                byte == UInt8(ascii: "%") && index + 2 < bytes.count
                && bytes[(index + 1)...(index + 2)].allSatisfy { Character(UnicodeScalar($0)).isHexDigit }
            let isAllowed =
                (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
                || "-._~!$&'()*+,;=:@/?#".utf8.contains(byte)
            if isEscape || isAllowed {
                result.unicodeScalars.append(UnicodeScalar(byte))
            } else {
                result += String(format: "%%%02X", byte)
            }
        }
        return result
    }

    static func url(_ string: String) throws -> URL {
        let text = string.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.contains(where: { $0.isWhitespace || $0.isNewline }),
            let url = URL(string: encoded(text), encodingInvalidCharacters: true),
            ["http", "https"].contains(url.scheme?.lowercased()),
            let host = url.host, !host.isEmpty, url.user == nil, url.password == nil,
            url.fragment == nil, (1...65535).contains(url.port ?? 80)
        else {
            throw InputError("Enter a complete HTTP or HTTPS URL without credentials or a fragment.")
        }
        return url
    }

    static func isValidToken(_ text: String) -> Bool {
        !text.isEmpty
            && text.utf8.allSatisfy { byte in
                (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
                    || "!#$%&'*+-.^_\u{60}|~".utf8.contains(byte)
            }
    }

    static func headers(_ text: String) throws -> [String: String] {
        guard text.utf8.count <= 65536 else { throw InputError("Headers are limited to 64 KB.") }
        var names = Set<String>()
        var result = [String: String]()
        for line in text.split(whereSeparator: \.isNewline) {
            let pair = line.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
            guard pair.count == 2 else { throw InputError("Use one Name: Value pair per line.") }
            let key = pair[0].trimmingCharacters(in: .whitespaces)
            let value = pair[1].trimmingCharacters(in: .whitespaces)
            guard isValidToken(key), value.rangeOfCharacter(from: .controlCharacters) == nil
            else {
                throw InputError("Check the header names and values.")
            }
            guard !managed.contains(key.lowercased()) else {
                throw InputError("\(key) is managed by the network stack.")
            }
            guard names.insert(key.lowercased()).inserted else {
                throw InputError("Remove the duplicate \(key) header.")
            }
            result[key] = value
        }
        return result
    }

    static func lines(_ headers: [String: String]) -> String {
        headers.keys.sorted().map { "\($0): \(headers[$0] ?? "")" }.joined(separator: "\n")
    }
}

struct ReplayDraft: Equatable, Codable, Sendable {
    var method = "GET"
    var url = ""
    var headers = ""
    var body = ""

    init() {}

    init(capture: CapturedRequest) throws {
        guard HTTPFields.methods.contains(capture.method) else { throw InputError("This method can’t be replayed.") }
        _ = try HTTPFields.url(capture.url)
        url = capture.url
        method = capture.method
        let fields = (capture.requestHeaders ?? [:]).filter {
            !HTTPFields.isSensitive($0.key) && !HTTPFields.managed.contains($0.key.lowercased())
                && $0.value != "[redacted]" && !$0.key.hasPrefix(":")
        }
        headers = HTTPFields.lines(fields)
        if let data = capture.requestBody {
            guard let text = String(data: data, encoding: .utf8), !text.utf8.contains(0) else {
                throw InputError("Binary requests can’t be edited as text.")
            }
            body = text
        } else if capture.requestSize > 0 {
            throw InputError("This capture does not include the original request body.")
        }
    }

    func request() throws -> URLRequest {
        guard HTTPFields.methods.contains(method) else { throw InputError("Unsupported HTTP method.") }
        var request = URLRequest(url: try HTTPFields.url(url), timeoutInterval: 30)
        request.httpMethod = method
        request.allHTTPHeaderFields = try HTTPFields.headers(headers)
        if !body.isEmpty {
            guard method != "GET" && method != "HEAD" else { throw InputError("Remove the body for GET or HEAD.") }
            guard body.utf8.count <= 1024 * 1024 else { throw InputError("Request bodies are limited to 1 MB.") }
            request.httpBody = Data(body.utf8)
        }
        return request
    }
}

final class ReplayDelegate: NSObject, URLSessionTaskDelegate {
    private let negotiated = OSAllocatedUnfairLock<String?>(initialState: nil)

    /// The HTTP version of the response, once the task has finished.
    var protocolVersion: String? { negotiated.withLock { $0 } }

    /// Converts an ALPN name such as h2 to the form HAR archives use.
    static func version(_ name: String) -> String {
        switch name.lowercased() {
        case "h2", "h2c": "HTTP/2"
        case "h3": "HTTP/3"
        default: name.uppercased()
        }
    }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, didFinishCollecting metrics: URLSessionTaskMetrics
    ) {
        guard let name = metrics.transactionMetrics.last?.networkProtocolName else { return }
        negotiated.withLock { $0 = Self.version(name) }
    }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

enum ProxyService {
    static func execute(_ draft: ReplayDraft, action: RuleAction?, reviewed: Bool = false) async throws
        -> CapturedRequest
    {
        var request = try draft.request()
        let start = Date()
        let clock = ContinuousClock.now
        var bytesPerSecond: Int?
        var mock: (Int, [String: String], Data)?
        switch action {
        case .statusCode(let code):
            guard (200...599).contains(code) else { throw InputError("Use a status code from 200 to 599.") }
            mock = (code, [:], Data())
        case .body(let text):
            mock = (
                200, ["Content-Type": "text/plain; charset=utf-8"], draft.method == "HEAD" ? Data() : Data(text.utf8)
            )
        case .redirect(let destination):
            mock = (302, ["Location": try HTTPFields.url(destination).absoluteString], Data())
        case .headers(let headers):
            guard !headers.keys.contains(where: HTTPFields.isSensitive) else {
                throw InputError("Remove sensitive headers from the rule and enter them in Replay.")
            }
            for (key, value) in try HTTPFields.headers(HTTPFields.lines(headers)) {
                request.setValue(value, forHTTPHeaderField: key)
            }
        case .delay(let seconds):
            guard (0...60).contains(seconds) else { throw InputError("Delay must be between 0 and 60 seconds.") }
            try await Task.sleep(for: .seconds(seconds))
        case .file(let value):
            let file = try MockFile.decode(value)
            mock = (200, ["Content-Type": file.type], draft.method == "HEAD" ? Data() : file.body)
        case .speed(let kbps):
            guard (1...10240).contains(kbps) else { throw InputError("Enter a speed from 1 to 10,240 KB/s.") }
            bytesPerSecond = kbps * 1024
        case .host, .intercept:
            throw InputError("This rule needs review before sending.")
        case .cors, nil:
            break
        }
        try Task.checkCancellation()
        let status: Int
        var fields: [String: String]
        var body = Data()
        var protocolVersion = "HTTP/1.1"
        if let mock {
            (status, fields, body) = mock
        } else {
            let config = URLSessionConfiguration.ephemeral
            config.urlCache = nil
            config.httpCookieStorage = nil
            config.urlCredentialStorage = nil
            config.timeoutIntervalForResource = 60
            let session = URLSession(configuration: config)
            defer { session.invalidateAndCancel() }
            let delegate = ReplayDelegate()
            let (bytes, response) = try await secureConnectionRequired {
                try await session.bytes(for: request, delegate: delegate)
            }
            guard let http = response as? HTTPURLResponse else { throw URLError(.badServerResponse) }
            status = http.statusCode
            fields = http.allHeaderFields as? [String: String] ?? [:]
            let received = ContinuousClock.now
            for try await byte in bytes {
                guard body.count < 4 * 1024 * 1024 else { throw InputError("Response exceeds the 4 MB capture limit.") }
                body.append(byte)
                if body.count.isMultiple(of: 8192) { try Task.checkCancellation() }
            }
            protocolVersion = delegate.protocolVersion ?? protocolVersion
            // Pace delivery in Replay once the transfer is complete, so a slow rate can’t run into
            // the connection’s timeouts.
            if let bytesPerSecond {
                let target = received.advanced(by: .seconds(Double(body.count) / Double(bytesPerSecond)))
                if target > .now { try await Task.sleep(until: target, clock: .continuous) }
            }
            if action == .cors {
                for key in fields.keys where key.lowercased() == "access-control-allow-origin" { fields[key] = nil }
                fields["Access-Control-Allow-Origin"] = "*"
            }
        }
        let elapsed = clock.duration(to: .now).components
        var capture = CapturedRequest(
            timestamp: start, method: draft.method, url: request.url?.absoluteString ?? draft.url, statusCode: status,
            duration: Double(elapsed.seconds) + Double(elapsed.attoseconds) / 1e18,
            requestSize: Int64(request.httpBody?.count ?? 0), responseSize: Int64(body.count),
            processName: mock == nil ? "Replay" : "Mock",
            protocolVersion: protocolVersion,
            isIntercepted: reviewed
        )
        capture.requestHeaders = HTTPFields.redacted(request.allHTTPHeaderFields ?? [:])
        capture.responseHeaders = HTTPFields.redacted(fields)
        capture.requestBody = request.httpBody
        capture.responseBody = body
        return capture
    }

    /// Explains App Transport Security, whose system message doesn’t say which hosts it allows.
    private static func secureConnectionRequired<T>(_ load: () async throws -> T) async throws -> T {
        do { return try await load() } catch let error as URLError
            where error.code == .appTransportSecurityRequiresSecureConnection
        {
            throw InputError(
                "iOS blocks plain HTTP to public hosts. Use HTTPS, or a local address: an IP address, a .local name or a name without dots such as localhost."
            )
        }
    }
}
