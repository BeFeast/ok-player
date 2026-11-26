import COKPCore
import Foundation

enum ZipUpdateChannel: String, Codable {
    case beta, stable

    var title: String { rawValue.capitalized }
}

struct ZipUpdateOffer: Codable, Equatable {
    let build: String
    let version: String
    let sha256: String
    let key: String
}

struct ZipUpdatePreferences: Codable {
    var channel: ZipUpdateChannel = .beta
    var automatic: Bool?
    var skippedBeta: String?
    var skippedStable: String?
}

struct ZipUpdateConfiguration: Encodable {
    struct Install: Encodable {
        var bundle: String
        var home: String
        var packaged: Bool
        var persistentIdentity: Bool
        var readOnly: Bool
        var updaterPresent: Bool
        var fixturePort: UInt16?
        var fixtureInstall = false
    }

    var version: String
    var build: String
    var install: Install
    var preferences: ZipUpdatePreferences
}

struct ZipUpdateView: Decodable {
    enum Phase: String, Decodable {
        case idle, checking, current, available, skipped, installing
        case checkFailed = "check_failed"
        case installFailed = "install_failed"
        case restartPending = "restart_pending"
    }

    let version: String
    let build: String
    let preferences: ZipUpdatePreferences
    let installKind: String
    let installGuidance: String?
    let feedUrl: URL
    let releasesUrl: URL
    let downloadUrl: URL?
    let lastCheck: Date?
    let phase: Phase
    let message: String
    let problem: String?
    let offer: ZipUpdateOffer?
    let canCheck: Bool
    let canInstall: Bool
    let canSkip: Bool
    let canConfigure: Bool
    let skipped: Bool
    let notify: Bool
}

final class ZipUpdatesBridge {
    private let handle: OpaquePointer
    private let decoder = JSONDecoder()

    init?(configuration: ZipUpdateConfiguration) {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        guard let data = try? encoder.encode(configuration),
              let handle = String(decoding: data, as: UTF8.self).withCString({ okp_zip_updates_new($0) })
        else { return nil }
        self.handle = handle
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        decoder.dateDecodingStrategy = .secondsSince1970
    }

    deinit { okp_zip_updates_free(handle) }

    func view() -> ZipUpdateView? { decode(okp_zip_updates_view(handle, nil)) }

    func dispatch(_ action: String, _ fields: [String: Any] = [:]) -> ZipUpdateView? {
        var document = fields
        document["action"] = action
        guard let data = try? JSONSerialization.data(withJSONObject: document) else { return nil }
        return String(decoding: data, as: UTF8.self).withCString {
            decode(okp_zip_updates_view(handle, $0))
        }
    }

    private func decode(_ result: UnsafeMutablePointer<CChar>?) -> ZipUpdateView? {
        guard let result else { return nil }
        defer { okp_string_free(result) }
        return try? decoder.decode(ZipUpdateView.self, from: Data(String(cString: result).utf8))
    }
}
