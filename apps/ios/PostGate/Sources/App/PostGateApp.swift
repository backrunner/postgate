import SwiftUI

@main
struct PostGateApp: App {
    @State private var appState: AppState

    init() {
        #if DEBUG && targetEnvironment(simulator)
            // UI tests must never clear an existing history or change real preferences.
            if let key = ProcessInfo.processInfo.environment["POSTGATE_TEST_SESSION"],
                let session = UUID(uuidString: key)
            {
                let file = FileManager.default.temporaryDirectory.appendingPathComponent(session.uuidString + ".db")
                _appState = State(
                    wrappedValue: AppState(
                        storage: StorageService(databaseURL: file),
                        defaults: UserDefaults(suiteName: session.uuidString)!
                    ))
                return
            }
        #endif
        _appState = State(wrappedValue: AppState())
    }

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environment(appState)
                .preferredColorScheme(appState.theme.scheme)
                .task { await appState.initialize() }
        }
    }
}
