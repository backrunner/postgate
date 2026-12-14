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
            if encoding == "base64" {
                guard let decoded = Data(base64Encoded: text) else { throw InputError("Invalid base64 in HAR body.") }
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
            // Never persist credentials embedded in the authority of an imported URL.
            var displayURL = request.url
            if var parts = URLComponents(string: request.url), parts.user != nil || parts.password != nil {
                parts.user = nil
                parts.password = nil
                guard let clean = parts.string else { throw InputError("Invalid URL in archive.") }
                displayURL = clean
            }
            guard let start = precise.date(from: entry.startedDateTime) ?? iso.date(from: entry.startedDateTime) else {
                throw InputError("An entry has an invalid start time.")
            }
            let sent = try request.postData?.data()
            let received = try response.content?.data()
            var capture = CapturedRequest(
                timestamp: start, method: request.method, url: displayURL,
                statusCode: response.status > 0 ? response.status : nil,
                duration: entry.time.flatMap { $0 < 0 ? nil : $0 / 1000 },
                requestSize: max(request.bodySize ?? 0, Int64(sent?.count ?? 0)),
                responseSize: max(response.bodySize ?? 0, response.content?.size ?? 0, Int64(received?.count ?? 0)),
                processName: source, protocolVersion: request.httpVersion ?? "HTTP"
            )
            capture.requestHeaders = headers(request.headers, mime: request.postData?.mimeType)
            capture.responseHeaders = headers(response.headers, mime: response.content?.mimeType)
            capture.requestBody = sent
            capture.responseBody = received
            return capture
        }
    }

    private static func headers(_ input: [Header], mime: String?) -> [String: String] {
        var fields = [String: String]()
        for item in input {
            guard !item.name.contains(where: \.isNewline), !item.value.contains(where: \.isNewline) else { continue }
            fields[item.name.lowercased()] = item.value
        }
        if fields["content-type"] == nil { fields["content-type"] = mime }
        return HTTPFields.redacted(fields)
    }
}
