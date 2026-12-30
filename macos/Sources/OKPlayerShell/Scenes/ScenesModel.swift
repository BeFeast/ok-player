import Foundation
import Observation

@MainActor @Observable
final class ScenesModel {
    typealias Refine = @Sendable (SceneExcerpt, String?) async -> SceneIntelligence.Refinement

    private let readPlayback: () -> ScenePlayback?
    private let send: (Command) -> Bool
    private let verify: (SceneSelection) -> Bool
    private let refine: Refine
    @ObservationIgnored private(set) var work: Task<Void, Never>?
    private(set) var revision: UInt64 = 0
    private var request: SceneRequest?
    private var activeSegment: UInt64?
    private(set) var citations: [SceneCitation] = []
    private(set) var status = ""
    private(set) var detail = ""
    private(set) var isBusy = false
    private(set) var canRead = false
    private(set) var canReplay = false
    var query = "" {
        didSet {
            if query != oldValue && request != nil { clear() }
        }
    }

    init(readPlayback: @escaping () -> ScenePlayback?, send: @escaping (Command) -> Bool,
         verify: @escaping (SceneSelection) -> Bool = { _ in true },
         refine: @escaping Refine = { excerpt, query in await SceneIntelligence.refine(excerpt, query: query) }) {
        self.readPlayback = readPlayback
        self.send = send
        self.verify = verify
        self.refine = refine
        refresh()
    }

    private static let guidance = "Find words or a described event in subtitles up to the playhead."
    private static let unavailable = "Select an external SRT, ASS or LRC file as the primary subtitle track."

    func refresh() {
        let current = readPlayback()
        canRead = current != nil
        if activeSegment != current?.segment || request.map({ current?.stillCovers($0.playback) != true }) == true {
            activeSegment = current?.segment
            clear()
            query = ""
        }
        if status.isEmpty { status = canRead ? Self.guidance : Self.unavailable }
    }

    func clear() {
        revision &+= 1
        work?.cancel()
        work = nil
        request = nil
        citations = []
        detail = ""
        isBusy = false
        canReplay = false
        status = canRead ? Self.guidance : Self.unavailable
    }

    func search() {
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { clear(); return }
        guard text.utf8.count <= 2048 else {
            clear()
            status = "Try a shorter phrase."
            return
        }
        run(query: text)
    }

    func recap() { run(query: nil) }

    private func run(query: String?) {
        refresh()
        clear()
        guard let playback = readPlayback(), verify(playback.selection) else { status = Self.unavailable; return }
        let input = SceneRequest(playback: playback, query: query)
        request = input
        if query == nil && playback.since >= playback.position {
            status = "No continuous playback recorded yet. Play a few lines or go back 30 seconds."
            canReplay = playback.position > 0
            return
        }
        let token = revision
        isBusy = true
        status = "Reading local subtitles…"
        work = Task.detached(priority: .utility) { [weak self, refine] in
            guard !Task.isCancelled else { return }
            guard let excerpt = try? input.read() else {
                await self?.failed(token)
                return
            }
            guard !Task.isCancelled else { return }
            let enhance = query == nil ? excerpt.lines.count > 3 : !excerpt.lines.isEmpty && excerpt.picks.count < 3
            // Show the Rust result before starting either local model.
            guard await self?.present(excerpt, token: token, pending: enhance) == true, enhance else { return }
            let result = await refine(excerpt, query)
            guard !Task.isCancelled else { return }
            _ = await self?.present(excerpt, token: token, pending: false, refinement: result)
        }
    }

    private func valid(_ token: UInt64) -> Bool {
        guard revision == token, let request else { return false }
        guard readPlayback()?.stillCovers(request.playback) == true, verify(request.playback.selection) else {
            clear()
            query = ""
            status = "Playback or subtitles changed. Try again."
            return false
        }
        return true
    }

    private func failed(_ token: UInt64) {
        guard valid(token) else { return }
        isBusy = false
        status = "No readable timed text. Choose a local UTF-8 SRT, ASS or LRC file up to 8 MB."
    }

    private func present(_ excerpt: SceneExcerpt, token: UInt64, pending: Bool,
                         refinement: SceneIntelligence.Refinement = .unavailable) -> Bool {
        guard valid(token), let request else { return false }
        let recap = request.query == nil
        let picks: [SceneExcerpt.Pick]
        let method: String
        switch refinement {
        case .unavailable:
            picks = excerpt.picks
            method = recap ? "Selected quotes" : "Word search only"
        case .meaning(let ranked):
            picks = ranked
            method = "Words and on-device sentence embeddings"
        case .highlights(let selected):
            picks = selected
            method = "Quotes selected by Apple Intelligence"
        }
        citations = excerpt.citations(for: picks)
        isBusy = pending
        let cutoff = Self.time(request.playback.position)
        let start = Self.time(max(request.playback.since, request.playback.position - 120))
        let scope = recap ? "\(start) – \(cutoff)" : "Through \(cutoff)"
        var notes = [scope, method]
        if excerpt.lyrics { notes.append("Lyrics by start time") }
        if excerpt.truncated { notes.append("Recent lines only") }
        detail = notes.joined(separator: "  ·  ")
        if pending {
            status = recap ? "Selecting highlights on this Mac…" : "Checking for similar meanings on this Mac…"
        } else if recap && excerpt.lyrics {
            status = "These lyrics lack end times. Search by words or go back 30 seconds."
        } else if citations.isEmpty {
            status = recap ? "No complete lines in the recent playback interval." : "No matching lines before the playhead."
        } else {
            status = recap ? "What did I miss?" : "Matching subtitles"
        }
        canReplay = recap && citations.isEmpty && request.playback.position > 0
        return true
    }

    func jump(to citation: SceneCitation, revision token: UInt64) -> Bool {
        guard valid(token), citations.contains(citation) else { return false }
        return seek(citation.seek)
    }

    func goBack() -> Bool {
        guard canReplay, valid(revision), let request else { return false }
        return seek(max(0, request.playback.position - 30))
    }

    private func seek(_ seconds: Double) -> Bool {
        guard send(.seek(seconds: seconds, mode: .absolute, precision: .exact)) else {
            status = "This media cannot seek to that position."
            return false
        }
        clear()
        return true
    }

    static func time(_ seconds: Double) -> String {
        Duration.seconds(seconds.rounded(.down)).formatted(.time(pattern: .hourMinuteSecond))
    }
}
