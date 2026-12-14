import Foundation

enum ProfileService {
    static func export(certificateDER: Data) throws -> URL {
        let payload: [String: Any] = [
            "PayloadCertificateFileName": "PostGate_CA.cer",
            "PayloadContent": certificateDER,
            "PayloadDisplayName": "PostGate Root CA",
            "PayloadIdentifier": "com.postgate.ios.ca-cert",
            "PayloadType": "com.apple.security.root",
            "PayloadUUID": UUID().uuidString,
            "PayloadVersion": 1,
        ]
        let profile: [String: Any] = [
            "PayloadContent": [payload],
            "PayloadDescription":
                "Trusting this root allows certificates signed with its private key to be accepted. Remove it when testing is complete.",
            "PayloadDisplayName": "PostGate CA Certificate",
            "PayloadIdentifier": "com.postgate.ios.profile",
            "PayloadRemovalDisallowed": false,
            "PayloadType": "Configuration",
            "PayloadUUID": UUID().uuidString,
            "PayloadVersion": 1,
        ]
        let data = try PropertyListSerialization.data(fromPropertyList: profile, format: .xml, options: 0)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("PostGate_CA.mobileconfig")
        try data.write(to: url, options: [.atomic, .completeFileProtection])
        return url
    }
}
