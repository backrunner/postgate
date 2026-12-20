import Foundation
import Network
import NetworkExtension
import os.log
import PostGateShared

final class ProxyServer: @unchecked Sendable {
    private static let headerDelimiter = Data("\r\n\r\n".utf8)
    private static let lineDelimiter = "\r\n"
    private static let maxActiveConnections = 256
    private static let connectionTTL: TimeInterval = 60
    private static let sensitiveHeaderNames: Set<String> = [
        "authorization", "cookie", "set-cookie", "proxy-authorization", "x-api-key",
        "x-auth-token", "api-key", "x-access-token", "x-csrf-token", "x-xsrf-token",
        "x-amz-security-token",
    ]

    private let appGroup: String
    private let packetFlow: NEPacketTunnelFlow
    private let logger: Logger
    private let lock = NSLock()
    private var isRunning = false

    // Shared storage for captured requests and rules
    private let sharedDefaults: UserDefaults?
    private var rules: [[String: Any]] = []
    private let storage: StorageService

    // TLS interception
    private let tlsInterceptor: TLSInterceptor

    // Track ongoing connections to match responses to requests
    private var activeConnections: [String: PendingRequest] = [:]
    private var connectionOrder: [String] = []

    init(appGroup: String, packetFlow: NEPacketTunnelFlow, logger: Logger, storage: StorageService) throws {
        self.appGroup = appGroup
        self.packetFlow = packetFlow
        self.logger = logger
        self.storage = storage
        self.sharedDefaults = UserDefaults(suiteName: appGroup)
        self.tlsInterceptor = TLSInterceptor(appGroup: appGroup, logger: logger)

        // Load legacy cached rules if present, then refresh from shared SQLite storage
        if let rulesData = sharedDefaults?.data(forKey: "proxyRules"),
            let loadedRules = try? JSONSerialization.jsonObject(with: rulesData) as? [[String: Any]]
        {
            self.rules = loadedRules
        }

        Task { [weak self] in
            await self?.reloadRulesFromStorage()
        }
    }

    func start() throws {
        lock.withLock {
            isRunning = true
        }
        Task { [weak self] in
            await self?.reloadRulesFromStorage()
        }
        logger.info("Proxy server started")
    }

    func stop() {
        lock.withLock {
            isRunning = false
            activeConnections.removeAll()
            connectionOrder.removeAll()
        }
        logger.info("Proxy server stopped")
    }

    func reloadRulesFromStorage() async {
        do {
            try await storage.initialize()
            let groups = try await storage.loadRuleGroups()
            let enabledRules = groups.filter(\.isEnabled).flatMap(\.rules).filter(\.isEnabled)
            let encoded = try JSONEncoder().encode(enabledRules)
            if let serialized = try JSONSerialization.jsonObject(with: encoded) as? [[String: Any]] {
                lock.withLock {
                    self.rules = serialized
                }
            }
        } catch {
            logger.error("Failed to load rules from StorageService: \(error.localizedDescription)")
        }
    }

    func processPacket(_ packet: Data) -> Data? {
        guard let ipPacket = RustCore.parseIPPacket(data: packet),
            ipPacket.`protocol` == 6,
            let tcpPacket = RustCore.parseTCPPacket(data: ipPacket.payload)
        else {
            return packet
        }

        let forwardKey = "\(ipPacket.sourceIP):\(tcpPacket.sourcePort)->\(ipPacket.destIP):\(tcpPacket.destPort)"
        let reverseKey = "\(ipPacket.destIP):\(tcpPacket.destPort)->\(ipPacket.sourceIP):\(tcpPacket.sourcePort)"

        if tcpPacket.flagRst {
            removeConnections(keys: [forwardKey, reverseKey])
            return packet
        }

        let isHTTP =
            tcpPacket.destPort == 80 || tcpPacket.sourcePort == 80
            || tcpPacket.destPort == 8080 || tcpPacket.sourcePort == 8080
        let isHTTPS = tcpPacket.destPort == 443 || tcpPacket.sourcePort == 443

        guard isHTTP || isHTTPS else {
            return packet
        }

        if tcpPacket.payload.isEmpty {
            if tcpPacket.flagFin {
                removeConnections(keys: [forwardKey, reverseKey])
            }
            return packet
        }

        defer {
            if tcpPacket.flagFin {
                removeConnections(keys: [forwardKey, reverseKey])
            }
        }

        if isHTTPS && tlsInterceptor.isAvailable {
            return handleHTTPSPacket(
                tcpPacket: tcpPacket,
                ipPacket: ipPacket,
                originalPacket: packet
            )
        }

        let isResponse =
            tcpPacket.sourcePort == 80 || tcpPacket.sourcePort == 8080 || tcpPacket.sourcePort == 443
        let isRequest =
            tcpPacket.destPort == 80 || tcpPacket.destPort == 8080 || tcpPacket.destPort == 443

        if isResponse && !isRequest {
            return processResponse(packet, ipPacket: ipPacket, tcpPacket: tcpPacket, connectionKey: reverseKey)
        }

        if let httpRequest = RustCore.parseHTTPRequest(data: tcpPacket.payload) {
            return processRequest(
                packet,
                ipPacket: ipPacket,
                tcpPacket: tcpPacket,
                httpRequest: httpRequest,
                connectionKey: forwardKey
            )
        }

        if isResponse {
            return processResponse(packet, ipPacket: ipPacket, tcpPacket: tcpPacket, connectionKey: reverseKey)
        }

        return packet
    }

    func updateRules(_ data: Data) {
        logger.info("Updating proxy rules")
        if let rulesArray = try? JSONSerialization.jsonObject(with: data) as? [[String: Any]] {
            lock.withLock {
                self.rules = rulesArray
            }
            sharedDefaults?.set(data, forKey: "proxyRules")
        }
    }

    func getStatus() -> [String: Any] {
        lock.withLock {
            [
                "isRunning": isRunning,
                "rulesCount": rules.count,
                "activeConnections": activeConnections.count,
            ]
        }
    }

    // MARK: - Request & Rule Processing

    private func processRequest(
        _ originalPacket: Data,
        ipPacket: RustIPPacket,
        tcpPacket: RustTCPPacket,
        httpRequest: RustHTTPRequest,
        connectionKey: String
    ) -> Data? {
        let fullURL = Self.resolveFullURL(
            target: httpRequest.url,
            headers: httpRequest.headers,
            destIP: ipPacket.destIP,
            destPort: tcpPacket.destPort
        )
        logger.info("Captured HTTP request: \(httpRequest.method) \(fullURL)")

        let requestId = UUID().uuidString
        let now = Date()
        let currentRules = lock.withLock { self.rules }
        let ruleMatch = RustCore.matchRule(rules: currentRules, url: fullURL, method: httpRequest.method)

        var applyCORS = false
        if let actionType = ruleMatch?.action["type"] as? String, actionType == "cors" {
            applyCORS = true
        }

        trackConnection(
            key: connectionKey,
            pending: PendingRequest(
                id: requestId,
                url: fullURL,
                timestamp: now,
                applyCORS: applyCORS
            )
        )

        saveCapturedRequest(
            id: requestId,
            timestamp: now,
            method: httpRequest.method,
            url: fullURL,
            protocolVersion: httpRequest.protocolVersion,
            headers: httpRequest.headers,
            body: httpRequest.body
        )

        if let ruleMatch {
            logger.info("Rule matched: \(ruleMatch.ruleId)")
            if let outcome = applyRuleAction(
                requestId: requestId,
                requestTimestamp: now,
                httpRequest: httpRequest,
                ipPacket: ipPacket,
                tcpPacket: tcpPacket,
                action: ruleMatch.action
            ) {
                return outcome
            }
        }

        return originalPacket
    }

    private func applyRuleAction(
        requestId: String,
        requestTimestamp: Date,
        httpRequest: RustHTTPRequest,
        ipPacket: RustIPPacket,
        tcpPacket: RustTCPPacket,
        action: [String: Any]
    ) -> Data? {
        guard let actionType = action["type"] as? String else {
            return nil
        }

        switch actionType {
        case "host":
            if let value = action["value"] as? String,
                let modifiedPayload = modifyHostHeader(request: httpRequest, newHost: value)
            {
                return wrapPacket(
                    ipVersion: ipPacket.version,
                    sourceIP: ipPacket.sourceIP,
                    destIP: ipPacket.destIP,
                    sourcePort: tcpPacket.sourcePort,
                    destPort: tcpPacket.destPort,
                    seqNumber: tcpPacket.seqNumber,
                    ackNumber: tcpPacket.ackNumber,
                    flagFin: tcpPacket.flagFin,
                    payload: modifiedPayload
                )
            }

        case "headers":
            let headers = (action["value"] as? [String: String]) ?? (action["headers"] as? [String: String])
            if let headers,
                let modifiedPayload = modifyHeaders(request: httpRequest, newHeaders: headers)
            {
                return wrapPacket(
                    ipVersion: ipPacket.version,
                    sourceIP: ipPacket.sourceIP,
                    destIP: ipPacket.destIP,
                    sourcePort: tcpPacket.sourcePort,
                    destPort: tcpPacket.destPort,
                    seqNumber: tcpPacket.seqNumber,
                    ackNumber: tcpPacket.ackNumber,
                    flagFin: tcpPacket.flagFin,
                    payload: modifiedPayload
                )
            }

        case "redirect":
            if let location = action["value"] as? String,
                !location.contains(where: \.isNewline)
            {
                let headers = [
                    "Location": location,
                    "Content-Length": "0",
                    "Connection": "close",
                ]
                return buildSyntheticResponsePacket(
                    requestId: requestId,
                    requestTimestamp: requestTimestamp,
                    ipPacket: ipPacket,
                    tcpPacket: tcpPacket,
                    statusCode: 302,
                    headers: headers,
                    body: Data()
                )
            }

        case "statusCode":
            let code = (action["value"] as? Int) ?? (action["code"] as? Int)
            if let code, (100...599).contains(code) {
                let headers = [
                    "Content-Length": "0",
                    "Connection": "close",
                ]
                return buildSyntheticResponsePacket(
                    requestId: requestId,
                    requestTimestamp: requestTimestamp,
                    ipPacket: ipPacket,
                    tcpPacket: tcpPacket,
                    statusCode: code,
                    headers: headers,
                    body: Data()
                )
            }

        case "body":
            let content = (action["value"] as? String) ?? (action["content"] as? String)
            if let content {
                let body = Data(content.utf8)
                let headers = [
                    "Content-Type": "text/plain; charset=utf-8",
                    "Content-Length": "\(body.count)",
                    "Connection": "close",
                ]
                return buildSyntheticResponsePacket(
                    requestId: requestId,
                    requestTimestamp: requestTimestamp,
                    ipPacket: ipPacket,
                    tcpPacket: tcpPacket,
                    statusCode: 200,
                    headers: headers,
                    body: httpRequest.method.uppercased() == "HEAD" ? Data() : body
                )
            }

        case "cors":
            // Applied on the HTTP response in processResponse via PendingRequest.applyCORS
            return nil

        case "intercept":
            logger.info("Request intercepted for manual modification")
            return nil

        default:
            break
        }

        return nil
    }

    private func buildSyntheticResponsePacket(
        requestId: String,
        requestTimestamp: Date,
        ipPacket: RustIPPacket,
        tcpPacket: RustTCPPacket,
        statusCode: Int,
        headers: [String: String],
        body: Data
    ) -> Data? {
        let forwardKey = "\(ipPacket.sourceIP):\(tcpPacket.sourcePort)->\(ipPacket.destIP):\(tcpPacket.destPort)"
        removeConnections(keys: [forwardKey])

        let responseBytes = Self.serializeHTTPResponse(
            protocolVersion: "HTTP/1.1",
            statusCode: statusCode,
            reasonPhrase: HTTPURLResponse.localizedString(forStatusCode: statusCode).capitalized,
            headers: headers,
            body: body
        )

        updateCapturedRequestWithResponse(
            requestId: requestId,
            statusCode: statusCode,
            responseHeaders: headers,
            responseBody: body,
            duration: Date().timeIntervalSince(requestTimestamp)
        )

        let nextAck = tcpPacket.seqNumber &+ UInt32(tcpPacket.payload.count)
        return wrapPacket(
            ipVersion: ipPacket.version,
            sourceIP: ipPacket.destIP,
            destIP: ipPacket.sourceIP,
            sourcePort: tcpPacket.destPort,
            destPort: tcpPacket.sourcePort,
            seqNumber: tcpPacket.ackNumber,
            ackNumber: nextAck,
            flagFin: true,
            payload: responseBytes
        )
    }

    private func wrapPacket(
        ipVersion: UInt8,
        sourceIP: String,
        destIP: String,
        sourcePort: UInt16,
        destPort: UInt16,
        seqNumber: UInt32,
        ackNumber: UInt32,
        flagFin: Bool,
        payload: Data
    ) -> Data? {
        guard
            let tcpSegment = RustCore.buildTCPPacket(
                sourceIP: sourceIP,
                destIP: destIP,
                sourcePort: sourcePort,
                destPort: destPort,
                seqNumber: seqNumber,
                ackNumber: ackNumber,
                flagSyn: false,
                flagAck: true,
                flagFin: flagFin,
                flagRst: false,
                flagPsh: true,
                windowSize: 65535,
                payload: payload
            )
        else {
            return nil
        }

        return RustCore.buildIPPacket(
            version: ipVersion,
            protocol: 6,
            sourceIP: sourceIP,
            destIP: destIP,
            payload: tcpSegment
        )
    }

    private static func setHeaderCaseInsensitive(
        in headers: inout [String: String],
        name: String,
        value: String
    ) {
        let lower = name.lowercased()
        for existing in Array(headers.keys) where existing.lowercased() == lower {
            headers.removeValue(forKey: existing)
        }
        headers[name] = value
    }

    private func modifyHostHeader(request: RustHTTPRequest, newHost: String) -> Data? {
        guard !newHost.contains(where: \.isNewline) else { return nil }
        var modifiedHeaders = request.headers
        Self.setHeaderCaseInsensitive(in: &modifiedHeaders, name: "Host", value: newHost)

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
        for (key, value) in newHeaders
        where !key.contains(where: \.isNewline) && !value.contains(where: \.isNewline) {
            Self.setHeaderCaseInsensitive(in: &modifiedHeaders, name: key, value: value)
        }

        return reconstructHTTPRequest(
            method: request.method,
            url: request.url,
            protocolVersion: request.protocolVersion,
            headers: modifiedHeaders,
            body: request.body
        )
    }

    private static func applyCORSHeaders(to headers: inout [String: String]) {
        setHeaderCaseInsensitive(in: &headers, name: "Access-Control-Allow-Origin", value: "*")
        setHeaderCaseInsensitive(
            in: &headers,
            name: "Access-Control-Allow-Methods",
            value: "GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS"
        )
        setHeaderCaseInsensitive(in: &headers, name: "Access-Control-Allow-Headers", value: "*")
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
        if let body {
            data.append(body)
        }
        return data
    }

    private static func serializeHTTPResponse(
        protocolVersion: String,
        statusCode: Int,
        reasonPhrase: String,
        headers: [String: String],
        body: Data
    ) -> Data {
        var out = "\(protocolVersion) \(statusCode) \(reasonPhrase)\r\n"
        for (key, value) in headers {
            out += "\(key): \(value)\r\n"
        }
        out += "\r\n"
        var data = Data(out.utf8)
        data.append(body)
        return data
    }

    static func resolveFullURL(
        target: String,
        headers: [String: String],
        destIP: String,
        destPort: UInt16
    ) -> String {
        let lower = target.lowercased()
        if lower.hasPrefix("http://") || lower.hasPrefix("https://") {
            return target
        }

        let scheme = destPort == 443 ? "https" : "http"
        let hostHeader = headers.first { $0.key.lowercased() == "host" }?
            .value
            .trimmingCharacters(in: .whitespacesAndNewlines)

        let authority: String
        if let hostHeader, !hostHeader.isEmpty {
            authority = hostHeader
        } else {
            let formattedIP = destIP.contains(":") && !destIP.hasPrefix("[") ? "[\(destIP)]" : destIP
            let isDefaultPort = (scheme == "http" && destPort == 80) || (scheme == "https" && destPort == 443)
            authority = isDefaultPort ? formattedIP : "\(formattedIP):\(destPort)"
        }

        if target == "*" {
            return "\(scheme)://\(authority)/"
        }
        let path = target.hasPrefix("/") ? target : "/\(target)"
        return "\(scheme)://\(authority)\(path)"
    }

    private static func redactedHeaders(_ headers: [String: String]) -> [String: String] {
        var result = headers
        for key in headers.keys {
            let normalized = key.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if sensitiveHeaderNames.contains(normalized) {
                result[key] = "[redacted]"
            }
        }
        return result
    }

    // MARK: - Connection Tracking

    private func trackConnection(key: String, pending: PendingRequest) {
        let now = pending.timestamp
        lock.withLock {
            // Evict expired connections first
            let expiredKeys = activeConnections.compactMap { entryKey, req in
                now.timeIntervalSince(req.timestamp) > Self.connectionTTL ? entryKey : nil
            }
            if !expiredKeys.isEmpty {
                let expiredSet = Set(expiredKeys)
                for k in expiredKeys {
                    activeConnections.removeValue(forKey: k)
                }
                connectionOrder.removeAll { expiredSet.contains($0) }
            }

            if activeConnections[key] != nil {
                connectionOrder.removeAll { $0 == key }
            } else {
                while activeConnections.count >= Self.maxActiveConnections, !connectionOrder.isEmpty {
                    let oldest = connectionOrder.removeFirst()
                    activeConnections.removeValue(forKey: oldest)
                }
            }

            activeConnections[key] = pending
            connectionOrder.append(key)
        }
    }

    private func popConnection(key: String) -> PendingRequest? {
        lock.withLock {
            guard let pending = activeConnections.removeValue(forKey: key) else {
                return nil
            }
            connectionOrder.removeAll { $0 == key }
            return pending
        }
    }

    private func removeConnections(keys: [String]) {
        let keySet = Set(keys)
        lock.withLock {
            for key in keySet {
                activeConnections.removeValue(forKey: key)
            }
            connectionOrder.removeAll { keySet.contains($0) }
        }
    }

    // MARK: - Persistence

    private func saveCapturedRequest(
        id: String,
        timestamp: Date,
        method: String,
        url: String,
        protocolVersion: String,
        headers: [String: String],
        body: Data?
    ) {
        let normalizedVersion =
            protocolVersion.uppercased().hasPrefix("HTTP/") ? protocolVersion : "HTTP/1.1"
        var request = CapturedRequest(
            id: id,
            timestamp: timestamp,
            method: method,
            url: url,
            statusCode: nil,
            duration: nil,
            requestSize: Int64(body?.count ?? 0),
            responseSize: 0,
            processName: nil,
            processId: nil,
            protocolVersion: normalizedVersion,
            isIntercepted: false
        )
        request.requestHeaders = Self.redactedHeaders(headers)
        request.requestBody = body

        let storage = self.storage
        let logger = self.logger
        Task {
            do {
                try await storage.initialize()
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
        guard let serverName = extractSNI(from: tcpPacket.payload) else {
            logger.warning("Failed to extract SNI from TLS packet")
            return originalPacket
        }

        logger.info("Intercepting HTTPS connection to \(serverName)")
        return originalPacket
    }

    private func extractSNI(from tlsData: Data) -> String? {
        let bytes = [UInt8](tlsData)
        guard bytes.count > 9, bytes[0] == 0x16 else { return nil }

        var offset = 5
        guard bytes[offset] == 0x01 else { return nil }

        // Skip handshake header (4) + version (2) + random (32)
        offset += 4 + 2 + 32
        guard offset < bytes.count else { return nil }

        let sessionIDLength = Int(bytes[offset])
        offset += 1 + sessionIDLength
        guard offset + 2 <= bytes.count else { return nil }

        let cipherSuitesLength = (Int(bytes[offset]) << 8) | Int(bytes[offset + 1])
        offset += 2 + cipherSuitesLength
        guard offset < bytes.count else { return nil }

        let compressionMethodsLength = Int(bytes[offset])
        offset += 1 + compressionMethodsLength
        guard offset + 2 <= bytes.count else { return nil }

        let extensionsLength = (Int(bytes[offset]) << 8) | Int(bytes[offset + 1])
        offset += 2

        let extensionsEnd = min(offset + extensionsLength, bytes.count)
        while offset + 4 <= extensionsEnd {
            let extensionType = (Int(bytes[offset]) << 8) | Int(bytes[offset + 1])
            let extensionLength = (Int(bytes[offset + 2]) << 8) | Int(bytes[offset + 3])
            offset += 4
            guard offset + extensionLength <= extensionsEnd else { return nil }

            if extensionType == 0x0000 {
                guard extensionLength >= 5 else { return nil }
                let nameType = bytes[offset + 2]
                let nameLength = (Int(bytes[offset + 3]) << 8) | Int(bytes[offset + 4])
                guard nameType == 0x00, 5 + nameLength <= extensionLength else { return nil }
                let nameBytes = bytes[(offset + 5)..<(offset + 5 + nameLength)]
                return String(bytes: nameBytes, encoding: .utf8)
            }

            offset += extensionLength
        }

        return nil
    }

    // MARK: - Response Handling

    private func processResponse(
        _ packet: Data,
        ipPacket: RustIPPacket,
        tcpPacket: RustTCPPacket,
        connectionKey: String
    ) -> Data? {
        guard let response = Self.parseHTTPResponse(from: tcpPacket.payload) else {
            return packet
        }

        guard let pendingRequest = popConnection(key: connectionKey) else {
            return packet
        }

        logger.info("Captured HTTP response: \(response.statusCode) for \(pendingRequest.url)")

        var responseHeaders = response.headers
        var outputPacket: Data? = packet

        if pendingRequest.applyCORS {
            Self.applyCORSHeaders(to: &responseHeaders)
            let modifiedResponseBytes = Self.serializeHTTPResponse(
                protocolVersion: response.protocolVersion,
                statusCode: response.statusCode,
                reasonPhrase: response.reasonPhrase,
                headers: responseHeaders,
                body: response.body
            )
            if let wrapped = wrapPacket(
                ipVersion: ipPacket.version,
                sourceIP: ipPacket.sourceIP,
                destIP: ipPacket.destIP,
                sourcePort: tcpPacket.sourcePort,
                destPort: tcpPacket.destPort,
                seqNumber: tcpPacket.seqNumber,
                ackNumber: tcpPacket.ackNumber,
                flagFin: tcpPacket.flagFin,
                payload: modifiedResponseBytes
            ) {
                outputPacket = wrapped
            }
        }

        updateCapturedRequestWithResponse(
            requestId: pendingRequest.id,
            statusCode: response.statusCode,
            responseHeaders: responseHeaders,
            responseBody: response.body,
            duration: Date().timeIntervalSince(pendingRequest.timestamp)
        )

        return outputPacket
    }

    static func parseHTTPResponse(from data: Data) -> HTTPResponse? {
        guard let separatorRange = data.range(of: headerDelimiter) else {
            return nil
        }

        let headerData = data[..<separatorRange.lowerBound]
        guard let headerString = String(data: headerData, encoding: .utf8)
            ?? String(data: headerData, encoding: .isoLatin1)
        else {
            return nil
        }

        let lines = headerString.components(separatedBy: lineDelimiter)
        guard let statusLine = lines.first else {
            return nil
        }

        let statusParts = statusLine.split(separator: " ", maxSplits: 2, omittingEmptySubsequences: true)
        guard statusParts.count >= 2,
            statusParts[0].uppercased().hasPrefix("HTTP/"),
            let statusCode = Int(statusParts[1]),
            (100...599).contains(statusCode)
        else {
            return nil
        }

        let protocolVersion = String(statusParts[0])
        let reasonPhrase =
            statusParts.count >= 3
            ? String(statusParts[2])
            : HTTPURLResponse.localizedString(forStatusCode: statusCode).capitalized

        var headers: [String: String] = [:]
        for line in lines.dropFirst() where !line.isEmpty {
            if let colonIndex = line.firstIndex(of: ":") {
                let key = String(line[..<colonIndex]).trimmingCharacters(in: .whitespaces)
                let value = String(line[line.index(after: colonIndex)...]).trimmingCharacters(in: .whitespaces)
                if !key.isEmpty {
                    setHeaderCaseInsensitive(in: &headers, name: key, value: value)
                }
            }
        }

        let body = Data(data[separatorRange.upperBound...])
        return HTTPResponse(
            protocolVersion: protocolVersion,
            statusCode: statusCode,
            reasonPhrase: reasonPhrase,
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
        let redactedResponseHeaders = Self.redactedHeaders(responseHeaders)
        let storage = self.storage
        let logger = self.logger
        Task {
            do {
                try await storage.initialize()
                // Use storage.capture(id:) so lazy-loaded requestHeaders and requestBody are preserved!
                guard let existingRequest = try await storage.capture(id: requestId) else {
                    logger.error("Could not find request \(requestId) to update with response")
                    return
                }

                var updatedRequest = CapturedRequest(
                    id: existingRequest.id,
                    timestamp: existingRequest.timestamp,
                    method: existingRequest.method,
                    url: existingRequest.url,
                    statusCode: statusCode,
                    duration: duration.isFinite && duration >= 0 ? duration : 0,
                    requestSize: existingRequest.requestSize,
                    responseSize: Int64(responseBody.count),
                    processName: existingRequest.processName,
                    processId: existingRequest.processId,
                    protocolVersion: existingRequest.protocolVersion,
                    isIntercepted: existingRequest.isIntercepted
                )

                updatedRequest.requestHeaders = existingRequest.requestHeaders
                updatedRequest.requestBody = existingRequest.requestBody
                updatedRequest.responseHeaders = redactedResponseHeaders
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

struct PendingRequest: Sendable {
    let id: String
    let url: String
    let timestamp: Date
    let applyCORS: Bool
}

struct HTTPResponse: Sendable {
    let protocolVersion: String
    let statusCode: Int
    let reasonPhrase: String
    let headers: [String: String]
    let body: Data
}
