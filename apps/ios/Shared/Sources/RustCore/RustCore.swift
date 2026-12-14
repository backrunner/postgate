import Foundation

// Swift wrapper for Rust Core FFI

#if POSTGATE_CERTIFICATE_LAB
    public struct RustCertificate {
        public let certificatePEM: String
        public let privateKeyPEM: String
        public let commonName: String
        public let expiresAt: Date
    }

#endif

public struct RustIPPacket {
    let version: UInt8
    let `protocol`: UInt8
    let sourceIP: String
    let destIP: String
    let payload: Data
}

public struct RustTCPPacket {
    let sourcePort: UInt16
    let destPort: UInt16
    let seqNumber: UInt32
    let ackNumber: UInt32
    let flagSyn: Bool
    let flagAck: Bool
    let flagFin: Bool
    let flagRst: Bool
    let payload: Data
}

public struct RustHTTPRequest {
    let method: String
    let url: String
    let protocolVersion: String
    let headers: [String: String]
    let body: Data?
}

public struct RustRuleMatch {
    let ruleId: String
    let action: [String: Any]
}

public enum RustCoreError: Error {
    case certificateGenerationFailed
    case invalidIPPacket
    case invalidTCPPacket
    case invalidHTTPRequest
    case ruleMatchingFailed
    case invalidData
}

public class RustCore {

    #if POSTGATE_CERTIFICATE_LAB
        public static func generateCertificate(commonName: String) throws -> RustCertificate {
            let result = commonName.withCString { cnPtr in
                postgate_generate_certificate(cnPtr)
            }

            guard result.success else {
                throw RustCoreError.certificateGenerationFailed
            }

            let certPEM = String(cString: result.cert.certificate_pem)
            let keyPEM = String(cString: result.cert.private_key_pem)
            let cn = String(cString: result.cert.common_name)
            let expiresAt = Date(timeIntervalSince1970: TimeInterval(result.cert.expires_at))

            // Free the C strings
            var mutableCert = result.cert
            postgate_free_certificate(&mutableCert)

            return RustCertificate(
                certificatePEM: certPEM,
                privateKeyPEM: keyPEM,
                commonName: cn,
                expiresAt: expiresAt
            )
        }

    #endif

    static func parseIPPacket(data: Data) -> RustIPPacket? {
        guard !data.isEmpty else { return nil }

        let packet = data.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<IPPacket>? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            return postgate_parse_ip_packet(baseAddress.assumingMemoryBound(to: UInt8.self), data.count)
        }

        guard let packet = packet else { return nil }
        defer { postgate_free_ip_packet(packet) }

        let ipPacket = packet.pointee
        let sourceIP = String(cString: ipPacket.source_ip)
        let destIP = String(cString: ipPacket.dest_ip)

        let payload: Data
        if ipPacket.payload_len > 0, let payloadPtr = ipPacket.payload {
            payload = Data(bytes: payloadPtr, count: ipPacket.payload_len)
        } else {
            payload = Data()
        }

        return RustIPPacket(
            version: ipPacket.version,
            protocol: ipPacket.protocol,
            sourceIP: sourceIP,
            destIP: destIP,
            payload: payload
        )
    }

    static func parseTCPPacket(data: Data) -> RustTCPPacket? {
        guard !data.isEmpty else { return nil }

        let packet = data.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<TCPPacket>? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            return postgate_parse_tcp_packet(baseAddress.assumingMemoryBound(to: UInt8.self), data.count)
        }

        guard let packet = packet else { return nil }
        defer { postgate_free_tcp_packet(packet) }

        let tcpPacket = packet.pointee

        let payload: Data
        if tcpPacket.payload_len > 0, let payloadPtr = tcpPacket.payload {
            payload = Data(bytes: payloadPtr, count: tcpPacket.payload_len)
        } else {
            payload = Data()
        }

        return RustTCPPacket(
            sourcePort: tcpPacket.source_port,
            destPort: tcpPacket.dest_port,
            seqNumber: tcpPacket.seq_number,
            ackNumber: tcpPacket.ack_number,
            flagSyn: tcpPacket.flag_syn,
            flagAck: tcpPacket.flag_ack,
            flagFin: tcpPacket.flag_fin,
            flagRst: tcpPacket.flag_rst,
            payload: payload
        )
    }

    static func parseHTTPRequest(data: Data) -> RustHTTPRequest? {
        guard !data.isEmpty else { return nil }

        let request = data.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<HTTPRequest>? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            return postgate_parse_http_request(baseAddress.assumingMemoryBound(to: UInt8.self), data.count)
        }

        guard let request = request else { return nil }
        defer { postgate_free_http_request(request) }

        let httpRequest = request.pointee
        let method = String(cString: httpRequest.method)
        let url = String(cString: httpRequest.url)
        let protocolVersion = String(cString: httpRequest.protocol_version)

        let headersJSON = String(cString: httpRequest.headers_json)
        let headers = (try? JSONSerialization.jsonObject(with: Data(headersJSON.utf8)) as? [String: String]) ?? [:]

        let body: Data?
        if httpRequest.body_len > 0, let bodyPtr = httpRequest.body {
            body = Data(bytes: bodyPtr, count: httpRequest.body_len)
        } else {
            body = nil
        }

        return RustHTTPRequest(
            method: method,
            url: url,
            protocolVersion: protocolVersion,
            headers: headers,
            body: body
        )
    }

    public static func validRegex(_ pattern: String) -> Bool {
        !pattern.utf8.contains(0) && pattern.withCString { postgate_valid_regex($0) }
    }

    public static func matchRule(groups: [RuleGroup], url: String, method: String) throws -> RuleAction? {
        let rules = groups.filter(\.isEnabled).flatMap(\.rules).filter(\.isEnabled)
        guard !rules.isEmpty else { return nil }
        // Only match metadata crosses the FFI. A file snapshot or body can be
        // large and is irrelevant to the matching engine.
        let matchers = rules.map { rule in
            var matcher = rule
            matcher.action = .intercept
            return matcher
        }
        let json = String(decoding: try JSONEncoder().encode(matchers), as: UTF8.self)
        let result = json.withCString { rulesPtr in
            url.withCString { urlPtr in
                method.withCString { postgate_match_rule(rulesPtr, urlPtr, $0) }
            }
        }
        guard let result else { return nil }
        defer { postgate_free_rule_match(result) }
        let id = String(cString: result.pointee.rule_id)
        guard let rule = rules.first(where: { $0.id == id }) else { throw RustCoreError.ruleMatchingFailed }
        return rule.action
    }
}
