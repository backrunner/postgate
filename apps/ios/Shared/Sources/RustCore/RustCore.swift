import Foundation

// Swift wrapper for Rust Core FFI

#if POSTGATE_CERTIFICATE_LAB
    public struct RustCertificate: Sendable {
        public let certificatePEM: String
        public let privateKeyPEM: String
        public let commonName: String
        public let expiresAt: Date
    }
#endif

public struct RustIPPacket: Sendable, Equatable {
    public let version: UInt8
    public let `protocol`: UInt8
    public let sourceIP: String
    public let destIP: String
    public let payload: Data
}

public struct RustTCPPacket: Sendable, Equatable {
    public let sourcePort: UInt16
    public let destPort: UInt16
    public let seqNumber: UInt32
    public let ackNumber: UInt32
    public let flagSyn: Bool
    public let flagAck: Bool
    public let flagFin: Bool
    public let flagRst: Bool
    public let payload: Data
}

public struct RustHTTPRequest: Sendable, Equatable {
    public let method: String
    public let url: String
    public let protocolVersion: String
    public let headers: [String: String]
    public let body: Data?
}

public struct RustRuleMatch {
    public let ruleId: String
    public let action: [String: Any]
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
            guard !commonName.utf8.contains(0) else {
                throw RustCoreError.invalidData
            }

            let result = commonName.withCString { cnPtr in
                postgate_generate_certificate(cnPtr)
            }

            guard result.success else {
                throw RustCoreError.certificateGenerationFailed
            }

            var mutableCert = result.cert
            defer { postgate_free_certificate(&mutableCert) }

            guard let certPEMPtr = mutableCert.certificate_pem,
                let keyPEMPtr = mutableCert.private_key_pem,
                let cnPtr = mutableCert.common_name
            else {
                throw RustCoreError.certificateGenerationFailed
            }

            let certPEM = String(cString: certPEMPtr)
            let keyPEM = String(cString: keyPEMPtr)
            let cn = String(cString: cnPtr)
            let expiresAt = Date(timeIntervalSince1970: TimeInterval(mutableCert.expires_at))

            return RustCertificate(
                certificatePEM: certPEM,
                privateKeyPEM: keyPEM,
                commonName: cn,
                expiresAt: expiresAt
            )
        }
    #endif

    public static func parseIPPacket(data: Data) -> RustIPPacket? {
        guard !data.isEmpty else { return nil }

        let packet = data.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<IPPacket>? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            return postgate_parse_ip_packet(baseAddress.assumingMemoryBound(to: UInt8.self), data.count)
        }

        guard let packet = packet else { return nil }
        defer { postgate_free_ip_packet(packet) }

        let ipPacket = packet.pointee
        guard let sourcePtr = ipPacket.source_ip,
            let destPtr = ipPacket.dest_ip
        else {
            return nil
        }

        let sourceIP = String(cString: sourcePtr)
        let destIP = String(cString: destPtr)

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

    public static func buildIPPacket(
        version: UInt8,
        protocol proto: UInt8,
        sourceIP: String,
        destIP: String,
        payload: Data
    ) -> Data? {
        guard !sourceIP.utf8.contains(0), !destIP.utf8.contains(0) else { return nil }

        let buffer = sourceIP.withCString { srcPtr in
            destIP.withCString { dstPtr in
                payload.withUnsafeBytes { (rawPtr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<ByteBuffer>? in
                    let payloadPtr = rawPtr.baseAddress?.assumingMemoryBound(to: UInt8.self)
                    return postgate_build_ip_packet(version, proto, srcPtr, dstPtr, payloadPtr, payload.count)
                }
            }
        }

        guard let buffer else { return nil }
        defer { postgate_free_byte_buffer(buffer) }

        let raw = buffer.pointee
        guard raw.len > 0, let dataPtr = raw.data else { return nil }
        return Data(bytes: dataPtr, count: raw.len)
    }

    public static func parseTCPPacket(data: Data) -> RustTCPPacket? {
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

    public static func buildTCPPacket(
        sourceIP: String? = nil,
        destIP: String? = nil,
        sourcePort: UInt16,
        destPort: UInt16,
        seqNumber: UInt32,
        ackNumber: UInt32,
        flagSyn: Bool = false,
        flagAck: Bool = true,
        flagFin: Bool = false,
        flagRst: Bool = false,
        flagPsh: Bool = false,
        windowSize: UInt16 = 65535,
        payload: Data = Data()
    ) -> Data? {
        if let sourceIP, sourceIP.utf8.contains(0) { return nil }
        if let destIP, destIP.utf8.contains(0) { return nil }

        func invoke(_ srcPtr: UnsafePointer<CChar>?, _ dstPtr: UnsafePointer<CChar>?) -> UnsafeMutablePointer<ByteBuffer>? {
            payload.withUnsafeBytes { (rawPtr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<ByteBuffer>? in
                let payloadPtr = rawPtr.baseAddress?.assumingMemoryBound(to: UInt8.self)
                return postgate_build_tcp_packet(
                    srcPtr,
                    dstPtr,
                    sourcePort,
                    destPort,
                    seqNumber,
                    ackNumber,
                    flagSyn,
                    flagAck,
                    flagFin,
                    flagRst,
                    flagPsh,
                    windowSize,
                    payloadPtr,
                    payload.count
                )
            }
        }

        let buffer: UnsafeMutablePointer<ByteBuffer>?
        if let sourceIP, let destIP {
            buffer = sourceIP.withCString { srcPtr in
                destIP.withCString { dstPtr in
                    invoke(srcPtr, dstPtr)
                }
            }
        } else {
            buffer = invoke(nil, nil)
        }

        guard let buffer else { return nil }
        defer { postgate_free_byte_buffer(buffer) }

        let raw = buffer.pointee
        guard raw.len > 0, let dataPtr = raw.data else { return nil }
        return Data(bytes: dataPtr, count: raw.len)
    }

    public static func parseHTTPRequest(data: Data) -> RustHTTPRequest? {
        guard !data.isEmpty else { return nil }

        let request = data.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> UnsafeMutablePointer<HTTPRequest>? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            return postgate_parse_http_request(baseAddress.assumingMemoryBound(to: UInt8.self), data.count)
        }

        guard let request = request else { return nil }
        defer { postgate_free_http_request(request) }

        let httpRequest = request.pointee
        guard let methodPtr = httpRequest.method,
            let urlPtr = httpRequest.url,
            let protocolPtr = httpRequest.protocol_version,
            let headersJSONPtr = httpRequest.headers_json
        else {
            return nil
        }

        let method = String(cString: methodPtr)
        let url = String(cString: urlPtr)
        let protocolVersion = String(cString: protocolPtr)

        let headersJSON = String(cString: headersJSONPtr)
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
        guard !url.utf8.contains(0) && !method.utf8.contains(0) else { return nil }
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
        guard !json.utf8.contains(0) else { return nil }
        let result = json.withCString { rulesPtr in
            url.withCString { urlPtr in
                method.withCString { postgate_match_rule(rulesPtr, urlPtr, $0) }
            }
        }
        guard let result else { return nil }
        defer { postgate_free_rule_match(result) }
        guard let ruleIdPtr = result.pointee.rule_id else { throw RustCoreError.ruleMatchingFailed }
        let id = String(cString: ruleIdPtr)
        guard let rule = rules.first(where: { $0.id == id }) else { throw RustCoreError.ruleMatchingFailed }
        return rule.action
    }
}
