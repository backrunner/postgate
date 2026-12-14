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
    static func destination(_ host: String) throws -> URLComponents {
        guard !host.isEmpty, !host.hasSuffix(":"),
            host.utf8.allSatisfy({
                (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || ".-:[]".utf8.contains($0)
            }),
            let parts = URLComponents(string: "https://" + host, encodingInvalidCharacters: false),
            let name = parts.host, !name.isEmpty, (1...65535).contains(parts.port ?? 443),
            !name.hasPrefix("."), !name.contains("..")
        else { throw InputError("Enter a host and optional port, such as staging.example.com:8443.") }
        return parts
    }

    func changingHost(to host: String) throws -> Self {
        let target = try Self.destination(host)
        guard var parts = URLComponents(url: try HTTPFields.url(url), resolvingAgainstBaseURL: false)
        else { throw InputError("Check the request URL.") }
        parts.host = target.host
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
