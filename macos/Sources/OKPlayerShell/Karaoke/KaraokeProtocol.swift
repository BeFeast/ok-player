import Foundation

/// Karaoke playback mode (`rust/crates/okp-session/src/karaoke.rs`).
enum KaraokeMode: String, Codable, CaseIterable {
    case original
    case instrumental
}

/// Karaoke lifecycle for the current audio file.
enum KaraokeState: String, Codable, CaseIterable {
    case unavailable
    case idle
    case checking
    case uploading
    case processing
    case downloading
    case ready
    case failed
    case cancelled

    var isRunning: Bool { [.checking, .uploading, .processing, .downloading].contains(self) }
}

/// Session commands for on-demand karaoke (`Command.karaoke`).
enum KaraokeAction: Codable, Equatable {
    case start
    case cancel
    case setMode(mode: KaraokeMode)
    /// Vocal blend level in percent (0 = pure instrumental), one global level.
    case setVocalLevel(level: Int)
    case configure(serviceUrl: String? = nil, token: String? = nil)
    /// Save the service URL (blank = not set up) and the token edit to settings.json.
    case saveService(serviceUrl: String, token: KaraokeTokenEdit)
    /// Test the configured service (`GET /me`); the result arrives with `karaokeChanged`.
    case testConnection
    /// Open the source and start karaoke for it once loaded (from the cache when ready).
    case open(source: MediaSource, resumeFrom: Double? = nil)
}

/// How a save treats the stored service token; the shell never reads the token back.
enum KaraokeTokenEdit: Codable, Equatable {
    case keep
    case clear
    case set(token: String)
}

/// Result of the last karaoke service connection test.
enum KaraokeConnectionState: String, Codable, CaseIterable {
    case notSetUp = "not_set_up"
    case untested
    case testing
    case connected
    case unreachable
    case unauthorized
    case unexpected
}

/// How the service identified the caller after a successful test.
enum KaraokeAuthMode: String, Codable, CaseIterable {
    case trustedLan = "trusted_lan"
    case machineBearer = "machine_bearer"
    case extensionToken = "extension_token"
    case clerkUser = "clerk_user"
    case `public`
    case other
}

/// Settings → Integration projection returned by `Query.karaokeService`
/// (`KaraokeServiceView` in okp-session). Carries only a masked token hint.
struct KaraokeServiceSnapshot: Codable, Equatable {
    var serviceUrl: String?
    var hasToken: Bool
    var tokenHint: String?
    var connection: KaraokeConnectionState
    var auth: KaraokeAuthMode?
    var message: String
    var detail: String?
    var canTest: Bool

    static let empty = KaraokeServiceSnapshot(
        serviceUrl: nil, hasToken: false, tokenHint: nil, connection: .notSetUp, auth: nil,
        message: "Karaoke service is not set up", detail: nil, canTest: true)
}

/// The karaoke view returned by `Query.karaoke`.
struct KaraokeSnapshot: Codable, Equatable {
    var source: MediaSource?
    var state: KaraokeState
    var mode: KaraokeMode
    var message: String?
    var detail: String?
    var progress: Double?
    var canStart: Bool
    var canCancel: Bool
    var hasLyrics: Bool
    var hasVocals: Bool
    var configured: Bool
    var privateSession: Bool
    /// Vocal blend level in percent (the global setting).
    var vocalLevel: Int
    /// The vocal level control acts now (ready, vocals stem present, instrumental playing).
    var canBlend: Bool
    /// Why this karaoke has no vocal blend (no vocals stem).
    var blendNote: String?
    /// The engine audio graph (mpv `lavfi-complex`) karaoke set for this file.
    var audioGraph: String?

    static let empty = KaraokeSnapshot(
        source: nil, state: .unavailable, mode: .original, message: nil, detail: nil, progress: nil,
        canStart: false, canCancel: false, hasLyrics: false, hasVocals: false, configured: false,
        privateSession: false, vocalLevel: 0, canBlend: false, blendNote: nil, audioGraph: nil)
}
