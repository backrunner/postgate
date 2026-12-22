import Foundation
import PostGateShared

/// Converts requests to and from the cURL commands that browser developer tools copy.
enum CURL {
    // MARK: Export

    static func command(method: String, url: String, headers: [(String, String)], body: Data?) -> String {
        var parts = ["curl"]
        let body = body ?? Data()
        let bodyText = body.contains(0) ? nil : String(data: body, encoding: .utf8)
        switch method {
        case "GET" where body.isEmpty:
            break
        case "HEAD" where body.isEmpty:
            parts.append("--head")
        default:
            parts.append("-X " + quote(method))
        }
        // Without this, cURL reads brackets and braces in the URL as ranges and lists.
        if url.contains(where: { "[]{}".contains($0) }) { parts.append("--globoff") }
        parts.append(quote(url))
        for (name, value) in headers where value != "[redacted]" {
            if name.lowercased() == "accept-encoding", value.lowercased() != "identity" {
                // Asks for the encodings this cURL supports and decodes the response.
                parts.append("--compressed")
            } else {
                parts.append("-H " + quote("\(name): \(value)"))
            }
        }
        guard !body.isEmpty else { return parts.joined(separator: " \\\n  ") }
        if let bodyText {
            parts.append("--data-raw " + quote(bodyText))
            return parts.joined(separator: " \\\n  ")
        }
        // A shell argument can’t hold arbitrary bytes, so binary bodies are piped in.
        parts.append("--data-binary @-")
        return "echo '\(body.base64EncodedString())' | base64 --decode | \\\n"
            + parts.joined(separator: " \\\n  ")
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
    static func importedDraft(replacing old: String, with new: String) throws -> ReplayDraft? {
        guard looksLikeCommand(new), !looksLikeCommand(old) else { return nil }
        return try draft(from: new)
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

    /// Short options with a long equivalent below. Other short options are flags that don’t
    /// change the request, such as -s or -L.
    private static let shortOptions: [Character: String] = [
        "A": "--user-agent", "b": "--cookie", "c": "--cookie-jar", "C": "--continue-at", "d": "--data",
        "D": "--dump-header", "e": "--referer", "E": "--cert", "F": "--form", "g": "--globoff", "G": "--get",
        "H": "--header", "I": "--head", "K": "--config", "m": "--max-time", "o": "--output", "P": "--ftp-port",
        "Q": "--quote", "r": "--range", "t": "--telnet-option", "T": "--upload-file", "u": "--user",
        "U": "--proxy-user", "w": "--write-out", "x": "--proxy", "X": "--request", "y": "--speed-time",
        "Y": "--speed-limit", "z": "--time-cond", ":": "--next",
    ]

    /// Options that change the request in ways a draft can’t represent.
    private static let unsupportedOptions: Set<String> = [
        "--form", "--form-string", "--upload-file", "--config", "--continue-at", "--time-cond", "--url-query",
        "--variable", "--aws-sigv4", "--digest", "--ntlm", "--negotiate", "--next",
    ]

    /// Options whose value is skipped because it affects the transfer, not the request.
    private static let ignoredValues: Set<String> = [
        "--output", "--max-time", "--connect-timeout", "--proxy", "--write-out", "--retry", "--retry-delay",
        "--retry-max-time", "--cacert", "--capath", "--cert", "--cert-type", "--key", "--key-type", "--pass",
        "--resolve", "--connect-to", "--limit-rate", "--max-redirs", "--cookie-jar", "--proto", "--proto-default",
        "--interface", "--speed-time", "--speed-limit", "--dump-header", "--ciphers", "--tls13-ciphers", "--curves",
        "--pinnedpubkey", "--crlfile", "--keepalive-time", "--expect100-timeout", "--dns-servers", "--dns-interface",
        "--dns-ipv4-addr", "--dns-ipv6-addr", "--doh-url", "--unix-socket", "--abstract-unix-socket", "--local-port",
        "--proxy-user", "--proxy-header", "--proxy-cacert", "--proxy-cert", "--proxy-key", "--noproxy", "--alt-svc",
        "--hsts", "--etag-compare", "--etag-save", "--rate", "--trace", "--trace-ascii", "--stderr", "--netrc-file",
        "--login-options", "--sasl-authzid", "--quote", "--ftp-port", "--telnet-option",
    ]

    /// Parses the subset of cURL that describes a single HTTP request. Returns nil when the text
    /// is not a cURL command or has no URL, and throws when importing would change the request.
    static func draft(from text: String) throws -> ReplayDraft? {
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("curl ^\"") else {
            throw InputError("This command is quoted for Windows. Copy it as cURL (bash) instead.")
        }
        let tokens = tokenize(text)
        guard tokens.first == "curl" else { return nil }
        var method: String?
        var explicitURL: String?
        var positional: [String] = []
        var headers: [(String, String)] = []
        // Headers that options imply. An explicit -H for the same name replaces them.
        var implied: [(String, String)] = []
        var cookies: [String] = []
        var body = ""
        var hasBody = false
        var asQuery = false
        var head = false
        var globoff = false
        var index = 1

        func imply(_ name: String, _ value: String) {
            implied.removeAll { $0.0 == name }
            implied.append((name, value))
        }

        func addBody(_ value: String, separator: String = "&") {
            body += (body.isEmpty ? "" : separator) + value
            hasBody = true
        }

        func addHeader(_ header: String) {
            if let colon = header.firstIndex(of: ":") {
                let name = header[..<colon].trimmingCharacters(in: .whitespaces)
                let value = header[header.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                if !name.isEmpty { headers.append((name, value)) }
            } else if header.hasSuffix(";") {
                headers.append((String(header.dropLast()), ""))  // cURL’s form for an empty value.
            }
        }

        /// Applies one option. Its value is attached, as in -XPOST, or the next token.
        func apply(_ option: String, attached: String? = nil) throws {
            guard !unsupportedOptions.contains(option), !option.hasPrefix("--expand-") else {
                throw InputError("Replay can’t import the \(option) option. Remove it, then paste the command again.")
            }
            func value() -> String? {
                if let attached { return attached }
                guard index < tokens.count else { return nil }
                index += 1
                return tokens[index - 1]
            }
            func content(isFile: (String) -> Bool = { $0.hasPrefix("@") }) throws -> String? {
                guard let value = value() else { return nil }
                guard !isFile(value) else {
                    throw InputError(
                        "This command reads \(option) from a file, which Replay can’t open. Replace the file name with its contents, then paste the command again."
                    )
                }
                return value
            }
            switch option {
            case "--request": method = value()?.uppercased()
            case "--header":
                if let header = try content() { addHeader(header) }
            case "--data", "--data-binary", "--data-ascii":
                if let value = try content() { addBody(value) }
            case "--data-raw":
                if let value = value() { addBody(value) }
            case "--data-urlencode":
                if let value = try content(isFile: { !$0.contains("=") && $0.contains("@") }) {
                    addBody(encodeDataURLEncode(value))
                }
            case "--json":
                if let value = try content() {
                    addBody(value, separator: "")
                    imply("Content-Type", "application/json")
                    imply("Accept", "application/json")
                }
            case "--cookie":
                if let value = try content(isFile: { !$0.isEmpty && !$0.contains("=") }), !value.isEmpty {
                    cookies.append(value)
                }
            case "--user-agent":
                if let value = value() { imply("User-Agent", value) }
            case "--referer":
                if let value = value() { imply("Referer", value) }
            case "--user":
                if let value = value() { imply("Authorization", "Basic " + Data(value.utf8).base64EncodedString()) }
            case "--oauth2-bearer":
                if let value = value() { imply("Authorization", "Bearer " + value) }
            case "--range":
                if let value = value() { imply("Range", "bytes=" + value) }
            case "--url": explicitURL = value()
            case "--head": head = true
            case "--get": asQuery = true
            case "--globoff": globoff = true
            default:
                if ignoredValues.contains(option) { _ = value() }
            }
        }

        while index < tokens.count {
            let token = tokens[index]
            index += 1
            if token.hasPrefix("--") {
                let parts = token.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
                try apply(String(parts[0]), attached: parts.count == 2 ? String(parts[1]) : nil)
            } else if token.hasPrefix("-") {
                // Short flags can share a token, and the last one can carry its value: -sXPOST.
                var rest = token.dropFirst()
                while let short = rest.popFirst() {
                    guard let option = shortOptions[short] else { continue }
                    if ["--head", "--get", "--globoff", "--next"].contains(option) {
                        try apply(option)
                    } else {
                        try apply(option, attached: rest.isEmpty ? nil : String(rest))
                        break
                    }
                }
            } else {
                positional.append(token)
            }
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
        if !globoff {
            // Browsers escape the characters that cURL would otherwise expand.
            for character in "[]{}" {
                target = target.replacingOccurrences(of: "\\\(character)", with: String(character))
            }
        }
        if asQuery {
            if !body.isEmpty { target += (target.contains("?") ? "&" : "?") + body }
            body = ""
            hasBody = false
        }

        let resolved = method ?? (head ? "HEAD" : hasBody ? "POST" : "GET")
        guard HTTPFields.methods.contains(resolved) else {
            throw InputError("Replay doesn’t support the \(resolved) method.")
        }
        if let host = headers.first(where: { $0.0.lowercased() == "host" })?.1,
            host.lowercased() != URLParts(target).host.lowercased()
        {
            throw InputError(
                "This command sets a Host header that differs from its URL, which Replay can’t send. Remove the header, then paste the command again."
            )
        }

        if !cookies.isEmpty { headers.append(("Cookie", cookies.joined(separator: "; "))) }
        let names = Set(headers.map { $0.0.lowercased() })
        headers += implied.filter { !names.contains($0.0.lowercased()) }

        var draft = ReplayDraft()
        draft.method = resolved
        draft.url = target
        draft.headers = headers.filter { name, _ in
            !name.hasPrefix(":") && !HTTPFields.managed.contains(name.lowercased())
        }
        .map { "\($0.0): \($0.1)" }
        .joined(separator: "\n")
        draft.body = body
        return draft
    }

    /// Splits a POSIX shell command line, honoring quotes, ANSI-C `$'…'` strings and
    /// backslash line continuations. Stops at a pipe or separator that ends the command.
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
            case _ where !started && "|;&".contains(c):
                return tokens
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
