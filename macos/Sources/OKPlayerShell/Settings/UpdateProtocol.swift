import COKPCore
import Foundation

enum ZipUpdateChannel: String, Codable {
    case beta, stable

    var title: String { rawValue.capitalized }
}

/// The app-wide update mode; okp-core decides what each one does.
enum ZipUpdateMode: String, Codable, CaseIterable {
    case background, ask, off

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
    var mode: ZipUpdateMode?
    /// The earlier automatic-check switch, sent once so okp-core can choose a mode.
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
        /// Then only Restart Now installs, and the words say so.
        var quarantined = false
        /// Installed at a quit, and did not get through its first start.
        var takenBack: String?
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
        case idle, checking, current, available, skipped, downloading, ready, confirming, unavailable
        case checkFailed = "check_failed"
        case installFailed = "install_failed"
        case restartPending = "restart_pending"
    }

    let version: String
    let build: String
    let preferences: ZipUpdatePreferences
    let installKind: String
    let installGuidance: String?
    let feedUrl: URL?
    let releasesUrl: URL?
    let downloadUrl: URL?
    let lastCheck: Date?
    let phase: Phase
    let message: String
    let problem: String?
    let offer: ZipUpdateOffer?
    let modeDescription: String
    let canCheck: Bool
    let canDownload: Bool
    let canRestart: Bool
    let installsAtQuit: Bool
    let canSkip: Bool
    let canConfigure: Bool
    let skipped: Bool
    let checkInterval: [Double]?
    let discardStage: Bool
    let startDownload: Bool
    let notice: String?
    let recheck: Bool

    static func unavailable(_ configuration: ZipUpdateConfiguration) -> Self {
        Self(version: configuration.version, build: configuration.build, preferences: configuration.preferences,
             installKind: configuration.install.packaged ? "Unavailable" : "Development build",
             installGuidance: nil, feedUrl: nil, releasesUrl: nil, downloadUrl: nil, lastCheck: nil,
             phase: .unavailable, message: "Update checks are unavailable for this build.", problem: nil,
             offer: nil, modeDescription: "", canCheck: false, canDownload: false, canRestart: false, installsAtQuit: false,
             canSkip: false, canConfigure: false, skipped: false, checkInterval: nil, discardStage: false,
             startDownload: false, notice: nil, recheck: false)
    }
}

protocol ZipUpdateState {
    func view() -> ZipUpdateView?
    func apply(_ action: String, _ fields: [String: Any]) -> Bool
}

final class ZipUpdatesBridge: ZipUpdateState {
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

    func view() -> ZipUpdateView? {
        guard let result = okp_zip_updates_view(handle) else { return nil }
        defer { okp_string_free(result) }
        return try? decoder.decode(ZipUpdateView.self, from: Data(String(cString: result).utf8))
    }

    func apply(_ action: String, _ fields: [String: Any]) -> Bool {
        var document = fields
        document["action"] = action
        guard let data = try? JSONSerialization.data(withJSONObject: document) else { return false }
        return String(decoding: data, as: UTF8.self).withCString { okp_zip_updates_apply(handle, $0) }
    }
}
