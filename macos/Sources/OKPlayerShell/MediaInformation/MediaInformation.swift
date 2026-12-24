import Foundation

/// The Media Information sheet the session projects (`okp_session::media_info::MediaInfoSheet`,
/// #993): the Linux window's Streams and Stats tabs, footer path and Copy all text.
struct MediaInfoSheet: Codable, Equatable {
    /// The video's public page (`okp_core::youtube_access::YoutubeVideo`, or
    /// `okp_core::web_page::WebPage` with a `site`): its description and the
    /// facts the site shows beside it. Each is absent until the extractor
    /// reports it.
    struct VideoPage: Codable, Equatable {
        /// `Facebook` or `Instagram`; absent for YouTube.
        var site: String? = nil
        let pageUrl: String
        var description: String?
        var channel: String? = nil
        /// The channel's own page.
        var channelUrl: String? = nil
        /// `YYYY-MM-DD`.
        var published: String? = nil
        var viewCount: UInt64? = nil
        var likeCount: UInt64? = nil
        var categories: [String]? = nil
        var tags: [String]? = nil
    }

    /// A run of the description, cut by the core
    /// (`okp_core::description_text`): plain text, a time code or a web link.
    struct DescriptionPart: Codable, Equatable {
        let text: String
        var seconds: Double? = nil
        var url: String? = nil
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
    var youtube: VideoPage?
    var webPage: VideoPage? = nil
    var descriptionParts: [DescriptionPart]? = nil

    /// The session resolves page identity. At the OS boundary accept only its
    /// exact canonical form, never a generic path, stream or link in the text.
    var youtubePage: URL? {
        guard let page = youtube?.pageUrl, page == path,
              page.wholeMatch(of: #/https:\/\/www\.youtube\.com\/watch\?v=[a-zA-Z0-9_-]{11}/#) != nil
        else { return nil }
        return URL(string: page)
    }

    /// The same check for a Facebook or Instagram video.
    private var verifiedWebPage: URL? {
        guard youtube == nil, let page = webPage?.pageUrl, page == path,
              page.wholeMatch(of: #/https:\/\/(?:www\.facebook\.com|fb\.watch|www\.instagram\.com)\/[a-zA-Z0-9._~=%\/\-]+(?:\?[a-z_]+=[a-zA-Z0-9_\-]+(?:&[a-z_]+=[a-zA-Z0-9_\-]+)*)?/#) != nil
        else { return nil }
        return URL(string: page)
    }

    /// The video's own page, whichever site it is on.
    var publicPage: URL? { youtubePage ?? verifiedWebPage }

    var publicSite: String { youtube == nil ? webPage?.site ?? "the web" : "YouTube" }

    /// What the About tab shows, for a verified page only.
    var videoAbout: VideoAbout? {
        guard publicPage != nil, let page = youtube ?? webPage else { return nil }
        let duration = streams.first { $0.title == "File" }?.rows.first { $0.label == "Duration" }?.value
        return VideoAbout(title: title, page: page, parts: descriptionParts ?? [], duration: duration)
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
