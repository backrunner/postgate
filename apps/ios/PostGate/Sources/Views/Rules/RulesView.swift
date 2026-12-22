import PostGateShared
import SwiftUI

struct RulesView: View {
    @Environment(AppState.self) private var state
    @State private var path: [String] = []
    @State private var naming: GroupNaming?
    @State private var name = ""

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if !state.groups.isEmpty {
                    Section {
                        ForEach(state.groups) { group in
                            NavigationLink(value: group.id) {
                                GroupRow(group: group) { setEnabled(group, $0) }
                            }
                            .swipeActions(edge: .leading) {
                                Button(group.isEnabled ? "Turn Off" : "Turn On") {
                                    setEnabled(group, !group.isEnabled)
                                }
                                .tint(group.isEnabled ? Palette.gray : Zinc.action)
                            }
                            .contextMenu {
                                Button(group.isEnabled ? "Turn Off" : "Turn On", systemImage: "power") {
                                    setEnabled(group, !group.isEnabled)
                                }
                                Button("Rename…", systemImage: "pencil") { rename(group) }
                                Divider()
                                Button("Delete Group", systemImage: "trash", role: .destructive) {
                                    state.edit { $0.removeAll { $0.id == group.id } }
                                }
                            }
                        }
                        .onMove { from, to in state.edit { $0.move(fromOffsets: from, toOffset: to) } }
                        .onDelete { offsets in state.edit { $0.remove(atOffsets: offsets) } }
                    } footer: {
                        Text("Replay checks enabled groups from top to bottom and applies the first rule that matches.")
                    }
                }
            }
            .listStyle(.insetGrouped)
            .readableWidth()
            .disabled(state.editingRules)
            .overlay {
                if state.groups.isEmpty {
                    FittedScroll {
                        ContentUnavailableView {
                            Label("No Rules", systemImage: "arrow.triangle.branch")
                        } description: {
                            Text(
                                "Rules mock responses, add headers, simulate slow networks or pause requests before Replay sends them."
                            )
                        } actions: {
                            Button("New Group") { create() }
                                .primaryButtonStyle()
                                .controlSize(.large)
                        }
                    }
                }
            }
            .navigationTitle("Rules")
            .tabTitleDisplayMode()
            .toolbar {
                if !state.groups.isEmpty {
                    ToolbarItem(placement: .topBarLeading) { EditButton() }
                }
                ToolbarItem(placement: .primaryAction) {
                    Button("New Group", systemImage: "plus") { create() }
                        .accessibilityIdentifier("newGroup")
                }
            }
            .navigationDestination(for: String.self) { id in
                RuleGroupView(id: id) { group in rename(group) }
            }
        }
        // On the stack rather than the list, so a pushed group can present it too.
        .alert(naming?.title ?? "", isPresented: .isPresent($naming), presenting: naming) { naming in
            TextField("Name", text: $name)
                .accessibilityIdentifier("groupName")
            Button("Cancel", role: .cancel) {}
            Button(naming.isNew ? "Create" : "Rename") { commit(naming) }
        } message: { naming in
            if naming.isNew { Text("Turn related rules on and off together.") }
        }
    }

    private func create() {
        name = ""
        naming = .new
    }

    private func rename(_ group: RuleGroup) {
        name = group.name
        naming = .rename(group.id)
    }

    private func commit(_ naming: GroupNaming) {
        let title = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { return }
        Task {
            do {
                var created: String?
                try await state.updateGroups { groups in
                    switch naming {
                    case .new:
                        let group = RuleGroup(name: title, order: groups.count)
                        created = group.id
                        groups.append(group)
                    case .rename(let id):
                        guard let i = groups.firstIndex(where: { $0.id == id }) else { return }
                        groups[i].name = title
                        groups[i].updatedAt = Date()
                    }
                }
                if let created { path = [created] }
            } catch { state.fail("Couldn’t Save Group", error) }
        }
    }

    private func setEnabled(_ group: RuleGroup, _ value: Bool) {
        state.edit { groups in
            guard let i = groups.firstIndex(where: { $0.id == group.id }) else { return }
            groups[i].isEnabled = value
            groups[i].updatedAt = Date()
        }
    }
}

private enum GroupNaming {
    case new
    case rename(String)

    var isNew: Bool { if case .new = self { true } else { false } }
    var title: String { isNew ? String(localized: "New Group") : String(localized: "Rename Group") }
}

private struct GroupRow: View {
    let group: RuleGroup
    let toggle: @MainActor (Bool) -> Void
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        Group {
            if typeSize.isAccessibilitySize {
                // At the largest text sizes, the name moves below the icon and switch when it
                // can't share their line, rather than breaking mid-word.
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 12) {
                        tile
                        labels(lines: 2)
                        Spacer(minLength: 8)
                        control
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            tile
                            Spacer(minLength: 8)
                            control
                        }
                        labels(lines: 4)
                    }
                }
            } else {
                HStack(spacing: 12) {
                    tile
                    labels(lines: 2)
                    Spacer(minLength: 8)
                    control
                }
            }
        }
        .padding(.vertical, 2)
    }

    private var tile: some View {
        IconTile(symbol: "folder.fill", dimmed: !group.isEnabled)
    }

    private var control: some View {
        Toggle("Enable \(group.name)", isOn: Binding(get: { group.isEnabled }, set: toggle))
            .labelsHidden()
            .tint(Zinc.control)
    }

    private func labels(lines: Int) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(group.name).font(.body.weight(.medium)).lineLimit(lines)
            Text(subtitle).font(.footnote).foregroundStyle(.secondary)
        }
    }

    private var subtitle: String {
        let total = group.rules.count
        let active = group.rules.filter(\.isEnabled).count
        if total == 0 { return String(localized: "No rules") }
        let rules = total == 1 ? String(localized: "1 rule") : String(localized: "\(total) rules")
        return group.isEnabled && active != total ? "\(rules) · \(active) on" : rules
    }
}

struct RuleGroupView: View {
    let id: String
    let rename: (RuleGroup) -> Void
    @Environment(AppState.self) private var state
    @Environment(\.dismiss) private var dismiss
    @State private var editing: Rule?
    @State private var deleting = false
    @State private var editMode = EditMode.inactive

    var body: some View {
        if let group = state.groups.first(where: { $0.id == id }) {
            List {
                Section {
                    Toggle("Group Enabled", isOn: Binding(get: { group.isEnabled }, set: { setEnabled($0) }))
                        .tint(Zinc.control)
                } footer: {
                    if !group.isEnabled { Text("Every rule in this group is skipped while it’s off.") }
                }
                Section {
                    if group.rules.isEmpty {
                        VStack(spacing: 10) {
                            Text("No Rules").font(.headline)
                            Text("Choose which requests to match and what to do with them.")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                            Button("Add Rule") { addRule() }
                                .primaryButtonStyle()
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 16)
                    }
                    ForEach(group.rules) { rule in
                        RuleRow(rule: rule, groupEnabled: group.isEnabled) {
                            editing = rule
                        } toggle: { value in
                            change { rules in
                                guard let j = rules.firstIndex(where: { $0.id == rule.id }) else { return }
                                rules[j].isEnabled = value
                            }
                        }
                        .contextMenu {
                            Button("Edit…", systemImage: "pencil") { editing = rule }
                            Button("Duplicate", systemImage: "plus.square.on.square") { duplicate(rule) }
                            Button(rule.isEnabled ? "Turn Off" : "Turn On", systemImage: "power") {
                                change { rules in
                                    guard let j = rules.firstIndex(where: { $0.id == rule.id }) else { return }
                                    rules[j].isEnabled.toggle()
                                }
                            }
                            Divider()
                            Button("Delete", systemImage: "trash", role: .destructive) {
                                change { $0.removeAll { $0.id == rule.id } }
                            }
                        }
                    }
                    .onMove { from, to in change { $0.move(fromOffsets: from, toOffset: to) } }
                    .onDelete { offsets in change { $0.remove(atOffsets: offsets) } }
                } header: {
                    if !group.rules.isEmpty { Text("Rules") }
                } footer: {
                    if group.rules.count > 1 {
                        Text("The first enabled rule that matches is applied. To reorder, choose Edit Rules in More.")
                    }
                }
            }
            .listStyle(.insetGrouped)
            .readableWidth()
            .disabled(state.editingRules)
            .environment(\.editMode, $editMode)
            .onChange(of: group.rules.isEmpty) { _, empty in
                if empty { editMode = .inactive }
            }
            .navigationTitle(group.name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                // Two trailing items keep the group name centered; editing lives in More.
                ToolbarItemGroup(placement: .topBarTrailing) {
                    if editMode.isEditing {
                        Button("Done") { withAnimation { editMode = .inactive } }
                            .fontWeight(.semibold)
                    } else {
                        Menu {
                            if !group.rules.isEmpty {
                                Button("Edit Rules", systemImage: "list.bullet") {
                                    withAnimation { editMode = .active }
                                }
                            }
                            Button("Rename…", systemImage: "pencil") { rename(group) }
                            Divider()
                            Button("Delete Group…", systemImage: "trash", role: .destructive) { deleting = true }
                        } label: {
                            Label("More", systemImage: Symbol.more)
                        }
                        Button("Add Rule", systemImage: "plus") { addRule() }
                            .accessibilityIdentifier("addRule")
                    }
                }
            }
            .sheet(item: $editing) { rule in RuleEditor(group: group, rule: rule) }
            .confirmationDialog(
                "Delete “\(group.name)”?", isPresented: $deleting, titleVisibility: .visible
            ) {
                Button("Delete Group", role: .destructive) {
                    state.edit { $0.removeAll { $0.id == id } }
                    dismiss()
                }
            } message: {
                Text(
                    group.rules.isEmpty
                        ? "This group has no rules."
                        : group.rules.count == 1
                            ? "Its rule will also be deleted."
                            : "All \(group.rules.count) of its rules will also be deleted.")
            }
        } else {
            ContentUnavailableView("Group Not Found", systemImage: "folder.badge.questionmark")
        }
    }

    private func addRule() { editing = Rule(pattern: "", action: .statusCode(200)) }

    private func duplicate(_ rule: Rule) {
        change { rules in
            guard let j = rules.firstIndex(where: { $0.id == rule.id }) else { return }
            var copy = Rule(
                pattern: rule.pattern, patternType: rule.patternType, action: rule.action, filters: rule.filters,
                isEnabled: rule.isEnabled)
            copy.order = j + 1
            rules.insert(copy, at: j + 1)
        }
    }

    private func setEnabled(_ value: Bool) {
        state.edit { groups in
            guard let i = groups.firstIndex(where: { $0.id == id }) else { return }
            groups[i].isEnabled = value
            groups[i].updatedAt = Date()
        }
    }

    private func change(_ edit: @escaping (inout [Rule]) -> Void) {
        state.edit { groups in
            guard let i = groups.firstIndex(where: { $0.id == id }) else { return }
            edit(&groups[i].rules)
            groups[i].updatedAt = Date()
        }
    }
}

private struct RuleRow: View {
    let rule: Rule
    let groupEnabled: Bool
    let open: () -> Void
    let toggle: @MainActor (Bool) -> Void
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let form = RuleForm(rule)
        Group {
            if typeSize.isAccessibilitySize {
                // At the largest text sizes, the pattern moves below the icon when it can't share
                // a line with the switch, rather than breaking mid-word.
                ViewThatFits(in: .horizontal) {
                    inline(form)
                    stacked(form)
                }
            } else {
                inline(form)
            }
        }
        .padding(.vertical, 2)
    }

    private func tile(_ form: RuleForm) -> some View {
        IconTile(symbol: form.kind.symbol, dimmed: !(rule.isEnabled && groupEnabled))
    }

    private var control: some View {
        Toggle("Enable \(rule.pattern)", isOn: Binding(get: { rule.isEnabled }, set: toggle))
            .labelsHidden()
            .tint(Zinc.control)
    }

    private func inline(_ form: RuleForm) -> some View {
        HStack(spacing: 12) {
            Button(action: open) {
                HStack(spacing: 12) {
                    tile(form)
                    labels(form, lines: 2)
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityElement(children: .combine)
            .accessibilityHint("Edits the rule")
            control
        }
    }

    /// The icon and switch share the top line, and the pattern takes the full width below.
    private func stacked(_ form: RuleForm) -> some View {
        Button(action: open) {
            VStack(alignment: .leading, spacing: 8) {
                tile(form)
                labels(form, lines: 4)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityHint("Edits the rule")
        .overlay(alignment: .topTrailing) { control }
    }

    private func labels(_ form: RuleForm, lines: Int) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(rule.pattern)
                .font(.callout.monospaced().weight(.medium))
                .lineLimit(lines)
                .truncationMode(.middle)
            Text(details(form))
                .font(.footnote)
                .foregroundStyle(.secondary)
                .lineLimit(lines)
        }
    }

    private func details(_ form: RuleForm) -> String {
        var parts = [form.summary, rule.patternType.shortTitle]
        if let method = rule.filters.first(where: { $0.type == .method })?.value { parts.insert(method, at: 1) }
        return parts.joined(separator: " · ")
    }
}
