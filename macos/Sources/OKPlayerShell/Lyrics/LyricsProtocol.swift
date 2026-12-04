import Foundation

/// Resolution state of local sidecar lyrics for the current audio track
/// (`rust/crates/okp-session/src/lyrics.rs`, backward-compatible `Query.lyrics`).
enum LyricsState: String, Codable, CaseIterable {
    case unavailable
    case loading
    case synced
    case plain
    case missing
    case invalid
}

/// Resolution state of local + on-demand LRCLIB lyrics (`Query.lyricsLookup`).
enum LyricsLookupState: String, Codable, CaseIterable {
    case unavailable
    case loading
    case synced
    case plain
    case instrumental
    case missing
    case invalid
    case notFound = "not_found"
    case error
}

/// Where the currently projected lyrics came from.
enum LyricsSourceKind: String, Codable, CaseIterable {
    case none
    case sidecar
    case cache
    case lrclibExact = "lrclib_exact"
    case lrclibSearch = "lrclib_search"
    case karaoke
}

/// Session commands for on-demand Level 1 LRCLIB lookup.
enum LyricsAction: Codable, Equatable {
    case lookup
    case cancel
    case configure(baseUrl: String? = nil, timeoutMs: UInt64? = nil)
}

/// One renderable lyric line projected by the shared Rust session.
struct LyricsLineView: Codable, Equatable {
    var timeSeconds: Double
    var text: String
    var isGap: Bool
}

/// The local sidecar lyrics view returned by `Query.lyrics`.
struct LyricsSnapshot: Codable, Equatable {
    var source: MediaSource?
    var generation: UInt64
    var header: String
    var state: LyricsState
    var message: String?
    var lines: [LyricsLineView]
    var activeIndex: Int?

    static let empty = LyricsSnapshot(
        source: nil, generation: 0, header: "LYRICS", state: .unavailable,
        message: nil, lines: [], activeIndex: nil)
}

/// Rich local + on-demand LRCLIB lyrics view returned by `Query.lyricsLookup`.
struct LyricsLookupSnapshot: Codable, Equatable {
    var source: MediaSource?
    var generation: UInt64
    var header: String
    var state: LyricsLookupState
    var origin: LyricsSourceKind
    var message: String?
    var detail: String?
    var lines: [LyricsLineView]
    var activeIndex: Int?
    var lookupInFlight: Bool
    var canLookupOnline: Bool
    var privateSession: Bool

    static let empty = LyricsLookupSnapshot(
        source: nil, generation: 0, header: "LYRICS", state: .unavailable,
        origin: .none, message: nil, detail: nil, lines: [], activeIndex: nil,
        lookupInFlight: false, canLookupOnline: false, privateSession: false)
}
