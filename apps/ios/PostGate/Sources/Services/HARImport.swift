import Foundation
import PostGateShared

enum HARImport {
    private struct Header: Decodable {
        let name: String
        let value: String
    }

    private struct Content: Decodable {
        let text: String?
        let encoding: String?
        let mimeType: String?
        let size: Int64?

        func data() throws -> Data? {
            guard let text else { return nil }
            if encoding?.lowercased() == "base64" {
                guard let decoded = Data(base64Encoded: text, options: .ignoreUnknownCharacters) else {
                    throw InputError("Invalid base64 in HAR body.")
                }
                if decoded.isEmpty, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    throw InputError("Invalid base64 in HAR body.")
                }
                return decoded
            }
            return Data(text.utf8)
        }
    }

    private struct Entry: Decodable {
        struct Request: Decodable {
            let method, url: String
            let httpVersion: String?
            let headers: [Header]
            let postData: Content?
            let bodySize: Int64?
        }
        struct Response: Decodable {
            let status: Int
            let headers: [Header]
            let content: Content?
            let bodySize: Int64?
        }
        let startedDateTime: String
        let time: Double?
        let request: Request
        let response: Response
    }

    private struct Archive: Decodable {
        struct Log: Decodable { let entries: [Entry] }
        let log: Log
    }

    static func read(_ file: URL, source: String = "HAR") async throws -> [CapturedRequest] {
        let scoped = file.startAccessingSecurityScopedResource()
        defer { if scoped { file.stopAccessingSecurityScopedResource() } }
        let input = try FileHandle(forReadingFrom: file)
        defer { try? input.close() }
        let cap = 16 * 1024 * 1024
        guard let data = try input.read(upToCount: cap + 1), data.count <= cap else {
            throw InputError("Select a nonempty HAR file up to 16 MB.")
        }
        return try decode(data, source: source)
    }

    static func decode(_ data: Data, source: String = "HAR") throws -> [CapturedRequest] {
        guard let entries = try? JSONDecoder().decode(Archive.self, from: data).log.entries, !entries.isEmpty else {
            throw InputError("Select a HAR file containing HTTP requests.")
        }
        let iso = ISO8601DateFormatter()
        let precise = ISO8601DateFormatter()
        precise.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return try entries.map { entry in
            let request = entry.request
            let response = entry.response
            guard HTTPFields.isValidToken(request.method) else {
                throw InputError("Invalid HTTP method in archive.")
            }
            // Never persist credentials or fragments embedded in an imported URL.
            var displayURL = request.url
            if var parts = URLComponents(string: request.url),
                parts.user != nil || parts.password != nil || parts.fragment != nil
            {
                parts.user = nil
                parts.password = nil
                parts.fragment = nil
                guard let clean = parts.string else { throw InputError("Invalid URL in archive.") }
                displayURL = clean
            }
            guard let start = precise.date(from: entry.startedDateTime) ?? iso.date(from: entry.startedDateTime) else {
                throw InputError("An entry has an invalid start time.")
            }
            let sent = try request.postData?.data()
            let received = try response.content?.data()
            let rawVersion = request.httpVersion?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let protocolVersion = rawVersion.uppercased().hasPrefix("HTTP/") ? rawVersion : "HTTP/1.1"
            var capture = CapturedRequest(
                timestamp: start, method: request.method, url: displayURL,
                statusCode: response.status > 0 ? response.status : nil,
                duration: entry.time.flatMap { !$0.isFinite || $0 < 0 ? nil : $0 / 1000 },
                requestSize: max(request.bodySize ?? 0, Int64(sent?.count ?? 0)),
                responseSize: max(response.bodySize ?? 0, response.content?.size ?? 0, Int64(received?.count ?? 0)),
                processName: source, protocolVersion: protocolVersion
            )
            capture.requestHeaders = headers(request.headers, fallbackMime: request.postData?.mimeType)
            capture.responseHeaders = headers(response.headers, fallbackMime: nil)
            capture.requestBody = sent
            capture.responseBody = received
            return capture
        }
    }

    private static func headers(_ input: [Header], fallbackMime: String?) -> [String: String] {
        // Repeating these is an error, so joining their values would only corrupt them.
        let single: Set = ["content-type", "content-length", "location"]
        var fields = [String: String]()
        for item in input {
            guard !item.name.contains(where: \.isNewline), !item.value.contains(where: \.isNewline) else { continue }
            let name = item.name.lowercased()
            if let earlier = fields[name], !single.contains(name) {
                fields[name] = earlier + ", " + item.value
            } else {
                fields[name] = item.value
            }
        }
        if fields["content-type"] == nil,
            let trimmedMime = fallbackMime?.trimmingCharacters(in: .whitespacesAndNewlines),
            !trimmedMime.isEmpty,
            !trimmedMime.contains(where: \.isNewline),
            trimmedMime.lowercased() != "application/octet-stream"
        {
            fields["content-type"] = trimmedMime
        }
        return HTTPFields.redacted(fields)
    }
}
