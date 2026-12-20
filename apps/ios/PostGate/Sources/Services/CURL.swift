import Foundation
import PostGateShared

/// Converts requests to and from the cURL commands that browser developer tools copy.
enum CURL {
    // MARK: Export

    static func command(method: String, url: String, headers: [(String, String)], body: Data?) -> String {
        var parts = ["curl"]
        let bodyText: String? =
            if let body, !body.isEmpty, !body.contains(0) {
                String(data: body, encoding: .utf8)
            } else {
                nil
            }
        switch method {
        case "GET" where bodyText == nil:
            break
        case "HEAD" where bodyText == nil:
            parts.append("--head")
        default:
            parts.append("-X " + quote(method))
        }
        parts.append(quote(url))
        for (name, value) in headers where value != "[redacted]" {
            parts.append("-H " + quote("\(name): \(value)"))
        }
        if let bodyText {
            parts.append("--data-raw " + quote(bodyText))
        }
        return parts.joined(separator: " \\\n  ")
    }

    static func command(for capture: CapturedRequest) -> String {
        let headers = (capture.requestHeaders ?? [:])
            .filter { name, _ in
                let lower = name.lowercased()
                return !lower.hasPrefix(":") && lower != "content-length"
            }
            .sorted { $0.key.lowercased() < $1.key.lowercased() }
        return command(
            method: capture.method, url: capture.url, headers: headers.map { ($0.key, $0.value) },
            body: capture.requestBody)
    }

    static func command(for draft: ReplayDraft) -> String {
        let headers = HeaderText.parse(draft.headers).filter { !$0.name.isEmpty }.map { ($0.name, $0.value) }
        return command(
            method: draft.method, url: draft.url.trimmingCharacters(in: .whitespacesAndNewlines), headers: headers,
            body: draft.body.isEmpty ? nil : Data(draft.body.utf8))
    }

    private static func quote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    // MARK: Import

    static func looksLikeCommand(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.hasPrefix("curl ") || trimmed.hasPrefix("curl\t") || trimmed.hasPrefix("curl\n")
            || trimmed.hasPrefix("curl\r")
    }

    /// Parses a pasted cURL command when replacing a non-cURL URL field value.
    static func importedDraft(replacing old: String, with new: String) -> ReplayDraft? {
        guard looksLikeCommand(new), !looksLikeCommand(old) else { return nil }
        return draft(from: new)
    }

    private static let formUnreserved = CharacterSet(
        charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~"
    )

    private static func encodeDataURLEncode(_ raw: String) -> String {
        func encode(_ text: String) -> String {
            text.addingPercentEncoding(withAllowedCharacters: formUnreserved) ?? text
        }
        if raw.hasPrefix("=") {
            return encode(String(raw.dropFirst()))
        }
        if let eq = raw.firstIndex(of: "=") {
            let name = String(raw[..<eq])
            let content = String(raw[raw.index(after: eq)...])
            return "\(name)=\(encode(content))"
        }
        return encode(raw)
    }

    /// Parses the subset of cURL that describes a single HTTP request. Returns nil
    /// when the text is not a cURL command or has no URL.
    static func draft(from text: String) -> ReplayDraft? {
        let tokens = tokenize(text)
        guard tokens.first == "curl" else { return nil }
        var method: String?
        var explicitURL: String?
        var positional: [String] = []
        var headers: [(String, String)] = []
        var data: [String] = []
        var asQuery = false
        var index = 1

        func next() -> String? {
            index += 1
            return index < tokens.count ? tokens[index] : nil
        }

        func addHeader(_ header: String) {
            if let colon = header.firstIndex(of: ":") {
                let name = header[..<colon].trimmingCharacters(in: .whitespaces)
                let value = header[header.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                if !name.isEmpty { headers.append((name, value)) }
            }
        }

        let skipsValue: Set<String> = [
            "-o", "--output", "-m", "--max-time", "--connect-timeout", "-x", "--proxy", "-w", "--write-out",
            "--retry", "--retry-delay", "--retry-max-time", "--cacert", "--capath", "--cert", "--cert-type",
            "--key", "--key-type", "--pass", "--resolve", "--connect-to", "-K", "--config", "--limit-rate",
            "--max-redirs", "-r", "--range", "-c", "--cookie-jar", "-F", "--form", "--form-string",
            "-T", "--upload-file", "--proto", "--proto-default", "--interface", "-y", "-Y", "--speed-time",
            "--speed-limit", "-D", "--dump-header", "-E", "--ciphers", "--tls13-ciphers", "--curves",
            "--pinnedpubkey", "--crlfile", "--aws-sigv4", "--oauth2-bearer", "--keepalive-time",
            "--expect100-timeout", "--dns-servers", "--dns-interface", "--dns-ipv4-addr", "--dns-ipv6-addr",
            "--doh-url", "--unix-socket", "--abstract-unix-socket", "--local-port", "-U", "--proxy-user",
            "--proxy-header", "--proxy-cacert", "--proxy-cert", "--proxy-key", "--noproxy", "--alt-svc",
            "--hsts", "--etag-compare", "--etag-save", "--rate", "--variable", "--trace", "--trace-ascii",
            "--stderr", "--netrc-file", "--login-options", "--sasl-authzid", "-z", "--time-cond",
            "-C", "--continue-at", "-Q", "--quote",
        ]

        while index < tokens.count {
            let token = tokens[index]
            switch token {
            case "-X", "--request":
                method = next()?.uppercased()
            case "-H", "--header":
                if let header = next() { addHeader(header) }
            case "-d", "--data", "--data-raw", "--data-binary", "--data-ascii":
                if let value = next() { data.append(value) }
            case "--data-urlencode":
                if let value = next() { data.append(encodeDataURLEncode(value)) }
            case "--json":
                if let value = next() {
                    data.append(value)
                    headers.append(("Content-Type", "application/json"))
                    headers.append(("Accept", "application/json"))
                }
            case "-b", "--cookie":
                if let value = next() { headers.append(("Cookie", value)) }
            case "-A", "--user-agent":
                if let value = next() { headers.append(("User-Agent", value)) }
            case "-e", "--referer":
                if let value = next() { headers.append(("Referer", value)) }
            case "-u", "--user":
                if let value = next() {
                    headers.append(("Authorization", "Basic " + Data(value.utf8).base64EncodedString()))
                }
            case "--url":
                explicitURL = next()
            case "-I", "--head":
                method = "HEAD"
            case "-G", "--get":
                asQuery = true
            default:
                if skipsValue.contains(token) {
                    index += 1
                } else if token.hasPrefix("--"), let eq = token.firstIndex(of: "=") {
                    let flag = String(token[..<eq])
                    let value = String(token[token.index(after: eq)...])
                    switch flag {
                    case "--request": method = value.uppercased()
                    case "--header": addHeader(value)
                    case "--data", "--data-raw", "--data-binary", "--data-ascii": data.append(value)
                    case "--data-urlencode": data.append(encodeDataURLEncode(value))
                    case "--json":
                        data.append(value)
                        headers.append(("Content-Type", "application/json"))
                        headers.append(("Accept", "application/json"))
                    case "--cookie": headers.append(("Cookie", value))
                    case "--user-agent": headers.append(("User-Agent", value))
                    case "--referer": headers.append(("Referer", value))
                    case "--user":
                        headers.append(("Authorization", "Basic " + Data(value.utf8).base64EncodedString()))
                    case "--url": explicitURL = value
                    default: break
                    }
                } else if token.hasPrefix("-X"), token.count > 2 {
                    method = String(token.dropFirst(2)).uppercased()
                } else if !token.hasPrefix("-") {
                    positional.append(token)
                }
            }
            index += 1
        }

        let selectedURL =
            explicitURL
            ?? positional.first(where: {
                let lower = $0.lowercased()
                return lower.hasPrefix("http://") || lower.hasPrefix("https://")
            })
            ?? positional.first

        guard var target = selectedURL?.trimmingCharacters(in: .whitespacesAndNewlines), !target.isEmpty else {
            return nil
        }
        if !target.contains("://") { target = "http://" + target }
        var body = data.joined(separator: "&")
        if asQuery, !body.isEmpty {
            target += (target.contains("?") ? "&" : "?") + body
            body = ""
        }

        var draft = ReplayDraft()
        draft.url = target
        let resolved = method ?? (body.isEmpty ? "GET" : "POST")
        draft.method = HTTPFields.methods.contains(resolved) ? resolved : (body.isEmpty ? "GET" : "POST")
        var seen = Set<String>()
        draft.headers = headers.filter { name, _ in
            let key = name.lowercased()
            return !key.hasPrefix(":") && !HTTPFields.managed.contains(key) && seen.insert(key).inserted
        }
        .map { "\($0.0): \($0.1)" }
        .joined(separator: "\n")
        draft.body = draft.method == "HEAD" ? "" : body
        return draft
    }

    /// Splits a POSIX shell command line, honoring quotes, ANSI-C `$'…'` strings and
    /// backslash line continuations.
    static func tokenize(_ text: String) -> [String] {
        var tokens: [String] = []
        var current = ""
        var started = false
        var chars = Array(text)[...]

        func flush() {
            if started { tokens.append(current) }
            current = ""
            started = false
        }

        func readHex(maxDigits: Int) -> UInt32? {
            var count = 0
            var value: UInt32 = 0
            while count < maxDigits, let next = chars.first, let digit = next.hexDigitValue {
                chars.removeFirst()
                value = (value << 4) | UInt32(digit)
                count += 1
            }
            return count > 0 ? value : nil
        }

        while let c = chars.popFirst() {
            switch c {
            case "\\":
                guard let escaped = chars.popFirst() else { break }
                if escaped.isNewline { continue }  // Line continuation.
                current.append(escaped)
                started = true
            case "'":
                started = true
                while let q = chars.popFirst(), q != "'" { current.append(q) }
            case "\"":
                started = true
                while let q = chars.popFirst(), q != "\"" {
                    if q == "\\", let escaped = chars.first, "\"\\$`\n".contains(escaped) {
                        chars.removeFirst()
                        if !escaped.isNewline { current.append(escaped) }
                    } else {
                        current.append(q)
                    }
                }
            case "$" where chars.first == "'":
                chars.removeFirst()
                started = true
                var pendingBytes: [UInt8] = []
                func flushPendingBytes() {
                    guard !pendingBytes.isEmpty else { return }
                    if let decoded = String(bytes: pendingBytes, encoding: .utf8) {
                        current.append(decoded)
                    } else {
                        for b in pendingBytes {
                            current.append(Character(UnicodeScalar(b)))
                        }
                    }
                    pendingBytes.removeAll(keepingCapacity: true)
                }
                while let q = chars.popFirst(), q != "'" {
                    guard q == "\\", let escaped = chars.popFirst() else {
                        flushPendingBytes()
                        current.append(q)
                        continue
                    }
                    switch escaped {
                    case "n":
                        flushPendingBytes()
                        current.append("\n")
                    case "t":
                        flushPendingBytes()
                        current.append("\t")
                    case "r":
                        flushPendingBytes()
                        current.append("\r")
                    case "a":
                        flushPendingBytes()
                        current.append("\u{07}")
                    case "b":
                        flushPendingBytes()
                        current.append("\u{08}")
                    case "e", "E":
                        flushPendingBytes()
                        current.append("\u{1B}")
                    case "f":
                        flushPendingBytes()
                        current.append("\u{0C}")
                    case "v":
                        flushPendingBytes()
                        current.append("\u{0B}")
                    case "\\", "'", "\"":
                        flushPendingBytes()
                        current.append(escaped)
                    case "x":
                        if let byteVal = readHex(maxDigits: 2) {
                            pendingBytes.append(UInt8(truncatingIfNeeded: byteVal))
                        } else {
                            flushPendingBytes()
                            current.append("x")
                        }
                    case "u":
                        flushPendingBytes()
                        if let code = readHex(maxDigits: 4) {
                            if (0xD800...0xDBFF).contains(code),
                                chars.count >= 6,
                                chars[chars.startIndex] == "\\",
                                chars[chars.index(after: chars.startIndex)] == "u"
                            {
                                let saved = chars
                                chars.removeFirst(2)
                                if let low = readHex(maxDigits: 4), (0xDC00...0xDFFF).contains(low),
                                    let scalar = UnicodeScalar(0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00))
                                {
                                    current.append(Character(scalar))
                                    continue
                                }
                                chars = saved
                            }
                            if let scalar = UnicodeScalar(code) {
                                current.append(Character(scalar))
                            }
                        } else {
                            current.append("u")
                        }
                    case "U":
                        flushPendingBytes()
                        if let code = readHex(maxDigits: 8), let scalar = UnicodeScalar(code) {
                            current.append(Character(scalar))
                        } else {
                            current.append("U")
                        }
                    case "0"..."7":
                        var octalValue = UInt32(escaped.asciiValue! - UInt8(ascii: "0"))
                        var digits = 1
                        while digits < 3, let next = chars.first, ("0"..."7").contains(next) {
                            chars.removeFirst()
                            octalValue = (octalValue << 3) | UInt32(next.asciiValue! - UInt8(ascii: "0"))
                            digits += 1
                        }
                        pendingBytes.append(UInt8(truncatingIfNeeded: octalValue))
                    default:
                        flushPendingBytes()
                        current.append(escaped)
                    }
                }
                flushPendingBytes()
            case "^" where chars.first?.isNewline == true:
                chars.removeFirst()  // Windows cmd continuation.
            default:
                if c.isWhitespace || c.isNewline {
                    flush()
                } else {
                    current.append(c)
                    started = true
                }
            }
        }
        flush()
        return tokens
    }
}

/// Converts between the editable header rows and the `Name: Value` text stored in drafts.
enum HeaderText {
    struct Field: Identifiable, Equatable {
        let id: UUID
        var name: String
        var value: String

        init(id: UUID = UUID(), name: String = "", value: String = "") {
            self.id = id
            self.name = name
            self.value = value
        }

        var isEmpty: Bool {
            name.trimmingCharacters(in: .whitespaces).isEmpty && value.trimmingCharacters(in: .whitespaces).isEmpty
        }
    }

    static func parse(_ text: String) -> [Field] {
        text.split(whereSeparator: \.isNewline).map { line in
            guard let colon = line.firstIndex(of: ":") else {
                return Field(name: line.trimmingCharacters(in: .whitespaces))
            }
            return Field(
                name: line[..<colon].trimmingCharacters(in: .whitespaces),
                value: line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces))
        }
    }

    static func serialize(_ fields: [Field]) -> String {
        fields.filter { !$0.isEmpty }
            .map { "\($0.name.trimmingCharacters(in: .whitespaces)): \($0.value.trimmingCharacters(in: .whitespaces))" }
            .joined(separator: "\n")
    }

    /// Common request headers offered when adding a field.
    static var presets: [(name: String, value: String)] {
        [
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("Authorization", "Bearer "),
            ("Cache-Control", "no-cache"),
            ("User-Agent", "PostGate"),
            ("Accept-Language", "en-US"),
            ("If-None-Match", ""),
            ("X-Request-ID", UUID().uuidString.lowercased()),
        ]
    }
}
