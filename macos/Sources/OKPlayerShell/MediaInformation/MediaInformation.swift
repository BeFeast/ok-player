import Foundation

/// The Media Information sheet the session projects (`okp_session::media_info::MediaInfoSheet`,
/// #993): the Linux window's Streams and Stats tabs, footer path and Copy all text.
struct MediaInfoSheet: Codable, Equatable {
    /// The public watch page (`okp_core::youtube_access::YoutubeVideo`): its
    /// description and the facts YouTube shows beside it. Each is absent until
    /// the extractor reports it.
    struct YouTube: Codable, Equatable {
        let pageUrl: String
        var description: String?
        var channel: String? = nil
        /// `YYYY-MM-DD`.
        var published: String? = nil
        var viewCount: UInt64? = nil
        var likeCount: UInt64? = nil
        var categories: [String]? = nil
        var tags: [String]? = nil
    }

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
    var youtube: YouTube?

    /// The session resolves page identity. At the OS boundary accept only its
    /// exact canonical form, never a generic path, stream or link in the text.
    var youtubePage: URL? {
        guard let page = youtube?.pageUrl, page == path,
              page.wholeMatch(of: #/https:\/\/www\.youtube\.com\/watch\?v=[a-zA-Z0-9_-]{11}/#) != nil
        else { return nil }
        return URL(string: page)
    }

    /// What the About tab shows, for a verified watch page only.
    var videoAbout: VideoAbout? {
        guard youtubePage != nil, let youtube else { return nil }
        let duration = streams.first { $0.title == "File" }?.rows.first { $0.label == "Duration" }?.value
        return VideoAbout(title: title, page: youtube, duration: duration)
    }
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
