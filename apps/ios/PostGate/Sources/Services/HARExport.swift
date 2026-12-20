import PostGateShared
import SwiftUI
import UniformTypeIdentifiers

extension UTType {
    static let httpArchive = UTType(importedAs: "com.postgate.har", conformingTo: .json)
}

// Export only the open transaction. The system file picker owns the output
// destination and the app never writes a second, unprotected temporary file.
struct HARExport: FileDocument {
    static let readableContentTypes: [UTType] = [.httpArchive]
    let data: Data

    init(configuration: ReadConfiguration) throws {
        guard let data = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        self.data = data
    }

    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: data)
    }

    init(request: CapturedRequest) throws {
        let url = try HTTPFields.url(request.url)
        let sent = HTTPFields.redacted(request.requestHeaders ?? [:])
        let received = HTTPFields.redacted(request.responseHeaders ?? [:])
        func headers(_ fields: [String: String]) -> [[String: String]] {
            fields.sorted { $0.key < $1.key }.map { ["name": $0.key, "value": $0.value] }
        }
        func content(_ body: Data?, _ fields: [String: String]) -> [String: Any] {
            let mime = fields.first { $0.key.lowercased() == "content-type" }?.value
            var output: [String: Any] = ["mimeType": mime ?? "application/octet-stream"]
            if let body {
                if let text = String(data: body, encoding: .utf8), !body.contains(0) {
                    output["text"] = text
                } else {
                    output["text"] = body.base64EncodedString()
                    output["encoding"] = "base64"
                }
            }
            return output
        }
        let rawVersion = request.protocolVersion.trimmingCharacters(in: .whitespacesAndNewlines)
        let httpVersion = rawVersion.uppercased().hasPrefix("HTTP/") ? rawVersion : "HTTP/1.1"
        let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        var outgoing: [String: Any] = [
            "method": request.method, "url": url.absoluteString, "httpVersion": httpVersion,
            "headers": headers(sent), "cookies": [], "headersSize": -1, "bodySize": request.requestSize,
            "queryString": query.map { ["name": $0.name, "value": $0.value ?? ""] },
        ]
        if let body = request.requestBody { outgoing["postData"] = content(body, sent) }
        var payload = content(request.responseBody, received)
        payload["size"] = request.responseSize
        let incoming: [String: Any] = [
            "status": request.statusCode ?? 0, "statusText": "", "httpVersion": httpVersion,
            "headers": headers(received), "cookies": [], "headersSize": -1, "bodySize": request.responseSize,
            "redirectURL": received.first { $0.key.lowercased() == "location" }?.value ?? "", "content": payload,
        ]
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let rawMilliseconds = (request.duration ?? 0) * 1000
        let milliseconds = rawMilliseconds.isFinite && rawMilliseconds >= 0 ? rawMilliseconds : 0
        let entry: [String: Any] = [
            "startedDateTime": iso.string(from: request.timestamp), "time": milliseconds,
            "request": outgoing, "response": incoming, "cache": [String: String](),
            "timings": ["send": 0, "wait": milliseconds, "receive": 0],
        ]
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "1"
        let log: [String: Any] = [
            "version": "1.2", "creator": ["name": "PostGate", "version": version], "entries": [entry],
        ]
        data = try JSONSerialization.data(
            withJSONObject: ["log": log], options: [.withoutEscapingSlashes, .sortedKeys])
        guard data.count <= 16 * 1024 * 1024 else { throw InputError("Encoded archive exceeds the 16 MB limit.") }
    }
}
