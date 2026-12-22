import PostGateShared
import SwiftUI

enum EditorFocus: Hashable {
    case url, bulkHeaders, body
    case headerName(UUID)
    case headerValue(UUID)
}

/// The URL, header and body sections of an editable request, for use inside a `Form`.
struct RequestEditorSections: View {
    @Binding var draft: ReplayDraft
    var focus: FocusState<EditorFocus?>.Binding
    /// Labels the request line when other content sits beside or above it.
    var title: LocalizedStringKey?

    var body: some View {
        if let title {
            Section {
                RequestLine(draft: $draft, focus: focus)
            } header: {
                Text(title)
            } footer: {
                URLHint(url: draft.url, editing: focus.wrappedValue == .url)
            }
        } else {
            Section {
                RequestLine(draft: $draft, focus: focus)
            } footer: {
                URLHint(url: draft.url, editing: focus.wrappedValue == .url)
            }
        }
        HeaderEditorSection(text: $draft.headers, focus: focus)
        BodyEditorSection(draft: $draft, focus: focus)
    }
}

// MARK: - Request line

/// The method and URL of a request. Pasting a cURL command into the URL imports it.
struct RequestLine: View {
    @Binding var draft: ReplayDraft
    var focus: FocusState<EditorFocus?>.Binding
    @Environment(AppState.self) private var state
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var importProblem: Problem?

    var body: some View {
        // At the largest text sizes on iPhone, the URL takes the full width below the method
        // instead of a narrow column beside it.
        let layout =
            typeSize.isAccessibilitySize && sizeClass != .regular
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 12))
        layout {
            MethodMenu(method: $draft.method)
            TextField("https://api.example.com/path", text: $draft.url, axis: .vertical)
                // The chip's size; on iPhone it fits a typical host on the first line instead of
                // leaving "https://" on a line of its own.
                .font(.subheadline.monospaced())
                .lineLimit(1...6)
                .keyboardType(.URL)
                .textContentType(.URL)
                .submitLabel(.done)
                .focused(focus, equals: .url)
                .accessibilityLabel("URL")
                .accessibilityIdentifier("replayURL")
                .onChange(of: draft.url) { old, new in handleURL(old: old, new: new) }
        }
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .padding(.vertical, 2)
        .problemAlert($importProblem)
    }

    /// Pasting a cURL command imports it; Return ends editing instead of adding a line.
    private func handleURL(old: String, new: String) {
        do {
            if let imported = try CURL.importedDraft(replacing: old, with: new) {
                draft = imported
                focus.wrappedValue = nil
                state.notify("Imported cURL command", symbol: "terminal.fill")
                return
            }
        } catch {
            // Keep the request as it was rather than import something different.
            draft.url = old
            importProblem = Problem("Can’t Import cURL Command", error)
            return
        }
        if new.contains(where: \.isNewline) {
            draft.url = new.filter { !$0.isNewline }
            if new.last?.isNewline == true { focus.wrappedValue = nil }
        }
    }
}

/// Chooses the HTTP method, shown as a chip in the method’s color.
struct MethodMenu: View {
    @Binding var method: String

    var body: some View {
        let color = HTTPColor.method(method)
        Menu {
            Picker("Method", selection: $method) {
                ForEach(HTTPFields.methods, id: \.self) { method in
                    Text(method).tag(method)
                }
            }
        } label: {
            HStack(spacing: 4) {
                Text(method)
                    .font(.subheadline.monospaced().weight(.bold))
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.bold))
            }
            .foregroundStyle(color)
            .padding(.horizontal, 10)
            .frame(minHeight: 30)
            .background(color.opacity(0.13), in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.borderless)
        .fixedSize()
        .accessibilityLabel("Method")
        .accessibilityValue(method)
        .accessibilityIdentifier("replayMethod")
    }
}

/// Explains the URL field, or says why the URL can’t be sent once editing ends.
struct URLHint: View {
    let url: String
    let editing: Bool

    var body: some View {
        let text = url.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty {
            Text("Enter a URL, or paste a cURL command copied from your browser’s developer tools.")
        } else if !editing, let message = problem({ _ = try HTTPFields.url(text) }) {
            Label(message, systemImage: "exclamationmark.circle.fill").foregroundStyle(Palette.red)
        }
    }
}

// MARK: - Body

/// The request body. GET and HEAD requests show it only so an existing body can be removed.
struct BodyEditorSection: View {
    @Binding var draft: ReplayDraft
    var focus: FocusState<EditorFocus?>.Binding

    var body: some View {
        if !["GET", "HEAD"].contains(draft.method) || !draft.body.isEmpty {
            Section {
                TextField("Request body", text: $draft.body, axis: .vertical)
                    .font(.callout.monospaced())
                    .lineLimit(6...30)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused(focus, equals: .body)
                    .accessibilityLabel("Body")
                    .accessibilityIdentifier("replayBody")
            } header: {
                HStack {
                    Text("Body")
                    Spacer()
                    if !draft.body.isEmpty {
                        Text(Format.bytes(draft.body.utf8.count)).monospacedDigit().textCase(nil)
                    }
                    Menu {
                        Button("Format JSON", systemImage: "curlybraces") { formatJSON() }
                            .disabled(json == nil)
                        Button("Clear Body", systemImage: "xmark.circle", role: .destructive) { draft.body = "" }
                            .disabled(draft.body.isEmpty)
                    } label: {
                        Image(systemName: "ellipsis.circle")
                            .imageScale(.large)
                            .frame(minWidth: 44, minHeight: 28)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel("Body Options")
                    .textCase(nil)
                }
            } footer: {
                footer
            }
        }
    }

    @ViewBuilder private var footer: some View {
        if ["GET", "HEAD"].contains(draft.method) {
            VStack(alignment: .leading, spacing: 6) {
                Label("\(draft.method) requests can’t include a body.", systemImage: "exclamationmark.circle.fill")
                    .foregroundStyle(Palette.red)
                Button("Remove Body") { draft.body = "" }
                    .font(.footnote.weight(.semibold))
            }
        } else if json != nil, !hasHeader("content-type") {
            Button {
                draft.headers = [draft.headers, "Content-Type: application/json"].filter { !$0.isEmpty }
                    .joined(separator: "\n")
            } label: {
                Label("Add Content-Type: application/json", systemImage: "plus.circle")
            }
            .font(.footnote.weight(.semibold))
        }
    }

    private var json: Data? {
        let data = Data(draft.body.utf8)
        guard let first = draft.body.first(where: { !$0.isWhitespace }), first == "{" || first == "[",
            (try? JSONSerialization.jsonObject(with: data)) != nil
        else { return nil }
        return data
    }

    private func formatJSON() {
        guard let data = json else { return }
        draft.body = JSONPrinter.format([UInt8](data), limit: .max).segments.map(\.1).joined()
    }

    private func hasHeader(_ name: String) -> Bool {
        HeaderText.parse(draft.headers).contains { $0.name.lowercased() == name }
    }
}

// MARK: - Headers

/// Edits `Name: Value` header text as rows, with a raw text mode for pasting.
struct HeaderEditorSection: View {
    @Binding var text: String
    var focus: FocusState<EditorFocus?>.Binding
    var title: LocalizedStringKey = "Headers"
    var note: LocalizedStringKey?
    @State private var fields: [HeaderText.Field] = []
    @AppStorage("bulkEditHeaders") private var bulk = false
    @ScaledMetric(relativeTo: .callout) private var nameWidth: CGFloat = 132
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        Section {
            if bulk {
                TextField("Name: Value", text: $text, axis: .vertical)
                    .font(.callout.monospaced())
                    .lineLimit(3...16)
                    .focused(focus, equals: .bulkHeaders)
                    .accessibilityLabel(title)
                    .accessibilityIdentifier("replayHeaders")
            } else {
                ForEach($fields) { $field in
                    row($field)
                }
                .onDelete { fields.remove(atOffsets: $0) }
                // At the largest text sizes the two commands stack instead of wrapping side by side.
                let stacked = typeSize.isAccessibilitySize
                let layout =
                    stacked ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12)) : AnyLayout(HStackLayout())
                layout {
                    Button {
                        add()
                    } label: {
                        Label("Add Header", systemImage: "plus.circle.fill")
                    }
                    .accessibilityIdentifier("addHeader")
                    if !stacked { Spacer() }
                    Menu {
                        ForEach(HeaderText.presets, id: \.name) { preset in
                            Button {
                                add(preset.name, preset.value)
                            } label: {
                                Text(preset.name)
                                if !preset.value.isEmpty { Text(preset.value) }
                            }
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Text("Presets")
                            Image(systemName: "chevron.up.chevron.down")
                                .imageScale(.small)
                        }
                        .font(.subheadline.weight(.medium))
                        .frame(minHeight: 32)
                        .contentShape(Rectangle())
                    }
                    .accessibilityLabel("Common Headers")
                }
                .buttonStyle(.borderless)
            }
        } header: {
            HStack {
                HStack(spacing: 4) {
                    Text(title)
                    let count = HeaderText.parse(text).count
                    if count > 0 { Text("(\(count))").monospacedDigit() }
                }
                Spacer()
                Button(bulk ? "Edit as Rows" : "Bulk Edit") {
                    focus.wrappedValue = nil
                    bulk.toggle()
                }
                .font(.footnote.weight(.semibold))
                .buttonStyle(.borderless)
                .textCase(nil)
            }
        } footer: {
            if let message = problem({ _ = try HTTPFields.headers(text) }), !text.isEmpty {
                Label(message, systemImage: "exclamationmark.circle.fill").foregroundStyle(Palette.red)
            } else if let note {
                Text(note)
            }
        }
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .onAppear { fields = HeaderText.parse(text) }
        .onChange(of: fields) { _, new in
            guard !bulk else { return }
            let serialized = HeaderText.serialize(new)
            if serialized != text { text = serialized }
        }
        .onChange(of: text) { _, new in
            if !bulk, HeaderText.serialize(fields) != new { fields = HeaderText.parse(new) }
        }
        .onChange(of: bulk) { _, bulk in
            if !bulk { fields = HeaderText.parse(text) }
        }
    }

    private func row(_ field: Binding<HeaderText.Field>) -> some View {
        let id = field.wrappedValue.id
        let layout =
            typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
            : AnyLayout(HStackLayout(spacing: 10))
        return layout {
            TextField("Name", text: field.name)
                .font(.callout.monospaced().weight(.medium))
                .submitLabel(.next)
                .focused(focus, equals: .headerName(id))
                .onSubmit { focus.wrappedValue = .headerValue(id) }
                .frame(width: typeSize.isAccessibilitySize ? nil : nameWidth)
                .accessibilityLabel("Header name")
            if !typeSize.isAccessibilitySize {
                Divider()
            }
            TextField("Value", text: field.value)
                .font(.callout.monospaced())
                .submitLabel(.done)
                .focused(focus, equals: .headerValue(id))
                .accessibilityLabel("Value for \(field.wrappedValue.name.isEmpty ? "header" : field.wrappedValue.name)")
        }
    }

    private func add(_ name: String = "", _ value: String = "") {
        if let index = fields.firstIndex(where: { $0.name.lowercased() == name.lowercased() && !name.isEmpty }) {
            fields[index].value = value
            focus.wrappedValue = .headerValue(fields[index].id)
            return
        }
        let field = HeaderText.Field(name: name, value: value)
        withAnimation { fields.append(field) }
        focus.wrappedValue = name.isEmpty ? .headerName(field.id) : .headerValue(field.id)
    }
}

/// Returns the user-facing message of a validation failure, or nil when valid.
func problem(_ check: () throws -> Void) -> String? {
    do {
        try check()
        return nil
    } catch {
        return error.localizedDescription
    }
}
