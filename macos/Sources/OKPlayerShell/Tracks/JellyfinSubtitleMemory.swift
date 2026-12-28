import CryptoKit
import Foundation

/// A Direct Play address is new on every open and never enters History, so the subtitles chosen
/// for a Jellyfin film are kept here, under a digest of the film. The server's tracks arrive one
/// by one after the film has begun; a choice the viewer makes meanwhile wins.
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

    /// What plays now, as the session and the preloader report it.
    struct Playing {
        var snapshot: SessionSnapshot
        /// The first subtitle on the screen, not the second one.
        var selected: Int64?
        /// The server's tracks handed to the player, in that order.
        var sidecars: [JellyfinSubtitleTrack]
        /// The film's digest; nil in a private session.
        var film: String?
        /// The language list of Settings, such as `ru,rus`.
        var preferred: String?
    }

    static let limit = 1000
    /// Where the choices are kept; nil keeps them until the player quits.
    var file: URL? { didSet { if file != oldValue { choices = nil } } }
    private var choices: [String: Choice]?

    private var location: String?
    private var film: String?
    private var wanted: Pick?
    private var languages: [Substring] = []
    private var chosen = false
    private var delay = 0.0
    private var awaitedDelay: Double?

    static func digest(item: String, version: String?) -> String {
        SHA256.hash(data: Data("\(item)\n\(version ?? "")".utf8)).map { String(format: "%02x", $0) }.joined()
    }

    func choice(for film: String) -> Choice? { load()[film] }

    /// The viewer picked a subtitle or Off, which ends the wait for the server's tracks.
    func viewerChose() {
        chosen = true
        wanted = nil
        languages = []
    }

    /// The film that is open goes on as it is and is kept again once it is opened anew.
    func clear() {
        choices = [:]
        film = nil
        if let file { try? FileManager.default.removeItem(at: file) }
    }

    func observe(_ now: Playing, send: (Command) -> Bool) {
        let snapshot = now.snapshot
        guard let source = snapshot.source, source.isJellyfinStream else { location = nil; return }
        guard snapshot.status == .playing || snapshot.status == .paused else { return }
        if location != source.location {
            begin(now, at: source.location, send: send)
        } else if now.film != film {
            // What was seen in a private session stays out, also after it has ended.
            film = nil
        }
        restore(now, send: send)
        keep(now)
    }

    private func begin(_ now: Playing, at source: String, send: (Command) -> Bool) {
        location = source
        film = now.film
        chosen = false
        let known = film.flatMap(choice)
        wanted = known?.pick
        languages = wanted == nil ? now.preferred?.split(separator: ",") ?? [] : []
        delay = now.snapshot.subtitleDelay
        awaitedDelay = nil
        if let known, known.delay != delay, send(.setSubtitleDelay(seconds: known.delay)) {
            awaitedDelay = known.delay
        }
    }

    private func restore(_ now: Playing, send: (Command) -> Bool) {
        func select(_ id: Int64?) {
            if now.selected != id { _ = send(.selectTrack(kind: .subtitle, id: id)) }
            wanted = nil
            languages = []
        }
        switch wanted {
        case .off?:
            select(nil)
        case .embedded(let id, let language)?:
            let there = now.snapshot.tracks.contains {
                $0.kind == .subtitle && !$0.external && $0.id == id && $0.lang == language
            }
            if there { select(id) } else { wanted = nil }
        case .sidecar(let index, let language)?:
            if let track = now.sidecars.first(where: { $0.index == index && $0.language == language }),
               let id = Self.id(of: track, in: now) { select(id) }
        case nil:
            guard !languages.isEmpty else { return }
            if now.selected != nil { languages = []; return }
            let first = now.sidecars.first { languages.contains(Substring($0.language)) }
            if let first, let id = Self.id(of: first, in: now) { select(id) }
        }
    }

    private func keep(_ now: Playing) {
        if let awaited = awaitedDelay {
            guard abs(now.snapshot.subtitleDelay - awaited) < 0.0005 else { return }
            awaitedDelay = nil
            delay = now.snapshot.subtitleDelay
        }
        guard let film else { return }
        let known = choice(for: film)
        var choice = known ?? Choice()
        if chosen, let pick = Self.pick(in: now) { choice.pick = pick }
        if now.snapshot.subtitleDelay != delay {
            delay = now.snapshot.subtitleDelay
            choice.delay = delay
        }
        guard choice.pick != known?.pick || choice.delay != known?.delay ?? 0 else { return }
        choice.used = Date()
        save(choice, for: film)
    }

    private static func sidecars(in now: Playing) -> [Track] {
        now.snapshot.tracks.filter { $0.kind == .subtitle && $0.external && $0.title == "Jellyfin" }
    }

    /// The player numbers the server's tracks in the order they were handed to it.
    private static func id(of track: JellyfinSubtitleTrack, in now: Playing) -> Int64? {
        let loaded = sidecars(in: now)
        guard let place = now.sidecars.firstIndex(of: track), loaded.indices.contains(place),
              loaded[place].lang == track.language else { return nil }
        return loaded[place].id
    }

    /// nil for a file added by hand, which is not there the next time.
    private static func pick(in now: Playing) -> Pick? {
        guard let selected = now.selected else { return .off }
        guard let track = now.snapshot.tracks.first(where: { $0.kind == .subtitle && $0.id == selected }) else { return nil }
        guard track.external else { return .embedded(id: selected, language: track.lang) }
        return now.sidecars.first { id(of: $0, in: now) == selected }
            .map { .sidecar(index: $0.index, language: $0.language) }
    }

    private func load() -> [String: Choice] {
        if let choices { return choices }
        let saved = file.flatMap { try? Data(contentsOf: $0) }
            .flatMap { try? JSONDecoder().decode([String: Choice].self, from: $0) } ?? [:]
        choices = saved
        return saved
    }

    private func save(_ choice: Choice, for film: String) {
        var all = load()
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

extension PlayerApp {
    /// The session, the preloader or the viewer moved: give the film its subtitles, or keep them.
    @MainActor func updateJellyfinSubtitles(chosenByViewer: Bool = false) {
        guard let client, let source = client.store.snapshot.source, source.isJellyfinStream else { return }
        if chosenByViewer { jellyfinSubtitleMemory.viewerChose() }
        guard case .tracks(let tracks)? = client.query(.tracks),
              case .subtitleSettings(let settings)? = client.query(.subtitleSettings) else { return }
        let edition = client.store.privateSession ? nil : jellyfinLibrary.playbackEdition(for: source)
        jellyfinSubtitleMemory.file = jellyfinLibrary.subtitleChoices
        jellyfinSubtitleMemory.observe(.init(
            snapshot: client.store.snapshot, selected: tracks.subtitles.first(where: \.selected)?.id,
            sidecars: jellyfinSubtitlePreloader.loaded,
            film: edition.map { JellyfinSubtitleMemory.digest(item: $0.item, version: $0.version) },
            preferred: settings.defaultLanguage
        )) { command in
            if case .accepted = client.dispatch(command) { return true }
            return false
        }
    }
}
