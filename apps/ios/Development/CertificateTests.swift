import XCTest
@testable import PostGate

@MainActor
final class CertificateTests: XCTestCase {
    func testLocalCAAndPublicOnlyProfile() async throws {
        let service = CertificateService(keychain: KeychainService(account: UUID().uuidString))
        addTeardownBlock { try await service.remove() }
        let initial = try await service.status()
        XCTAssertNil(initial)
        try await service.generate()
        let generated = try await service.status()
        let cert = try XCTUnwrap(generated)
        try await service.generate()
        let next = try await service.status()
        XCTAssertEqual(next?.id, cert.id)
        XCTAssertFalse(cert.trusted)
        let url = try await service.getProfileURL()
        defer { try? FileManager.default.removeItem(at: url) }
        let data = try Data(contentsOf: url)
        let plist = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
        let entries = try XCTUnwrap(plist?["PayloadContent"] as? [[String: Any]])
        XCTAssertEqual(entries.count, 1)
        let der = try XCTUnwrap(entries.first?["PayloadContent"] as? Data)
        XCTAssertNotNil(SecCertificateCreateWithData(nil, der as CFData))
        XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("PRIVATE KEY"))
        try await service.remove()
        let removed = try await service.status()
        XCTAssertNil(removed)
    }

}
