import CryptoKit
import Foundation
import Network
import Security
import os.log

/// TLS interceptor that performs MITM for HTTPS traffic
final class TLSInterceptor: @unchecked Sendable {
    private static let maxCacheEntries = 128

    private let logger: Logger
    private let appGroup: String
    private let lock = NSLock()

    // CA certificate and ECDSA P-256 private key for signing dynamic certificates
    private var caCertificate: SecCertificate?
    private var caPrivateKey: SecKey?

    // Synchronized, bounded cache for dynamically generated certificates
    private var certificateCache: [String: (SecCertificate, SecKey)] = [:]
    private var cacheOrder: [String] = []

    init(appGroup: String, logger: Logger) {
        self.appGroup = appGroup
        self.logger = logger

        loadCACertificate()
    }

    /// Decodes a PEM-encoded block to raw DER bytes, or returns `data` unchanged if already DER.
    static func decodePEM(_ data: Data) -> Data? {
        if let pem = String(data: data, encoding: .utf8), pem.contains("-----BEGIN ") {
            var base64Lines: [String] = []
            var insideBlock = false
            for rawLine in pem.components(separatedBy: .newlines) {
                let line = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
                if line.hasPrefix("-----BEGIN ") {
                    insideBlock = true
                    continue
                }
                if line.hasPrefix("-----END ") {
                    break
                }
                if insideBlock && !line.isEmpty {
                    base64Lines.append(line)
                }
            }
            let joined = base64Lines.joined()
            guard !joined.isEmpty else { return nil }
            return Data(base64Encoded: joined, options: .ignoreUnknownCharacters)
        }
        // Raw ASN.1 SEQUENCE (DER) starts with 0x30
        if data.first == 0x30 {
            return data
        }
        return nil
    }

    /// Converts an `rcgen` ECDSA P-256 private key (PKCS#8 PEM or DER, or raw X9.63) into a `SecKey`.
    static func importECPrivateKey(from rawData: Data) throws -> SecKey {
        let x963Data: Data
        if let pemString = String(data: rawData, encoding: .utf8),
            pemString.contains("-----BEGIN "),
            let p256Key = try? P256.Signing.PrivateKey(pemRepresentation: pemString)
        {
            x963Data = p256Key.x963Representation
        } else if let der = decodePEM(rawData),
            let p256Key = try? P256.Signing.PrivateKey(derRepresentation: der)
        {
            x963Data = p256Key.x963Representation
        } else {
            x963Data = decodePEM(rawData) ?? rawData
        }

        let keyAttributes: [String: Any] = [
            kSecAttrKeyType as String: kSecAttrKeyTypeECSECPrimeRandom,
            kSecAttrKeyClass as String: kSecAttrKeyClassPrivate,
            kSecAttrKeySizeInBits as String: 256,
        ]

        var error: Unmanaged<CFError>?
        if let key = SecKeyCreateWithData(x963Data as CFData, keyAttributes as CFDictionary, &error) {
            return key
        }
        if let cfError = error?.takeRetainedValue() {
            throw cfError as Error
        }
        throw TLSInterceptorError.certificateNotInstalled
    }

    /// Load CA certificate and ECDSA P-256 private key from the shared App Group container.
    private func loadCACertificate() {
        guard
            let containerURL = FileManager.default.containerURL(
                forSecurityApplicationGroupIdentifier: appGroup
            )
        else {
            logger.error("Failed to get app group container")
            return
        }

        let certURL = containerURL.appendingPathComponent("ca_cert.pem")
        let keyURL = containerURL.appendingPathComponent("ca_key.pem")

        guard let rawCertData = try? Data(contentsOf: certURL),
            let rawKeyData = try? Data(contentsOf: keyURL)
        else {
            logger.warning("CA certificate not found in app group")
            return
        }

        guard let certDER = Self.decodePEM(rawCertData),
            let cert = SecCertificateCreateWithData(nil, certDER as CFData)
        else {
            logger.error("Failed to decode CA certificate PEM to DER")
            return
        }

        do {
            let key = try Self.importECPrivateKey(from: rawKeyData)
            lock.withLock {
                self.caCertificate = cert
                self.caPrivateKey = key
            }
            logger.info("CA certificate and ECDSA P-256 private key loaded successfully")
        } catch {
            logger.error("Failed to load CA private key: \(error.localizedDescription)")
        }
    }

    /// Stores a certificate/key pair in the bounded LRU cache.
    func cacheCertificate(_ pair: (SecCertificate, SecKey), for hostname: String) {
        lock.withLock {
            if certificateCache[hostname] != nil {
                cacheOrder.removeAll { $0 == hostname }
            } else {
                while certificateCache.count >= Self.maxCacheEntries, !cacheOrder.isEmpty {
                    let oldest = cacheOrder.removeFirst()
                    certificateCache.removeValue(forKey: oldest)
                }
            }
            certificateCache[hostname] = pair
            cacheOrder.append(hostname)
        }
    }

    /// Generate or retrieve a cached certificate for the given hostname.
    func generateCertificate(for hostname: String) -> (SecCertificate, SecKey)? {
        let cached: (SecCertificate, SecKey)? = lock.withLock {
            guard let hit = certificateCache[hostname] else { return nil }
            cacheOrder.removeAll { $0 == hostname }
            cacheOrder.append(hostname)
            return hit
        }
        if let cached {
            return cached
        }

        let hasCA = lock.withLock { caCertificate != nil && caPrivateKey != nil }
        guard hasCA else {
            logger.error("CA certificate not available")
            return nil
        }

        logger.warning("Dynamic leaf certificate signing not yet implemented")
        return nil
    }

    /// Resolves a `sec_identity_t` via public Keychain APIs without private SPI or force-unwraps.
    private func resolveLocalIdentity(certificate: SecCertificate, privateKey: SecKey) -> sec_identity_t? {
        // Look up an existing matching SecIdentity in Keychain using public Security APIs
        let query: [String: Any] = [
            kSecClass as String: kSecClassIdentity,
            kSecMatchItemList as String: [certificate],
            kSecReturnRef as String: true,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess,
            let ref = item,
            CFGetTypeID(ref) == SecIdentityGetTypeID()
        else {
            _ = privateKey  // Retained for Keychain import flows when provisioned
            return nil
        }
        let identity = unsafeDowncast(ref as AnyObject, to: SecIdentity.self)
        return sec_identity_create(identity)
    }

    /// Intercept TLS connection for HTTPS traffic.
    func interceptTLS(
        connection: NWConnection,
        serverName: String,
        completion: @escaping @Sendable (NWConnection?, Error?) -> Void
    ) {
        _ = connection
        guard let (cert, key) = generateCertificate(for: serverName) else {
            logger.error("Failed to generate certificate for \(serverName)")
            completion(nil, TLSInterceptorError.certificateGenerationFailed)
            return
        }

        guard let secIdentity = resolveLocalIdentity(certificate: cert, privateKey: key) else {
            logger.error("Failed to resolve local TLS identity for \(serverName)")
            completion(nil, TLSInterceptorError.certificateNotInstalled)
            return
        }

        let tlsOptions = NWProtocolTLS.Options()
        sec_protocol_options_set_local_identity(
            tlsOptions.securityProtocolOptions,
            secIdentity
        )

        let parameters = NWParameters(tls: tlsOptions)
        let interceptedConnection = NWConnection(
            to: .hostPort(host: NWEndpoint.Host(serverName), port: .https),
            using: parameters
        )

        interceptedConnection.start(queue: .global())
        completion(interceptedConnection, nil)
    }

    /// Check if TLS interception is available.
    var isAvailable: Bool {
        lock.withLock {
            caCertificate != nil && caPrivateKey != nil
        }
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
