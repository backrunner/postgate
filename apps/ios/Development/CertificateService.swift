import Foundation
import PostGateShared
import Security

// Keychain operations and trust evaluation can block. Keep them off the UI
// thread and publish only metadata, never the private key.
actor CertificateService {
    struct Status: Sendable {
        let id: String
        let expiresAt: Date
        let trusted: Bool
    }

    private let keychain: KeychainService

    init(keychain: KeychainService = KeychainService()) {
        self.keychain = keychain
    }

    func status() throws -> Status? {
        guard let certificate = try keychain.loadCertificate() else { return nil }
        let root = try Self.root(certificate)
        var trust: SecTrust?
        guard SecTrustCreateWithCertificates(root, SecPolicyCreateBasicX509(), &trust) == errSecSuccess,
            let trust
        else { throw CertificateError.invalidPEM }
        SecTrustSetNetworkFetchAllowed(trust, false)
        return Status(
            id: certificate.id, expiresAt: certificate.expiresAt,
            trusted: certificate.expiresAt > Date() && SecTrustEvaluateWithError(trust, nil))
    }

    func generate() throws {
        guard try keychain.loadCertificate() == nil else { return }
        let generated = try RustCore.generateCertificate(commonName: "PostGate CA")
        let certificate = CACertificate(
            certificatePEM: generated.certificatePEM, privateKeyPEM: generated.privateKeyPEM,
            expiresAt: generated.expiresAt
        )
        _ = try Self.root(certificate)
        try keychain.saveCertificate(certificate)
    }

    func remove() throws {
        try keychain.deleteCertificate()
    }

    func getProfileURL() throws -> URL {
        guard let certificate = try keychain.loadCertificate(), certificate.expiresAt > Date() else {
            throw CertificateError.noCertificate
        }
        let der = SecCertificateCopyData(try Self.root(certificate)) as Data
        return try ProfileService.export(certificateDER: der)
    }

    private static func root(_ certificate: CACertificate) throws -> SecCertificate {
        let encoded = certificate.certificatePEM.components(separatedBy: .newlines)
            .filter { !$0.hasPrefix("-----") }.joined()
        guard let data = Data(base64Encoded: encoded),
            let root = SecCertificateCreateWithData(nil, data as CFData)
        else { throw CertificateError.invalidPEM }
        return root
    }
}

enum CertificateError: LocalizedError {
    case noCertificate, invalidPEM
    var errorDescription: String? {
        switch self {
        case .noCertificate: "No valid local certificate is available."
        case .invalidPEM: "The certificate is invalid."
        }
    }
}
