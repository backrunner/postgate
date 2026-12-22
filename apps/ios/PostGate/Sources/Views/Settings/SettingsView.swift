import SwiftUI

struct SettingsView: View {
    @Environment(AppState.self) private var state
    @State private var erasing = false
    @State private var clearing = false

    private var version: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "—"
        let build = info?["CFBundleVersion"] as? String
        return build.map { "\(short) (\($0))" } ?? short
    }

    var body: some View {
        @Bindable var state = state
        NavigationStack {
            Form {
                Section {
                    HStack(spacing: 14) {
                        Image("AppIconImage")
                            .resizable()
                            .frame(width: 56, height: 56)
                            .clipShape(RoundedRectangle(cornerRadius: 13, style: .continuous))
                            .overlay {
                                RoundedRectangle(cornerRadius: 13, style: .continuous)
                                    .strokeBorder(.separator, lineWidth: 0.5)
                            }
                            .accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("PostGate").font(.title3.weight(.semibold))
                            Text("HTTP Replay & HAR Inspector").font(.subheadline).foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 4)
                    .accessibilityElement(children: .combine)
                }

                Section("Appearance") {
                    Picker("Theme", selection: $state.theme) {
                        ForEach(Theme.allCases) { theme in
                            Text(theme.title).tag(theme)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }

                Section {
                    Toggle(isOn: $state.saveHistory) {
                        Label("Save Replay History", systemImage: "clock.arrow.circlepath")
                    }
                    .tint(Zinc.control)
                    .disabled(state.running != nil)
                } header: {
                    Text("History")
                } footer: {
                    Text(
                        "When on, every Replay response is added to Capture. Imported archives are always kept. Common credential headers are masked, but URLs and bodies can still contain secrets."
                    )
                }

                Section {
                    DestructiveRow(
                        "Clear Capture History…", systemImage: "clock.badge.xmark",
                        enabled: !state.captures.isEmpty && !state.changingCaptures && state.running == nil
                    ) { clearing = true }
                    DestructiveRow(
                        "Erase Workspace…", systemImage: "trash",
                        enabled: state.running == nil && !state.changingCaptures && !state.editingRules
                    ) { erasing = true }
                } header: {
                    Text("Data")
                } footer: {
                    Text(
                        "PostGate stores everything on this device. iOS keeps it encrypted after a restart until you first unlock the device. Nothing is synced or backed up."
                    )
                }

                Section("About") {
                    LabeledContent("Version", value: version)
                    NavigationLink {
                        LocalGuide(title: "Help & Support", file: "Support")
                    } label: {
                        Label("Help & Support", systemImage: "questionmark.circle")
                    }
                    NavigationLink {
                        LocalGuide(title: "Privacy Policy", file: "Privacy")
                    } label: {
                        Label("Privacy Policy", systemImage: "hand.raised")
                    }
                    NavigationLink {
                        LocalGuide(title: "Open Source Licenses", file: "Licenses")
                    } label: {
                        Label("Open Source Licenses", systemImage: "doc.text")
                    }
                    if let url = URL(string: "https://github.com/backrunner/postgate/issues") {
                        Link(destination: url) {
                            HStack {
                                Label("Report an Issue", systemImage: "exclamationmark.bubble")
                                Spacer()
                                Image(systemName: "arrow.up.right")
                                    .font(.footnote.weight(.semibold))
                                    .foregroundStyle(.tertiary)
                            }
                        }
                    }
                }
            }
            .readableWidth(720)
            .navigationTitle("Settings")
            .tabTitleDisplayMode()
            .confirmationDialog("Clear capture history?", isPresented: $clearing, titleVisibility: .visible) {
                Button("Clear History", role: .destructive) { Task { await state.changeCaptures(file: nil) } }
            } message: {
                Text("All captured requests are deleted. Saved requests, rules and preferences are kept.")
            }
            .confirmationDialog("Erase workspace?", isPresented: $erasing, titleVisibility: .visible) {
                Button("Erase Workspace", role: .destructive) { Task { await state.eraseWorkspace() } }
            } message: {
                Text(
                    "This deletes all history, saved requests, rules, mock files and your current Replay request. Your settings are kept. This can’t be undone."
                )
            }
        }
    }
}

/// A destructive row whose icon and title share the system red, and dim together while unavailable.
private struct DestructiveRow: View {
    let title: LocalizedStringKey
    let systemImage: String
    let enabled: Bool
    let action: () -> Void

    init(_ title: LocalizedStringKey, systemImage: String, enabled: Bool, action: @escaping () -> Void) {
        self.title = title
        self.systemImage = systemImage
        self.enabled = enabled
        self.action = action
    }

    var body: some View {
        Button(role: .destructive, action: action) {
            Label(title, systemImage: systemImage)
                .foregroundStyle(enabled ? Color.red : Color(.tertiaryLabel))
        }
        .disabled(!enabled)
    }
}

private struct LocalGuide: View {
    let title: LocalizedStringKey
    let file: String

    private var sections: [String] {
        guard let url = Bundle.main.url(forResource: file, withExtension: "txt"),
            let text = try? String(contentsOf: url, encoding: .utf8)
        else { return [] }
        return text.components(separatedBy: file == "Licenses" ? "\n\n---\n\n" : "\n\n")
    }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 24) {
                ForEach(Array(sections.enumerated()), id: \.offset) { _, section in
                    let parts = section.split(separator: "\n", maxSplits: 1)
                    VStack(alignment: .leading, spacing: 8) {
                        if let heading = parts.first {
                            Text(String(heading))
                                .font(file == "Licenses" ? .headline : .title3.weight(.semibold))
                                .accessibilityAddTraits(.isHeader)
                        }
                        if parts.count == 2 {
                            // Guides are read in full, so they use the primary color; license text is reference.
                            Text(String(parts[1]))
                                .font(file == "Licenses" ? .footnote.monospaced() : .body)
                                .foregroundStyle(file == "Licenses" ? .secondary : .primary)
                                .lineSpacing(file == "Licenses" ? 0 : 2)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                if file != "Licenses", let url = URL(string: "https://github.com/backrunner/postgate/issues") {
                    Link(destination: url) {
                        Label("Open PostGate Issues on GitHub", systemImage: "arrow.up.right.square")
                    }
                    .font(.body.weight(.semibold))
                }
            }
            .textSelection(.enabled)
            .frame(maxWidth: 680, alignment: .leading)
            .padding(20)
            .frame(maxWidth: .infinity)
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
    }
}
