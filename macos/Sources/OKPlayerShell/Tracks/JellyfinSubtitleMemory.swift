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
        /// Of the track, as with the server's; nil for the full text, and when nothing is known.
        var rank: Int?
        var delay = 0.0
        var used = Date()
    }

    /// Whose choices these are.
    enum Film: Equatable {
        /// Not known yet, so nothing is decided.
        case unknown
        /// A private session, or a server that does not name its accounts: nothing is read or kept.
        case nobody
        /// The digest of the account, the film and its edition.
        case film(String)

        var key: String? { if case .film(let key) = self { key } else { nil } }
    }

    /// What the next episode takes over from this one. Never the delay.
    private enum Habit: Equatable {
        case off
        case language(String, embedded: Bool, rank: Int)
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
        /// The number of this opening: a row of a playlist opens again at the same address.
        var opening: UInt64 = 0
        /// The first subtitle on the screen, not the second one, and its file.
        var selected: Int64?
        var selectedFile: String?
        /// The server's tracks that were handed to the player.
        var sidecars: [JellyfinSubtitleFile]
        /// What the open film says of its subtitles; nil until that is known.
        var listing: JellyfinSubtitleReply?
        /// The server's tracks are being handed to the player.
        var loads = true
        /// The server's tracks that could not be loaded.
        var failed: Set<Int32> = []
        /// The track that is on, or Off, is the viewer's: the session carried it on from the row
        /// of the queue before.
        var carried = false
        /// The rows of one queue have the same one: the language goes along them.
        var run: UInt64 = 0
        /// The delay asked for, which the snapshot shows a moment later.
        var delay = 0.0
        var film: Film
        /// The language list of Settings, such as `ru,rus`.
        var preferred: String?

        /// The session is asked what is on, and the snapshot can be a moment older. Whose track that
        /// is becomes known with the next one.
        var knowsSelected: Bool { selected == nil || snapshot.tracks.contains { $0.kind == .subtitle && $0.id == selected } }
    }

    static let limit = 1000
    /// The rank of a forced track.
    private static let forced = 2
    static let largestFile = 1 << 20
    /// Where the choices are kept; nil keeps them until the player quits.
    var file: URL? { didSet { if file != oldValue { choices = nil } } }
    private var choices: [String: Choice]?

    private var location: String?
    private var opening: UInt64 = 0
    private var run: UInt64 = 0
    /// The history was cleared while this film was open.
    private var cleared = false
    /// What to begin with is known: the choice on the film's page, the remembered one or the
    /// language of Settings, in this order.
    private var ready = false
    /// The viewer has asked for a subtitle, or for a delay, in this playback.
    private var decided = false
    private var delayed = false
    /// The server's track chosen on the page, which the player does not have yet.
    private var missing: (index: Int32, language: String)?
    private var wanted: Pick?
    private var languages: [String] = []
    /// The language of the episode before, which goes before that of Settings.
    private var inherited: (language: String, embedded: Bool)?
    /// The rank of the track that is looked for, or that the viewer had in the episode before.
    private var like = 0
    private var asked: Request?
    private var askedDelay: Double?
    private var habit: Habit?
    private var following: (location: String, habit: Habit?)?

    nonisolated static func digest(account: String, item: String, version: String?) -> String {
        SHA256.hash(data: Data([account, item, version ?? ""].joined(separator: "\n").utf8))
            .map { String(format: "%02x", $0) }.joined()
    }

    func choice(for film: String) -> Choice? { load()[film] }

    /// The viewer asked for something, and the session took it. Subtitles end the wait for the
    /// server's tracks.
    func asked(for request: Request, _ now: Playing, send: (Command) -> Bool) {
        guard let source = now.snapshot.source, source.isJellyfinStream else { return }
        begin(now, at: source.location)
        if request == .delay {
            delayed = true
            askedDelay = now.delay
        } else {
            decided = true
            stopLooking()
            asked = request
        }
        observe(now, send: send)
    }

    /// The film that is open goes on as it is and is kept again once it is opened anew.
    /// False when the choices are still on the disk.
    func clear() -> Bool {
        choices = [:]
        cleared = true
        habit = nil
        following = nil
        guard let file, FileManager.default.fileExists(atPath: file.path) else { return true }
        return (try? FileManager.default.removeItem(at: file)) != nil || (try? Data("{}".utf8).write(to: file)) != nil
    }

    func observe(_ now: Playing, send: (Command) -> Bool) {
        let snapshot = now.snapshot
        guard let source = snapshot.source, source.isJellyfinStream else { location = nil; return }
        guard snapshot.status == .playing || snapshot.status == .paused else { return }
        begin(now, at: source.location)
        guard now.knowsSelected else { return }
        prepare(now, send: send)
        restore(now, send: send)
        confirm(now)
    }

    /// `command` can take the film away: what was asked for is kept while the player still has it.
    /// `playing` asks the player, which can take a moment, so only when something is not kept yet.
    func settle(before command: Command, _ playing: () -> Playing?) {
        guard location != nil, asked != nil || askedDelay != nil, command.leavesFilm, let now = playing(),
              location == now.snapshot.source?.location, opening == now.opening, now.knowsSelected else { return }
        confirm(now)
    }

    /// The next episode opens at `source`: it takes over the language, or Off, of this one.
    func follow(at source: String) { following = (source, habit) }

    private func stopLooking() {
        missing = nil
        wanted = nil
        languages = []
        inherited = nil
        like = 0
    }

    private func begin(_ now: Playing, at source: String) {
        guard location != source || opening != now.opening else { return }
        opening = now.opening
        let before = following
        following = nil
        // A step along the queue takes over the language, or Off, as the offer of an episode does.
        if before?.location == source { habit = before?.habit } else if run != now.run { habit = nil }
        run = now.run
        location = source
        cleared = false
        ready = false
        decided = false
        delayed = false
        stopLooking()
        asked = nil
        askedDelay = nil
    }

    private func prepare(_ now: Playing, send: (Command) -> Bool) {
        guard !ready, let listing = now.listing, now.film != .unknown else { return }
        ready = true
        if now.film == .nobody { habit = nil }
        let known = now.film.key.flatMap(choice)
        if !delayed, let known, known.delay != 0 { _ = send(.setSubtitleDelay(seconds: known.delay)) }
        guard !decided else { return }
        // The player has it, but for the last one. It is the viewer's own choice, so it is kept
        // like one.
        switch listing.chosen {
        case .off?: asked = .track(nil)
        case .track(let id)?: asked = .track(id)
        case .file(let path, _, _)?: asked = .file(path)
        case .missing(let index, let language)?: missing = (index, language)
        case nil: remember(now)
        }
    }

    /// What to begin with when nothing was chosen on the page.
    private func remember(_ now: Playing) {
        let known = now.film.key.flatMap(choice)
        languages = now.preferred?.split(separator: ",").compactMap { Self.language(String($0)) } ?? []
        if let pick = known?.pick {
            wanted = pick
            like = known?.rank ?? 0
            habit = switch pick {
            case .off: .off
            case .sidecar(_, let language): Self.language(language).map { .language($0, embedded: false, rank: like) }
            case .embedded(_, let language): Self.language(language).map { .language($0, embedded: true, rank: like) }
            }
            return
        }
        if now.carried { stopLooking(); return }
        switch habit {
        case .off?: wanted = .off
        case .language(let language, let embedded, let rank)?: (inherited, like) = ((language, embedded), rank)
        case nil: break
        }
    }

    /// One name for `en-US`, `en` and `eng`; nil when no language is named.
    private static func language(_ tag: String?) -> String? {
        let code = tag?.lowercased().trimmingCharacters(in: .whitespaces).split(whereSeparator: { "-_".contains($0) }).first.map(String.init)
        guard let code, !["und", "zxx", "mis", "mul", "qaa"].contains(code) else { return nil }
        // The older three-letter names, which files and servers still use.
        let older = ["fre": "fra", "ger": "deu", "dut": "nld", "gre": "ell", "chi": "zho", "cze": "ces", "rum": "ron",
                     "per": "fas", "slo": "slk", "ice": "isl", "arm": "hye", "geo": "kat", "may": "msa", "mac": "mkd", "iw": "heb"]
        return older[code] ?? Locale.LanguageCode(code).identifier(.alpha3) ?? code
    }

    /// The best of the server's tracks in one of these languages. They arrive one by one, so it is
    /// known before it is there. Without a list, or when nothing loads them, it is the best of those
    /// that are there.
    private static func best(_ languages: [String], like: Int, in now: Playing) -> JellyfinSubtitleTrack? {
        let tracks = now.listing?.tracks ?? now.sidecars.map { JellyfinSubtitleTrack(index: $0.index, language: $0.language) }
        let there = Set(now.sidecars.map(\.index))
        return tracks.filter { language($0.language).map(languages.contains) == true && !now.failed.contains($0.index) }
            .filter { (now.loads || there.contains($0.index)) && suits($0.rank, like: like, now) }
            .min { (order($0.rank, like: like), $0.index) < (order($1.rank, like: like), $1.index) }
    }

    /// The best of the film's own tracks in this language, the first of its kind.
    private static func bestInside(_ language: String, like: Int, in now: Playing) -> Track? {
        now.snapshot.tracks.filter { $0.kind == .subtitle && !$0.external && Self.language($0.lang) == language && suits($0.rank, like: like, now) }
            .min { order($0.rank, like: like) < order($1.rank, like: like) }
    }

    /// Of the tracks of one language the lowest goes first: the kind that the viewer had, and then
    /// the full text, the one for the hard of hearing and the forced one.
    private static func order(_ rank: Int, like: Int) -> Int { rank == like ? 0 : rank + 1 }

    /// A forced one has no dialogue, so it does not replace a track that is on. Who chose a forced
    /// one gets no other.
    private static func suits(_ rank: Int, like: Int, _ now: Playing) -> Bool {
        like == forced ? rank == forced : rank < forced || now.selected == nil
    }

    /// The kind of the track that is on. The server knows it of its own files.
    private static func rank(in now: Playing) -> Int {
        guard let track = now.snapshot.tracks.first(where: { $0.kind == .subtitle && $0.id == now.selected }) else { return 0 }
        guard track.external else { return track.rank }
        var index = now.sidecars.first { $0.url.path == now.selectedFile }?.index
        if case .file(let path, let chosen, _)? = now.listing?.chosen, path == now.selectedFile { index = chosen }
        return now.listing?.tracks?.first { $0.index == index }?.rank ?? track.rank
    }

    private func restore(_ now: Playing, send: (Command) -> Bool) {
        /// The file is handed over before the player has loaded it. Until then this is refused, and
        /// asked again when the track is reported.
        func select(_ sidecar: JellyfinSubtitleFile) {
            if now.selectedFile == sidecar.url.path || send(.subtitles(action: .restore(path: sidecar.url.path))) { stopLooking() }
        }
        /// What was remembered is not there any more: its language, and then those of Settings.
        func lost(_ language: String?, embedded: Bool) {
            wanted = nil
            inherited = Self.language(language).map { ($0, embedded) }
            restore(now, send: send)
        }
        /// Whether a track of the server can still arrive.
        func comes(_ index: Int32, _ language: String) -> Bool {
            !now.failed.contains(index) && now.listing?.tracks?.contains { $0.index == index && $0.language == language } != false
        }
        if let track = missing {
            if let there = now.sidecars.first(where: { $0.index == track.index }) {
                asked = .file(there.url.path)
                select(there)
                return
            }
            guard !now.loads || !comes(track.index, track.language) else { return }
            missing = nil
            remember(now)
        }
        switch wanted {
        case .off?:
            stopLooking()
            // Also when nothing is on: the session does not know that this is the viewer's.
            _ = send(.subtitles(action: .restore(id: nil, remembered: true)))
        case .embedded(let id, let language)?:
            let there = now.snapshot.tracks.contains {
                $0.kind == .subtitle && !$0.external && $0.id == id && $0.lang == language
            }
            guard there else { lost(language, embedded: true); return }
            stopLooking()
            _ = send(.subtitles(action: .restore(id: id, remembered: true)))
        case .sidecar(let index, let language)?:
            if let there = now.sidecars.first(where: { $0.index == index && $0.language == language }) {
                select(there)
            } else if !comes(index, language) {
                lost(language, embedded: false)
            }
        case nil:
            guard ready, inherited != nil || !languages.isEmpty else { return }
            let own = now.snapshot.tracks.first { $0.kind == .subtitle && $0.id == now.selected }.map { Self.language($0.lang) }
            if let (language, first) = inherited {
                let like = self.like
                let embedded = Self.bestInside(language, like: like, in: now)
                let served = Self.best([language], like: like, in: now)
                if own == language {
                    // The player can have begun with one of another kind.
                    let on = Self.rank(in: now)
                    if [embedded?.rank, served?.rank].compactMap({ $0 }).allSatisfy({ Self.order($0, like: like) >= Self.order(on, like: like) }) {
                        stopLooking()
                        if like == Self.forced, on != Self.forced { _ = send(.subtitles(action: .restore(id: nil))) }
                        return
                    }
                }
                let inside = embedded.map { Self.order($0.rank, like: like) } ?? .max
                let outside = served.map { Self.order($0.rank, like: like) } ?? .max
                if let embedded, inside < outside || first && inside == outside {
                    stopLooking()
                    _ = send(.subtitles(action: .restore(id: embedded.id)))
                    return
                }
                if let served {
                    if let there = now.sidecars.first(where: { $0.index == served.index }) { select(there) }
                    return
                }
                inherited = nil // this episode does not have it
                // The full text of Settings is not what the viewer reads.
                if like == Self.forced { stopLooking(); return }
            }
            // The film's own track gives way only when it is known to be in another language.
            if let own, own.map(languages.contains) != false { languages = []; return }
            if let best = Self.best(languages, like: 0, in: now), let there = now.sidecars.first(where: { $0.index == best.index }) { select(there) }
        }
    }

    /// Keep what was asked for when the player has it, once.
    private func confirm(_ now: Playing) {
        switch now.film {
        case .unknown: return
        case .nobody: (asked, askedDelay, habit) = (nil, nil, nil)
        case .film(let film):
            let taken = switch asked {
            case .track(let id)?: now.selected == id
            case .file(let path)?: now.selectedFile == path
            case .delay?, nil: false
            }
            if taken {
                asked = nil
                let track = now.snapshot.tracks.first { $0.kind == .subtitle && $0.id == now.selected }
                let rank = Self.rank(in: now)
                habit = now.selected == nil ? .off : Self.language(track?.lang).map { .language($0, embedded: track?.external == false, rank: rank) }
                if let pick = Self.pick(in: now) { keep(film) { ($0.pick, $0.rank) = (pick, rank == 0 ? nil : rank) } }
            }
            if let seconds = askedDelay, abs(now.snapshot.subtitleDelay - seconds) < 0.0005 {
                askedDelay = nil
                // The time of a file added by hand is not that of the track which comes back instead.
                if Self.pick(in: now) != nil { keep(film) { $0.delay = seconds } }
            }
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

    /// Whether something else opens with it, the film closes, or a private session begins.
    var leavesFilm: Bool {
        switch self {
        case .close, .closeForQuit, .invokeCommand("close-media"), .restoreQueue, .handleLink, .handleLaunchArgs,
             .playlist(.next), .playlist(.previous), .playlist(.jump), .history(.setPrivate(true)),
             .playlist(.libraryChanged(.signedOut)), .playlist(.libraryChanged(.privateSession)): return true
        default: return chosen != nil
        }
    }
}

extension PlayerApp {
    /// Every command of this app comes by here: menus, keys, Settings, Get Subtitles and phones.
    func followSubtitleCommands(of client: SessionClient) {
        jellyfinLibrary.nextEpisodeOpens = { [weak self] source in
            MainActor.assumeIsolated { self?.jellyfinSubtitleMemory.follow(at: source.location) }
        }
        client.beforeCommand = { [weak self] command in
            MainActor.assumeIsolated {
                self?.jellyfinSubtitleMemory.settle(before: command) { self?.jellyfinPlaying(asksPlayer: true) }
            }
        }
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
        guard let client, let now = jellyfinPlaying(asksPlayer: request != nil) else { return }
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

    /// `asksPlayer`: right after a command the session does not know yet what it did.
    @MainActor private func jellyfinPlaying(asksPlayer: Bool) -> JellyfinSubtitleMemory.Playing? {
        guard let client, let source = client.store.snapshot.source, source.isJellyfinStream,
              case .tracks(let tracks)? = client.query(.tracks),
              case .subtitleSettings(let settings)? = client.query(.subtitleSettings),
              case .sceneSelection(let path, let track, let opening, let carried, let run)? = client.query(.sceneSelection) else { return nil }
        let selected = tracks.subtitles.first(where: \.selected)?.id
        let status = client.store.snapshot.status
        let listing = status != .playing && status != .paused ? nil
            : jellyfinSubtitleListing.reply(for: source.location, opening: opening) { [weak self] in self?.updateJellyfinSubtitles() }
        jellyfinSubtitlePreloader.onFailure = { [weak self] in self?.updateJellyfinSubtitles() }
        var now = JellyfinSubtitleMemory.Playing(
            snapshot: client.store.snapshot, opening: opening, selected: selected, selectedFile: track == selected ? path : nil,
            sidecars: jellyfinSubtitleFiles.sidecars(at: source.location), listing: listing,
            loads: settings.autoLoadExternal && !client.store.privateSession,
            failed: jellyfinSubtitlePreloader.failed, carried: carried, run: run, delay: tracks.subtitleDelay.value,
            film: client.store.privateSession ? .nobody : jellyfinLibrary.subtitleFilm(listing),
            preferred: settings.defaultLanguage
        )
        if asksPlayer, now.film != .nobody, case .subtitleNow(let answer?)? = client.query(.subtitleNow), answer.sourceGeneration == opening {
            (now.selected, now.selectedFile, now.snapshot.subtitleDelay) = (answer.trackId, answer.path, answer.delay)
        }
        return now
    }
}
