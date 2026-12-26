import Foundation

/// Which film comes before the pictures of network volumes: the chosen one from the moment it
/// is chosen, and the open one while it opens or plays. A paused film leaves the line free.
struct PosterTurn {
    /// A choice that the session never answers must not keep the pictures back for good.
    static let patience: TimeInterval = 30

    private var chosen: (path: String, at: Date)?

    mutating func choose(_ source: MediaSource?, at now: Date = Date()) {
        chosen = source.flatMap { Self.film($0) }.map { ($0, now) }
    }

    /// The film that comes first after `events`, which `snapshot` includes.
    mutating func film(after events: [Event], _ snapshot: SessionSnapshot, at now: Date = Date()) -> String? {
        for event in events {
            switch event {
            case .error: chosen = nil
            case .snapshotChanged(let changes):
                let begun = changes.contains {
                    if case .status(let status) = $0 { return [.opening, .playing, .paused].contains(status) }
                    return false
                }
                if begun { chosen = nil }
            default: break
            }
        }
        if let chosen, now.timeIntervalSince(chosen.at) < Self.patience { return chosen.path }
        chosen = nil
        guard snapshot.status == .opening || snapshot.status == .playing,
              let source = snapshot.source else { return nil }
        return Self.film(source)
    }

    /// Music asks little of the line, and an album can play for hours.
    private static func film(_ source: MediaSource) -> String? {
        source.kind == .local && !MediaKind.isAudioFile(source.location) ? source.location : nil
    }
}

extension Command {
    /// The source that this command opens in place of what plays.
    var chosen: MediaSource? {
        switch self {
        case .open(let source, _, _, _), .playlist(.openTitle(let source, _)), .history(.open(let source, _)),
             .karaoke(.open(let source, _)):
            return source
        case .playlist(.open(let sources, _)): return sources.first
        case .playlist(.openSaved(let sources, let index, _)):
            return sources.indices.contains(index) ? sources[index] : nil
        default: return nil
        }
    }
}
