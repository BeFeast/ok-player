import Foundation

// Chapters and bookmarks wire types mirroring rust/crates/okp-session/src/chapters.rs.

enum ChaptersAction: Codable, Equatable {
    case select(index: Int)
    case previous
    case next
    case addBookmark(time: Double? = nil, title: String? = nil)
    case renameBookmark(time: Double, title: String)
    case removeBookmark(time: Double)
    case jumpBookmark(time: Double)
    case detectChapters
}

enum ChaptersActionResult: Codable, Equatable {
    case done(message: String)
    case unchanged(message: String)
    case suppressed(message: String)
    case failed(message: String)

    var message: String {
        switch self {
        case .done(let text), .unchanged(let text), .suppressed(let text), .failed(let text):
            return text
        }
    }
}

/// A timestamped, in-memory JPEG cut from a YouTube storyboard sheet.
struct ChapterFrame: Codable, Equatable {
    var time: Double
    var jpeg: Data
}

struct ChapterRow: Codable, Equatable {
    var index: Int
    var time: Double
    var title: String
    var timeLabel: String
    var isCurrent: Bool
    /// A cached frame a shell attached; this shell loads its own (`BookmarkThumbnails`).
    var thumbnail: String? = nil
}

/// The Detect chapters section for media without embedded chapters (the Linux panel's).
struct DetectionRow: Codable, Equatable {
    var heading: String
    /// The action title while idle, otherwise the detection status.
    var title: String
    var subtitle: String?
    /// True while clicking the row starts detection.
    var canDetect: Bool
}

struct BookmarkRow: Codable, Equatable {
    var time: Double
    var customTitle: String?
    var title: String
    var timeLabel: String
}

/// An evenly spaced preview point of media without chapter metadata.
struct IntervalMarkerRow: Codable, Equatable {
    var index: Int
    var time: Double
    var title: String
    var timeLabel: String
}

struct ChaptersView: Codable, Equatable {
    var chapters: [ChapterRow] = []
    var currentIndex: Int?
    var canPrevious = false
    var canNext = false
    var chaptersHeading: String?
    var detection: DetectionRow?
    var emptyMessage: String?
    var markers: [IntervalMarkerRow] = []
    var markersHeading: String?
    var markersCaption: String?
    /// Interval marker positions (0..1) for the scrubber's marker ticks.
    var markerTicks: [Double] = []
    var bookmarks: [BookmarkRow] = []
    var bookmarksHeading: String?
    var bookmarkTicks: [Double] = []
    var bookmarksSupported = false
    var canAddBookmark = false
    var privateSession = false
    var privacyNotice: String?
}
