import SwiftUI

struct CertificateSettingsView: View {
    @State private var service = CertificateService()
    @State private var certificate: CertificateService.Status?
    @State private var busy = false
    @Environment(\.scenePhase) private var phase
    @State private var profile: Export?
    @State private var removing = false
    @State private var problem: String?

    struct Export: Identifiable {
        let url: URL
        var id: URL { url }
    }

    var body: some View {
        List {
            Section {
                LabeledContent("Local CA", value: certificate == nil ? "None" : "PostGate CA")
                if let cert = certificate {
                    LabeledContent("Expires") { Text(cert.expiresAt, style: .date) }
                    LabeledContent(
                        "System trust",
                        value: cert.expiresAt <= Date() ? "Expired" : cert.trusted ? "Trusted" : "Not trusted")
                }
            } footer: {
                Text(
                    "Replay and HAR import work without a CA. A local certificate does not enable device-wide capture.")
            }
            Section {
                if let cert = certificate {
                    Button("Export Public Profile", systemImage: "square.and.arrow.up") {
                        perform { profile = Export(url: try await service.getProfileURL()) }
                    }
                    .disabled(cert.expiresAt <= Date())
                    Button("Remove Local CA", role: .destructive) { removing = true }
                } else {
                    Button("Generate Local CA", systemImage: "key") { perform { try await service.generate() } }
                }
            } footer: {
                Text(
                    "The private key stays in this device’s Keychain. Trusting a root lets its key holder sign certificates for any site. Remove test profiles from Settings › General › VPN & Device Management when finished."
                )
            }
        }
        .navigationTitle("CA Certificate")
        .navigationBarTitleDisplayMode(.inline)
        .disabled(busy)
        .task { await refresh() }
        .onChange(of: phase) { _, value in
            if value == .active { Task { await refresh() } }
        }
        .sheet(item: $profile) { export in
            ShareSheet(url: export.url)
                .onDisappear { try? FileManager.default.removeItem(at: export.url) }
        }
        .alert("Remove Local CA?", isPresented: $removing) {
            Button("Remove", role: .destructive) { perform { try await service.remove() } }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(
                "This permanently deletes the private key. Any profile installed in Settings must be removed separately."
            )
        }
        .alert("Certificate Error", isPresented: Binding(get: { problem != nil }, set: { _ in problem = nil })) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(problem ?? "")
        }
    }

    private func refresh() async {
        do { certificate = try await service.status() } catch { problem = error.localizedDescription }
    }

    private func perform(_ work: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                try await work()
                await refresh()
            } catch { problem = error.localizedDescription }
        }
    }
}

struct ShareSheet: UIViewControllerRepresentable {
    let url: URL
    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [url], applicationActivities: nil)
    }
    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}
