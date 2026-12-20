import SwiftUI

struct ContentView: View {
    @Environment(AppState.self) private var state
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var confirmingStartupReset = false

    /// Keeps the toast clear of the tab bar, which sits at the bottom unless iPadOS 18+
    /// shows it at the top in regular width.
    private var toastInset: CGFloat {
        guard state.ready else { return 24 }
        if #available(iOS 18, *), sizeClass == .regular { return 24 }
        return 72
    }

    var body: some View {
        Group {
            if state.ready {
                tabs
                    .id(state.workspaceID)
                    .disabled(state.erasing)
            } else if let message = state.startupError {
                ContentUnavailableView {
                    Label("Can’t Open PostGate", systemImage: "externaldrive.badge.exclamationmark")
                } description: {
                    Text(message)
                } actions: {
                    VStack(spacing: 12) {
                        Button("Try Again") { Task { await state.initialize() } }
                            .primaryButtonStyle()
                        Button("Erase Workspace…", role: .destructive) { confirmingStartupReset = true }
                            .buttonStyle(.bordered)
                    }
                    .disabled(state.erasing)
                }
                .confirmationDialog(
                    "Erase workspace and start fresh?",
                    isPresented: $confirmingStartupReset,
                    titleVisibility: .visible
                ) {
                    Button("Erase Workspace", role: .destructive) {
                        Task { await state.resetCorruptedWorkspace() }
                    }
                } message: {
                    Text(
                        "This deletes all local history, saved requests and rules on this device so PostGate can open again. This can’t be undone."
                    )
                }
            } else {
                ProgressView()
                    .controlSize(.large)
                    .accessibilityLabel("Opening PostGate")
            }
        }
        .overlay(alignment: .bottom) {
            if let toast = state.toast {
                // A HUD never takes input, so it can't block the controls beneath it.
                ToastView(toast: toast)
                    .padding(.horizontal, 24)
                    .padding(.bottom, toastInset)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                    .allowsHitTesting(false)
                    .task(id: toast.id) {
                        try? await Task.sleep(for: .seconds(1.8))
                        withAnimation(.snappy) { state.dismissToast(toast.id) }
                    }
            }
        }
        .animation(.snappy, value: state.toast)
        .sensoryFeedback(.success, trigger: state.toast?.id) { _, id in id != nil }
        .sensoryFeedback(.error, trigger: state.error) { _, error in error != nil }
        .alert(
            state.errorTitle ?? String(localized: "Something Went Wrong"),
            isPresented: Binding(
                get: { state.error != nil },
                set: {
                    if !$0 {
                        Task { @MainActor in
                            state.error = nil
                            state.errorTitle = nil
                        }
                    }
                })
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(state.error ?? "")
        }
    }

    @ViewBuilder private var tabs: some View {
        @Bindable var state = state
        if #available(iOS 18, *) {
            TabView(selection: $state.tab) {
                Tab("Capture", systemImage: "network", value: AppState.Tab.capture) { CaptureView() }
                Tab("Replay", systemImage: "paperplane", value: AppState.Tab.replay) { ReplayView() }
                Tab("Rules", systemImage: "arrow.triangle.branch", value: AppState.Tab.rules) { RulesView() }
                Tab("Settings", systemImage: "gearshape", value: AppState.Tab.settings) { SettingsView() }
            }
            .tabViewStyle(.sidebarAdaptable)
            .background { WindowTint() }
        } else {
            TabView(selection: $state.tab) {
                CaptureView()
                    .tabItem { Label("Capture", systemImage: "network") }
                    .tag(AppState.Tab.capture)
                ReplayView()
                    .tabItem { Label("Replay", systemImage: "paperplane") }
                    .tag(AppState.Tab.replay)
                RulesView()
                    .tabItem { Label("Rules", systemImage: "arrow.triangle.branch") }
                    .tag(AppState.Tab.rules)
                SettingsView()
                    .tabItem { Label("Settings", systemImage: "gearshape") }
                    .tag(AppState.Tab.settings)
            }
        }
    }
}
