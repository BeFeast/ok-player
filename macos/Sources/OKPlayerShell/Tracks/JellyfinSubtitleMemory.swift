import CryptoKit
import Foundation

/// A Direct Play address is new on every open and never enters History, so the subtitles chosen
/// for a Jellyfin film are kept here, under a digest of the account and the film. The server's
/// tracks arrive one by one after the film has begun; a choice the viewer makes meanwhile wins.
///
/// Kept is what the viewer asked for, once the player has it. The tracks and the delay of a
/// snapshot also change when a file ends, closes or loads once more, which is nobody's choice.
@MainActor
final class JellyfinSubtitleMemory {
    enum Pick: Codable, Equatable {
        case off
        case sidecar(index: Int32, language: String)
        case embedded(id: Int64, language: String?)
    }

    struct Choice: Codable, Equatable {
        var pick: Pick?
        var delay = 0.0
        var used = Date()
    }

    /// What the viewer asked the player for.
    enum Request: Equatable {
        /// A track, or Off.
        case track(Int64?)
        case file(String)
        case delay
    }

    /// What plays now, as the session reports it.
    struct Playing {
        var snapshot: SessionSnapshot
        /// The first subtitle on the screen, not the second one, and its file.
        var selected: Int64?
        var selectedFile: String?
        /// The server's tracks that were handed to the player.
        var sidecars: [JellyfinSubtitleFile]
        /// What the open film says of its subtitles; nil until that is known.
        var listing: JellyfinSubtitleReply?
        /// The server's tracks that could not be loaded.
        var failed: Set<Int32> = []
        /// The delay asked for, which the snapshot shows a moment later.
        var delay = 0.0
        /// The digest of the account and the film; nil in a private session.
        var film: String?
        /// The language list of Settings, such as `ru,rus`.
        var preferred: String?
    }

    static let limit = 1000
    static let largestFile = 1 << 20
    /// Where the choices are kept; nil keeps them until the player quits.
    var file: URL? { didSet { if file != oldValue { choices = nil } } }
    private var choices: [String: Choice]?

    private var location: String?
    /// The history was cleared while this film was open.
    private var cleared = false
    /// What to begin with is known: the choice on the film's page, the remembered one or the
    /// language of Settings, in this order.
    private var ready = false
    /// The viewer has asked for a subtitle, or for a delay, in this playback.
    private var decided = false
    private var delayed = false
    private var wanted: Pick?
    private var languages: [String] = []
    private var asked: (request: Request, film: String)?
    private var askedDelay: (seconds: Double, film: String)?

    nonisolated static func digest(account: String, item: String, version: String?) -> String {
        SHA256.hash(data: Data([account, item, version ?? ""].joined(separator: "\n").utf8))
            .map { String(format: "%02x", $0) }.joined()
    }

    func choice(for film: String) -> Choice? { load()[film] }

    /// The viewer asked for something, and the session took it. Subtitles end the wait for the
    /// server's tracks.
    func asked(for request: Request, _ now: Playing, send: (Command) -> Bool) {
        guard let source = now.snapshot.source, source.isJellyfinStream else { return }
        if location != source.location { begin(at: source.location) }
        if request == .delay {
            delayed = true
            askedDelay = now.film.map { (now.delay, $0) }
        } else {
            decided = true
            wanted = nil
            languages = []
            asked = now.film.map { (request, $0) }
        }
        observe(now, send: send)
    }

    /// The film that is open goes on as it is and is kept again once it is opened anew.
    /// False when the choices are still on the disk.
    func clear() -> Bool {
        choices = [:]
        cleared = true
        guard let file, FileManager.default.fileExists(atPath: file.path) else { return true }
        return (try? FileManager.default.removeItem(at: file)) != nil || (try? Data("{}".utf8).write(to: file)) != nil
    }

    func observe(_ now: Playing, send: (Command) -> Bool) {
        let snapshot = now.snapshot
        guard let source = snapshot.source, source.isJellyfinStream else { location = nil; return }
        guard snapshot.status == .playing || snapshot.status == .paused else { return }
        if location != source.location { begin(at: source.location) }
        prepare(now, send: send)
        restore(now, send: send)
        confirm(now)
    }

    private func begin(at source: String) {
        location = source
        cleared = false
        ready = false
        decided = false
        delayed = false
        wanted = nil
        languages = []
        asked = nil
        askedDelay = nil
    }

    private func prepare(_ now: Playing, send: (Command) -> Bool) {
        guard !ready, let listing = now.listing else { return }
        ready = true
        let known = now.film.flatMap(choice)
        if !delayed, let known, known.delay != 0 { _ = send(.setSubtitleDelay(seconds: known.delay)) }
        guard !decided else { return }
        if let chosen = listing.chosen {
            // The player has it. It is the viewer's own choice, so it is kept like one.
            let request: Request = switch chosen {
            case .off: .track(nil)
            case .track(let id): .track(id)
            case .file(let path, _, _): .file(path)
            }
            asked = now.film.map { (request, $0) }
            return
        }
        wanted = known?.pick
        languages = wanted == nil ? Self.codes(now.preferred) : []
    }

    private static func codes(_ list: String?) -> [String] {
        list?.lowercased().split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) } ?? []
    }

    /// `en-US` is `en`; nil for a track that names no language.
    private static func language(_ track: Track?) -> String? {
        let code = track?.lang?.lowercased().split(whereSeparator: { "-_".contains($0) }).first.map(String.init)
        return code.flatMap { ["und", "zxx", "mis", "mul", "qaa"].contains($0) ? nil : $0 }
    }

    private func restore(_ now: Playing, send: (Command) -> Bool) {
        /// The player selects the track it has from this file; it loads none twice.
        func select(_ sidecar: JellyfinSubtitleFile) {
            wanted = nil
            languages = []
            if now.selectedFile != sidecar.url.path { _ = send(.addSubtitle(path: sidecar.url.path)) }
        }
        switch wanted {
        case .off?:
            wanted = nil
            if now.selected != nil { _ = send(.selectTrack(kind: .subtitle, id: nil)) }
        case .embedded(let id, let language)?:
            wanted = nil
            let there = now.snapshot.tracks.contains {
                $0.kind == .subtitle && !$0.external && $0.id == id && $0.lang == language
            }
            if there, now.selected != id { _ = send(.selectTrack(kind: .subtitle, id: id)) }
        case .sidecar(let index, let language)?:
            if let there = now.sidecars.first(where: { $0.index == index && $0.language == language }) { select(there) }
        case nil:
            guard !languages.isEmpty else { return }
            if let selected = now.selected {
                // The film's own track gives way only when it is known to be in another language. In a
                // row of a playlist or a folder it may be the viewer's, carried on from the row before.
                let track = now.snapshot.tracks.first { $0.kind == .subtitle && $0.id == selected }
                guard now.film != nil, let own = Self.language(track), !languages.contains(own) else { languages = []; return }
            }
            // They arrive one by one, so the best is known before it is there. Without a list it is
            // the best of those that are there.
            let tracks = now.listing?.tracks ?? now.sidecars.map { JellyfinSubtitleTrack(index: $0.index, language: $0.language) }
            // A forced one has no dialogue, so it does not replace a track that is on.
            let last = now.selected == nil ? 2 : 1
            let best = tracks.filter { languages.contains($0.language) && !now.failed.contains($0.index) && $0.rank <= last }
                .min { ($0.rank, $0.index) < ($1.rank, $1.index) }
            if let best, let there = now.sidecars.first(where: { $0.index == best.index }) { select(there) }
        }
    }

    /// Keep what was asked for when the player has it, once.
    private func confirm(_ now: Playing) {
        if let (request, film) = asked {
            let taken: Bool
            switch request {
            case .track(let id): taken = now.selected == id
            case .file(let path): taken = now.selectedFile == path
            case .delay: taken = false
            }
            if taken || film != now.film { asked = nil }
            if taken, film == now.film, let pick = Self.pick(in: now) { keep(film) { $0.pick = pick } }
        }
        if let (seconds, film) = askedDelay {
            let taken = abs(now.snapshot.subtitleDelay - seconds) < 0.0005
            if taken || film != now.film { askedDelay = nil }
            if taken, film == now.film { keep(film) { $0.delay = seconds } }
        }
    }

    /// nil for a file added by hand, which is not there the next time.
    private static func pick(in now: Playing) -> Pick? {
        guard let selected = now.selected else { return .off }
        guard let track = now.snapshot.tracks.first(where: { $0.kind == .subtitle && $0.id == selected }) else { return nil }
        guard track.external else { return .embedded(id: selected, language: track.lang) }
        if case .file(let path, let index, let language)? = now.listing?.chosen, path == now.selectedFile {
            return .sidecar(index: index, language: language)
        }
        return now.sidecars.first { $0.url.path == now.selectedFile }.map { .sidecar(index: $0.index, language: $0.language) }
    }

    private func load() -> [String: Choice] {
        if let choices { return choices }
        var saved: [String: Choice] = [:]
        if let file, let reader = try? FileHandle(forReadingFrom: file) {
            defer { try? reader.close() }
            if let data = try? reader.read(upToCount: Self.largestFile + 1), data.count <= Self.largestFile {
                saved = (try? JSONDecoder().decode([String: Choice].self, from: data)) ?? [:]
            }
        }
        choices = saved
        return saved
    }

    private func keep(_ film: String, _ change: (inout Choice) -> Void) {
        guard !cleared else { return }
        var all = load()
        var choice = all[film] ?? Choice()
        let before = choice
        change(&choice)
        guard choice != before else { return }
        choice.used = Date()
        all[film] = choice
        if all.count > Self.limit, let oldest = all.min(by: { $0.value.used < $1.value.used }) {
            all[oldest.key] = nil
        }
        choices = all
        guard let file, let data = try? JSONEncoder().encode(all) else { return }
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: file, options: .atomic)
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
    }
}

extension Command {
    /// The subtitles or the delay this command asks for, whoever sends it.
    var subtitleRequest: JellyfinSubtitleMemory.Request? {
        switch self {
        case .selectTrack(.subtitle, let id): return .track(id)
        case .addSubtitle(let path): return .file(path)
        case .setSubtitleDelay, .invokeCommand(TrackMenus.delayForward), .invokeCommand(TrackMenus.delayBack),
             .subtitles(.syncCue), .subtitles(.undoCueSync): return .delay
        default: return nil
        }
    }
}

extension PlayerApp {
    /// Every command of this app comes by here: menus, keys, Settings, Get Subtitles and phones.
    func followSubtitleCommands(of client: SessionClient) {
        client.onCommand = { [weak self] command, result in
            guard command.subtitleRequest != nil else { return }
            MainActor.assumeIsolated { self?.subtitleCommand(command, result) }
        }
    }

    @MainActor private func subtitleCommand(_ command: Command, _ result: DispatchResult) {
        guard !restoringSubtitles, let request = command.subtitleRequest else { return }
        switch result {
        case .accepted, .applied, .noOp, .subtitles(.done), .subtitles(.unchanged): updateJellyfinSubtitles(after: request)
        default: break
        }
    }

    /// The session or the preloader moved, or the viewer asked for something: give the film its
    /// subtitles, or keep them.
    @MainActor func updateJellyfinSubtitles(after request: JellyfinSubtitleMemory.Request? = nil) {
        guard let client, let source = client.store.snapshot.source, source.isJellyfinStream,
              case .tracks(let tracks)? = client.query(.tracks),
              case .subtitleSettings(let settings)? = client.query(.subtitleSettings),
              case .sceneSelection(let path, let track, _)? = client.query(.sceneSelection) else { return }
        let selected = tracks.subtitles.first(where: \.selected)?.id
        let status = client.store.snapshot.status
        let listing = status != .playing && status != .paused ? nil
            : jellyfinSubtitleListing.reply(for: source.location) { [weak self] in self?.updateJellyfinSubtitles() }
        jellyfinSubtitlePreloader.onFailure = { [weak self] in self?.updateJellyfinSubtitles() }
        let now = JellyfinSubtitleMemory.Playing(
            snapshot: client.store.snapshot, selected: selected, selectedFile: track == selected ? path : nil,
            sidecars: jellyfinSubtitleFiles.sidecars(at: source.location), listing: listing,
            failed: jellyfinSubtitlePreloader.failed, delay: tracks.subtitleDelay.value,
            film: client.store.privateSession ? nil : jellyfinLibrary.subtitleKey(for: source),
            preferred: settings.defaultLanguage
        )
        let send: (Command) -> Bool = { [weak self] command in
            self?.restoringSubtitles = true
            defer { self?.restoringSubtitles = false }
            if case .accepted = client.dispatch(command) { return true }
            return false
        }
        if let request {
            jellyfinSubtitleMemory.asked(for: request, now, send: send)
        } else {
            jellyfinSubtitleMemory.observe(now, send: send)
        }
    }
}
