import Foundation

// MARK: - Captured Request
public struct CapturedRequest: Identifiable, Codable, Equatable, Sendable {
    public let id: String
    public let timestamp: Date
    public let method: String
    public let url: String
    public let statusCode: Int?
    public let duration: TimeInterval?
    public let requestSize: Int64
    public let responseSize: Int64
    public let processName: String?
    public let processId: Int32?
    public let protocolVersion: String  // "HTTP/1.1", "HTTP/2", "WebSocket", etc.
    public let isIntercepted: Bool

    // Headers and body are loaded lazily
    public var requestHeaders: [String: String]?
    public var responseHeaders: [String: String]?
    public var requestBody: Data?
    public var responseBody: Data?

    public init(
        id: String = UUID().uuidString,
        timestamp: Date = Date(),
        method: String,
        url: String,
        statusCode: Int? = nil,
        duration: TimeInterval? = nil,
        requestSize: Int64 = 0,
        responseSize: Int64 = 0,
        processName: String? = nil,
        processId: Int32? = nil,
        protocolVersion: String = "HTTP/1.1",
        isIntercepted: Bool = false
    ) {
        self.id = id
        self.timestamp = timestamp
        self.method = method
        self.url = url
        self.statusCode = statusCode
        self.duration = duration
        self.requestSize = requestSize
        self.responseSize = responseSize
        self.processName = processName
        self.processId = processId
        self.protocolVersion = protocolVersion
        self.isIntercepted = isIntercepted
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        timestamp = try container.decode(Date.self, forKey: .timestamp)
        method = try container.decode(String.self, forKey: .method)
        url = try container.decode(String.self, forKey: .url)
        statusCode = try container.decodeIfPresent(Int.self, forKey: .statusCode)
        duration = try container.decodeIfPresent(TimeInterval.self, forKey: .duration)
        requestSize = try container.decode(Int64.self, forKey: .requestSize)
        responseSize = try container.decode(Int64.self, forKey: .responseSize)
        processName = try container.decodeIfPresent(String.self, forKey: .processName)
        processId = try container.decodeIfPresent(Int32.self, forKey: .processId)
        protocolVersion = try container.decode(String.self, forKey: .protocolVersion)
        isIntercepted = try container.decode(Bool.self, forKey: .isIntercepted)
        requestHeaders = try container.decodeIfPresent([String: String].self, forKey: .requestHeaders)
        responseHeaders = try container.decodeIfPresent([String: String].self, forKey: .responseHeaders)
        requestBody = try container.decodeIfPresent(Data.self, forKey: .requestBody)
        responseBody = try container.decodeIfPresent(Data.self, forKey: .responseBody)
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(id, forKey: .id)
        try container.encode(timestamp, forKey: .timestamp)
        try container.encode(method, forKey: .method)
        try container.encode(url, forKey: .url)
        try container.encodeIfPresent(statusCode, forKey: .statusCode)
        try container.encodeIfPresent(duration, forKey: .duration)
        try container.encode(requestSize, forKey: .requestSize)
        try container.encode(responseSize, forKey: .responseSize)
        try container.encodeIfPresent(processName, forKey: .processName)
        try container.encodeIfPresent(processId, forKey: .processId)
        try container.encode(protocolVersion, forKey: .protocolVersion)
        try container.encode(isIntercepted, forKey: .isIntercepted)
        try container.encodeIfPresent(requestHeaders, forKey: .requestHeaders)
        try container.encodeIfPresent(responseHeaders, forKey: .responseHeaders)
        try container.encodeIfPresent(requestBody, forKey: .requestBody)
        try container.encodeIfPresent(responseBody, forKey: .responseBody)
    }

    private enum CodingKeys: String, CodingKey {
        case id, timestamp, method, url, statusCode, duration
        case requestSize, responseSize, processName, processId
        case protocolVersion, isIntercepted
        case requestHeaders, responseHeaders, requestBody, responseBody
    }
}

// MARK: - Rule Group
public struct RuleGroup: Identifiable, Codable, Sendable {
    public let id: String
    public var name: String
    public var isEnabled: Bool
    public var rules: [Rule]
    public var order: Int
    public let createdAt: Date
    public var updatedAt: Date

    public init(
        id: String = UUID().uuidString,
        name: String,
        isEnabled: Bool = true,
        rules: [Rule] = [],
        order: Int = 0,
        createdAt: Date = Date(),
        updatedAt: Date = Date()
    ) {
        self.id = id
        self.name = name
        self.isEnabled = isEnabled
        self.rules = rules
        self.order = order
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }
}

// MARK: - Rule
public struct Rule: Identifiable, Codable, Sendable {
    public let id: String
    public var pattern: String
    public var patternType: PatternType
    public var action: RuleAction
    public var filters: [RuleFilter]
    public var isEnabled: Bool
    public var order: Int

    public init(
        id: String = UUID().uuidString,
        pattern: String,
        patternType: PatternType = .wildcard,
        action: RuleAction,
        filters: [RuleFilter] = [],
        isEnabled: Bool = true,
        order: Int = 0
    ) {
        self.id = id
        self.pattern = pattern
        self.patternType = patternType
        self.action = action
        self.filters = filters
        self.isEnabled = isEnabled
        self.order = order
    }

    public enum PatternType: String, Codable, CaseIterable, Sendable {
        case exact
        case wildcard
        case regex
        case pathPrefix
        case domain
        case url
    }
}

// MARK: - Rule Action
public enum RuleAction: Codable, Equatable, Sendable {
    case host(String)
    case redirect(String)
    case statusCode(Int)
    case headers([String: String])
    case body(String)
    case file(String)
    case delay(TimeInterval)
    case speed(Int)  // KB/s
    case cors
    case intercept

    enum CodingKeys: String, CodingKey {
        case type, value
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let type = try container.decode(String.self, forKey: .type)

        switch type {
        case "host":
            let value = try container.decode(String.self, forKey: .value)
            self = .host(value)
        case "redirect":
            let value = try container.decode(String.self, forKey: .value)
            self = .redirect(value)
        case "statusCode":
            let value = try container.decode(Int.self, forKey: .value)
            self = .statusCode(value)
        case "headers":
            let value = try container.decode([String: String].self, forKey: .value)
            self = .headers(value)
        case "body":
            let value = try container.decode(String.self, forKey: .value)
            self = .body(value)
        case "file":
            let value = try container.decode(String.self, forKey: .value)
            self = .file(value)
        case "delay":
            let value = try container.decode(TimeInterval.self, forKey: .value)
            self = .delay(value)
        case "speed":
            let value = try container.decode(Int.self, forKey: .value)
            self = .speed(value)
        case "cors":
            self = .cors
        case "intercept":
            self = .intercept
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type,
                in: container,
                debugDescription: "Unknown action type: \(type)"
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)

        switch self {
        case .host(let value):
            try container.encode("host", forKey: .type)
            try container.encode(value, forKey: .value)
        case .redirect(let value):
            try container.encode("redirect", forKey: .type)
            try container.encode(value, forKey: .value)
        case .statusCode(let value):
            try container.encode("statusCode", forKey: .type)
            try container.encode(value, forKey: .value)
        case .headers(let value):
            try container.encode("headers", forKey: .type)
            try container.encode(value, forKey: .value)
        case .body(let value):
            try container.encode("body", forKey: .type)
            try container.encode(value, forKey: .value)
        case .file(let value):
            try container.encode("file", forKey: .type)
            try container.encode(value, forKey: .value)
        case .delay(let value):
            try container.encode("delay", forKey: .type)
            try container.encode(value, forKey: .value)
        case .speed(let value):
            try container.encode("speed", forKey: .type)
            try container.encode(value, forKey: .value)
        case .cors:
            try container.encode("cors", forKey: .type)
        case .intercept:
            try container.encode("intercept", forKey: .type)
        }
    }
}

// MARK: - Rule Filter
public struct RuleFilter: Codable, Equatable, Sendable {
    public let type: FilterType
    public let value: String

    public enum FilterType: String, Codable, CaseIterable, Sendable {
        case method  // m:GET
        case `protocol`  // p:https
        case port  // port:443
        case contentType  // ct:json
    }

    public init(type: FilterType, value: String) {
        self.type = type
        self.value = value
    }
}

// MARK: - Intercept Request
public struct InterceptRequest: Identifiable {
    public let id: String
    public let capturedRequest: CapturedRequest
    public var modifiedMethod: String
    public var modifiedURL: String
    public var modifiedHeaders: [String: String]
    public var modifiedBody: Data?
    public var shouldContinue: Bool = false
    public var shouldDrop: Bool = false

    public init(capturedRequest: CapturedRequest) {
        self.id = capturedRequest.id
        self.capturedRequest = capturedRequest
        self.modifiedMethod = capturedRequest.method
        self.modifiedURL = capturedRequest.url
        self.modifiedHeaders = capturedRequest.requestHeaders ?? [:]
        self.modifiedBody = capturedRequest.requestBody
    }
}

// MARK: - CA Certificate
public struct CACertificate: Codable, Sendable {
    public let id: String
    public let certificatePEM: String
    public let privateKeyPEM: String
    public let createdAt: Date
    public let expiresAt: Date
    public var isInstalled: Bool
    public var isSynced: Bool

    public init(
        id: String = UUID().uuidString,
        certificatePEM: String,
        privateKeyPEM: String,
        createdAt: Date = Date(),
        expiresAt: Date,
        isInstalled: Bool = false,
        isSynced: Bool = false
    ) {
        self.id = id
        self.certificatePEM = certificatePEM
        self.privateKeyPEM = privateKeyPEM
        self.createdAt = createdAt
        self.expiresAt = expiresAt
        self.isInstalled = isInstalled
        self.isSynced = isSynced
    }
}
