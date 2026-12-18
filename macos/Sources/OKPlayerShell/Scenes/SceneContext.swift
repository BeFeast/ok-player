import COKPCore
import Foundation

/// The session resolves the selected primary external track, including relative paths.
struct SceneSelection: Equatable, Sendable {
    let path: String
    let trackId: Int64
    let sourceGeneration: UInt64
}

struct ScenePlayback: Equatable, Sendable {
    let selection: SceneSelection
    let delay: Double
    let privateSession: Bool
    let position: Double
    let since: Double
    let segment: UInt64

    func stillCovers(_ request: ScenePlayback) -> Bool {
        selection == request.selection && privateSession == request.privateSession
            && delay == request.delay && segment == request.segment && position >= request.position
    }
}

/// Sample the app's already-drained snapshots, including while the window is
/// closed. Retain only times and the active selection, never subtitle text.
struct SceneTimeline {
    private(set) var current: ScenePlayback?
    private var segment: UInt64 = 0
    private var lastUpdate: TimeInterval = 0
    private var wasPlaying = false

    mutating func record(selection: SceneSelection?, snapshot: SessionSnapshot, privateSession: Bool,
                         now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        guard let selection, snapshot.status == .playing || snapshot.status == .paused,
              let position = snapshot.timePos, position.isFinite, position >= 0,
              snapshot.subtitleDelay.isFinite else {
            current = nil
            return
        }
        let elapsed = now - lastUpdate
        var since = position
        if let previous = current, previous.selection == selection,
           previous.privateSession == privateSession, previous.delay == snapshot.subtitleDelay,
           position >= previous.position,
           position == previous.position || (wasPlaying && (0...2).contains(elapsed)
                && position - previous.position <= elapsed * (snapshot.speed ?? 1) + 0.35) {
            since = previous.since
        } else {
            segment &+= 1
        }
        if current?.position != position || current?.segment != segment || !wasPlaying { lastUpdate = now }
        wasPlaying = snapshot.status == .playing && !snapshot.buffering
        current = ScenePlayback(selection: selection, delay: snapshot.subtitleDelay,
                                privateSession: privateSession, position: position, since: since, segment: segment)
    }
}

struct SceneRequest: Sendable {
    let playback: ScenePlayback
    /// A missing query asks Rust for a restricted, extractive recap.
    let query: String?

    func read() throws -> SceneExcerpt {
        let path = playback.selection.path
        guard !path.utf8.contains(0), query?.utf8.contains(0) != true else { throw CocoaError(.fileReadCorruptFile) }
        return try path.withCString { file in
            func load(_ text: UnsafePointer<CChar>?) throws -> SceneExcerpt {
                let since = query == nil ? playback.since : 0
                let raw = okp_scene_context(file, playback.position, playback.delay, since, text)
                // SessionClient.decode releases the Rust allocation, including on decoding failure.
                return try SessionClient.decode(SceneExcerpt.self, from: raw)
            }
            if let query { return try query.withCString { try load($0) } }
            return try load(nil)
        }
    }
}

struct SceneExcerpt: Decodable, Sendable {
    struct Line: Decodable, Sendable {
        let startSeconds: Double
        let endSeconds: Double?
        let seekSeconds: Double
        let text: String
    }

    struct Pick: Decodable, Sendable, Equatable {
        enum Kind: String, Decodable, Sendable {
            case phrase, words, quote, semantic

            var title: String {
                switch self {
                case .phrase: "Phrase"
                case .words: "All words"
                case .quote: "Quote"
                case .semantic: "Similar meaning"
                }
            }
        }
        let first: Int
        let last: Int
        let kind: Kind
    }

    let lines: [Line]
    let picks: [Pick]
    let truncated: Bool
    let lyrics: Bool

    func citations(for choices: [Pick]) -> [SceneCitation] {
        choices.compactMap { pick in
            guard lines.indices.contains(pick.first), lines.indices.contains(pick.last),
                  pick.first <= pick.last else { return nil }
            let range = lines[pick.first...pick.last]
            return SceneCitation(id: pick.first, kind: pick.kind, start: lines[pick.first].startSeconds,
                                 end: range.compactMap(\.endSeconds).max(), seek: lines[pick.first].seekSeconds,
                                 text: range.map(\.text).joined(separator: "\n"))
        }
    }
}

struct SceneCitation: Identifiable, Equatable, Sendable {
    let id: Int
    let kind: SceneExcerpt.Pick.Kind
    let start: Double
    let end: Double?
    let seek: Double
    let text: String
}
