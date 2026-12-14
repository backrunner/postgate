import Foundation
import PostGateShared
import Security

struct KeychainService {
    let account: String

    init(account: String = "ca_certificate") {
        self.account = account
    }

    // Let Security resolve the app's signed default access group.
    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "com.postgate.ios",
            kSecAttrAccount as String: account,
        ]
    }

    func saveCertificate(_ certificate: CACertificate) throws {
        let attributes: [String: Any] = [
            kSecValueData as String: try JSONEncoder().encode(certificate),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query.merging(attributes) { _, new in new } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }

    func loadCertificate() throws -> CACertificate? {
        var lookup = query
        lookup[kSecReturnData as String] = true
        var result: AnyObject?
        let status = SecItemCopyMatching(lookup as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw KeychainError(status: status) }
        return try JSONDecoder().decode(CACertificate.self, from: data)
    }

    func deleteCertificate() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainError(status: status) }
    }
}

struct KeychainError: LocalizedError {
    let status: OSStatus
    var errorDescription: String? { "Keychain operation failed (\(status))." }
}
