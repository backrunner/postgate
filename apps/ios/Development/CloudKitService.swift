import CloudKit
import Foundation
import PostGateShared

@MainActor
class CloudKitService {
    private let container: CKContainer
    private let privateDatabase: CKDatabase

    init() {
        self.container = CKContainer(identifier: "iCloud.com.postgate.ios")
        self.privateDatabase = container.privateCloudDatabase
    }

    // MARK: - Rule Groups Sync

    func saveRuleGroup(_ group: RuleGroup) async throws {
        let record = CKRecord(recordType: "RuleGroup", recordID: CKRecord.ID(recordName: group.id))
        record["name"] = group.name
        record["isEnabled"] = group.isEnabled
        record["order"] = group.order
        record["createdAt"] = group.createdAt
        record["updatedAt"] = group.updatedAt

        // Encode rules as JSON
        let encoder = JSONEncoder()
        let rulesData = try encoder.encode(group.rules)
        record["rulesJSON"] = String(data: rulesData, encoding: .utf8)

        _ = try await privateDatabase.save(record)
    }

    func fetchRuleGroups() async throws -> [RuleGroup] {
        let query = CKQuery(recordType: "RuleGroup", predicate: NSPredicate(value: true))
        query.sortDescriptors = [NSSortDescriptor(key: "order", ascending: true)]

        let results = try await privateDatabase.records(matching: query)

        var groups: [RuleGroup] = []
        for (_, result) in results.matchResults {
            guard let record = try? result.get(),
                let name = record["name"] as? String,
                let isEnabled = record["isEnabled"] as? Bool,
                let order = record["order"] as? Int,
                let createdAt = record["createdAt"] as? Date,
                let updatedAt = record["updatedAt"] as? Date
            else {
                continue
            }

            var rules: [Rule] = []
            if let rulesJSON = record["rulesJSON"] as? String,
                let rulesData = rulesJSON.data(using: .utf8)
            {
                let decoder = JSONDecoder()
                rules = (try? decoder.decode([Rule].self, from: rulesData)) ?? []
            }

            groups.append(
                RuleGroup(
                    id: record.recordID.recordName,
                    name: name,
                    isEnabled: isEnabled,
                    rules: rules,
                    order: order,
                    createdAt: createdAt,
                    updatedAt: updatedAt
                ))
        }

        return groups
    }

    func deleteRuleGroup(_ id: String) async throws {
        let recordID = CKRecord.ID(recordName: id)
        try await privateDatabase.deleteRecord(withID: recordID)
    }

    // MARK: - Sync Status

    func checkSyncStatus() async throws -> Bool {
        let status = try await container.accountStatus()
        return status == .available
    }
}
