import Foundation
import Network
import NetworkExtension
import os.log
import PostGateShared

class ProxyServer {
    private let appGroup: String
    private let packetFlow: NEPacketTunnelFlow
    private let logger: Logger
    private var isRunning = false

    // Shared storage for captured requests and rules
    private let sharedDefaults: UserDefaults?
    private var rules: [[String: Any]] = []
    private let storage: StorageService

    // TLS interception
    private let tlsInterceptor: TLSInterceptor

    // Track ongoing connections to match responses to requests
    private var activeConnections: [String: PendingRequest] = [:]

    init(appGroup: String, packetFlow: NEPacketTunnelFlow, logger: Logger, storage: StorageService) throws {
        self.appGroup = appGroup
        self.packetFlow = packetFlow
        self.logger = logger
        self.storage = storage
        self.sharedDefaults = UserDefaults(suiteName: appGroup)
        self.tlsInterceptor = TLSInterceptor(appGroup: appGroup, logger: logger)

        // Load rules from shared storage
        if let rulesData = sharedDefaults?.data(forKey: "proxyRules"),
           let loadedRules = try? JSONSerialization.jsonObject(with: rulesData) as? [[String: Any]] {
            self.rules = loadedRules
        }
    }

    func start() throws {
        isRunning = true
        logger.info("Proxy server started")
    }

    func stop() {
        isRunning = false
        logger.info("Proxy server stopped")
    }

    func processPacket(_ packet: Data) -> Data? {
        // Parse IP packet using Rust core
        guard let ipPacket = RustCore.parseIPPacket(data: packet) else {
            return packet
        }

        // Only handle TCP (protocol 6) for now
        guard ipPacket.`protocol` == 6 else {
            return packet
        }

        // Parse TCP packet using Rust core
        guard let tcpPacket = RustCore.parseTCPPacket(data: ipPacket.payload) else {
            return packet
        }

        // Check if this is HTTP/HTTPS traffic
        let isHTTP = tcpPacket.destPort == 80 || tcpPacket.sourcePort == 80
        let isHTTPS = tcpPacket.destPort == 443 || tcpPacket.sourcePort == 443

        guard (isHTTP || isHTTPS) && !tcpPacket.payload.isEmpty else {
            return packet
        }

        // Handle HTTPS traffic with TLS interception if available
        if isHTTPS && tlsInterceptor.isAvailable {
            return handleHTTPSPacket(
                tcpPacket: tcpPacket,
                ipPacket: ipPacket,
                originalPacket: packet
            )
        }

        // Determine if this is a request or response based on port direction
        let isRequest = tcpPacket.destPort == 80 || tcpPacket.destPort == 443
        let isResponse = tcpPacket.sourcePort == 80 || tcpPacket.sourcePort == 443

        if isResponse {
            // Handle HTTP response
            return processResponse(packet, ipPacket: ipPacket, tcpPacket: tcpPacket)
        }

        // Try to parse HTTP request using Rust core
        guard let httpRequest = RustCore.parseHTTPRequest(data: tcpPacket.payload) else {
            return packet
        }

        logger.info("Captured HTTP request: \(httpRequest.method) \(httpRequest.url)")

        // Generate unique request ID
        let requestId = UUID().uuidString

        // Track this request for response matching
        let connectionKey = "\(ipPacket.sourceIP):\(tcpPacket.sourcePort)-\(ipPacket.destIP):\(tcpPacket.destPort)"
        activeConnections[connectionKey] = PendingRequest(
            id: requestId,
            url: httpRequest.url,
            timestamp: Date()
        )

        // Save captured request
        saveCapturedRequest(
            id: requestId,
            method: httpRequest.method,
            url: httpRequest.url,
            sourceIP: ipPacket.sourceIP,
            destIP: ipPacket.destIP,
            sourcePort: tcpPacket.sourcePort,
            destPort: tcpPacket.destPort,
            headers: httpRequest.headers,
            body: httpRequest.body
        )

        // Match against rules using Rust core
        if let ruleMatch = RustCore.matchRule(rules: rules, url: httpRequest.url, method: httpRequest.method) {
            logger.info("Rule matched: \(ruleMatch.ruleId)")

            // Apply rule action
            if let modifiedPacket = applyRuleAction(
                httpRequest: httpRequest,
                action: ruleMatch.action,
                originalPacket: packet
            ) {
                return modifiedPacket
            }
        }

        // Return original packet if no modification
        return packet
    }

    func updateRules(_ data: Data) {
        logger.info("Updating proxy rules")

        // Parse and store rules
        if let rulesArray = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] {
            self.rules = rulesArray
            sharedDefaults?.set(data, forKey: "proxyRules")
        }
    }

    func getStatus() -> [String: Any] {
        return [
            "isRunning": isRunning,
            "rulesCount": rules.count
        ]
    }

    // MARK: - Private Methods

    private func applyRuleAction(
        httpRequest: RustHTTPRequest,
        action: [String: Any],
        originalPacket: Data
    ) -> Data? {
        guard let actionType = action["type"] as? String else {
            return nil
        }

        switch actionType {
        case "host":
            if let value = action["value"] as? String {
                return modifyHostHeader(request: httpRequest, newHost: value)
            }

        case "redirect":
            if let value = action["value"] as? String {
                return createRedirectResponse(location: value)
            }

        case "statusCode":
            if let code = action["code"] as? Int {
                return createStatusCodeResponse(code: code)
            }

        case "body":
            if let content = action["content"] as? String {
                return createBodyResponse(content: content)
            }

        case "headers":
            if let headers = action["headers"] as? [String: String] {
                return modifyHeaders(request: httpRequest, newHeaders: headers)
            }

        case "cors":
            return addCORSHeaders(request: httpRequest)

        case "intercept":
            // Mark for interception - handled at higher level
            logger.info("Request intercepted for manual modification")
            return nil

        default:
            break
        }

        return nil
    }

    private func modifyHostHeader(request: RustHTTPRequest, newHost: String) -> Data? {
        var modifiedHeaders = request.headers
        modifiedHeaders["Host"] = newHost

        return reconstructHTTPRequest(
            method: request.method,
            url: request.url,
            protocolVersion: request.protocolVersion,
            headers: modifiedHeaders,
            body: request.body
        )
    }

    private func modifyHeaders(request: RustHTTPRequest, newHeaders: [String: String]) -> Data? {
        var modifiedHeaders = request.headers
        for (key, value) in newHeaders {
            modifiedHeaders[key] = value
        }

        return reconstructHTTPRequest(
            method: request.method,
            url: request.url,
            protocolVersion: request.protocolVersion,
            headers: modifiedHeaders,
            body: request.body
        )
    }

    private func addCORSHeaders(request: RustHTTPRequest) -> Data? {
        var modifiedHeaders = request.headers
        modifiedHeaders["Access-Control-Allow-Origin"] = "*"
        modifiedHeaders["Access-Control-Allow-Methods"] = "GET, POST, PUT, DELETE, OPTIONS"
        modifiedHeaders["Access-Control-Allow-Headers"] = "*"

        return reconstructHTTPRequest(
            method: request.method,
            url: request.url,
            protocolVersion: request.protocolVersion,
            headers: modifiedHeaders,
            body: request.body
        )
    }

    private func reconstructHTTPRequest(
        method: String,
        url: String,
        protocolVersion: String,
        headers: [String: String],
        body: Data?
    ) -> Data? {
        var requestString = "\(method) \(url) \(protocolVersion)\r\n"

        for (key, value) in headers {
            requestString += "\(key): \(value)\r\n"
        }

        requestString += "\r\n"

        var data = Data(requestString.utf8)
        if let body = body {
            data.append(body)
        }

        return data
    }

    private func createRedirectResponse(location: String) -> Data {
        let response = """
        HTTP/1.1 302 Found\r
        Location: \(location)\r
        Content-Length: 0\r
        Connection: close\r
        \r

        """
        return Data(response.utf8)
    }

    private func createStatusCodeResponse(code: Int) -> Data {
        let statusText = HTTPURLResponse.localizedString(forStatusCode: code)
        let response = """
        HTTP/1.1 \(code) \(statusText)\r
        Content-Length: 0\r
        Connection: close\r
        \r

        """
        return Data(response.utf8)
    }

    private func createBodyResponse(content: String) -> Data {
        let body = content.data(using: .utf8) ?? Data()
        let response = """
        HTTP/1.1 200 OK\r
        Content-Type: text/plain; charset=utf-8\r
        Content-Length: \(body.count)\r
        Connection: close\r
        \r

        """
        var data = Data(response.utf8)
        data.append(body)
        return data
    }

    private func saveCapturedRequest(
        id: String,
        method: String,
        url: String,
        sourceIP: String,
        destIP: String,
        sourcePort: UInt16,
        destPort: UInt16,
        headers: [String: String],
        body: Data?
    ) {
        // Create captured request model
        let request = CapturedRequest(
            id: id,
            timestamp: Date(),
            method: method,
            url: url,
            statusCode: nil,
            duration: nil,
            requestSize: Int64(body?.count ?? 0),
            responseSize: 0,
            processName: nil, // TODO: Extract from packet metadata
            processId: nil,
            protocolVersion: "HTTP/1.1",
            isIntercepted: false
        )

        // Save to database asynchronously
        Task {
            do {
                try await storage.saveCapturedRequest(request)
            } catch {
                logger.error("Failed to save captured request: \(error.localizedDescription)")
            }
        }
    }

    // MARK: - HTTPS/TLS Handling

    private func handleHTTPSPacket(
        tcpPacket: RustTCPPacket,
        ipPacket: RustIPPacket,
        originalPacket: Data
    ) -> Data? {
        // Extract SNI (Server Name Indication) from TLS ClientHello
        guard let serverName = extractSNI(from: tcpPacket.payload) else {
            logger.warning("Failed to extract SNI from TLS packet")
            return originalPacket
        }

        logger.info("Intercepting HTTPS connection to \(serverName)")

        // TODO: Implement full TLS interception flow:
        // 1. Extract TLS ClientHello and parse SNI
        // 2. Use TLSInterceptor to generate certificate for serverName
        // 3. Establish connection to real server
        // 4. Decrypt client -> proxy traffic
        // 5. Re-encrypt proxy -> server traffic
        // 6. Parse decrypted HTTP request
        // 7. Apply rules and modifications
        // 8. Forward to server and capture response

        // For now, just pass through
        return originalPacket
    }

    private func extractSNI(from tlsData: Data) -> String? {
        // Parse TLS ClientHello to extract SNI
        // TLS Record: Type (1 byte) | Version (2 bytes) | Length (2 bytes) | Data
        guard tlsData.count > 5 else { return nil }

        let recordType = tlsData[0]
        guard recordType == 0x16 else { return nil } // Handshake

        // Skip to handshake payload
        var offset = 5
        guard tlsData.count > offset + 4 else { return nil }

        let handshakeType = tlsData[offset]
        guard handshakeType == 0x01 else { return nil } // ClientHello

        // Skip handshake header (4 bytes) + version (2 bytes) + random (32 bytes)
        offset += 4 + 2 + 32

        // Skip session ID
        guard tlsData.count > offset else { return nil }
        let sessionIDLength = Int(tlsData[offset])
        offset += 1 + sessionIDLength

        // Skip cipher suites
        guard tlsData.count > offset + 2 else { return nil }
        let cipherSuitesLength = Int(tlsData[offset]) << 8 | Int(tlsData[offset + 1])
        offset += 2 + cipherSuitesLength

        // Skip compression methods
        guard tlsData.count > offset else { return nil }
        let compressionMethodsLength = Int(tlsData[offset])
        offset += 1 + compressionMethodsLength

        // Parse extensions
        guard tlsData.count > offset + 2 else { return nil }
        let extensionsLength = Int(tlsData[offset]) << 8 | Int(tlsData[offset + 1])
        offset += 2

        let extensionsEnd = offset + extensionsLength
        while offset < extensionsEnd && offset + 4 < tlsData.count {
            let extensionType = Int(tlsData[offset]) << 8 | Int(tlsData[offset + 1])
            let extensionLength = Int(tlsData[offset + 2]) << 8 | Int(tlsData[offset + 3])
            offset += 4

            // SNI extension type is 0x0000
            if extensionType == 0x0000 {
                // SNI data: List Length (2) | Type (1) | Length (2) | Name
                guard offset + 5 < tlsData.count else { return nil }
                let nameLength = Int(tlsData[offset + 3]) << 8 | Int(tlsData[offset + 4])
                offset += 5

                guard offset + nameLength <= tlsData.count else { return nil }
                let nameData = tlsData[offset..<(offset + nameLength)]
                return String(data: nameData, encoding: .utf8)
            }

            offset += extensionLength
        }

        return nil
    }

    // MARK: - Response Handling

    private func processResponse(
        _ packet: Data,
        ipPacket: RustIPPacket,
        tcpPacket: RustTCPPacket
    ) -> Data? {
        // Generate connection key (reversed for response)
        let connectionKey = "\(ipPacket.sourceIP):\(tcpPacket.sourcePort)-\(ipPacket.destIP):\(tcpPacket.destPort)"

        // Check if we have a pending request for this connection
        guard let pendingRequest = activeConnections[connectionKey] else {
            return packet // No matching request, pass through
        }

        // Try to parse HTTP response
        guard let response = parseHTTPResponse(from: tcpPacket.payload) else {
            return packet
        }

        logger.info("Captured HTTP response: \(response.statusCode) for \(pendingRequest.url)")

        // Update the stored request with response data
        updateCapturedRequestWithResponse(
            requestId: pendingRequest.id,
            statusCode: response.statusCode,
            responseHeaders: response.headers,
            responseBody: response.body,
            duration: Date().timeIntervalSince(pendingRequest.timestamp)
        )

        // Clean up completed connection
        activeConnections.removeValue(forKey: connectionKey)

        return packet
    }

    private func parseHTTPResponse(from data: Data) -> HTTPResponse? {
        guard let responseString = String(data: data, encoding: .utf8),
              let firstLine = responseString.components(separatedBy: "\r\n").first else {
            return nil
        }

        // Parse status line: HTTP/1.1 200 OK
        let components = firstLine.components(separatedBy: " ")
        guard components.count >= 2,
              let statusCode = Int(components[1]) else {
            return nil
        }

        // Parse headers
        var headers: [String: String] = [:]
        let lines = responseString.components(separatedBy: "\r\n")
        var bodyStartIndex = 0

        for (index, line) in lines.enumerated() {
            if line.isEmpty {
                bodyStartIndex = index + 1
                break
            }
            if index > 0, let colonIndex = line.firstIndex(of: ":") {
                let key = String(line[..<colonIndex]).trimmingCharacters(in: .whitespaces)
                let value = String(line[line.index(after: colonIndex)...]).trimmingCharacters(in: .whitespaces)
                headers[key] = value
            }
        }

        // Extract body
        let headerEnd = lines[..<bodyStartIndex].joined(separator: "\r\n").count + 2
        let body = headerEnd < data.count ? data[headerEnd...] : Data()

        return HTTPResponse(
            statusCode: statusCode,
            headers: headers,
            body: body
        )
    }

    private func updateCapturedRequestWithResponse(
        requestId: String,
        statusCode: Int,
        responseHeaders: [String: String],
        responseBody: Data,
        duration: TimeInterval
    ) {
        Task {
            do {
                // Load existing requests to find the one to update
                let requests = try await storage.loadCapturedRequests(limit: 1000)

                guard var existingRequest = requests.first(where: { $0.id == requestId }) else {
                    logger.error("Could not find request \(requestId) to update with response")
                    return
                }

                // Update with response data
                let responseSize = Int64(responseBody.count)
                var updatedRequest = CapturedRequest(
                    id: existingRequest.id,
                    timestamp: existingRequest.timestamp,
                    method: existingRequest.method,
                    url: existingRequest.url,
                    statusCode: statusCode,
                    duration: duration,
                    requestSize: existingRequest.requestSize,
                    responseSize: responseSize,
                    processName: existingRequest.processName,
                    processId: existingRequest.processId,
                    protocolVersion: existingRequest.protocolVersion,
                    isIntercepted: existingRequest.isIntercepted
                )

                updatedRequest.requestHeaders = existingRequest.requestHeaders
                updatedRequest.responseHeaders = responseHeaders
                updatedRequest.requestBody = existingRequest.requestBody
                updatedRequest.responseBody = responseBody

                try await storage.saveCapturedRequest(updatedRequest)

                logger.info("Updated request \(requestId) with response data")
            } catch {
                logger.error("Failed to update captured request with response: \(error.localizedDescription)")
            }
        }
    }
}

// MARK: - Helper Structures

struct PendingRequest {
    let id: String
    let url: String
    let timestamp: Date
}

struct HTTPResponse {
    let statusCode: Int
    let headers: [String: String]
    let body: Data
}
