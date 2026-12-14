import PostGateShared
import SwiftUI

struct ReplayView: View {
    @Environment(AppState.self) private var state
    @Environment(\.horizontalSizeClass) private var sizeClass
    @FocusState private var focus: EditorFocus?
    @State private var library = false
    @State private var saving = false
    @State private var clearing = false

    /// Wide enough for the request and its response side by side.
    private static let columnsWidth: CGFloat = 900

    private var canSend: Bool {
        state.running == nil && !state.editingRules
            && !state.draft.url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        NavigationStack {
            GeometryReader { proxy in
                if sizeClass == .regular && proxy.size.width >= Self.columnsWidth {
                    columns
                } else {
                    stacked
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle("Replay")
            // The request line leads this editor, so the title stays in the bar. On iPad the
            // tab bar takes its place.
            .toolbarTitleDisplayMode(.inline)
            .toolbar { toolbar }
            .sheet(isPresented: $library) { CollectionsView() }
            .sheet(isPresented: $saving) { SaveRequestSheet(draft: state.draft) }
            .sheet(isPresented: Binding(get: { state.review != nil }, set: { if !$0 { state.review = nil } })) {
                if let draft = state.review { InterceptView(draft: draft) }
            }
            .confirmationDialog("Clear this request?", isPresented: $clearing, titleVisibility: .visible) {
                Button("Clear Request", role: .destructive) {
                    state.draft = ReplayDraft()
                    state.result = nil
                }
            } message: {
                Text("The URL, headers, body and last response are removed. Saved requests aren’t affected.")
            }
            .sensoryFeedback(trigger: state.result?.id) { _, id in id == nil ? nil : .success }
        }
    }

    /// The request with its response below, on iPhone and in narrow windows.
    private var stacked: some View {
        @Bindable var state = state
        return ScrollViewReader { proxy in
            Form {
                RequestEditorSections(draft: $state.draft, focus: $focus)
                    .disabled(state.running != nil)
                ResponseSection(running: state.running, result: state.result, saved: state.saveHistory) { anchor in
                    withAnimation { proxy.scrollTo(ResponseSection.firstRow, anchor: anchor) }
                }
            }
            .readableWidth()
        }
    }

    /// The request beside its full response, when the window has room for both.
    private var columns: some View {
        @Bindable var state = state
        return HStack(spacing: 0) {
            Form {
                RequestEditorSections(draft: $state.draft, focus: $focus, title: "Request")
                    .disabled(state.running != nil)
            }
            ResponsePane(running: state.running, result: state.result, saved: state.saveHistory)
        }
    }

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            Button("Collections", systemImage: "books.vertical") {
                focus = nil
                library = true
            }
            .disabled(state.running != nil)
        }
        if focus != nil, UIDevice.current.userInterfaceIdiom != .pad {
            // The keyboard toolbar misreports its layout on iOS 26, so Done lives in the navigation bar.
            // An iPad keyboard has its own dismiss key, and beside the tab bar there's no room to spare.
            ToolbarItem(placement: .topBarTrailing) {
                Button("Done") { focus = nil }
                    .fontWeight(.semibold)
                    .accessibilityIdentifier("dismissReplayKeyboard")
            }
        }
        ToolbarItem(placement: .topBarTrailing) { moreMenu }
        ToolbarItem(placement: .topBarTrailing) {
            if let running = state.running {
                Button("Stop", systemImage: "stop.fill") { running.cancel() }
                    .accessibilityIdentifier("stopRequest")
            } else {
                Button {
                    focus = nil
                    state.send(state.draft)
                } label: {
                    Label("Send", systemImage: "paperplane.fill").labelStyle(.titleAndIcon)
                }
                .prominentButtonStyle()
                .disabled(!canSend)
                .keyboardShortcut(.return, modifiers: .command)
                .accessibilityIdentifier("sendRequest")
            }
        }
    }

    private var moreMenu: some View {
        Menu {
            Button("Save to Collection…", systemImage: "bookmark") { save() }
                .disabled(state.draft.url.isEmpty)
            Button("Copy as cURL", systemImage: "terminal") {
                state.copy(CURL.command(for: state.draft), label: "cURL Command")
            }
            .disabled(state.draft.url.isEmpty)
            Divider()
            Button("Clear Request…", systemImage: "xmark.circle", role: .destructive) { clearing = true }
                .disabled(state.running != nil || (state.draft == ReplayDraft() && state.result == nil))
        } label: {
            Label("More", systemImage: Symbol.more)
        }
        .accessibilityIdentifier("replayActions")
    }

    private func save() {
        do {
            _ = try state.draft.request()
            focus = nil
            saving = true
        } catch { state.fail("Can’t Save Request", error) }
    }
}

// MARK: - Response

/// The status, reason, timing and size of a response.
private struct ResponseSummary: View {
    let result: CapturedRequest

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(result.statusCode.map(String.init) ?? "—")
                    .font(.title2.weight(.bold).monospacedDigit())
                    .foregroundStyle(HTTPColor.status(result.statusCode))
                Text(Format.reason(result.statusCode))
                    .font(.headline)
                    .lineLimit(1)
                Spacer(minLength: 8)
                if result.processName == "Mock" {
                    Text("Mock")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(.fill.tertiary, in: Capsule())
                }
            }
            Text(details)
                .font(.subheadline.monospacedDigit())
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
    }

    private var details: String {
        let type = result.responseHeaders?.first { $0.key.lowercased() == "content-type" }?.value
            .split(separator: ";").first.map { $0.trimmingCharacters(in: .whitespaces) }
        return [Format.duration(result.duration), Format.bytes(result.responseSize), type]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

private struct SendingRow: View {
    let cancel: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            ProgressView()
            Text("Waiting for response…").foregroundStyle(.secondary)
            Spacer()
            Button("Cancel", role: .cancel, action: cancel)
                .buttonStyle(.borderless)
        }
    }
}

private func historyNote(_ saved: Bool) -> Text {
    Text(saved ? "Saved to Capture history." : "Replay history is off. Responses aren’t saved to Capture.")
}

/// The response below the request: progress while sending, then a summary with a body preview.
private struct ResponseSection: View {
    /// The first row in every state, which the form scrolls to.
    static let firstRow = "responseFirstRow"

    let running: Task<Void, Never>?
    let result: CapturedRequest?
    let saved: Bool
    /// Scrolls the form to the first row, placing it at the given anchor.
    let reveal: (UnitPoint) -> Void
    @State private var preview: RenderedBody?
    @State private var revealed: String?

    init(
        running: Task<Void, Never>?, result: CapturedRequest?, saved: Bool,
        reveal: @escaping (UnitPoint) -> Void
    ) {
        self.running = running
        self.result = result
        self.saved = saved
        self.reveal = reveal
        // Only a response that arrives while the form is open scrolls it.
        _revealed = State(initialValue: result?.id)
    }

    /// The response to show, once sending has finished.
    private var shown: CapturedRequest? { running == nil ? result : nil }

    var body: some View {
        Section {
            if let running {
                SendingRow(cancel: running.cancel)
                    .id(Self.firstRow)
            } else if let result {
                ResponseSummary(result: result)
                    .id(Self.firstRow)
                if let text = previewText {
                    text
                        .font(.footnote.monospaced())
                        .lineLimit(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.vertical, 4)
                        .accessibilityLabel("Response body preview")
                }
                NavigationLink {
                    RequestDetailView(request: result, allowsReplay: false, opening: .response)
                } label: {
                    Text("View Full Response")
                }
                .accessibilityIdentifier("lastResponse")
            } else {
                Label("Send the request to see the response here.", systemImage: "paperplane")
                    .foregroundStyle(.secondary)
                    .id(Self.firstRow)
            }
        } header: {
            Text("Response")
        } footer: {
            if shown != nil { historyNote(saved) }
        }
        .task(id: running == nil) {
            // A slow request shows its progress below the editor.
            guard running != nil, await settled() else { return }
            reveal(.bottom)
        }
        .task(id: shown?.id) {
            guard let result = shown else {
                preview = nil
                return
            }
            let data = result.responseBody
            let type = result.responseHeaders?.first { $0.key.lowercased() == "content-type" }?.value ?? ""
            preview = await Task.detached(priority: .userInitiated) {
                RenderedBody.make(data, contentType: type)
            }.value
            // Scroll once the preview has its height, so the whole response comes into view.
            guard revealed != result.id, await settled() else { return }
            revealed = result.id
            reveal(.top)
        }
    }

    /// Waits for the list to lay out new rows. False if the task was cancelled.
    private func settled() async -> Bool {
        (try? await Task.sleep(for: .milliseconds(150))) != nil
    }

    private var previewText: Text? {
        switch preview?.kind {
        case .json(let pretty, _): Text(pretty)
        case .text(let text): Text(text)
        case .image(let width, let height): Text("Image · \(width) × \(height)")
        case .binary: Text("Binary data")
        case .empty, nil: nil
        }
    }
}

/// The full response beside the request: summary, body and headers.
private struct ResponsePane: View {
    let running: Task<Void, Never>?
    let result: CapturedRequest?
    let saved: Bool

    var body: some View {
        List {
            if running == nil, let result {
                Section {
                    ResponseSummary(result: result)
                    NavigationLink {
                        // The pane already shows the response, so the details start with the summary.
                        RequestDetailView(request: result, allowsReplay: false, opening: .overview)
                    } label: {
                        Text("View Details")
                    }
                    .accessibilityIdentifier("lastResponse")
                } header: {
                    Text("Response")
                } footer: {
                    historyNote(saved)
                }
                BodySection(
                    title: "Body", id: result.id + "-replay", data: result.responseBody,
                    size: result.responseSize, headers: result.responseHeaders)
                HeadersSection(headers: result.responseHeaders)
            }
        }
        .listStyle(.insetGrouped)
        // An empty list drops its grouped background; keep it so both columns match.
        .scrollContentBackground(.hidden)
        .background(Color(.systemGroupedBackground))
        .overlay {
            if let running {
                VStack(spacing: 16) {
                    ProgressView().controlSize(.large)
                    Text("Waiting for response…").foregroundStyle(.secondary)
                    Button("Cancel", role: .cancel) { running.cancel() }
                        .buttonStyle(.bordered)
                }
            } else if result == nil {
                ContentUnavailableView {
                    Label("No Response", systemImage: "paperplane")
                } description: {
                    Text("Send the request to see its status, headers and body here.")
                }
            }
        }
    }
}
