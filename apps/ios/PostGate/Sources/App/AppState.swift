import Observation
import PostGateShared
import SwiftUI

@MainActor
@Observable
final class AppState {
    @ObservationIgnored let storage: StorageService
    @ObservationIgnored private let defaults: UserDefaults
    var theme: Theme {
        didSet { defaults.set(theme.rawValue, forKey: "theme") }
    }
    var saveHistory: Bool {
        didSet { defaults.set(!saveHistory, forKey: "skipReplayHistory") }
    }
    private(set) var erasing = false
    private(set) var workspaceID = UUID()
    var tab: Tab = .capture
    var draft = ReplayDraft()
    private(set) var captures: [CapturedRequest] = []
    private(set) var groups: [RuleGroup] = []
    private(set) var ready = false
    private(set) var editingRules = false
    private(set) var changingCaptures = false
    var startupError: String?
    var error: String?
    var errorTitle: String?
    var result: CapturedRequest?
    var review: ReplayDraft?
    private(set) var running: Task<Void, Never>?
    private(set) var toast: Toast?

    enum Tab: Hashable { case capture, replay, rules, settings }

    struct Toast: Equatable, Identifiable {
        let id = UUID()
        let message: String
        let symbol: String
    }

    init(storage: StorageService = StorageService(), defaults: UserDefaults = .standard) {
        self.storage = storage
        self.defaults = defaults
        saveHistory = !defaults.bool(forKey: "skipReplayHistory")
        theme = defaults.string(forKey: "theme").flatMap(Theme.init(rawValue:)) ?? .system
    }

    func initialize() async {
        guard !ready else { return }
        startupError = nil
        do {
            try await storage.initialize()
            groups = try await storage.loadRuleGroups()
            try await reload()
            ready = true
        } catch { startupError = error.localizedDescription }
    }

    func reload() async throws {
        captures = try await storage.loadCapturedRequests(limit: 1000)
    }

    // MARK: Feedback

    /// Presents a titled alert. Titles describe what failed; messages say how to fix it.
    func fail(_ title: String, _ error: Error) {
        fail(title, message: error.localizedDescription)
    }

    func fail(_ title: String, message: String) {
        errorTitle = title
        self.error = message
    }

    /// Shows a brief, non-blocking confirmation and announces it to VoiceOver.
    func notify(_ message: String, symbol: String = "checkmark.circle.fill") {
        toast = Toast(message: message, symbol: symbol)
        AccessibilityNotification.Announcement(message).post()
    }

    func dismissToast(_ id: Toast.ID) {
        if toast?.id == id { toast = nil }
    }

    func copy(_ text: String, label: String) {
        UIPasteboard.general.string = text
        notify("Copied \(label)", symbol: "doc.on.doc.fill")
    }

    func copyCURL(_ capture: CapturedRequest) {
        copy(CURL.command(for: capture), label: "cURL Command")
        if capture.requestBody == nil, capture.requestSize > 0 {
            notify(
                "Copied cURL Command without its body, which wasn’t recorded", symbol: "exclamationmark.triangle.fill")
        }
    }

    // MARK: Rules

    func updateGroups(_ changes: (inout [RuleGroup]) throws -> Void) async throws {
        guard !editingRules else { throw InputError("Wait for the current edit to finish.") }
        editingRules = true
        defer { editingRules = false }
        var snapshot = groups
        try changes(&snapshot)
        for i in snapshot.indices {
            snapshot[i].order = i
            for j in snapshot[i].rules.indices { snapshot[i].rules[j].order = j }
        }
        try await storage.saveRuleGroups(snapshot)
        groups = snapshot
    }

    func edit(_ changes: @escaping (inout [RuleGroup]) throws -> Void) {
        Task {
            do { try await updateGroups(changes) } catch { self.fail("Couldn’t Update Rules", error) }
        }
    }

    // MARK: Captures

    func changeCaptures(file: URL?, example: Bool = false) async {
        guard !changingCaptures else { return }
        changingCaptures = true
        defer { changingCaptures = false }
        do {
            if let file {
                let incoming = try await HARImport.read(file, source: example ? "Example" : "HAR")
                try await storage.saveCapturedRequests(incoming)
                try await reload()
                let hidden = Set(incoming.map(\.id)).subtracting(captures.map(\.id)).count
                let message = incoming.count == 1 ? "Imported 1 request" : "Imported \(incoming.count) requests"
                if hidden > 0 {
                    notify(
                        "\(message). \(hidden) not shown: Capture lists only the latest 1,000 by date.",
                        symbol: "exclamationmark.triangle.fill")
                } else if !example {
                    notify(message)
                }
            } else {
                try await storage.clearCaptures()
                result = nil
                try await reload()
            }
        } catch {
            fail(file == nil ? "Couldn’t Clear History" : "Couldn’t Import Archive", error)
        }
    }

    func deleteCaptures(_ ids: [String]) async {
        guard !changingCaptures, !ids.isEmpty else { return }
        changingCaptures = true
        defer { changingCaptures = false }
        do {
            try await storage.deleteCaptures(ids: ids)
            try await reload()
        } catch { fail("Couldn’t Delete Request", error) }
    }

    /// Loads the full record, including headers and bodies, for a list row.
    func record(_ id: String) async throws -> CapturedRequest {
        guard let record = try await storage.capture(id: id) else {
            throw InputError("This request has been removed from history.")
        }
        return record
    }

    // MARK: Replay

    /// Whether loading `next` would discard unsent edits in the current draft.
    func wouldReplaceDraft(with next: ReplayDraft) -> Bool {
        draft != ReplayDraft() && draft != next
    }

    func openInReplay(_ next: ReplayDraft) {
        draft = next
        result = nil
        tab = .replay
    }

    func eraseWorkspace() async {
        guard !erasing, running == nil, !editingRules, !changingCaptures else { return }
        erasing = true
        defer { erasing = false }
        do {
            try await storage.eraseWorkspace()
            captures = []
            groups = []
            draft = ReplayDraft()
            review = nil
            result = nil
            workspaceID = UUID()
            notify("Workspace erased", symbol: "trash.fill")
        } catch { fail("Couldn’t Erase Workspace", error) }
    }

    /// Recovers from a startup failure by deleting and recreating the local database.
    func resetCorruptedWorkspace() async {
        guard !erasing else { return }
        erasing = true
        defer { erasing = false }
        startupError = nil
        do {
            try await storage.resetDatabase()
            captures = []
            groups = []
            draft = ReplayDraft()
            review = nil
            result = nil
            workspaceID = UUID()
            ready = true
            notify("Workspace erased", symbol: "trash.fill")
        } catch {
            startupError = error.localizedDescription
        }
    }

    func send(_ draft: ReplayDraft, reviewed: Bool = false) {
        guard running == nil, !erasing, !editingRules else { return }
        result = nil
        running = Task {
            defer { running = nil }
            do {
                _ = try draft.request()
                // Match the URL as entered, like Try It, rather than its percent-encoded form.
                let url = draft.url.trimmingCharacters(in: .whitespacesAndNewlines)
                let action =
                    reviewed
                    ? nil
                    : try RustCore.matchRule(groups: groups, url: url, method: draft.method)
                if case .host(let target) = action {
                    review = try draft.changingHost(to: target)
                    return
                }
                if action == .intercept {
                    review = draft
                    return
                }
                let capture = try await ProxyService.execute(draft, action: action, reviewed: reviewed)
                try Task.checkCancellation()
                result = capture
                guard saveHistory else { return }
                do {
                    try await storage.saveCapturedRequest(capture)
                    try await reload()
                } catch {
                    fail(
                        "History Not Updated",
                        message: "The response arrived, but it couldn’t be saved. \(error.localizedDescription)")
                }
            } catch {
                if !Task.isCancelled { fail("Couldn’t Send Request", error) }
            }
        }
    }
}

enum Theme: String, CaseIterable, Identifiable {
    case system, light, dark
    var id: Self { self }
    var scheme: ColorScheme? {
        switch self {
        case .light: .light
        case .dark: .dark
        case .system: nil
        }
    }
    var title: LocalizedStringKey {
        switch self {
        case .system: "Automatic"
        case .light: "Light"
        case .dark: "Dark"
        }
    }
}
