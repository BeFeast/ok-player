import Foundation

/// The subtitles of the open video, as the core tells about them. AVKit has the menu.
struct TVCaptions: Decodable, Equatable {
    /// Tracks to choose from, without those for only the foreign lines of a film.
    var tracks = 0
    /// Tracks that are pictures. AVPlayer cannot show them.
    var pictures = 0
    /// Those of them that the server can draw into the film.
    var pictureTracks: [TVPictureTrack]?
    var loading = false
    var failed = false
    /// Goes up when a text came after the player had been answered without it. The player keeps
    /// the empty parts until the track is chosen again.
    var late = 0
    /// Tracks with only the foreign lines of a film.
    var forced: Int?
    /// The chosen track has not one line.
    var silent: Bool?

    /// Not offered yet. On an Apple TV the film with a drawn track had grey blacks and was softer than
    /// the film itself, and the menu does not say so.
    static let offersPictures = false

    /// What the menu offers when the film has no text at all. A drawn track costs the server an
    /// encoder and the film its 4K and HDR, so a film with text keeps to that.
    var drawable: [TVPictureTrack] { Self.offersPictures && tracks == 0 ? pictureTracks ?? [] : [] }

    /// What the menu says when there is nothing to choose.
    var absence: String? {
        guard tracks == 0 else { return nil }
        return pictures > 0 ? "Pictures only" : "None for this video"
    }
}

/// Subtitles that are pictures, by the number that the server has for them.
struct TVPictureTrack: Decodable, Equatable {
    let index: Int
    let name: String
}

/// What the viewer chose for a film.
enum TVSubtitleChoice: Equatable {
    case off
    /// By the name of the core.
    case track(String)
    /// The server draws it into the film.
    case picture(Int)
}

/// The menu of AVKit has one row for each language and shows the first track of it. The others,
/// such as commentary or SDH, cannot be chosen there.
enum TVCaptionMenu {
    /// Whether the video needs a menu of its own, with a row for each track.
    static func isOwn(_ tracks: [(language: String?, isForced: Bool)]) -> Bool {
        let languages = tracks.filter { !$0.isForced }.map { track -> String in
            let code = track.language?.split(separator: "-").first?.lowercased() ?? ""
            return code == "und" ? "" : code
        }
        return Set(languages).count < languages.count
    }
}

/// Decides, a few times in a second, what to tell the viewer and when to choose the track again.
struct TVCaptionWatch {
    static let loading = "Loading subtitles…"
    #if os(tvOS)
    static let failed = "The subtitles did not load. Turn them off and on again to retry."
    #else
    static let failed = "The subtitles did not load. Choose them again to retry."
    #endif

    private var late = 0
    private var waits = false
    private var selection: Int?
    private var loadingSince: ContinuousClock.Instant?
    private var failedSince: ContinuousClock.Instant?

    /// A renewed request for status must not repeat an earlier error.
    mutating func showLoadingAgain() { loadingSince = nil }

    /// Only an explicit choice starts a fresh attempt on the same track.
    mutating func retrySelection() {
        loadingSince = nil
        failedSince = nil
    }

    /// `chosen`: the viewer has a track on, not one that the system shows by itself for the few
    /// foreign lines of a film. `shown`: the film has its first picture. Choosing a track again
    /// before that makes the player go back, and a slow encoder starts over: 25 s instead of 11.
    mutating func look(_ captions: TVCaptions, chosen: Bool, shown: Bool, track: Int = 0,
                       at now: ContinuousClock.Instant = .now) -> (note: String?, again: Bool) {
        if captions.late != late { waits = true }
        late = captions.late
        let again = waits && shown
        if again { waits = false }
        let current = chosen ? track : nil
        if current != selection || (!captions.loading && !captions.failed) {
            selection = current
            loadingSince = nil
            failedSince = nil
        }
        guard chosen else { return (nil, again) }
        // Use wall time, including pauses. Automatic retries stay in the same
        // attempt until the track succeeds or the viewer changes the selection.
        if captions.failed {
            let since = failedSince ?? now
            failedSince = since
            return (since.duration(to: now) < .seconds(8) ? Self.failed : nil, again)
        }
        guard captions.loading, shown, failedSince == nil else { return (nil, again) }
        let since = loadingSince ?? now
        loadingSince = since
        return (since.duration(to: now) < .seconds(8) ? Self.loading : nil, again)
    }
}

/// What the menu of a phone shows. The one of AVKit has a single row for each language there, and an
/// app cannot put its own into it.
struct TVCaptionRows: Equatable {
    var names: [String]
    var chosen: String?
    var loading = false
    /// The text of the chosen track did not come.
    var failed = false
    var silent = false
    var pictures = 0

    /// Under the row that is on.
    var trouble: String? {
        guard chosen != nil else { return nil }
        if loading { return TVCaptionWatch.loading }
        return failed ? "Did not load. Choose it again to retry." : silent ? "There are no lines in it." : nil
    }

    /// A row that cannot be chosen, about the tracks that are not there.
    var remark: String? {
        switch pictures {
        case 0: nil
        case 1: "1 more is pictures, which this iPhone cannot show"
        default: "\(pictures) more are pictures, which this iPhone cannot show"
        }
    }
}

/// What to keep for a film. Off in the menu of AVKit changes the settings of the device and needs no
/// memory. Off in the menu of the app does: the device would choose a track again for the next stream.
struct TVCaptionMemory {
    private var last: TVSubtitleChoice?

    mutating func applied(_ choice: TVSubtitleChoice) { last = choice }

    /// Whether the viewer asked for this track in the menu of the app. The system shows one with only the
    /// foreign lines by itself, and that is no choice.
    func isAskedFor(_ name: String) -> Bool { last == .track(name) }

    /// `chosen`: the track that is on now, whichever menu has chosen it.
    mutating func keep(_ chosen: String?) -> TVSubtitleChoice? {
        if let chosen, last != .track(chosen) { last = nil }
        return chosen.map(TVSubtitleChoice.track) ?? (last == .off ? .off : nil)
    }
}
