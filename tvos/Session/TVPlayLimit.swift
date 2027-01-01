import Foundation

/// For a check on a real device in somebody's room: the app pauses by itself, also when whoever started the check is
/// gone. `--pause-after=15` at the start of the app; without it there is no limit.
struct TVPlayLimit {
    private let time: Duration
    private var since: ContinuousClock.Instant?

    init?(_ arguments: [String]) {
        let name = "--pause-after="
        guard let seconds = arguments.first(where: { $0.hasPrefix(name) }).flatMap({ Int($0.dropFirst(name.count)) }),
              (1...60).contains(seconds) else { return nil }
        time = .seconds(seconds)
    }

    /// Only a pause begins a new time. Waiting for the server or for another sound does not.
    mutating func isOver(paused: Bool, playing: Bool, at now: ContinuousClock.Instant = .now) -> Bool {
        if playing, since == nil { since = now }
        guard let since else { return false }
        if since.duration(to: now) >= time {
            if paused { self.since = nil }
            return !paused
        }
        if paused { self.since = nil }
        return false
    }
}
