import Foundation
import GRDB
import os.log

public struct SavedRequest: Identifiable, Sendable {
    public let id: String
    public let name: String
    public let method: String
    /// The saved destination, read without loading the stored body.
    public let url: String
}

public struct ReplayCollection: Identifiable, Sendable {
    public let id: String
    public let name: String
    public let requests: [SavedRequest]
}

public actor StorageService {
    public static let databaseFileProtection: FileProtectionType = .completeUntilFirstUserAuthentication
    private static let logger = Logger(subsystem: "com.postgate.ios", category: "Storage")

    private var queue: DatabaseQueue?
    private var initTask: Task<DatabaseQueue, Error>?
    private let databaseURL: URL?

    public init(databaseURL: URL? = nil) {
        self.databaseURL = databaseURL
    }

    private func resolvedDatabaseURL() throws -> URL {
        guard
            let url = databaseURL
                ?? FileManager.default
                .containerURL(forSecurityApplicationGroupIdentifier: "group.com.postgate.ios")?
                .appendingPathComponent("postgate.db")
        else {
            throw StorageError.appGroupNotFound
        }
        return url
    }

    public func initialize() async throws {
        if queue != nil { return }
        if let existingTask = initTask {
            let connection = try await existingTask.value
            if queue == nil {
                queue = connection
            }
            return
        }

        let url = try resolvedDatabaseURL()
        let task = Task<DatabaseQueue, Error> {
            try await Self.openAndMigrateDatabase(at: url)
        }
        initTask = task

        do {
            let connection = try await task.value
            if queue == nil {
                queue = connection
            }
            initTask = nil
        } catch {
            initTask = nil
            throw error
        }
    }

    public func resetDatabase() async throws {
        let url = try resolvedDatabaseURL()
        if let existing = queue {
            try? existing.close()
        }
        queue = nil
        initTask = nil
        for path in [url.path, url.path + "-wal", url.path + "-shm"]
        where FileManager.default.fileExists(atPath: path) {
            try FileManager.default.removeItem(atPath: path)
        }
        try await initialize()
    }

    private static func openAndMigrateDatabase(at url: URL) async throws -> DatabaseQueue {
        var configuration = Configuration()
        configuration.busyMode = .timeout(3)
        configuration.foreignKeysEnabled = true
        configuration.prepareDatabase { db in
            if !db.configuration.readonly {
                try db.execute(sql: "PRAGMA journal_mode = WAL")
            }
            try db.execute(sql: "PRAGMA secure_delete = ON")
        }
        let connection = try DatabaseQueue(path: url.path, configuration: configuration)
        // Allow background extension / locked-screen access after first unlock after boot.
        for path in [url.path, url.path + "-wal", url.path + "-shm"]
        where FileManager.default.fileExists(atPath: path) {
            try FileManager.default.setAttributes(
                [.protectionKey: Self.databaseFileProtection],
                ofItemAtPath: path
            )
        }
        var file = url
        var attributes = URLResourceValues()
        attributes.isExcludedFromBackup = true
        try file.setResourceValues(attributes)
        try await connection.write { db in
            // Rule groups table
            try db.create(table: "rule_groups", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("name", .text).notNull()
                t.column("is_enabled", .boolean).notNull()
                t.column("order", .integer).notNull()
                t.column("created_at", .datetime).notNull()
                t.column("updated_at", .datetime).notNull()
            }

            // Rules table
            try db.create(table: "rules", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("group_id", .text).notNull()
                    .references("rule_groups", onDelete: .cascade)
                t.column("pattern", .text).notNull()
                t.column("pattern_type", .text).notNull()
                t.column("action_type", .text).notNull()
                t.column("action_value", .text)
                t.column("filters", .text)  // JSON
                t.column("is_enabled", .boolean).notNull()
                t.column("order", .integer).notNull()
            }

            // Captured requests table
            try db.create(table: "captured_requests", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("timestamp", .datetime).notNull()
                t.column("method", .text).notNull()
                t.column("url", .text).notNull()
                t.column("status_code", .integer)
                t.column("duration", .double)
                t.column("request_size", .integer).notNull()
                t.column("response_size", .integer).notNull()
                t.column("process_name", .text)
                t.column("process_id", .integer)
                t.column("protocol_version", .text).notNull()
                t.column("is_intercepted", .boolean).notNull()
                t.column("request_headers", .text)  // JSON
                t.column("response_headers", .text)  // JSON
                t.column("request_body", .blob)
                t.column("response_body", .blob)
            }

            // Replay collections table
            try db.create(table: "replay_collections", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("name", .text).notNull()
                t.column("created_at", .datetime).notNull()
            }

            // Replay items table
            try db.create(table: "replay_items", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("collection_id", .text).notNull()
                    .references("replay_collections", onDelete: .cascade)
                t.column("request_id", .text).notNull()
                t.column("order", .integer).notNull()
            }
            // Saved drafts must survive Capture cleanup. Keep the old replay_items
            // table intact for databases created by the initial prototype.
            try db.create(table: "saved_requests", ifNotExists: true) { t in
                t.column("id", .text).primaryKey()
                t.column("collection_id", .text).notNull().indexed()
                    .references("replay_collections", onDelete: .cascade)
                t.column("name", .text).notNull()
                t.column("method", .text).notNull()
                t.column("draft", .blob).notNull()
            }
            try db.create(index: "captures_by_date", on: "captured_requests", columns: ["timestamp"], ifNotExists: true)
        }
        return connection
    }

    private var database: DatabaseQueue {
        get throws {
            guard let queue else { throw StorageError.notInitialized }
            return queue
        }
    }

    public func loadRuleGroups() async throws -> [RuleGroup] {
        try await database.read { db in
            let rules = try RuleRecord.order(Column("order"), Column("id")).fetchAll(db)
            let grouped = Dictionary(grouping: rules, by: \.groupId)
            return try RuleGroupRecord.order(Column("order"), Column("id")).fetchAll(db).map { group in
                let decodedRules = grouped[group.id, default: []].compactMap { record -> Rule? in
                    do {
                        return try record.toRule()
                    } catch {
                        Self.logger.error(
                            "Skipping invalid rule \(record.id, privacy: .public): \(error.localizedDescription, privacy: .public)"
                        )
                        return nil
                    }
                }
                return group.toRuleGroup(rules: decodedRules)
            }
        }
    }

    // One transaction for the complete editor snapshot. A failed reorder or edit
    // must never leave the group list out of sync with its rules.
    public func saveRuleGroups(_ groups: [RuleGroup]) async throws {
        try await database.write { db in
            let keep = Set(groups.map(\.id))
            for id in try String.fetchAll(db, sql: "SELECT id FROM rule_groups") where !keep.contains(id) {
                try RuleGroupRecord.deleteOne(db, key: id)
            }
            for (index, var group) in groups.enumerated() {
                group.order = index
                try RuleGroupRecord(from: group).save(db)
                try RuleRecord.filter(Column("group_id") == group.id).deleteAll(db)
                for (order, var rule) in group.rules.enumerated() {
                    rule.order = order
                    try RuleRecord(from: rule, groupId: group.id).insert(db)
                }
            }
        }
    }

    public func saveCapturedRequest(_ request: CapturedRequest) async throws {
        try await saveCapturedRequests([request])
    }

    public func saveCapturedRequests(_ requests: [CapturedRequest]) async throws {
        try await database.write { db in
            for request in requests {
                try CapturedRequestRecord(from: request).save(db)
            }
        }
    }

    public func loadCapturedRequests(limit: Int = 100, offset: Int = 0) async throws -> [CapturedRequest] {
        try await database.read { db in
            try CapturedRequestRecord.fetchAll(
                db,
                sql: """
                    SELECT id, timestamp, method, url, status_code, duration, request_size, response_size,
                           process_name, process_id, protocol_version, is_intercepted
                    FROM captured_requests ORDER BY timestamp DESC, rowid DESC LIMIT ? OFFSET ?
                    """, arguments: [limit, offset]
            ).map { $0.toCapturedRequest() }
        }
    }

    public func capture(id: String) async throws -> CapturedRequest? {
        try await database.read { db in
            try CapturedRequestRecord.fetchOne(db, key: id)?.toCapturedRequest()
        }
    }

    public func collections() async throws -> [ReplayCollection] {
        try await database.read { db in
            var items: [String: [SavedRequest]] = [:]
            let rows = try Row.fetchAll(
                db,
                sql: """
                    SELECT id, collection_id, name, method,
                           CASE WHEN json_valid(CAST(draft AS TEXT))
                                THEN json_extract(CAST(draft AS TEXT), '$.url') END AS url
                    FROM saved_requests ORDER BY rowid DESC
                    """)
            for row in rows {
                items[row["collection_id"], default: []].append(
                    SavedRequest(
                        id: row["id"], name: row["name"], method: row["method"],
                        url: (row["url"] as String?) ?? ""))
            }
            return try Row.fetchAll(db, sql: "SELECT id, name FROM replay_collections ORDER BY name COLLATE NOCASE").map
            {
                ReplayCollection(id: $0["id"], name: $0["name"], requests: items[$0["id"]] ?? [])
            }
        }
    }

    public func saveDraft(_ data: Data, method: String, name: String, collection: String) async throws {
        let group = collection.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !group.isEmpty, !label.isEmpty else { throw StorageError.invalidName }
        try await database.write { db in
            let id: String
            if let existing = try String.fetchOne(
                db, sql: "SELECT id FROM replay_collections WHERE name = ? COLLATE NOCASE", arguments: [group])
            {
                id = existing
            } else {
                id = UUID().uuidString
                try db.execute(
                    sql: "INSERT INTO replay_collections (id, name, created_at) VALUES (?, ?, ?)",
                    arguments: [id, group, Date()])
            }
            try db.execute(
                sql: "INSERT INTO saved_requests (id, collection_id, name, method, draft) VALUES (?, ?, ?, ?, ?)",
                arguments: [UUID().uuidString, id, label, method, data])
        }
    }

    public func draft(id: String) async throws -> Data? {
        try await database.read { db in
            try Data.fetchOne(db, sql: "SELECT draft FROM saved_requests WHERE id = ?", arguments: [id])
        }
    }

    public func renameCollection(id: String, name: String) async throws {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        try await database.write { db in
            guard !trimmed.isEmpty,
                try Bool.fetchOne(
                    db,
                    sql: "SELECT EXISTS(SELECT 1 FROM replay_collections WHERE name = ? COLLATE NOCASE AND id <> ?)",
                    arguments: [trimmed, id]) == false
            else { throw StorageError.invalidName }
            try db.execute(sql: "UPDATE replay_collections SET name = ? WHERE id = ?", arguments: [trimmed, id])
        }
    }

    public func deleteCollection(id: String) async throws {
        try await database.write { db in
            try db.execute(sql: "DELETE FROM replay_collections WHERE id = ?", arguments: [id])
        }
    }

    public func deleteDraft(id: String) async throws {
        try await database.write { db in
            try db.execute(sql: "DELETE FROM saved_requests WHERE id = ?", arguments: [id])
        }
    }

    public func eraseWorkspace() async throws {
        try await database.write { db in
            try db.execute(sql: "DELETE FROM captured_requests")
            try db.execute(sql: "DELETE FROM rule_groups")
            try db.execute(sql: "DELETE FROM replay_collections")
        }
    }

    public func deleteCaptures(ids: [String]) async throws {
        guard !ids.isEmpty else { return }
        try await database.write { db in
            _ = try CapturedRequestRecord.deleteAll(db, keys: ids)
        }
    }

    public func clearCaptures() async throws {
        try await database.write { db in
            _ = try CapturedRequestRecord.deleteAll(db)
        }
    }
}

// MARK: - Database Records

struct RuleGroupRecord: Codable, FetchableRecord, PersistableRecord {
    static let databaseTableName = "rule_groups"

    let id: String
    let name: String
    let isEnabled: Bool
    let order: Int
    let createdAt: Date
    let updatedAt: Date

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case isEnabled = "is_enabled"
        case order
        case createdAt = "created_at"
        case updatedAt = "updated_at"
    }

    init(from group: RuleGroup) {
        self.id = group.id
        self.name = group.name
        self.isEnabled = group.isEnabled
        self.order = group.order
        self.createdAt = group.createdAt
        self.updatedAt = group.updatedAt
    }

    func toRuleGroup(rules: [Rule]) -> RuleGroup {
        RuleGroup(
            id: id,
            name: name,
            isEnabled: isEnabled,
            rules: rules,
            order: order,
            createdAt: createdAt,
            updatedAt: updatedAt
        )
    }
}

struct RuleRecord: Codable, FetchableRecord, PersistableRecord {
    static let databaseTableName = "rules"

    let id: String
    let groupId: String
    let pattern: String
    let patternType: String
    let actionType: String
    let actionValue: String?
    let filters: String?
    let isEnabled: Bool
    let order: Int

    enum CodingKeys: String, CodingKey {
        case id
        case groupId = "group_id"
        case pattern
        case patternType = "pattern_type"
        case actionType = "action_type"
        case actionValue = "action_value"
        case filters
        case isEnabled = "is_enabled"
        case order
    }

    init(from rule: Rule, groupId: String) throws {
        self.id = rule.id
        self.groupId = groupId
        self.pattern = rule.pattern
        self.patternType = rule.patternType.rawValue

        let encoder = JSONEncoder()
        // Encode action
        switch rule.action {
        case .host(let value):
            self.actionType = "host"
            self.actionValue = value
        case .redirect(let value):
            self.actionType = "redirect"
            self.actionValue = value
        case .statusCode(let value):
            self.actionType = "statusCode"
            self.actionValue = String(value)
        case .headers(let value):
            self.actionType = "headers"
            self.actionValue = String(decoding: try encoder.encode(value), as: UTF8.self)
        case .body(let value):
            self.actionType = "body"
            self.actionValue = value
        case .file(let value):
            self.actionType = "file"
            self.actionValue = value
        case .delay(let value):
            guard value.isFinite else { throw StorageError.invalidRule }
            self.actionType = "delay"
            self.actionValue = String(value)
        case .speed(let value):
            self.actionType = "speed"
            self.actionValue = String(value)
        case .cors:
            self.actionType = "cors"
            self.actionValue = nil
        case .intercept:
            self.actionType = "intercept"
            self.actionValue = nil
        }

        // Encode filters
        self.filters = String(decoding: try encoder.encode(rule.filters), as: UTF8.self)
        self.isEnabled = rule.isEnabled
        self.order = rule.order
    }

    func toRule() throws -> Rule {
        // Decode action
        let action: RuleAction
        switch actionType {
        case "host":
            action = .host(actionValue ?? "")
        case "redirect":
            action = .redirect(actionValue ?? "")
        case "statusCode":
            guard let value = Int(actionValue ?? "") else { throw StorageError.invalidRule }
            action = .statusCode(value)
        case "headers":
            guard let value = actionValue else { throw StorageError.invalidRule }
            let headers = try JSONDecoder().decode([String: String].self, from: Data(value.utf8))
            action = .headers(headers)
        case "body":
            action = .body(actionValue ?? "")
        case "file":
            action = .file(actionValue ?? "")
        case "delay":
            guard let value = TimeInterval(actionValue ?? ""), value.isFinite else {
                throw StorageError.invalidRule
            }
            action = .delay(value)
        case "speed":
            guard let value = Int(actionValue ?? "") else { throw StorageError.invalidRule }
            action = .speed(value)
        case "cors":
            action = .cors
        case "intercept":
            action = .intercept
        default:
            throw StorageError.invalidRule
        }

        // Decode filters
        let decodedFilters: [RuleFilter]
        if let filters {
            decodedFilters = try JSONDecoder().decode([RuleFilter].self, from: Data(filters.utf8))
        } else {
            decodedFilters = []
        }

        guard let kind = Rule.PatternType(rawValue: patternType) else { throw StorageError.invalidRule }
        return Rule(
            id: id,
            pattern: pattern,
            patternType: kind,
            action: action,
            filters: decodedFilters,
            isEnabled: isEnabled,
            order: order
        )
    }
}

struct CapturedRequestRecord: Codable, FetchableRecord, PersistableRecord {
    static let databaseTableName = "captured_requests"

    let id: String
    let timestamp: Date
    let method: String
    let url: String
    let statusCode: Int?
    let duration: Double?
    let requestSize: Int64
    let responseSize: Int64
    let processName: String?
    let processId: Int32?
    let protocolVersion: String
    let isIntercepted: Bool
    let requestHeaders: String?
    let responseHeaders: String?
    let requestBody: Data?
    let responseBody: Data?

    enum CodingKeys: String, CodingKey {
        case id
        case timestamp
        case method
        case url
        case statusCode = "status_code"
        case duration
        case requestSize = "request_size"
        case responseSize = "response_size"
        case processName = "process_name"
        case processId = "process_id"
        case protocolVersion = "protocol_version"
        case isIntercepted = "is_intercepted"
        case requestHeaders = "request_headers"
        case responseHeaders = "response_headers"
        case requestBody = "request_body"
        case responseBody = "response_body"
    }

    init(from request: CapturedRequest) throws {
        self.id = request.id
        self.timestamp = request.timestamp
        self.method = request.method
        self.url = request.url
        self.statusCode = request.statusCode
        self.duration = request.duration
        self.requestSize = request.requestSize
        self.responseSize = request.responseSize
        self.processName = request.processName
        self.processId = request.processId
        self.protocolVersion = request.protocolVersion
        self.isIntercepted = request.isIntercepted

        let encoder = JSONEncoder()
        self.requestHeaders = try request.requestHeaders.map {
            String(decoding: try encoder.encode($0), as: UTF8.self)
        }
        self.responseHeaders = try request.responseHeaders.map {
            String(decoding: try encoder.encode($0), as: UTF8.self)
        }
        self.requestBody = request.requestBody
        self.responseBody = request.responseBody
    }

    func toCapturedRequest() -> CapturedRequest {
        let reqHeaders: [String: String]? = requestHeaders.flatMap {
            guard let data = $0.data(using: .utf8) else { return nil }
            return try? JSONDecoder().decode([String: String].self, from: data)
        }

        let resHeaders: [String: String]? = responseHeaders.flatMap {
            guard let data = $0.data(using: .utf8) else { return nil }
            return try? JSONDecoder().decode([String: String].self, from: data)
        }

        var request = CapturedRequest(
            id: id,
            timestamp: timestamp,
            method: method,
            url: url,
            statusCode: statusCode,
            duration: duration,
            requestSize: requestSize,
            responseSize: responseSize,
            processName: processName,
            processId: processId,
            protocolVersion: protocolVersion,
            isIntercepted: isIntercepted
        )

        request.requestHeaders = reqHeaders
        request.responseHeaders = resHeaders
        request.requestBody = requestBody
        request.responseBody = responseBody

        return request
    }
}

public enum StorageError: LocalizedError {
    case appGroupNotFound
    case notInitialized
    case invalidName
    case invalidRule

    public var errorDescription: String? {
        switch self {
        case .appGroupNotFound: "The shared PostGate storage is unavailable."
        case .notInitialized: "Storage has not finished opening."
        case .invalidName: "Enter a name that isn’t already in use."
        case .invalidRule: "A saved rule could not be decoded."
        }
    }
}
