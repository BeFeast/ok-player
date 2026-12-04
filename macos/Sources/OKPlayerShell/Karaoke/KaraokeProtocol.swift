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
    case configure(serviceUrl: String? = nil, token: String? = nil)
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

    static let empty = KaraokeSnapshot(
        source: nil, state: .unavailable, mode: .original, message: nil, detail: nil, progress: nil,
        canStart: false, canCancel: false, hasLyrics: false, hasVocals: false, configured: false,
        privateSession: false)
}
