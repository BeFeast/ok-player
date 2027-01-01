import Foundation
import Security

/// Only this serial queue touches the opaque handle. Its work items retain
/// the owner, so releasing the handle cannot race an in-flight request.
final class TVConnection: @unchecked Sendable {
    private let worker = DispatchQueue(label: "OKPlayer.TV.Jellyfin", qos: .userInitiated)
    private let handle = okp_jellyfin_new()
    /// On a device that keeps places. The core writes one here, while the worker may still wait for
    /// a server. Every request passes here first then, which keeps their order.
    private let places: DispatchQueue?
    private let lists = DispatchQueue(label: "OKPlayer.Library", qos: .userInitiated, attributes: .concurrent)

    private let lock = NSLock()
    /// The last sign-out, as the core has numbered it. A sign-in says after which one it was asked for.
    private var lastSignOut: UInt64 = 0

    init(keepsPlaces: Bool = false) {
        places = keepsPlaces ? DispatchQueue(label: "OKPlayer.Places", qos: .userInitiated) : nil
    }

    deinit { if let handle { okp_jellyfin_free(handle) } }

    /// Phones browse with this client on the server's threads.
    func share(with server: OpaquePointer) {
        if let handle { okp_remote_set_jellyfin(server, handle) }
    }

    /// Only for a device that keeps no places: the core does this itself for one that asks it ahead.
    /// What the last account gave out ends here, not when the worker comes to this request.
    private func leavesAccount(_ request: [String: Any]) -> [String: Any] {
        guard places == nil, let action = request["action"] as? String, let handle else { return request }
        return lock.withLock {
            if ["logout", "disconnect", "connect", "login"].contains(action) { lastSignOut = okp_jellyfin_sign_out(handle) }
            guard ["connect", "login", "restore"].contains(action) else { return request }
            return request.merging(["after": lastSignOut]) { _, new in new }
        }
    }

    func send(_ request: [String: Any]) async -> TVReply {
        let reply = await requestData(request, as: TVReply.self)
        #if OKP_UPDATE_TEST && targetEnvironment(simulator)
        if let action = request["action"] as? String, ["connect", "poll", "tvrestore", "tvplay"].contains(action) {
            updateTrace("\(action) success=\(reply != nil && reply?.error == nil) rows=\(reply?.items?.count ?? 0) stream=\(reply?.stream != nil)")
        }
        #endif
        return reply ?? TVReply(error: "Could not read the server response.")
    }

    /// Screen-specific replies use the same ordered queue without changing playback decoding.
    func requestData<Answer: Decodable>(_ request: [String: Any], as type: Answer.Type) async -> Answer? {
        let request = leavesAccount(request)
        guard let bytes = try? JSONSerialization.data(withJSONObject: request) else { return nil }
        return await withCheckedContinuation { continuation in
            let answer = { (data: Data?) in
                let reply = data.flatMap { try? JSONDecoder().decode(type, from: $0) }
                continuation.resume(returning: reply)
            }
            guard let places else {
                worker.async { [self] in answer(call(bytes) { okp_jellyfin_request(handle, $0) }) }
                return
            }
            places.async { [self] in
                var bytes = bytes
                if let ahead = call(bytes, { okp_jellyfin_ahead(handle, $0) }) {
                    guard let number = (try? JSONSerialization.jsonObject(with: ahead) as? [String: Any])?["ask"] else {
                        answer(ahead)
                        return
                    }
                    var asked = request
                    asked["ask"] = number
                    bytes = (try? JSONSerialization.data(withJSONObject: asked)) ?? bytes
                }
                worker.async { [self] in answer(call(bytes) { okp_jellyfin_request(handle, $0) }) }
            }
        }
    }

    /// The library as a phone sees it, answered inside this app.
    func ask(library question: [String: Any]) async -> Data? {
        guard let bytes = try? JSONSerialization.data(withJSONObject: question) else { return nil }
        return await withCheckedContinuation { continuation in
            lists.async { [self] in continuation.resume(returning: call(bytes) { okp_jellyfin_library(handle, $0) }) }
        }
    }

    private func call(_ request: Data, _ work: (UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?) -> Data? {
        guard handle != nil, let raw = String(decoding: request, as: UTF8.self).withCString(work) else { return nil }
        defer { okp_string_free(raw) }
        return Data(String(cString: raw).utf8)
    }
}

final class TVKeychain: TVStore {
    private var importedLaunchGrant = false
    private let service: String
    /// An operator can hand a grant over at launch.
    private let enrolls: Bool

    init(service: String = "com.befeast.okplayer.tv.jellyfin", enrolls: Bool = true) {
        self.service = service
        self.enrolls = enrolls
    }

    private(set) var source = TVGrantSource.none

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: "current",
            kSecAttrSynchronizable as String: false,
        ]
    }

    func load() throws -> TVGrant? {
        let env = ProcessInfo.processInfo.environment
        source = .none
        if enrolls && !importedLaunchGrant && env["OKP_TV_ACCESS_TOKEN"] != nil {
            let grant = try TVGrant.enroll(env)
            try save(grant)
            importedLaunchGrant = true
            source = .environment
            return grant
        }
        // An operator may transfer a single file to the installed app's data
        // container. Delete it as soon as Keychain takes ownership.
        if enrolls, let directory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first {
            let url = directory.appendingPathComponent("OKPlayerEnrollment.json")
            if FileManager.default.fileExists(atPath: url.path) {
                let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                guard values.isRegularFile == true, let size = values.fileSize, size < 32_768
                else { throw TVFailure.enrollment }
                let grant = try TVGrant.enroll(file: Data(contentsOf: url))
                try save(grant)
                try FileManager.default.removeItem(at: url)
                source = .enrollment
                return grant
            }
        }
        var request = query
        request[kSecReturnData as String] = true
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw TVFailure.storage }
        let grant = try JSONDecoder().decode(TVGrant.self, from: data)
        source = .keychain
        return grant
    }

    func save(_ grant: TVGrant?) throws {
        guard let grant else {
            let status = SecItemDelete(query as CFDictionary)
            guard status == errSecSuccess || status == errSecItemNotFound else { throw TVFailure.storage }
            return
        }
        let fields: [String: Any] = [
            kSecValueData as String: try JSONEncoder().encode(grant),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(query as CFDictionary, fields as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query.merging(fields) { _, new in new } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw TVFailure.storage }
    }
}

/// The secure store for several users: one item for each name, on this device only.
struct TVKeychainItems: TVSecretItems {
    let service: String

    private func query(_ name: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: name,
            kSecAttrSynchronizable as String: false,
        ]
    }

    func read(_ name: String) throws -> Data? {
        var request = query(name)
        request[kSecReturnData as String] = true
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw TVFailure.storage }
        return data
    }

    func write(_ data: Data, _ name: String) throws {
        let fields: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(query(name) as CFDictionary, fields as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query(name).merging(fields) { _, new in new } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw TVFailure.storage }
    }

    func delete(_ name: String) throws {
        let status = SecItemDelete(query(name) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw TVFailure.storage }
    }
}
