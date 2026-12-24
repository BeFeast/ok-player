import Foundation
import Security

/// Only this serial queue touches the opaque handle. Its work items retain
/// the owner, so releasing the handle cannot race an in-flight request.
final class TVConnection: @unchecked Sendable {
    private let worker = DispatchQueue(label: "OKPlayer.TV.Jellyfin", qos: .userInitiated)
    private let handle = okp_jellyfin_new()

    deinit { if let handle { okp_jellyfin_free(handle) } }

    /// Phones browse with this client on the server's threads.
    func share(with server: OpaquePointer) {
        if let handle { okp_remote_set_jellyfin(server, handle) }
    }

    func send(_ request: [String: Any]) async -> TVReply {
        let failure = TVReply(error: "Could not read the server response.")
        guard let bytes = try? JSONSerialization.data(withJSONObject: request) else { return failure }
        return await withCheckedContinuation { continuation in
            worker.async { [self] in
                guard let handle, let raw = String(decoding: bytes, as: UTF8.self).withCString({
                    okp_jellyfin_request(handle, $0)
                }) else {
                    continuation.resume(returning: failure)
                    return
                }
                defer { okp_string_free(raw) }
                let data = Data(String(cString: raw).utf8)
                continuation.resume(returning: (try? JSONDecoder().decode(TVReply.self, from: data)) ?? failure)
            }
        }
    }
}

final class TVKeychain: TVStore {
    private var importedLaunchGrant = false
    private(set) var source = TVGrantSource.none

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "com.befeast.okplayer.tv.jellyfin",
            kSecAttrAccount as String: "current",
            kSecAttrSynchronizable as String: false,
        ]
    }

    func load() throws -> TVGrant? {
        let env = ProcessInfo.processInfo.environment
        source = .none
        if !importedLaunchGrant && env["OKP_TV_ACCESS_TOKEN"] != nil {
            let grant = try TVGrant.enroll(env)
            try save(grant)
            importedLaunchGrant = true
            source = .environment
            return grant
        }
        // An operator may transfer a single file to the installed app's data
        // container. Delete it as soon as Keychain takes ownership.
        if let directory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first {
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
