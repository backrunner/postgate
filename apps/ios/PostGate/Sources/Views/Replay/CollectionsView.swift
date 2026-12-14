import PostGateShared
import SwiftUI

struct CollectionsView: View {
    @Environment(AppState.self) private var state
    @Environment(\.dismiss) private var dismiss
    @State private var groups: [ReplayCollection] = []
    @State private var loaded = false
    @State private var saving = false
    @State private var renaming: ReplayCollection?
    @State private var newName = ""
    @State private var removing: ReplayCollection?
    @State private var replacement: ReplayDraft?
    @State private var busy = false
    @State private var problem: Problem?

    var body: some View {
        NavigationStack {
            List {
                ForEach(groups) { group in
                    Section {
                        if group.requests.isEmpty {
                            Text("No Saved Requests").foregroundStyle(.secondary)
                        }
                        ForEach(group.requests) { item in
                            Button {
                                open(item)
                            } label: {
                                SavedRequestRow(item: item)
                            }
                            .foregroundStyle(.primary)
                            .accessibilityIdentifier("savedRequest")
                            .swipeActions {
                                Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
                            }
                            .contextMenu {
                                Button("Open in Replay", systemImage: "paperplane") { open(item) }
                                if !item.url.isEmpty {
                                    Button("Copy URL", systemImage: "link") { state.copy(item.url, label: "URL") }
                                }
                                Divider()
                                Button("Delete", systemImage: "trash", role: .destructive) { delete(item) }
                            }
                        }
                    } header: {
                        HStack {
                            Text(group.name)
                            Spacer()
                            Menu {
                                Button("Rename…", systemImage: "pencil") {
                                    newName = group.name
                                    renaming = group
                                }
                                Button("Delete Collection…", systemImage: "trash", role: .destructive) {
                                    removing = group
                                }
                            } label: {
                                Image(systemName: "ellipsis.circle")
                                    .imageScale(.large)
                                    .frame(minWidth: 44, minHeight: 28)
                                    .contentShape(Rectangle())
                            }
                            .textCase(nil)
                            .accessibilityLabel("Manage \(group.name)")
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
            .disabled(busy)
            .overlay {
                if loaded && groups.isEmpty {
                    ContentUnavailableView {
                        Label("No Saved Requests", systemImage: "books.vertical")
                    } description: {
                        Text("Save requests you send often and reopen them in Replay with one tap.")
                    } actions: {
                        Button("Save Current Request") { save() }
                            .primaryButtonStyle()
                            .disabled(state.draft.url.isEmpty)
                    }
                }
            }
            .navigationTitle("Collections")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .primaryAction) {
                    Button("Save Current Request", systemImage: "plus") { save() }
                        .disabled(state.draft.url.isEmpty)
                }
            }
            .task { await reload() }
            .sheet(isPresented: $saving, onDismiss: { Task { await reload() } }) {
                SaveRequestSheet(draft: state.draft)
            }
            .alert("Rename Collection", isPresented: .isPresent($renaming), presenting: renaming) { group in
                TextField("Name", text: $newName)
                Button("Cancel", role: .cancel) {}
                Button("Rename") {
                    let name = newName
                    perform { try await state.storage.renameCollection(id: group.id, name: name) }
                }
            }
            .confirmationDialog(
                "Delete “\(removing?.name ?? "")”?", isPresented: .isPresent($removing),
                titleVisibility: .visible, presenting: removing
            ) { group in
                Button("Delete Collection", role: .destructive) {
                    perform { try await state.storage.deleteCollection(id: group.id) }
                }
            } message: { group in
                Text(
                    group.requests.count == 1
                        ? "The saved request in this collection will also be deleted."
                        : "All \(group.requests.count) saved requests in this collection will also be deleted.")
            }
            .confirmationDialog(
                "Replace the Request in Replay?", isPresented: .isPresent($replacement),
                titleVisibility: .visible, presenting: replacement
            ) { draft in
                Button("Replace Request", role: .destructive) { load(draft) }
            } message: { _ in
                Text("Your unsent changes in Replay will be lost.")
            }
            .problemAlert($problem)
        }
    }

    private func save() {
        do {
            _ = try state.draft.request()
            saving = true
        } catch { problem = Problem("Can’t Save Request", error) }
    }

    private func open(_ item: SavedRequest) {
        perform {
            guard let data = try await state.storage.draft(id: item.id) else {
                throw InputError("This request has been removed.")
            }
            let draft = try JSONDecoder().decode(ReplayDraft.self, from: data).savedCopy()
            if state.wouldReplaceDraft(with: draft) {
                replacement = draft
            } else {
                load(draft)
            }
        }
    }

    private func load(_ draft: ReplayDraft) {
        state.openInReplay(draft)
        dismiss()
    }

    private func delete(_ item: SavedRequest) {
        perform { try await state.storage.deleteDraft(id: item.id) }
    }

    private func reload() async {
        do { groups = try await state.storage.collections() } catch {
            problem = Problem("Couldn’t Load Collections", error)
        }
        loaded = true
    }

    private func perform(_ work: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                try await work()
                await reload()
            } catch { problem = Problem("Something Went Wrong", error) }
        }
    }
}

private struct SavedRequestRow: View {
    let item: SavedRequest
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let large = typeSize.isAccessibilitySize
        // At the largest text sizes the name takes the full width below the method.
        let layout =
            large
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 10))
        layout {
            MethodBadge(method: item.method, fixedWidth: !large)
            VStack(alignment: .leading, spacing: 3) {
                Text(item.name).font(.body.weight(.medium)).lineLimit(large ? 4 : 2)
                if !item.url.isEmpty {
                    Text(item.url)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(large ? 2 : 1)
                        .truncationMode(.middle)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityHint("Opens in Replay")
    }
}

/// Saves a copy of a draft, without credential headers, to a new or existing collection.
struct SaveRequestSheet: View {
    let draft: ReplayDraft
    @Environment(AppState.self) private var state
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var collections: [String] = []
    @State private var choice = ""
    @State private var newCollection = "Favorites"
    @State private var saving = false
    @State private var problem: Problem?
    @FocusState private var focused: Bool

    private static let newTag = "\u{0}new"

    private var destination: String {
        (collections.isEmpty || choice == Self.newTag ? newCollection : choice)
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name", text: $name)
                        .focused($focused)
                        .submitLabel(.done)
                        .accessibilityIdentifier("saveRequestName")
                } header: {
                    Text("Name")
                } footer: {
                    HStack(spacing: 6) {
                        MethodBadge(method: draft.method)
                        Text(draft.url).lineLimit(1).truncationMode(.middle)
                    }
                }
                Section {
                    if !collections.isEmpty {
                        Picker("Collection", selection: $choice) {
                            ForEach(collections, id: \.self) { Text($0).tag($0) }
                            Divider()
                            Text("New Collection…").tag(Self.newTag)
                        }
                    }
                    if collections.isEmpty || choice == Self.newTag {
                        TextField("Collection Name", text: $newCollection)
                            .accessibilityIdentifier("saveRequestCollection")
                    }
                } header: {
                    Text("Collection")
                } footer: {
                    Text(
                        "Authorization, cookie and other credential headers aren’t saved. Check the URL and body for other secrets."
                    )
                }
            }
            .navigationTitle("Save Request")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }
                        .disabled(
                            saving || name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || destination.isEmpty)
                }
            }
            .task {
                if name.isEmpty { name = suggestedName }
                let groups = (try? await state.storage.collections()) ?? []
                collections = groups.map(\.name)
                if choice.isEmpty { choice = collections.first ?? Self.newTag }
            }
            .onAppear { focused = true }
            .problemAlert($problem)
        }
        .phoneDetents([.medium, .large])
    }

    private var suggestedName: String {
        guard let url = URL(string: draft.url.trimmingCharacters(in: .whitespacesAndNewlines)) else { return "" }
        let path = url.path == "/" || url.path.isEmpty ? "" : url.path
        return "\(url.host ?? "")\(path)"
    }

    private func save() {
        saving = true
        Task {
            defer { saving = false }
            do {
                let copy = try draft.savedCopy()
                try await state.storage.saveDraft(
                    JSONEncoder().encode(copy), method: copy.method, name: name, collection: destination)
                state.notify("Saved to \(destination)", symbol: "bookmark.fill")
                dismiss()
            } catch { problem = Problem("Couldn’t Save Request", error) }
        }
    }
}
