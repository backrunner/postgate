import PostGateShared
import SwiftUI
import UniformTypeIdentifiers

struct CaptureFilters: Equatable {
    var method: String?
    var status: Int?
    var source: String?
    var host: String?

    var isActive: Bool { method != nil || status != nil || source != nil || host != nil }

    var summary: String {
        [method, status.map { "\($0)xx" }, host, source].compactMap { $0 }.joined(separator: " · ")
    }

    func matches(_ item: CapturedRequest, search: String) -> Bool {
        (method == nil || item.method == method)
            && (status == nil || (item.statusCode ?? 0) / 100 == status)
            && (source == nil || item.processName == source)
            && (host == nil || URLParts(item.url).host == host)
            && (search.isEmpty || item.url.localizedCaseInsensitiveContains(search)
                || item.method.localizedCaseInsensitiveContains(search)
                || item.statusCode.map { String($0).hasPrefix(search) } == true)
    }
}

struct CaptureView: View {
    @Environment(AppState.self) private var state
    /// Read outside the split view, whose columns report compact width.
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.verticalSizeClass) private var verticalSizeClass
    @State private var selection: String?
    @State private var text = ""
    @State private var search = ""
    @State private var searching = false
    @State private var filters = CaptureFilters()
    @State private var clearing = false
    @State private var importing = false
    @State private var replacement: ReplayDraft?
    /// The width of the split view, which sets the width of the list column.
    @State private var width: CGFloat = 0

    private var rows: [CapturedRequest] {
        guard filters.isActive || !search.isEmpty else { return state.captures }
        return state.captures.filter { filters.matches($0, search: search) }
    }

    /// The list and detail sit side by side; a compact split view shows one at a time.
    private var expanded: Bool { sizeClass == .regular }

    /// The list column widens with the window and with larger text, so hosts and paths stay
    /// readable, while the detail keeps most of the room.
    private var listWidth: CGFloat {
        let minimum: CGFloat = typeSize >= .xxLarge ? 360 : 320
        return min(max((width * 0.36).rounded(), minimum), 460)
    }

    var body: some View {
        Group {
            if expanded {
                // The list stays beside the detail on every iPad, including narrow portrait
                // windows. A split view inside the tab view keeps the system's column width
                // whatever its content asks for, which cuts hosts and paths short beside a mostly
                // empty detail, so the list gets a column sized to the window instead. Both
                // columns stay even with no history: with a single navigation bar, iPadOS moves
                // the tab bar into it and keeps it there once the list narrows, covering the
                // list's buttons.
                HStack(spacing: 0) {
                    NavigationStack { list }
                        .frame(width: listWidth)
                    Divider()
                        .ignoresSafeArea()
                    NavigationStack { detail }
                        .frame(maxWidth: .infinity)
                }
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            } else {
                // On iPhone a request opens on its own page.
                NavigationSplitView {
                    list
                } detail: {
                    NavigationStack { detail }
                }
            }
        }
        .confirmationDialog(
            "Delete all captured requests?", isPresented: $clearing, titleVisibility: .visible
        ) {
            Button("Clear History", role: .destructive) {
                resetFilters()
                selection = nil
                Task { await state.changeCaptures(file: nil) }
            }
        } message: {
            Text(
                "This removes every request in history, including those hidden by filters. Saved requests and rules aren’t affected."
            )
        }
        .confirmationDialog(
            "Replace the Request in Replay?", isPresented: .isPresent($replacement),
            titleVisibility: .visible, presenting: replacement
        ) { draft in
            Button("Replace Request", role: .destructive) { state.openInReplay(draft) }
        } message: { _ in
            Text("Your unsent changes in Replay will be lost.")
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.httpArchive, .json]) { result in
            do {
                let file = try result.get()
                resetFilters()
                Task { await state.changeCaptures(file: file) }
            } catch { state.fail("Couldn’t Open File", error) }
        }
    }

    // MARK: List

    private var list: some View {
        let rows = rows
        return List(selection: $selection) {
            if filters.isActive {
                Section {
                    HStack(spacing: 10) {
                        Image(systemName: "line.3.horizontal.decrease.circle.fill")
                            .foregroundStyle(.tint)
                            .accessibilityHidden(true)
                        Text(filters.summary).font(.subheadline.weight(.medium)).lineLimit(1)
                        Spacer(minLength: 8)
                        Button("Clear") { withAnimation { filters = CaptureFilters() } }
                            .buttonStyle(.borderless)
                            .font(.subheadline.weight(.semibold))
                            .accessibilityLabel("Clear Filters")
                    }
                    .accessibilityElement(children: .combine)
                }
            }
            Section {
                ForEach(rows) { item in
                    RequestRow(request: item)
                        .tag(item.id)
                        // Beside the detail, the selected request keeps a quiet fill, as on the desktop.
                        .listRowBackground(expanded && selection == item.id ? Zinc.fill : nil)
                        .accessibilityIdentifier("captureRow")
                        .swipeActions(edge: .trailing) {
                            Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
                        }
                        .swipeActions(edge: .leading) {
                            Button("Replay", systemImage: "paperplane") { replay(item) }
                                .tint(Zinc.action)
                        }
                        .contextMenu { menu(for: item) }
                }
            } footer: {
                if state.captures.count >= 1000 && !rows.isEmpty {
                    Text("Showing the latest 1,000 requests.")
                }
            }
        }
        .listStyle(.plain)
        // Search appears once there's something to search.
        .searchable(if: !state.captures.isEmpty, text: $text, isPresented: $searching)
        .task(id: text) {
            if !text.isEmpty { try? await Task.sleep(for: .milliseconds(250)) }
            guard !Task.isCancelled else { return }
            search = text.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        .refreshable {
            do { try await state.reload() } catch { state.fail("Couldn’t Refresh", error) }
        }
        .overlay { overlay(rows: rows) }
        .navigationTitle("Capture")
        .subtitle(subtitle(rows.count))
        // Beside the detail, the list has its own bar, where a larger inline title and the
        // count read as a column header.
        .toolbarTitleDisplayMode(expanded ? .inlineLarge : .automatic)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if !state.captures.isEmpty { filterMenu }
                moreMenu
            }
        }
        .onChange(of: state.captures.map(\.id)) { _, ids in
            if let selection, !ids.contains(selection) { self.selection = nil }
            // Search and filters hide with an empty history, so they start over instead of
            // returning active when requests arrive, as after clearing history in Settings.
            if ids.isEmpty { resetFilters() }
        }
    }

    @ViewBuilder private func overlay(rows: [CapturedRequest]) -> some View {
        if state.captures.isEmpty {
            if expanded {
                // The detail beside the list shows the ways to start, or the progress.
                if !state.changingCaptures {
                    Text("No Requests")
                        .font(.title3.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
            } else if state.changingCaptures {
                ProgressView()
            } else {
                FittedScroll { welcome }
            }
        } else if rows.isEmpty {
            ContentUnavailableView {
                Label("No Matches", systemImage: "magnifyingglass")
            } description: {
                Text("No requests match the current search and filters.")
            } actions: {
                Button("Clear Search and Filters") { resetFilters() }
            }
        }
    }

    @ViewBuilder private var detail: some View {
        if let selection {
            CaptureDetail(id: selection).id(selection)
        } else if state.captures.isEmpty {
            // The detail has the room to explain how to start; the list stays quiet.
            if state.changingCaptures {
                ProgressView()
            } else {
                welcome
            }
        } else {
            ContentUnavailableView(
                "No Request Selected", systemImage: "network",
                description: Text("Select a request to inspect its headers, body and timing."))
        }
    }

    /// The ways to start when there's no history yet.
    private var welcome: some View {
        ContentUnavailableView {
            Label("No Requests Yet", systemImage: "network")
        } description: {
            Text("Import a HAR archive from PostGate Desktop or a browser, or send a request from Replay.")
        } actions: {
            if verticalSizeClass == .compact {
                // In landscape on iPhone the buttons sit side by side when they fit, so all of
                // them show above the tab bar.
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) { welcomeActions }
                    VStack(spacing: 16) { welcomeActions }
                }
            } else {
                welcomeActions
            }
        }
    }

    @ViewBuilder private var welcomeActions: some View {
        Button("Import HAR File") { importing = true }
            .primaryButtonStyle()
            .controlSize(.large)
        Button("Try Example Requests") { loadExample() }
            .buttonStyle(.bordered)
            .controlSize(.large)
        Button("Open Replay") { state.tab = .replay }
    }

    private func subtitle(_ visible: Int) -> String {
        let total = state.captures.count
        guard total > 0 else { return "" }
        if visible != total { return "\(visible.formatted()) of \(total.formatted()) requests" }
        return total == 1 ? "1 request" : "\(total.formatted()) requests"
    }

    // MARK: Menus

    private var filterMenu: some View {
        Menu {
            Picker(selection: $filters.method) {
                Text("Any Method").tag(String?.none)
                ForEach(Set(state.captures.map(\.method)).sorted(), id: \.self) { Text($0).tag(Optional($0)) }
            } label: {
                Label("Method", systemImage: "arrow.up.arrow.down")
            }
            .pickerStyle(.menu)
            Picker(selection: $filters.status) {
                Text("Any Status").tag(Int?.none)
                ForEach(1...5, id: \.self) { Text("\($0)xx · \(statusClass($0))").tag(Optional($0)) }
            } label: {
                Label("Status", systemImage: "number")
            }
            .pickerStyle(.menu)
            Picker(selection: $filters.source) {
                Text("Any Source").tag(String?.none)
                ForEach(Set(state.captures.compactMap(\.processName)).sorted(), id: \.self) {
                    Text($0).tag(Optional($0))
                }
            } label: {
                Label("Source", systemImage: "tray")
            }
            .pickerStyle(.menu)
            if let host = filters.host {
                Button("Show All Hosts", systemImage: "globe") { filters.host = nil }
                    .accessibilityHint("Currently showing \(host)")
            }
            if filters.isActive {
                Divider()
                Button("Clear Filters", systemImage: "xmark.circle") { filters = CaptureFilters() }
            }
        } label: {
            Label("Filters", systemImage: Symbol.filter(active: filters.isActive))
        }
    }

    private var moreMenu: some View {
        Menu {
            Button("Import HAR File…", systemImage: "square.and.arrow.down") { importing = true }
                .disabled(state.changingCaptures)
            if state.captures.isEmpty {
                Button("Load Example Requests", systemImage: "sparkles") { loadExample() }
            }
            Divider()
            Button("Clear History…", systemImage: "trash", role: .destructive) { clearing = true }
                .disabled(state.captures.isEmpty || state.changingCaptures || state.running != nil)
        } label: {
            Label("More", systemImage: Symbol.more)
        }
        .accessibilityIdentifier("captureActions")
    }

    @ViewBuilder private func menu(for item: CapturedRequest) -> some View {
        Button("Edit in Replay", systemImage: "paperplane") { replay(item) }
            .disabled(state.running != nil)
        Divider()
        Button("Copy URL", systemImage: "link") { state.copy(item.url, label: "URL") }
        Button("Copy as cURL", systemImage: "terminal") {
            Task {
                do { state.copy(CURL.command(for: try await state.record(item.id)), label: "cURL Command") } catch {
                    state.fail("Couldn’t Copy Request", error)
                }
            }
        }
        let host = URLParts(item.url).host
        if !host.isEmpty, filters.host != host {
            Divider()
            Button("Show Only \(host)", systemImage: "line.3.horizontal.decrease.circle") {
                withAnimation { filters.host = host }
            }
        }
        Divider()
        Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
    }

    // MARK: Actions

    private func statusClass(_ value: Int) -> String {
        switch value {
        case 1: "Informational"
        case 2: "Success"
        case 3: "Redirection"
        case 4: "Client Error"
        default: "Server Error"
        }
    }

    private func replay(_ item: CapturedRequest) {
        Task {
            do {
                let draft = try ReplayDraft(capture: try await state.record(item.id))
                if state.wouldReplaceDraft(with: draft) {
                    replacement = draft
                } else {
                    state.openInReplay(draft)
                }
            } catch { state.fail("Can’t Edit in Replay", error) }
        }
    }

    private func delete(_ item: CapturedRequest) {
        if selection == item.id { selection = nil }
        Task { await state.deleteCaptures([item.id]) }
    }

    private func loadExample() {
        guard let file = Bundle.main.url(forResource: "Example", withExtension: "har") else { return }
        resetFilters()
        Task { await state.changeCaptures(file: file, example: true) }
    }

    private func resetFilters() {
        searching = false
        text = ""
        search = ""
        filters = CaptureFilters()
    }
}

/// Loads the full record for a list selection, including headers and bodies.
private struct CaptureDetail: View {
    private struct TaskKey: Equatable {
        let id: String
        let statusCode: Int?
        let responseSize: Int64?
    }

    let id: String
    @Environment(AppState.self) private var state
    @State private var record: CapturedRequest?
    @State private var problem: String?

    private var summary: CapturedRequest? {
        state.captures.first { $0.id == id }
    }

    var body: some View {
        Group {
            if let record {
                RequestDetailView(request: record)
            } else if let problem {
                ContentUnavailableView(
                    "Request Unavailable", systemImage: "exclamationmark.triangle", description: Text(problem))
            } else {
                ProgressView()
            }
        }
        .task(id: TaskKey(id: id, statusCode: summary?.statusCode, responseSize: summary?.responseSize)) {
            do {
                problem = nil
                record = try await state.record(id)
            } catch {
                if record == nil {
                    problem = error.localizedDescription
                }
            }
        }
    }
}

struct RequestRow: View {
    let request: CapturedRequest
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let parts = URLParts(request.url)
        let large = typeSize.isAccessibilitySize
        let layout =
            large
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 10))
        layout {
            MethodBadge(method: request.method, fixedWidth: !large)
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    // Explicit label colors: a selected row turns hierarchical styles white,
                    // which would vanish on its quiet fill.
                    Text(parts.path)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(Color(uiColor: .label))
                        .lineLimit(large ? 3 : 1)
                        .truncationMode(.middle)
                    Spacer(minLength: 4)
                    StatusText(code: request.statusCode)
                        .fixedSize()
                }
                let duration = Format.duration(request.duration)
                let time = request.timestamp.formatted(date: .omitted, time: .shortened)
                // A narrow column drops the source, then the duration, before shortening the host.
                ViewThatFits(in: .horizontal) {
                    details([parts.host, request.processName], [duration, time])
                    details([parts.host], [duration, time])
                    details([parts.host], [time])
                }
                .font(.caption.monospacedDigit())
                .foregroundStyle(Color(uiColor: .secondaryLabel))
            }
        }
        .padding(.vertical, 3)
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(request.method) \(parts.host)\(parts.path)")
        .accessibilityValue(
            [
                request.statusCode.map { "Status \($0), \(Format.reason($0))" } ?? "No response",
                request.isIntercepted ? "Reviewed" : nil,
                request.processName, Format.duration(request.duration),
                request.timestamp.formatted(date: .omitted, time: .shortened),
            ].compactMap { $0 }.joined(separator: ", "))
    }

    /// The second line: where the request went, then how long it took and when.
    private func details(_ origin: [String?], _ timing: [String?]) -> some View {
        HStack(spacing: 6) {
            if request.isIntercepted {
                Image(systemName: "hand.raised.fill").imageScale(.small)
            }
            Text(origin.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 4)
            Text(timing.compactMap { $0 }.joined(separator: " · "))
                .fixedSize()
        }
    }
}

private extension View {
    /// Adds the capture search field only when `enabled`; an empty history has nothing to search.
    @ViewBuilder func searchable(if enabled: Bool, text: Binding<String>, isPresented: Binding<Bool>) -> some View {
        if enabled {
            searchable(
                text: text, isPresented: isPresented, placement: .navigationBarDrawer(displayMode: .always),
                prompt: "URL, Method or Status")
        } else {
            self
        }
    }
}

extension View {
    /// Shows a navigation subtitle on iOS 26 and later.
    @ViewBuilder func subtitle(_ text: String) -> some View {
        if #available(iOS 26, *), !text.isEmpty {
            self.navigationSubtitle(text)
        } else {
            self
        }
    }
}
