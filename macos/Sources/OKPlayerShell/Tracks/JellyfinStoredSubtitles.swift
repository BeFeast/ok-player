import Foundation

/// The subtitles that the viewer added to a Jellyfin film, found or had made for it, kept on this Mac for the
/// next time it opens (#1879). The core owns the files and the rules. This hands over what was added, and gives
/// the film what was kept.
@MainActor
final class JellyfinStoredSubtitles {
    struct Edition: Equatable, Sendable {
        let account, item, edition: String
        var wire: [String: String] { ["account": account, "item": item, "edition": edition] }
    }

    struct File: Decodable, Equatable, Sendable {
        let id, path, label, language: String
    }

    enum Origin: String, Sendable { case added, found, scribe }

    /// `ask` answers off the main thread, one request after the other. `now` answers at once: it only ends an
    /// opening, and one that still waits for the disk hears of it.
    struct Store {
        var open: (Edition, UInt64) async -> [File]
        var keep: (UInt64, String, Origin, String) async -> File?
        var close: (UInt64) -> Void
    }

    private struct Opening: Equatable {
        let number: UInt64
        let film: String
        let location: String
    }

    private let store: Store
    /// The engine reads a file on its own thread and says nothing of one that it cannot read.
    private let patience: Duration
    private var opening: Opening?
    private var hasAnswered = false
    /// Kept files that the film does not have yet, and those that the engine is still reading.
    private var toAdd: [File] = []
    private var awaited: Set<String> = []
    /// What the viewer has added to this opening, until the engine has it.
    private var added: Set<String> = []
    /// The same while nobody can say yet whose film it is.
    private var early: (opening: UInt64, paths: Set<String>)?
    private var copies: [String: [String: String]] = [:]
    private var known: [String: (origin: Origin, language: String)] = [:]

    init(store: Store, patience: Duration = .seconds(5)) {
        self.store = store
        self.patience = patience
    }

    /// Where a file comes from, told before it is added. Any other was the viewer's own.
    func comes(_ url: URL, from origin: Origin, language: String) { known[url.path] = (origin, language) }

    /// The film may still get the subtitle that was on the last time.
    func isPending(_ playback: JellyfinSubtitlePlayback, film: JellyfinSubtitleMemory.Film) -> Bool {
        guard case .film(let key) = film, !playback.privateSession else { return false }
        guard opening == Opening(number: playback.opening, film: key, location: playback.location) else { return true }
        return !hasAnswered || !toAdd.isEmpty || !awaited.isEmpty
    }

    /// The rules know an added file by its copy, so that it is the same one the next time.
    func named(_ tracks: [JellyfinSubtitlePlayback.OpenTrack], film: JellyfinSubtitleMemory.Film)
        -> [JellyfinSubtitlePlayback.OpenTrack] {
        guard case .film(let key) = film, let copies = copies[key] else { return tracks }
        return tracks.map { track in
            guard let file = track.file, let copy = copies[file] else { return track }
            return .init(id: track.id, language: track.language, rank: track.rank, file: copy)
        }
    }

    /// The viewer added `path`, and the player took it. Only in public: `playback` says so.
    func wasAdded(_ path: String, playback: JellyfinSubtitlePlayback) {
        guard !playback.privateSession else { early = nil; return }
        if opening?.number == playback.opening { added.insert(path); return }
        early = (playback.opening, (early?.opening == playback.opening ? early?.paths ?? [] : []).union([path]))
    }

    /// With each change of what plays. `add` hands a kept file to the player, which answers nil when it cannot
    /// take one yet. `chosen` is called when the subtitle that is on has got its copy.
    func follow(_ playback: JellyfinSubtitlePlayback, film: JellyfinSubtitleMemory.Film, edition: Edition?,
                serverFiles: Set<String>, add: @escaping (File) -> Bool?, changed: @escaping () -> Void,
                chosen: @escaping (String) -> Void) {
        guard case .film(let key) = film, let edition, !playback.privateSession else {
            // Unknown for a moment, as while the content policy is applied: the opening goes on.
            if playback.privateSession || film == .nobody { early = nil }
            if playback.privateSession || film == .nobody || opening?.number != playback.opening { close() }
            return
        }
        let now = Opening(number: playback.opening, film: key, location: playback.location)
        if opening != now {
            close()
            opening = now
            if let early, early.opening == now.number { added = early.paths }
            early = nil
            Task { [weak self, store] in
                let files = await store.open(edition, now.number)
                guard let self, opening == now else { store.close(now.number); return }
                hasAnswered = true
                toAdd = files
                changed()
            }
            return
        }
        guard hasAnswered else { return }
        let here = Set(playback.tracks.compactMap(\.file))
        let same = Set(named(playback.tracks, film: film).compactMap(\.file))
        awaited.subtract(here)
        while let file = toAdd.first {
            // The player has the file itself, from where the viewer added it.
            if !same.contains(file.path) {
                guard let taken = add(file) else { return }
                if taken { wait(for: file.path, in: now, changed) }
            }
            toAdd.removeFirst()
        }
        for path in added.intersection(here) {
            added.remove(path)
            // Also one that was added before: its text can be another one by now.
            guard !serverFiles.contains(path) else { continue }
            let (origin, language) = known.removeValue(forKey: path) ?? (.added, "")
            Task { [weak self, store] in
                guard let file = await store.keep(now.number, path, origin, language),
                      let self, opening == now else { return }
                copies[key, default: [:]][path] = file.path
                chosen(path)
            }
        }
    }

    private func wait(for path: String, in turn: Opening, _ changed: @escaping () -> Void) {
        awaited.insert(path)
        Task { [weak self, patience] in
            try? await Task.sleep(for: patience)
            guard let self, opening == turn, awaited.remove(path) != nil else { return }
            changed()
        }
    }

    /// The film is gone, or a private session has begun. Nothing that is on its way is kept any more.
    func close() {
        if let opening { store.close(opening.number) }
        opening = nil
        hasAnswered = false
        toAdd = []
        awaited = []
        added = []
    }

    /// The files are gone, with the history or with the account.
    func forget() {
        close()
        early = nil
        copies = [:]
        known = [:]
    }
}

extension JellyfinSubtitleMemory {
    private struct Files: Decodable { let files: [JellyfinStoredSubtitles.File]? }
    private struct Kept: Decodable { let file: JellyfinStoredSubtitles.File? }

    /// `memory` has another store once the folders of the app are known.
    static func store(of memory: JellyfinSubtitleMemory) -> JellyfinStoredSubtitles.Store {
        .init(
            open: { [weak memory] edition, opening in
                let reply: Files? = await memory?.offMain([
                    "operation": "open_stored", "film": edition.wire, "opening": opening, "private_session": false,
                ])
                return reply?.files ?? []
            },
            keep: { [weak memory] opening, path, origin, language in
                let reply: Kept? = await memory?.offMain([
                    "operation": "store_external", "opening": opening, "path": path, "origin": origin.rawValue,
                    "language": language, "private_session": false,
                ])
                return reply?.file
            },
            close: { [weak memory] in memory?.closeStored($0) }
        )
    }
}
