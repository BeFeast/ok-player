import Foundation

/// The subtitles of the open video, as the core tells about them. AVKit has the menu.
struct TVCaptions: Decodable, Equatable {
    /// Tracks to choose from, without those for only the foreign lines of a film.
    var tracks = 0
    /// Tracks that are pictures. AVPlayer cannot show them.
    var pictures = 0
    var loading = false
    var failed = false
    /// Goes up when a text came after the player had been answered without it. The player keeps
    /// the empty parts until the track is chosen again.
    var late = 0

    /// What the menu says when there is nothing to choose.
    var absence: String? {
        guard tracks == 0 else { return nil }
        return pictures > 0 ? "Pictures only" : "None for this video"
    }
}

/// Decides, a few times in a second, what to tell the viewer and when to choose the track again.
struct TVCaptionWatch {
    static let loading = "Loading subtitles…"
    static let failed = "The subtitles did not load. Turn them off and on again to retry."

    private var late = 0
    private var waits = false
    private var failedSince: ContinuousClock.Instant?

    /// `chosen`: the viewer has a track on, not one that the system shows by itself for the few
    /// foreign lines of a film. `shown`: the film has its first picture. Choosing a track again
    /// before that makes the player go back, and a slow encoder starts over: 25 s instead of 11.
    mutating func look(_ captions: TVCaptions, chosen: Bool, shown: Bool,
                       at now: ContinuousClock.Instant = .now) -> (note: String?, again: Bool) {
        if captions.late != late { waits = true }
        late = captions.late
        let again = waits && shown
        if again { waits = false }
        guard chosen, captions.failed else {
            failedSince = nil
            return (chosen && captions.loading ? Self.loading : nil, again)
        }
        let since = failedSince ?? now
        failedSince = since
        // Long enough to read. The film goes on under it.
        return (since.duration(to: now) < .seconds(8) ? Self.failed : nil, again)
    }
}
