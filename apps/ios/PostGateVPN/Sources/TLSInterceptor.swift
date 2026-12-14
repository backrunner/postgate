import Foundation
import Network
import Security
import os.log

/// TLS interceptor that performs MITM for HTTPS traffic
class TLSInterceptor {
    private let logger: Logger
    private let appGroup: String

    // CA certificate for signing dynamic certificates
    private var caCertificate: SecCertificate?
    private var caPrivateKey: SecKey?

    // Cache for dynamically generated certificates
    private var certificateCache: [String: (SecCertificate, SecKey)] = [:]

    init(appGroup: String, logger: Logger) {
        self.appGroup = appGroup
        self.logger = logger

        // Load CA certificate from shared keychain
        loadCACertificate()
    }

    /// Load CA certificate and private key from shared keychain
    private func loadCACertificate() {
        guard let containerURL = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: appGroup
        ) else {
            logger.error("Failed to get app group container")
            return
        }

        // Load certificate data from shared container
        let certPath = containerURL.appendingPathComponent("ca_cert.pem").path
        let keyPath = containerURL.appendingPathComponent("ca_key.pem").path

        guard let certData = try? Data(contentsOf: URL(fileURLWithPath: certPath)),
              let keyData = try? Data(contentsOf: URL(fileURLWithPath: keyPath)) else {
            logger.warning("CA certificate not found in app group")
            return
        }

        // Import certificate
        if let cert = SecCertificateCreateWithData(nil, certData as CFData) {
            self.caCertificate = cert
            logger.info("CA certificate loaded successfully")
        }

        // Import private key
        let keyDict: [String: Any] = [
            kSecAttrKeyType as String: kSecAttrKeyTypeRSA,
            kSecAttrKeyClass as String: kSecAttrKeyClassPrivate,
            kSecAttrKeySizeInBits as String: 2048
        ]

        var error: Unmanaged<CFError>?
        if let key = SecKeyCreateWithData(keyData as CFData, keyDict as CFDictionary, &error) {
            self.caPrivateKey = key
            logger.info("CA private key loaded successfully")
        } else if let err = error?.takeRetainedValue() {
            logger.error("Failed to load CA private key: \(err)")
        }
    }

    /// Generate a certificate for the given hostname
    func generateCertificate(for hostname: String) -> (SecCertificate, SecKey)? {
        // Check cache first
        if let cached = certificateCache[hostname] {
            return cached
        }

        guard let caCert = caCertificate,
              let caKey = caPrivateKey else {
            logger.error("CA certificate not available")
            return nil
        }

        // Use Rust core to generate certificate
        // TODO: Add FFI function for certificate generation with specific hostname
        // For now, return nil to indicate feature not ready
        logger.warning("Dynamic certificate generation not yet implemented")
        return nil
    }

    /// Intercept TLS connection for HTTPS traffic
    func interceptTLS(
        connection: NWConnection,
        serverName: String,
        completion: @escaping (NWConnection?, Error?) -> Void
    ) {
        // Generate certificate for this hostname
        guard let (cert, key) = generateCertificate(for: serverName) else {
            logger.error("Failed to generate certificate for \(serverName)")
            completion(nil, TLSInterceptorError.certificateGenerationFailed)
            return
        }

        // Create TLS options with our certificate
        let tlsOptions = NWProtocolTLS.Options()

        // Set server identity
        let identity = SecIdentityCreate(nil, cert, key)
        if let identity = identity {
            sec_protocol_options_set_local_identity(
                tlsOptions.securityProtocolOptions,
                sec_identity_create(identity)!
            )
        }

        // Create new connection with TLS
        let parameters = NWParameters(tls: tlsOptions)
        let interceptedConnection = NWConnection(
            to: .hostPort(host: NWEndpoint.Host(serverName), port: .https),
            using: parameters
        )

        // Start connection
        interceptedConnection.start(queue: .global())

        completion(interceptedConnection, nil)
    }

    /// Check if TLS interception is available
    var isAvailable: Bool {
        return caCertificate != nil && caPrivateKey != nil
    }
}

enum TLSInterceptorError: Error, LocalizedError {
    case certificateNotInstalled
    case certificateGenerationFailed
    case tlsHandshakeFailed

    var errorDescription: String? {
        switch self {
        case .certificateNotInstalled:
            return "CA certificate is not installed"
        case .certificateGenerationFailed:
            return "Failed to generate certificate for hostname"
        case .tlsHandshakeFailed:
            return "TLS handshake failed"
        }
    }
}
