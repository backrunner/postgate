import PostGateShared
import SwiftUI

struct RequestDetailView: View {
    let request: CapturedRequest
    var allowsReplay = true
    @Environment(AppState.self) private var state
    /// The section chosen last, which new details open on.
    @SceneStorage("requestDetailSection") private var remembered = Part.overview
    /// The section chosen here, or the one this detail was asked to open on.
    @State private var chosen: Part?
    @State private var replacement: ReplayDraft?
    @State private var confirmingExport = false
    @State private var exporting = false
    @State private var document: HARExport?
    @Environment(\.dynamicTypeSize) private var typeSize

    enum Part: String, CaseIterable {
        case overview, request, response
        var title: LocalizedStringKey {
            switch self {
            case .overview: "Overview"
            case .request: "Request"
            case .response: "Response"
            }
        }
    }

    /// - Parameter opening: The section to show first, such as the response after a replay,
    ///   instead of the one chosen last.
    init(request: CapturedRequest, allowsReplay: Bool = true, opening: Part? = nil) {
        self.request = request
        self.allowsReplay = allowsReplay
        _chosen = State(initialValue: opening)
    }

    private var parts: URLParts { URLParts(request.url) }

    private var section: Binding<Part> {
        Binding(
            get: { chosen ?? remembered },
            set: {
                chosen = $0
                remembered = $0
            })
    }

    var body: some View {
        List {
            switch section.wrappedValue {
            case .overview: overview
            case .request:
                HeadersSection(headers: request.requestHeaders)
                BodySection(
                    title: "Body", id: "\(request.id)-request-\(request.requestSize)", data: request.requestBody,
                    size: request.requestSize, headers: request.requestHeaders)
            case .response:
                Section {
                    LabeledContent("Status") { StatusText(code: request.statusCode, showsReason: true) }
                    if let duration = Format.duration(request.duration) {
                        LabeledContent("Time", value: duration)
                    }
                }
                HeadersSection(headers: request.responseHeaders)
                BodySection(
                    title: "Body",
                    id: "\(request.id)-response-\(request.statusCode ?? -1)-\(request.responseSize)",
                    data: request.responseBody, size: request.responseSize, headers: request.responseHeaders,
                    statusCode: request.statusCode)
            }
        }
        .listStyle(.insetGrouped)
        .readableWidth(820)
        .pinnedTopBar {
            Picker("Section", selection: section) {
                ForEach(Part.allCases, id: \.self) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .frame(maxWidth: 520)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity)
        }
        .navigationTitle(parts.path)
        .subtitle(parts.host)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if allowsReplay {
                    Button("Edit in Replay", systemImage: "paperplane") { openReplay() }
                        .disabled(state.running != nil)
                }
                Menu {
                    shareActions
                } label: {
                    Label("More", systemImage: Symbol.more)
                }
            }
        }
        .confirmationDialog(
            "Replace the Request in Replay?", isPresented: .isPresent($replacement),
            titleVisibility: .visible, presenting: replacement
        ) { draft in
            Button("Replace Request", role: .destructive) { state.openInReplay(draft) }
        } message: { _ in
            Text("Your unsent changes in Replay will be lost.")
        }
        .alert("Export This Request and Response?", isPresented: $confirmingExport) {
            Button("Export") { prepareExport() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(
                "The file includes the URL, headers and bodies. Common credential headers are masked. Check for other secrets before sharing."
            )
        }
        .fileExporter(
            isPresented: $exporting, document: document, contentType: .httpArchive,
            defaultFilename: "\(parts.host.isEmpty ? "PostGate" : parts.host) \(request.method)"
        ) { result in
            document = nil
            switch result {
            case .success: state.notify("Exported HAR file", symbol: "square.and.arrow.up.fill")
            case .failure(let error): state.fail("Couldn’t Export", error)
            }
        }
    }

    // MARK: Overview

    @ViewBuilder private var overview: some View {
        Section {
            VStack(alignment: .leading, spacing: 14) {
                HStack(alignment: .firstTextBaseline, spacing: 10) {
                    MethodBadge(method: request.method)
                    StatusText(code: request.statusCode, showsReason: true, font: .headline)
                    Spacer(minLength: 0)
                    if request.isIntercepted {
                        Label("Reviewed", systemImage: "hand.raised.fill")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }
                }
                Text(request.url)
                    .font(.callout.monospaced())
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("detailURL")
                Divider()
                let metrics =
                    typeSize.isAccessibilitySize
                    ? AnyLayout(VStackLayout(alignment: .leading, spacing: 10))
                    : AnyLayout(HStackLayout(alignment: .top, spacing: 12))
                metrics {
                    Metric(title: "Duration", value: Format.duration(request.duration) ?? "—")
                    Metric(title: "Size", value: Format.bytes(request.responseSize))
                    Metric(title: "Protocol", value: request.protocolVersion)
                }
            }
            .padding(.vertical, 6)
        }

        Section("Details") {
            LabeledContent("Host", value: parts.host.isEmpty ? "—" : parts.host)
            if let source = request.processName { LabeledContent("Source", value: source) }
            LabeledContent("Started") {
                Text(request.timestamp.formatted(date: .abbreviated, time: .standard))
            }
            LabeledContent("Request Body", value: Format.bytes(request.requestSize))
            LabeledContent("Response Body", value: Format.bytes(request.responseSize))
        }
        .monospacedDigit()

        let query = URLComponents(string: request.url)?.queryItems ?? []
        if !query.isEmpty {
            Section {
                ForEach(Array(query.enumerated()), id: \.offset) { _, item in
                    FieldRow(name: item.name, value: item.value ?? "")
                }
            } header: {
                Text("Query Parameters")
            }
        }

        Section {
            shareActions
        }
    }

    @ViewBuilder private var shareActions: some View {
        Button("Copy URL", systemImage: "link") { state.copy(request.url, label: "URL") }
        Button("Copy as cURL", systemImage: "terminal") {
            state.copy(CURL.command(for: request), label: "cURL Command")
        }
        Button("Export as HAR…", systemImage: "square.and.arrow.up") { confirmingExport = true }
    }

    // MARK: Actions

    private func prepareExport() {
        Task {
            do {
                let record = request
                document = try await Task.detached(priority: .userInitiated) {
                    try HARExport(request: record)
                }.value
                exporting = true
            } catch { state.fail("Couldn’t Export", error) }
        }
    }

    private func openReplay() {
        do {
            let draft = try ReplayDraft(capture: request)
            if state.wouldReplaceDraft(with: draft) {
                replacement = draft
            } else {
                state.openInReplay(draft)
            }
        } catch { state.fail("Can’t Edit in Replay", error) }
    }
}

/// Headers sorted by name; credential values show as redacted.
struct HeadersSection: View {
    let headers: [String: String]?

    var body: some View {
        let fields = (headers ?? [:]).sorted { $0.key.lowercased() < $1.key.lowercased() }
        Section {
            if fields.isEmpty {
                Text("No Headers Recorded").foregroundStyle(.secondary)
            }
            ForEach(fields, id: \.key) { field in
                FieldRow(
                    name: field.key, value: field.value,
                    redacted: field.value == "[redacted]" || (HTTPFields.isSensitive(field.key) && field.value.isEmpty))
            }
        } header: {
            HStack {
                Text("Headers")
                Spacer()
                if !fields.isEmpty { Text(fields.count.formatted()).monospacedDigit() }
            }
        }
    }
}

/// A name above a monospaced value, with copy actions on long press.
struct FieldRow: View {
    let name: String
    let value: String
    var redacted = false
    @Environment(AppState.self) private var state

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(name)
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            if redacted {
                Label("Redacted", systemImage: "lock.fill")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            } else {
                Text(value.isEmpty ? " " : value)
                    .font(.callout.monospaced())
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.vertical, 2)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .contextMenu {
            if !redacted {
                Button("Copy Value", systemImage: "doc.on.doc") { state.copy(value, label: "Value") }
                Button("Copy “\(name): …”", systemImage: "text.quote") {
                    state.copy("\(name): \(value)", label: "Header")
                }
            }
        }
    }
}
