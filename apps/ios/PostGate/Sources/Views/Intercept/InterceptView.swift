import PostGateShared
import SwiftUI

/// Pauses a Replay request that matched a review or change-host rule.
struct InterceptView: View {
    @Environment(AppState.self) private var state
    @State var draft: ReplayDraft
    @FocusState private var focus: EditorFocus?
    @State private var problem: Problem?

    /// Change-host rules rewrite the draft; review rules present it unchanged.
    private var destinationChanged: Bool { state.review != nil && state.review != state.draft }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    if destinationChanged {
                        VStack(alignment: .leading, spacing: 12) {
                            Label("Destination Changed", systemImage: "exclamationmark.triangle.fill")
                                .font(.headline)
                                .foregroundStyle(Palette.amber)
                            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 12, verticalSpacing: 6) {
                                GridRow {
                                    Text("From").foregroundStyle(.secondary)
                                    Text(host(of: state.draft.url)).font(.callout.monospaced())
                                }
                                GridRow {
                                    Text("To").foregroundStyle(.secondary)
                                    Text(host(of: draft.url)).font(.callout.monospaced().weight(.semibold))
                                }
                            }
                            Text(
                                "A rule sends this request to a different host. Only the Accept and Content-Type headers were kept. Check the URL and body before forwarding."
                            )
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 4)
                        .accessibilityElement(children: .combine)
                        .accessibilityIdentifier("destinationChanged")
                    } else {
                        VStack(alignment: .leading, spacing: 8) {
                            Label("Paused for Review", systemImage: "hand.raised.fill")
                                .font(.headline)
                                .foregroundStyle(.tint)
                            Text(
                                "Edit the request if needed. Forward sends it once without applying further rules; Drop cancels it without contacting the server."
                            )
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 4)
                        .accessibilityElement(children: .combine)
                    }
                }
                RequestEditorSections(draft: $draft, focus: $focus, title: "Request")
            }
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle("Review Request")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Drop", role: .destructive) { state.review = nil }
                        .tint(Palette.red)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Forward") { forward() }
                        .disabled(draft.url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
            .keyboardDoneButton { focus = nil }
            .problemAlert($problem)
        }
        .interactiveDismissDisabled()
    }

    private func host(of url: String) -> String {
        let host = URLParts(url).host
        return host.isEmpty ? "—" : host
    }

    private func forward() {
        do {
            _ = try draft.request()
            state.draft = draft
            state.review = nil
            state.send(draft, reviewed: true)
        } catch { problem = Problem("Check the Request", error) }
    }
}
