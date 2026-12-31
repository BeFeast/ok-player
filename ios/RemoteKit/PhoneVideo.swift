import Foundation

// The rules of a video that plays on this phone, without UIKit and AVKit.

/// Whether the viewer has closed the video. The system takes the player off the screen for two reasons:
/// it was closed, or it floats on in Picture in Picture. Only the first one ends the film.
public struct VideoPresence: Sendable {
    private var wasShown = false
    private var missing = 0

    public init() {}

    /// To be asked again and again. `isMoving`: it is on its way to the screen or off it. True once it is gone.
    public mutating func isClosed(isShown: Bool, isMoving: Bool, isFloating: Bool) -> Bool {
        if isShown || isFloating {
            wasShown = true
            missing = 0
            return false
        }
        guard wasShown, !isMoving else { return false }
        // Between the screen and Picture in Picture, one look can see neither.
        missing += 1
        return missing > 1
    }
}

/// When a paused video gives its stream back. Behind a locked screen or another app nothing keeps a
/// silent app running, and the address of the stream does not outlive it.
public struct VideoRest: Sendable {
    /// iOS lets an app finish for about half a minute. It has to be over before that.
    public static let patience: TimeInterval = 20
    private var since: Date?

    public init() {}

    /// `isFloating`: a window with a paused video is still on the screen, and the viewer sees it.
    public mutating func isDue(inBackground: Bool, isFloating: Bool, isPaused: Bool, at now: Date = Date()) -> Bool {
        guard inBackground, !isFloating, isPaused else { since = nil; return false }
        guard let since else { self.since = now; return false }
        return now.timeIntervalSince(since) >= Self.patience
    }
}

/// When a film that stands still after its first picture says that it is loading.
public struct VideoWait: Sendable {
    /// A jump on a quick server is over before that, and nothing flickers.
    public static let patience: TimeInterval = 1
    private var since: Date?

    public init() {}

    /// `isWaiting`: the player wants to play and has nothing to show. `controlsShown`: AVKit has its
    /// own sign among its buttons, so the time runs on and nothing is shown beside it.
    public mutating func isTold(isWaiting: Bool, hadPicture: Bool, isOutOfSight: Bool, controlsShown: Bool, at now: Date = Date()) -> Bool {
        guard isWaiting, hadPicture, !isOutOfSight else { since = nil; return false }
        let since = self.since ?? now
        self.since = since
        return !controlsShown && now.timeIntervalSince(since) >= Self.patience
    }
}

/// The room for the status bar and the Dynamic Island over a video. A small iPhone gives it back while
/// AVKit hides the status bar, and what stands below it would move up and down with the buttons.
public struct VideoTopBar: Sendable {
    private var upright = 0.0

    public init() {}

    /// `inset`: what the window says now. Nil before there is one.
    public mutating func height(inset: Double?, isOnItsSide: Bool) -> Double {
        guard !isOnItsSide else { return inset ?? 0 }
        upright = max(upright, inset ?? 0)
        return upright
    }
}

/// What a video that is out of sight does with the time that iOS lends the app. Sound keeps the app
/// running, and nothing else does: neither a paused film nor one whose stream is still being opened.
public enum VideoErrand: Sendable {
    case takesTime
    /// A later pause gets the whole of it then, and not what is left.
    case givesItBack
    /// The stream was given back, and the last words to the core are on their way.
    case finishes

    public init(isPaused: Bool, isOpening: Bool, isAsleep: Bool) {
        self = isAsleep ? .finishes : (isPaused || isOpening ? .takesTime : .givesItBack)
    }
}

/// When the stream of a video is asked for: at first, and after everything that took it away.
public struct VideoTurns: Sendable {
    private struct Turn: Equatable {
        var attempt: Int
        var rests: Int
        var isAsleep: Bool
    }
    private var rests = 0
    private var begun: Turn?

    public init() {}

    /// The stream was given back. Play can come before anybody has seen that the video was asleep.
    public mutating func rested() { rests += 1 }

    public mutating func isDue(attempt: Int, isAsleep: Bool) -> Bool {
        let now = Turn(attempt: attempt, rests: rests, isAsleep: isAsleep)
        guard now != begun else { return false }
        begun = now
        return true
    }
}

/// What the lock screen says. In a Private Session it says as little as Now Playing on the Mac does.
public struct LockScreenCard: Equatable, Sendable {
    public var title: String
    public var detail: String?
    /// Nil also for the system's own placeholder.
    public var artwork: String?
    public var position: Double
    public var duration: Double?
    public var isPlaying: Bool

    public init(title: String, series: String?, season: Int?, episode: Int?, year: Int?, artwork: String?,
                position: Double, duration: Double?, isPlaying: Bool, isPrivate: Bool) {
        self.position = position
        self.duration = duration
        self.isPlaying = isPlaying
        guard !isPrivate else { self.title = "OK Player"; return }
        self.title = title
        self.artwork = artwork
        if let series {
            detail = season.flatMap { season in episode.map { "\(series) · S\(season) E\($0)" } } ?? series
        } else {
            detail = year.map(String.init)
        }
    }

    /// The system moves the position on by itself. It hears of a change and of a jump, not of every second.
    public func says(moreThan last: LockScreenCard?, after passed: TimeInterval) -> Bool {
        guard var expected = last else { return true }
        if expected.isPlaying { expected.position += passed }
        let jumped = abs(expected.position - position) > 1.5
        expected.position = position
        return jumped || expected != self
    }
}
