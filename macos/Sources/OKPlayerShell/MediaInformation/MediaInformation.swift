import Foundation

/// The Media Information sheet the session projects (`okp_session::media_info::MediaInfoSheet`,
/// #993): the Linux window's Streams and Stats tabs, footer path and Copy all text.
struct MediaInfoSheet: Codable, Equatable {
    struct Row: Codable, Equatable {
        let label: String
        let value: String
        /// A headline diagnostic (currently active HDR) the window accents.
        let highlight: Bool
    }

    struct Section: Codable, Equatable {
        let title: String
        let rows: [Row]
    }

    struct Track: Codable, Equatable {
        /// `#0:<id>` for an embedded track, `ext` for an external file.
        let idLabel: String
        let title: String
        let detail: String
        let selected: Bool
        /// `ON`, `DEFAULT` or `EXT` for the selected track.
        let badge: String?
    }

    struct TrackGroup: Codable, Equatable {
        let kind: TrackKind
        /// Counted, e.g. `Audio · 2 tracks`.
        let title: String
        let tracks: [Track]
    }

    let title: String
    let path: String?
    let streams: [Section]
    let trackGroups: [TrackGroup]
    let streamsEmpty: String?
    let stats: [Section]
    let statsEmpty: String?
    let clipboardText: String
}

extension MediaInfoSheet {
    /// What heads the Copy all text: the app build and the platform.
    static func clipboardIdentity(bundle: Bundle = .main) -> (appBuild: String, platform: String) {
        func info(_ key: String) -> String? { bundle.object(forInfoDictionaryKey: key) as? String }
        let version = info("CFBundleShortVersionString") ?? "unknown"
        let build = info("CFBundleVersion").map { "\(version) (\($0))" } ?? version
        return (build, "macOS / libmpv")
    }
}
