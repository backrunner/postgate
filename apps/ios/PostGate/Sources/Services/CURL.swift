import Foundation
import PostGateShared

/// Converts requests to and from the cURL commands that browser developer tools copy.
enum CURL {
    // MARK: Export

    static func command(method: String, url: String, headers: [(String, String)], body: Data?) -> String {
        var parts = ["curl"]
        switch method {
        case "GET": break
        case "HEAD": parts.append("--head")
        default: parts.append("-X \(method)")
        }
        parts.append(quote(url))
        for (name, value) in headers where value != "[redacted]" {
            parts.append("-H " + quote("\(name): \(value)"))
        }
        if let body, !body.isEmpty, !body.contains(0), let text = String(data: body, encoding: .utf8) {
            parts.append("--data-raw " + quote(text))
        }
        return parts.joined(separator: " \\\n  ")
    }

    static func command(for capture: CapturedRequest) -> String {
        let headers = (capture.requestHeaders ?? [:]).sorted { $0.key.lowercased() < $1.key.lowercased() }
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
        return trimmed.hasPrefix("curl ") || trimmed.hasPrefix("curl\t")
    }

    /// Parses the subset of cURL that describes a single HTTP request. Returns nil
    /// when the text is not a cURL command or has no URL.
    static func draft(from text: String) -> ReplayDraft? {
        let tokens = tokenize(text)
        guard tokens.first == "curl" else { return nil }
        var method: String?
        var url: String?
        var headers: [(String, String)] = []
        var data: [String] = []
        var asQuery = false
        var index = 1

        func next() -> String? {
            index += 1
            return index < tokens.count ? tokens[index] : nil
        }

        let skipsValue: Set<String> = [
            "-o", "--output", "-m", "--max-time", "--connect-timeout", "-x", "--proxy", "-w", "--write-out",
            "--retry", "--cacert", "--cert", "--key", "--resolve", "-K", "--config", "--limit-rate",
            "--max-redirs", "-r", "--range", "-c", "--cookie-jar", "-F", "--form", "-T", "--upload-file",
            "--proto", "--interface", "-y", "-Y", "--speed-time", "--speed-limit",
        ]

        while index < tokens.count {
            let token = tokens[index]
            switch token {
            case "-X", "--request": method = next()?.uppercased()
            case "-H", "--header":
                if let header = next(), let colon = header.firstIndex(of: ":") {
                    let name = header[..<colon].trimmingCharacters(in: .whitespaces)
                    let value = header[header.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                    if !name.isEmpty { headers.append((name, value)) }
                }
            case "-d", "--data", "--data-raw", "--data-binary", "--data-ascii", "--data-urlencode":
                if let value = next() { data.append(value) }
            case "--json":
                if let value = next() {
                    data.append(value)
                    headers.append(("Content-Type", "application/json"))
                    headers.append(("Accept", "application/json"))
                }
            case "-b", "--cookie": if let value = next() { headers.append(("Cookie", value)) }
            case "-A", "--user-agent": if let value = next() { headers.append(("User-Agent", value)) }
            case "-e", "--referer": if let value = next() { headers.append(("Referer", value)) }
            case "-u", "--user":
                if let value = next() {
                    headers.append(("Authorization", "Basic " + Data(value.utf8).base64EncodedString()))
                }
            case "--url": url = next()
            case "-I", "--head": method = "HEAD"
            case "-G", "--get": asQuery = true
            default:
                if skipsValue.contains(token) {
                    index += 1
                } else if token.hasPrefix("-X"), token.count > 2 {
                    method = String(token.dropFirst(2)).uppercased()
                } else if !token.hasPrefix("-"), url == nil {
                    url = token
                }
            }
            index += 1
        }

        guard var target = url?.trimmingCharacters(in: .whitespacesAndNewlines), !target.isEmpty else {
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
        draft.body = ["GET", "HEAD"].contains(draft.method) ? "" : body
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
                while let q = chars.popFirst(), q != "'" {
                    guard q == "\\", let escaped = chars.popFirst() else {
                        current.append(q)
                        continue
                    }
                    switch escaped {
                    case "n": current.append("\n")
                    case "t": current.append("\t")
                    case "r": current.append("\r")
                    default: current.append(escaped)
                    }
                }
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
