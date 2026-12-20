import Darwin
import Foundation
import UniformTypeIdentifiers

// A file rule owns a bounded snapshot. Never interpret values from earlier
// prototypes as filesystem paths, even after the app restarts.
struct MockFile: Codable, Sendable {
    let name: String
    let type: String
    let body: Data

    static let limit = 1024 * 1024
    static func read(_ url: URL) async throws -> String {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        let body = try file.read(upToCount: limit + 1) ?? Data()
        guard body.count <= limit else { throw InputError("Choose a file up to 1 MB.") }
        let type = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
        let snapshot = MockFile(name: url.lastPathComponent, type: type, body: body)
        return String(decoding: try JSONEncoder().encode(snapshot), as: UTF8.self)
    }

    static func decode(_ value: String) throws -> MockFile {
        guard let snapshot = try? JSONDecoder().decode(Self.self, from: Data(value.utf8)),
            snapshot.body.count <= limit, !snapshot.name.isEmpty,
            snapshot.type.rangeOfCharacter(from: .controlCharacters) == nil
        else { throw InputError("Select the file again to save a local copy.") }
        return snapshot
    }
}

extension ReplayDraft {
    private static func isValidIPv6Literal(_ literal: String) -> Bool {
        var addr = in6_addr()
        return !literal.utf8.contains(0) && literal.withCString { inet_pton(AF_INET6, $0, &addr) == 1 }
    }

    static func destination(_ host: String) throws -> URLComponents {
        guard !host.isEmpty else {
            throw InputError("Enter a host and optional port, such as staging.example.com:8443.")
        }
        // Allow bare IPv6 literals like "::1" as well as bracketed "[::1]:8080"
        let normalizedHost: String
        if !host.contains("[") && !host.contains("]") && isValidIPv6Literal(host) {
            normalizedHost = "[\(host)]"
        } else {
            guard !host.hasSuffix(":") else {
                throw InputError("Enter a host and optional port, such as staging.example.com:8443.")
            }
            normalizedHost = host
        }
        if normalizedHost.hasPrefix("[") {
            guard let closeBracket = normalizedHost.firstIndex(of: "]") else {
                throw InputError("Enter a host and optional port, such as staging.example.com:8443.")
            }
            let inner = String(normalizedHost[normalizedHost.index(after: normalizedHost.startIndex)..<closeBracket])
            guard isValidIPv6Literal(inner) else {
                throw InputError("Enter a valid IPv6 literal, such as [::1]:8080.")
            }
        }
        guard
            normalizedHost.utf8.allSatisfy({
                (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || ".-:[]".utf8.contains($0)
            }),
            let parts = URLComponents(string: "https://" + normalizedHost, encodingInvalidCharacters: false),
            let name = parts.host, !name.isEmpty, (1...65535).contains(parts.port ?? 443),
            !name.hasPrefix("."), (normalizedHost.hasPrefix("[") || !name.contains(".."))
        else { throw InputError("Enter a host and optional port, such as staging.example.com:8443.") }
        return parts
    }

    func changingHost(to host: String) throws -> Self {
        let target = try Self.destination(host)
        guard var parts = URLComponents(url: try HTTPFields.url(url), resolvingAgainstBaseURL: false),
            let targetHost = target.host
        else { throw InputError("Check the request URL.") }
        let formattedHost =
            (targetHost.contains(":") && !targetHost.hasPrefix("["))
            ? "[\(targetHost)]"
            : targetHost
        parts.percentEncodedHost = formattedHost
        parts.port = target.port
        var draft = self
        draft.url = try HTTPFields.url(parts.string ?? "").absoluteString
        draft.headers = HTTPFields.lines(
            try HTTPFields.headers(headers).filter {
                ["accept", "content-type"].contains($0.key.lowercased())
            })
        return draft
    }

    func savedCopy() throws -> Self {
        _ = try request()
        var draft = self
        draft.headers = HTTPFields.lines(try HTTPFields.headers(headers).filter { !HTTPFields.isSensitive($0.key) })
        return draft
    }
}
