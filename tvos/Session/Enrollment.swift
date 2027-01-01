import Foundation

enum TVFailure: Error {
    case enrollment, storage
}

/// The grant is a bearer credential. Only its Keychain record survives launch.
/// Neither the record nor the enrollment data belongs in the app bundle.
struct TVGrant: Codable, Equatable {
    let server: String
    let credential: String
    var route: [String: String]?
    var privateLibraries: [String] = []
    /// The libraries chosen on a device that shows only those. Nil until somebody was asked.
    var allowedLibraries: [String]?

    static func enroll(file: Data) throws -> TVGrant {
        guard var fields = try JSONSerialization.jsonObject(with: file) as? [String: Any] else {
            throw TVFailure.enrollment
        }
        if let ids = fields["OKP_TV_PRIVATE_LIBRARIES"] as? [String] {
            fields["OKP_TV_PRIVATE_LIBRARIES"] = String(decoding: try JSONEncoder().encode(ids), as: UTF8.self)
        }
        guard let strings = fields as? [String: String] else { throw TVFailure.enrollment }
        return try enroll(strings)
    }

    static func enroll(_ fields: [String: String]) throws -> TVGrant {
        guard let value = fields["OKP_TV_SERVER_URL"],
              let url = URLComponents(string: value), url.scheme == "https",
              url.host?.isEmpty == false, url.user == nil, url.password == nil,
              url.query == nil, url.fragment == nil, !value.contains("\\"),
              let token = fields["OKP_TV_ACCESS_TOKEN"], !token.isEmpty,
              token.utf8.count < 8192, token.utf8.allSatisfy({
                  (48...57).contains($0) || (65...90).contains($0) ||
                      (97...122).contains($0) || [45, 46, 95].contains($0)
              }) else { throw TVFailure.enrollment }
        var server = value
        while server.hasSuffix("/") { server.removeLast() }
        func valid(_ text: String) -> Bool {
            let compact = text.replacingOccurrences(of: "-", with: "")
            return compact.utf8.count == 32 && compact.allSatisfy { $0.isHexDigit }
                && compact.contains { $0 != "0" } && (text == compact || UUID(uuidString: text) != nil)
        }
        func identifier(_ key: String) throws -> String {
            guard let text = fields[key], valid(text) else { throw TVFailure.enrollment }
            return text
        }
        let policy = fields["OKP_TV_PRIVATE_LIBRARIES"] ?? "[]"
        let privateIDs = try JSONDecoder().decode([String].self, from: Data(policy.utf8))
        guard privateIDs.count <= 256, privateIDs.allSatisfy(valid) else { throw TVFailure.enrollment }
        // The portable core checks the exact origin and public server ID before
        // installing authorization, then verifies the authenticated user ID.
        let serverID = try identifier("OKP_TV_SERVER_ID")
        let record: [String: Any] = [
            "version": 1, "server": server, "server_id": serverID,
            "user_id": try identifier("OKP_TV_USER_ID"),
            "device_id": try identifier("OKP_TV_DEVICE_ID"), "token": token,
        ]
        let encoded = try JSONSerialization.data(withJSONObject: record).base64EncodedString()
        let route = fields["OKP_TV_ROUTE_IP"].map { ["server": server, "ip": $0, "id": serverID] }
        return TVGrant(server: server, credential: encoded, route: route, privateLibraries: privateIDs)
    }
}

enum TVGrantSource: String, Codable {
    case none, environment, enrollment, keychain, quickConnect
}

protocol TVStore {
    var source: TVGrantSource { get }
    func load() throws -> TVGrant?
    func save(_ grant: TVGrant?) throws
    /// The name that the server has for the one who is signed in now.
    func signedIn(as name: String)
    /// The file with the places of the one who is signed in now.
    func keepsPlaces(in document: String)
}
