import PostGateShared
import SwiftUI
import UniformTypeIdentifiers

// MARK: - Model

struct RuleForm {
    enum Category: CaseIterable {
        case response, request, network

        var title: LocalizedStringKey {
            switch self {
            case .response: "Local Response"
            case .request: "Request"
            case .network: "Network"
            }
        }

        var kinds: [Kind] {
            switch self {
            case .response: [.status, .body, .file, .redirect]
            case .request: [.headers, .host, .intercept]
            case .network: [.delay, .speed, .cors]
            }
        }
    }

    enum Kind: String, CaseIterable, Identifiable {
        case status, body, file, redirect, headers, host, intercept, delay, speed, cors

        var id: Self { self }

        var title: String {
            switch self {
            case .status: String(localized: "Mock Status")
            case .body: String(localized: "Mock Body")
            case .file: String(localized: "Mock File")
            case .redirect: String(localized: "Redirect")
            case .headers: String(localized: "Add Request Headers")
            case .host: String(localized: "Change Host")
            case .intercept: String(localized: "Review Before Sending")
            case .delay: String(localized: "Delay")
            case .speed: String(localized: "Throttle Response")
            case .cors: String(localized: "Allow CORS")
            }
        }

        var detail: LocalizedStringKey {
            switch self {
            case .status: "Respond locally with an empty body and a status code."
            case .body: "Respond locally with text you enter."
            case .file: "Respond locally with a file from your device."
            case .redirect: "Respond locally with a 302 redirect."
            case .headers: "Add or replace headers on the outgoing request."
            case .host: "Send the request to another server after you review it."
            case .intercept: "Pause to edit, forward or drop the request."
            case .delay: "Wait before sending the request."
            case .speed: "Receive the response at a limited rate."
            case .cors: "Set Access-Control-Allow-Origin to * on the response."
            }
        }

        var symbol: String {
            switch self {
            case .status: "number"
            case .body: "text.alignleft"
            case .file: "doc.fill"
            case .redirect: "arrow.turn.up.right"
            case .headers: "list.bullet.indent"
            case .host: "server.rack"
            case .intercept: "hand.raised.fill"
            case .delay: "hourglass"
            case .speed: "tortoise.fill"
            case .cors: "globe"
            }
        }

        var category: Category {
            Category.allCases.first { $0.kinds.contains(self) } ?? .response
        }

        var placeholder: String? {
            switch self {
            case .status: "200"
            case .body: String(localized: "Response body")
            case .redirect: "https://example.com"
            case .delay: "1.5"
            case .host: "staging.example.com:8443"
            case .speed: "128"
            default: nil
            }
        }

        var defaultValue: String {
            switch self {
            case .status: "200"
            case .delay: "1"
            case .speed: "128"
            default: ""
            }
        }
    }

    var rule: Rule
    var kind: Kind
    var value: String

    var summary: String {
        switch kind {
        case .status: return "Mock \(value) \(Int(value).map { Format.reason($0) } ?? "")"
        case .body: return "Mock body · \(Format.bytes(value.utf8.count))"
        case .file:
            return (try? MockFile.decode(value)).map { "Mock file · \($0.name)" } ?? kind.title
        case .redirect: return "Redirect to \(URL(string: value)?.host ?? value)"
        case .headers:
            let count = HeaderText.parse(value).count
            return count == 1 ? "Add 1 header" : "Add \(count) headers"
        case .host: return "Send to \(value)"
        case .intercept: return "Review before sending"
        case .delay: return "Delay \(value) s"
        case .speed: return "Throttle to \(value) KB/s"
        case .cors: return "Allow any origin"
        }
    }

    init(_ rule: Rule) {
        self.rule = rule
        (kind, value) =
            switch rule.action {
            case .statusCode(let code): (.status, String(code))
            case .redirect(let url): (.redirect, url)
            case .body(let text): (.body, text)
            case .headers(let fields): (.headers, HTTPFields.lines(fields))
            case .delay(let seconds): (.delay, String(seconds))
            case .cors: (.cors, "")
            case .intercept: (.intercept, "")
            case .file(let data): (.file, data)
            case .host(let host): (.host, host)
            case .speed(let rate): (.speed, String(rate))
            }
    }

    func validated() throws -> Rule {
        var output = rule
        output.pattern = rule.pattern.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !output.pattern.isEmpty, output.pattern.utf8.count <= 4096, !output.pattern.utf8.contains(0) else {
            throw InputError("Enter a URL pattern.")
        }
        if output.patternType == .regex && !RustCore.validRegex(output.pattern) {
            throw InputError("Check the regular expression.")
        }
        if output.patternType == .url || output.patternType == .exact {
            _ = try HTTPFields.url(output.pattern)
        }
        if output.patternType == .domain
            && (output.pattern.contains(where: { "/:*?#@".contains($0) || $0.isWhitespace }))
        {
            throw InputError("Enter a domain without a scheme, wildcard or path.")
        }
        if output.patternType == .pathPrefix && !output.pattern.hasPrefix("/") {
            throw InputError("Start the path with /.")
        }
        switch kind {
        case .status:
            guard let code = Int(value), (200...599).contains(code) else {
                throw InputError("Use a status code from 200 to 599.")
            }
            output.action = .statusCode(code)
        case .body:
            guard value.utf8.count <= MockFile.limit else { throw InputError("Mock bodies are limited to 1 MB.") }
            output.action = .body(value)
        case .redirect: output.action = .redirect(try HTTPFields.url(value).absoluteString)
        case .headers:
            let fields = try HTTPFields.headers(value)
            guard !fields.isEmpty else { throw InputError("Add at least one header.") }
            guard !fields.keys.contains(where: HTTPFields.isSensitive) else {
                throw InputError("Enter sensitive headers in Replay instead of storing them in rules.")
            }
            output.action = .headers(fields)
        case .delay:
            guard let seconds = Double(value), seconds > 0, seconds <= 60 else {
                throw InputError("Enter a delay above 0 and up to 60 seconds.")
            }
            output.action = .delay(seconds)
        case .cors: output.action = .cors
        case .intercept: output.action = .intercept
        case .host:
            _ = try ReplayDraft.destination(value)
            output.action = .host(value)
        case .file:
            _ = try MockFile.decode(value)
            output.action = .file(value)
        case .speed:
            guard let rate = Int(value), (1...10240).contains(rate) else {
                throw InputError("Enter a speed from 1 to 10,240 KB/s.")
            }
            output.action = .speed(rate)
        }
        return output
    }
}

extension Rule.PatternType {
    var title: LocalizedStringKey {
        switch self {
        case .wildcard: "Wildcard"
        case .exact: "Exact URL"
        case .url: "Normalized URL"
        case .regex: "Regular Expression"
        case .domain: "Domain"
        case .pathPrefix: "Path Prefix"
        }
    }

    var shortTitle: String {
        switch self {
        case .wildcard: String(localized: "Wildcard")
        case .exact: String(localized: "Exact")
        case .url: String(localized: "URL")
        case .regex: String(localized: "Regex")
        case .domain: String(localized: "Domain")
        case .pathPrefix: String(localized: "Path")
        }
    }

    var placeholder: String {
        switch self {
        case .wildcard: "https://api.example.com/*"
        case .exact, .url: "https://api.example.com/v1/users"
        case .regex: "^https://.*\\.example\\.com/"
        case .domain: "example.com"
        case .pathPrefix: "/api/v1"
        }
    }

    var help: LocalizedStringKey {
        switch self {
        case .wildcard: "Matches the whole URL. * matches any text and ? matches one character."
        case .exact: "Matches only this URL, character for character."
        case .url: "Matches this URL after normalization, such as letter case in the host or a default port."
        case .regex: "Matches when the expression is found anywhere in the URL."
        case .domain: "Matches this host and all of its subdomains."
        case .pathPrefix: "Matches any URL whose path starts with this text."
        }
    }
}

// MARK: - Editor

struct RuleEditor: View {
    let group: RuleGroup
    @Environment(AppState.self) private var state
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize
    private enum Field: Hashable { case pattern, value, test }
    @FocusState private var focus: Field?
    @FocusState private var headerFocus: EditorFocus?
    @State private var form: RuleForm
    @State private var importing = false
    @State private var reading = false
    @State private var deleting = false
    @State private var discarding = false
    @State private var problem: Problem?
    @AppStorage("ruleTestURL") private var testURL = ""
    private let initial: RuleForm

    init(group: RuleGroup, rule: Rule) {
        self.group = group
        initial = RuleForm(rule)
        _form = State(initialValue: initial)
    }

    private var hasChanges: Bool {
        form.kind != initial.kind || form.value != initial.value || form.rule.pattern != initial.rule.pattern
            || form.rule.patternType != initial.rule.patternType || form.rule.filters != initial.rule.filters
            || form.rule.isEnabled != initial.rule.isEnabled
    }

    private var existing: Bool { group.rules.contains { $0.id == form.rule.id } }

    var body: some View {
        NavigationStack {
            Form {
                matchSection
                actionSection
                testSection
                Section {
                    Toggle("Enabled", isOn: $form.rule.isEnabled)
                        .tint(Zinc.control)
                }
                if existing {
                    Section {
                        Button("Delete Rule", role: .destructive) { deleting = true }
                            .frame(maxWidth: .infinity)
                    }
                }
            }
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .scrollDismissesKeyboard(.interactively)
            .disabled(reading)
            .navigationTitle(existing ? "Edit Rule" : "New Rule")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        if hasChanges { discarding = true } else { dismiss() }
                    }
                    .confirmationDialog(
                        "Discard your changes to this rule?", isPresented: $discarding, titleVisibility: .visible
                    ) {
                        Button("Discard Changes", role: .destructive) { dismiss() }
                        Button("Keep Editing", role: .cancel) {}
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }
                        .disabled(
                            reading || state.editingRules
                                || form.rule.pattern.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
            .keyboardDoneButton {
                focus = nil
                headerFocus = nil
            }
            .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
                reading = true
                Task {
                    defer { reading = false }
                    do { form.value = try await MockFile.read(result.get()) } catch {
                        problem = Problem("Couldn’t Read File", error)
                    }
                }
            }
            .confirmationDialog("Delete this rule?", isPresented: $deleting, titleVisibility: .visible) {
                Button("Delete Rule", role: .destructive) { delete() }
            }
            .problemAlert($problem)
        }
        .interactiveDismissDisabled(hasChanges)
    }

    // MARK: Sections

    private var matchSection: some View {
        Section {
            Picker("Match Type", selection: $form.rule.patternType) {
                ForEach([Rule.PatternType.wildcard, .exact, .url, .regex, .domain, .pathPrefix], id: \.self) {
                    Text($0.title).tag($0)
                }
            }
            TextField(form.rule.patternType.placeholder, text: $form.rule.pattern, axis: .vertical)
                .font(.callout.monospaced())
                .lineLimit(1...5)
                .keyboardType(.URL)
                .focused($focus, equals: .pattern)
                .accessibilityLabel("URL pattern")
                .accessibilityIdentifier("rulePattern")
            Picker("Method", selection: method) {
                Text("Any").tag("")
                ForEach(HTTPFields.methods, id: \.self) { Text($0).tag($0) }
            }
            ForEach(form.rule.filters.indices, id: \.self) { index in
                let filter = form.rule.filters[index]
                if filter.type != .method {
                    LabeledContent(filter.type.rawValue.capitalized, value: filter.value)
                }
            }
        } header: {
            Text("Match")
        } footer: {
            Text(form.rule.patternType.help)
        }
    }

    private var actionSection: some View {
        Section {
            NavigationLink {
                ActionPicker(selection: kind)
            } label: {
                HStack(spacing: 12) {
                    IconTile(symbol: form.kind.symbol)
                    LabeledContent("Action", value: form.kind.title)
                }
            }
            .accessibilityIdentifier("actionKind")
            valueEditor
        } header: {
            Text("Action")
        } footer: {
            actionFooter
        }
    }

    @ViewBuilder private var valueEditor: some View {
        switch form.kind {
        case .status:
            numberField(
                "Status Code", keyboard: .numberPad,
                suffix: Int(form.value).flatMap { (100...599).contains($0) ? Format.reason($0) : nil },
                presets: Format.commonStatusCodes.map { ("\($0) \(Format.reason($0))", String($0)) })
        case .delay:
            numberField(
                "Wait", keyboard: .decimalPad, suffix: String(localized: "seconds"),
                presets: [
                    ("0.5 s", "0.5"), ("1 s", "1"), ("2 s", "2"), ("5 s", "5"), ("10 s", "10"), ("30 s", "30"),
                ])
        case .speed:
            numberField(
                "Rate", keyboard: .numberPad, suffix: "KB/s",
                presets: [
                    ("Slow 3G · 50 KB/s", "50"), ("Fast 3G · 200 KB/s", "200"),
                    ("LTE · 1,500 KB/s", "1500"), ("Wi-Fi · 5,000 KB/s", "5000"),
                ])
        case .body:
            TextField("Response body", text: $form.value, axis: .vertical)
                .font(.callout.monospaced())
                .lineLimit(4...16)
                .focused($focus, equals: .value)
                .accessibilityIdentifier("ruleValue")
        case .redirect, .host:
            TextField(form.kind.placeholder ?? "", text: $form.value)
                .font(.callout.monospaced())
                .keyboardType(.URL)
                .focused($focus, equals: .value)
                .accessibilityLabel(form.kind == .host ? "Host" : "Redirect URL")
                .accessibilityIdentifier("ruleValue")
        case .headers:
            EmptyView()
        case .file:
            if let file = try? MockFile.decode(form.value) {
                LabeledContent {
                    Text(Format.bytes(file.body.count)).monospacedDigit()
                } label: {
                    Label(file.name, systemImage: "doc")
                }
            }
            Button(form.value.isEmpty ? "Choose File…" : "Replace File…", systemImage: "folder") {
                importing = true
            }
        case .cors, .intercept:
            EmptyView()
        }
    }

    @ViewBuilder private var actionFooter: some View {
        switch form.kind {
        case .file: Text("PostGate keeps a private copy of up to 1 MB. Choose the file again to update it.")
        case .host: Text("You’ll confirm the new destination each time before the request is sent.")
        case .speed: Text("Affects only Replay. Other apps’ traffic is unaffected.")
        case .status: Text("Use a code from 200 to 599.")
        default: Text(form.kind.detail)
        }
    }

    @ViewBuilder private var testSection: some View {
        if form.kind == .headers {
            HeaderEditorSection(
                text: $form.value, focus: $headerFocus, title: "Headers to Add",
                note: "Credential headers such as Authorization can’t be stored in rules. Enter them in Replay.")
        }
        Section {
            TextField("https://api.example.com/v1/users", text: $testURL)
                .font(.callout.monospaced())
                .keyboardType(.URL)
                .focused($focus, equals: .test)
                .accessibilityLabel("Test URL")
            if let match = testResult {
                Label(match.text, systemImage: match.symbol)
                    .foregroundStyle(match.color)
                    .font(.subheadline.weight(.medium))
            }
        } header: {
            Text("Try It")
        } footer: {
            Text("Enter a URL to check whether this pattern matches it.")
        }
    }

    private var testResult: (text: LocalizedStringKey, symbol: String, color: Color)? {
        let url = testURL.trimmingCharacters(in: .whitespacesAndNewlines)
        let pattern = form.rule.pattern.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !url.isEmpty, !pattern.isEmpty else { return nil }
        if form.rule.patternType == .regex && !RustCore.validRegex(pattern) {
            return ("Check the regular expression.", "exclamationmark.triangle.fill", Palette.amber)
        }
        var probe = form.rule
        probe.pattern = pattern
        probe.isEnabled = true
        probe.action = .intercept
        let method = form.rule.filters.first { $0.type == .method }?.value ?? "GET"
        let matched =
            (try? RustCore.matchRule(groups: [RuleGroup(name: "probe", rules: [probe])], url: url, method: method))
            != nil
        return matched
            ? ("Matches", "checkmark.circle.fill", Palette.emerald)
            : ("Doesn’t match", "xmark.circle.fill", Palette.red)
    }

    // MARK: Helpers

    /// A labeled number with its unit or meaning and a menu of common values, laid out like a settings row.
    private func numberField(
        _ label: LocalizedStringKey, keyboard: UIKeyboardType, suffix: String?, presets options: [(String, String)]
    ) -> some View {
        let value = HStack(spacing: 8) {
            TextField(form.kind.placeholder ?? "", text: $form.value)
                .keyboardType(keyboard)
                .font(.body.monospacedDigit())
                .multilineTextAlignment(.trailing)
                .fixedSize()
                .frame(minWidth: 44, alignment: .trailing)
                .focused($focus, equals: .value)
                .accessibilityLabel(label)
                .accessibilityIdentifier("ruleValue")
            if let suffix {
                Text(suffix).foregroundStyle(.secondary).lineLimit(1)
            }
            presets(options)
        }
        return Group {
            if typeSize.isAccessibilitySize {
                // At the largest text sizes the label sits above the value instead of wrapping beside it.
                VStack(alignment: .leading, spacing: 6) {
                    Text(label)
                    value
                }
            } else {
                HStack(spacing: 8) {
                    Text(label)
                    Spacer(minLength: 8)
                    value
                }
            }
        }
    }

    private func presets(_ options: [(String, String)]) -> some View {
        Menu {
            ForEach(options, id: \.1) { option in
                Button(option.0) { form.value = option.1 }
            }
        } label: {
            Image(systemName: "chevron.up.chevron.down")
                .font(.footnote.weight(.semibold))
                .frame(minWidth: 44, minHeight: 32)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .accessibilityLabel("Common Values")
    }

    private var kind: Binding<RuleForm.Kind> {
        Binding(
            get: { form.kind },
            set: { kind in
                guard kind != form.kind else { return }
                form.kind = kind
                form.value = kind.defaultValue
            })
    }

    private var method: Binding<String> {
        Binding(
            get: { form.rule.filters.first(where: { $0.type == .method })?.value ?? "" },
            set: { method in
                form.rule.filters.removeAll { $0.type == .method }
                if !method.isEmpty { form.rule.filters.append(RuleFilter(type: .method, value: method)) }
            })
    }

    private func save() {
        Task {
            do {
                let rule = try form.validated()
                try await state.updateGroups { groups in
                    guard let i = groups.firstIndex(where: { $0.id == group.id }) else {
                        throw InputError("This group was deleted.")
                    }
                    if let j = groups[i].rules.firstIndex(where: { $0.id == rule.id }) {
                        groups[i].rules[j] = rule
                    } else {
                        groups[i].rules.append(rule)
                    }
                    groups[i].updatedAt = Date()
                }
                dismiss()
            } catch { problem = Problem("Can’t Save Rule", error) }
        }
    }

    private func delete() {
        let id = form.rule.id
        Task {
            do {
                try await state.updateGroups { groups in
                    guard let i = groups.firstIndex(where: { $0.id == group.id }) else { return }
                    groups[i].rules.removeAll { $0.id == id }
                    groups[i].updatedAt = Date()
                }
                dismiss()
            } catch { problem = Problem("Couldn’t Delete Rule", error) }
        }
    }
}

/// Lists every action by category with a short explanation.
private struct ActionPicker: View {
    @Binding var selection: RuleForm.Kind
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        List {
            ForEach(RuleForm.Category.allCases, id: \.self) { category in
                Section(category.title) {
                    ForEach(category.kinds) { kind in
                        Button {
                            selection = kind
                            dismiss()
                        } label: {
                            HStack(spacing: 12) {
                                IconTile(symbol: kind.symbol)
                                // Explicit colors: inside a button, hierarchical styles take its tint.
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(kind.title).foregroundStyle(Color.primary)
                                    Text(kind.detail).font(.footnote).foregroundStyle(Color.secondary)
                                }
                                Spacer(minLength: 8)
                                if selection == kind {
                                    Image(systemName: "checkmark")
                                        .fontWeight(.semibold)
                                        .foregroundStyle(.tint)
                                        .accessibilityHidden(true)
                                }
                            }
                            .padding(.vertical, 2)
                            .contentShape(Rectangle())
                        }
                        .accessibilityElement(children: .combine)
                        .accessibilityAddTraits(selection == kind ? .isSelected : [])
                    }
                }
            }
        }
        .navigationTitle("Action")
        .navigationBarTitleDisplayMode(.inline)
    }
}
