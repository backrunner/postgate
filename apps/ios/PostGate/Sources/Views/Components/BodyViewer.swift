import SwiftUI
import UIKit

/// A rendered preview of a request or response body, prepared off the main thread.
struct RenderedBody: Sendable {
    enum Kind: Sendable {
        case empty
        case json(pretty: AttributedString, raw: String)
        case text(String)
        case image(width: Int, height: Int)
        case binary(hex: String)
    }

    let kind: Kind
    let truncated: Bool

    static let previewLimit = 64 * 1024
    private static let formatLimit = 2 * 1024 * 1024

    static func make(_ data: Data?, contentType: String) -> RenderedBody {
        guard var data, !data.isEmpty else { return RenderedBody(kind: .empty, truncated: false) }
        let mime = contentType.lowercased()
        if mime.hasPrefix("image/"), !mime.contains("svg"), let image = UIImage(data: data) {
            let scale = image.scale
            return RenderedBody(
                kind: .image(width: Int(image.size.width * scale), height: Int(image.size.height * scale)),
                truncated: false)
        }
        data = utf8(data, contentType: contentType)
        let head = data.prefix(previewLimit)
        guard !head.contains(0), let text = decode(head) else {
            return RenderedBody(kind: .binary(hex: hexDump(data.prefix(256))), truncated: data.count > 256)
        }
        let first = text.first { !$0.isWhitespace }
        if data.count <= formatLimit, mime.contains("json") || first == "{" || first == "[",
            (try? JSONSerialization.jsonObject(with: data, options: .fragmentsAllowed)) != nil
        {
            let (segments, cut) = JSONPrinter.format([UInt8](data), limit: previewLimit)
            return RenderedBody(
                kind: .json(pretty: JSONPrinter.highlight(segments), raw: text),
                truncated: cut || data.count > previewLimit)
        }
        return RenderedBody(kind: .text(text), truncated: data.count > previewLimit)
    }

    /// Converts text in the charset its Content-Type declares to UTF-8. Other bodies, and text
    /// that is already UTF-8 whatever its declaration, are returned unchanged.
    static func utf8(_ data: Data, contentType: String) -> Data {
        guard let encoding = charset(contentType), data.contains(0) || String(data: data, encoding: .utf8) == nil
        else { return data }
        return String(data: data, encoding: encoding).map { Data($0.utf8) } ?? data
    }

    private static func charset(_ contentType: String) -> String.Encoding? {
        for parameter in contentType.split(separator: ";").dropFirst() {
            let pair = parameter.split(separator: "=", maxSplits: 1).map {
                $0.trimmingCharacters(in: CharacterSet(charactersIn: " \t\"'")).lowercased()
            }
            guard pair.count == 2, pair[0] == "charset" else { continue }
            // Like browsers, read the older Chinese charsets as their superset.
            let name = ["gb2312", "gbk", "x-gbk"].contains(pair[1]) ? "gb18030" : pair[1]
            let encoding = CFStringConvertIANACharSetNameToEncoding(name as CFString)
            guard encoding != kCFStringEncodingInvalidId else { return nil }
            return String.Encoding(rawValue: CFStringConvertEncodingToNSStringEncoding(encoding))
        }
        return nil
    }

    /// Decodes a bounded prefix that may end in the middle of a UTF-8 scalar.
    private static func decode(_ data: Data) -> String? {
        for trim in 0...3 where trim < data.count || trim == 0 {
            if let text = String(data: data.dropLast(trim), encoding: .utf8) { return text }
        }
        return nil
    }

    private static func hexDump(_ data: Data) -> String {
        let bytes = [UInt8](data)
        return stride(from: 0, to: bytes.count, by: 8).map { offset in
            let row = bytes[offset..<min(offset + 8, bytes.count)]
            let hex = row.map { String(format: "%02X", $0) }.joined(separator: " ")
            let ascii = String(row.map { (32...126).contains($0) ? Character(UnicodeScalar($0)) : "." })
            return String(format: "%04X  ", offset) + hex.padding(toLength: 23, withPad: " ", startingAt: 0) + "  "
                + ascii
        }
        .joined(separator: "\n")
    }
}

/// Re-indents JSON text without reordering keys and tags each token for highlighting.
enum JSONPrinter {
    enum Token: Sendable { case punctuation, key, string, number, literal }

    static func format(_ bytes: [UInt8], limit: Int) -> (segments: [(Token, String)], truncated: Bool) {
        var out: [(Token, String)] = []
        var length = 0
        var depth = 0
        var i = 0
        let n = bytes.count

        func isSpace(_ b: UInt8) -> Bool { b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D }
        func skipSpace() { while i < n, isSpace(bytes[i]) { i += 1 } }
        func emit(_ token: Token, _ text: String) {
            if let last = out.last, last.0 == token {
                out[out.count - 1].1 += text
            } else {
                out.append((token, text))
            }
            length += text.utf16.count
        }
        func newline() { emit(.punctuation, "\n" + String(repeating: "  ", count: depth)) }

        while i < n {
            if length >= limit { return (out, true) }
            skipSpace()
            guard i < n else { break }
            let c = bytes[i]
            switch c {
            case UInt8(ascii: "{"), UInt8(ascii: "["):
                let close = c == UInt8(ascii: "{") ? UInt8(ascii: "}") : UInt8(ascii: "]")
                i += 1
                skipSpace()
                if i < n, bytes[i] == close {
                    emit(.punctuation, String(decoding: [c, close], as: UTF8.self))
                    i += 1
                } else {
                    emit(.punctuation, String(decoding: [c], as: UTF8.self))
                    depth += 1
                    newline()
                }
            case UInt8(ascii: "}"), UInt8(ascii: "]"):
                depth = max(0, depth - 1)
                newline()
                emit(.punctuation, String(decoding: [c], as: UTF8.self))
                i += 1
            case UInt8(ascii: ","):
                emit(.punctuation, ",")
                newline()
                i += 1
            case UInt8(ascii: ":"):
                emit(.punctuation, ": ")
                i += 1
            case UInt8(ascii: "\""):
                let start = i
                i += 1
                while i < n, bytes[i] != UInt8(ascii: "\"") { i += bytes[i] == UInt8(ascii: "\\") ? 2 : 1 }
                i = min(i + 1, n)
                var j = i
                while j < n, isSpace(bytes[j]) { j += 1 }
                let isKey = j < n && bytes[j] == UInt8(ascii: ":")
                emit(isKey ? .key : .string, String(decoding: bytes[start..<i], as: UTF8.self))
            default:
                let start = i
                while i < n, !isSpace(bytes[i]), !"{}[],:\"".utf8.contains(bytes[i]) { i += 1 }
                if i == start { i += 1 }
                let word = String(decoding: bytes[start..<i], as: UTF8.self)
                emit(["true", "false", "null"].contains(word) ? .literal : .number, word)
            }
        }
        return (out, false)
    }

    static func highlight(_ segments: [(Token, String)]) -> AttributedString {
        var result = AttributedString()
        for (token, text) in segments {
            var part = AttributedString(text)
            switch token {
            // The JSON colors of PostGate Desktop's body preview.
            case .punctuation: part.foregroundColor = .secondary
            case .key: part.foregroundColor = Palette.purple
            case .string: part.foregroundColor = Palette.amber
            case .number: part.foregroundColor = Palette.emerald
            case .literal: part.foregroundColor = Palette.orange
            }
            result.append(part)
        }
        return result
    }
}

/// A list section that previews a body with format, copy and size controls.
struct BodySection: View {
    private struct TaskKey: Equatable {
        let id: String
        let statusCode: Int?
        let size: Int64
        let dataCount: Int
        let contentType: String
    }

    let title: LocalizedStringKey
    /// Identifies the body so the preview re-renders only when it changes.
    let id: String
    let data: Data?
    let size: Int64
    let headers: [String: String]?
    var statusCode: Int? = nil
    @Environment(AppState.self) private var state
    @State private var rendered: RenderedBody?
    @AppStorage("prettyBodies") private var pretty = true

    private var contentType: String {
        headers?.first { $0.key.lowercased() == "content-type" }?.value ?? ""
    }

    var body: some View {
        Section {
            content
        } header: {
            HStack(alignment: .firstTextBaseline) {
                Text(title)
                Spacer()
                if size > 0 {
                    Text(Format.bytes(size)).monospacedDigit().textCase(nil)
                }
                if let text = copyableText {
                    Menu {
                        if case .json = rendered?.kind {
                            Picker("Format", selection: $pretty) {
                                Label("Formatted", systemImage: "text.alignleft").tag(true)
                                Label("Raw", systemImage: "text.justify.leading").tag(false)
                            }
                        }
                        Button("Copy Body", systemImage: "doc.on.doc") { state.copy(text, label: "Body") }
                    } label: {
                        Image(systemName: "ellipsis.circle")
                            .imageScale(.large)
                            .frame(minWidth: 44, minHeight: 28)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel("Body Options")
                    .textCase(nil)
                }
            }
        } footer: {
            if rendered?.truncated == true {
                Text("Showing the first \(Format.bytes(RenderedBody.previewLimit)). Copy the body to get all of it.")
            }
        }
        .task(
            id: TaskKey(
                id: id,
                statusCode: statusCode,
                size: size,
                dataCount: data?.count ?? -1,
                contentType: contentType
            )
        ) {
            let data = data
            let type = contentType
            rendered = await Task.detached(priority: .userInitiated) {
                RenderedBody.make(data, contentType: type)
            }.value
        }
    }

    private var copyableText: String? {
        guard let data, !data.isEmpty else { return nil }
        let text = RenderedBody.utf8(data, contentType: contentType)
        return text.contains(0) ? nil : String(data: text, encoding: .utf8)
    }

    @ViewBuilder private var content: some View {
        switch rendered?.kind {
        case nil:
            HStack {
                Spacer()
                ProgressView()
                Spacer()
            }
            .frame(minHeight: 44)
        case .empty:
            Text(size > 0 ? "Body Not Recorded" : "No Body").foregroundStyle(.secondary)
        case .json(let formatted, let raw):
            code(pretty ? Text(formatted) : Text(raw))
        case .text(let text):
            code(Text(text))
        case .image(let width, let height):
            VStack(alignment: .leading, spacing: 8) {
                if let data, let image = UIImage(data: data) {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: .infinity, maxHeight: 320)
                        .accessibilityLabel("Image preview")
                }
                Text("\(contentType.isEmpty ? "Image" : contentType) · \(width) × \(height)")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            .padding(.vertical, 4)
        case .binary(let hex):
            VStack(alignment: .leading, spacing: 8) {
                Label("Binary Data", systemImage: "doc.zipper").font(.subheadline.weight(.medium))
                Text(hex)
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            .padding(.vertical, 4)
        }
    }

    private func code(_ text: Text) -> some View {
        text
            .font(.footnote.monospaced())
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 4)
    }
}
