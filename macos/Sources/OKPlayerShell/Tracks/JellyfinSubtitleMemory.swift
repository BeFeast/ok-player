import COKPCore
import Foundation

/// A consistent observation from the session, including every external subtitle's path.
struct JellyfinSubtitlePlayback: Codable, Equatable {
    struct OpenTrack: Codable, Equatable {
        let id: Int64
        let language: String?
        let rank: Int
        let file: String?
    }

    let location: String
    let opening: UInt64
    let again: Bool
    let active: Bool
    let run: UInt64
    let privateSession: Bool
    var tracks: [OpenTrack]
    let selected: Int64?
    let other: Int64?
    let carried: Bool
    let carriedSecond: Bool
    let carriedSecondId: Int64?
    let delay: Double
    let askedDelay: Double
    let preferred: String?
}

/// Transport only. Rust owns the choices, their lifetime and what to select.
@MainActor
final class JellyfinSubtitleMemory {
    enum Pick: Decodable, Equatable {
        case off
        case kept(id: String)
        case sidecar(index: Int32, language: String)
        case embedded(id: Int64, language: String?)
    }

    struct Choice: Decodable {
        let pick: Pick?
        let delay: Double
    }

    enum Film: Equatable {
        case unknown
        case nobody
        case film(String)

        var key: String? { if case .film(let key) = self { key } else { nil } }
        var json: Any {
            switch self {
            case .unknown: return "unknown"
            case .nobody: return "nobody"
            case .film(let key): return ["known": key]
            }
        }
    }

    enum Request: Equatable {
        case track(Int64?)
        case second(Int64?)
        case file(String)
        case delay

        var json: Any {
            switch self {
            case .track(let id): return ["track": id.map { $0 as Any } ?? NSNull()]
            case .second(let id): return ["second": id.map { $0 as Any } ?? NSNull()]
            case .file(let path): return ["file": path]
            case .delay: return "delay"
            }
        }
    }

    struct Playing {
        let playback: JellyfinSubtitlePlayback
        let sidecars: [JellyfinSubtitleFile]
        let listing: JellyfinSubtitleReply?
        let loads: String
        let failed: Set<Int32>
        let film: Film
        var storedPending = false
        /// The tracks with the files that the player itself has. In `playback` an added file has the name of
        /// its copy.
        var tracksOfPlayer: [JellyfinSubtitlePlayback.OpenTrack] = []

        func json() -> [String: Any]? {
            guard let bytes = try? SessionJSON.makeEncoder().encode(playback),
                  let engine = try? JSONSerialization.jsonObject(with: bytes) else { return nil }
            var now: [String: Any] = [
                "playback": engine, "film": film.json, "loads": loads,
                "served": sidecars.map { [$0.index as Any, $0.url.path] },
                "waiting": [Int32](), "failed": failed.sorted(),
                "stored_pending": storedPending,
            ]
            if let listing, let data = try? JSONEncoder().encode(listing) {
                now["listing"] = try? JSONSerialization.jsonObject(with: data)
            }
            return now
        }
    }

    /// `open_stored` and `store_external` wait for disk I/O and must run off the main
    /// thread. Rust releases its opening lock before I/O, so `observe` on this
    /// same handle can proceed. Keep the handle alive through both calls.
    private final class Handle: @unchecked Sendable {
        let raw: OpaquePointer?

        init(file: URL? = nil, legacy: Bool = false) {
            raw = file.map { url in url.path.withCString { okp_jellyfin_subtitle_memory_new($0, legacy) } }
                ?? okp_jellyfin_subtitle_memory_new(nil, false)
        }

        deinit { if let raw { okp_jellyfin_subtitle_memory_free(raw) } }

        func call<T: Decodable>(_ request: [String: Any]) -> T? {
            guard let data = try? JSONSerialization.data(withJSONObject: request) else { return nil }
            return call(data)
        }

        func call<T: Decodable>(_ data: Data) -> T? {
            guard let raw, let reply = String(decoding: data, as: UTF8.self).withCString({
                      okp_jellyfin_subtitle_memory_request(raw, $0)
                  }) else { return nil }
            defer { okp_string_free(reply) }
            return try? SessionJSON.makeDecoder().decode(T.self, from: Data(bytes: reply, count: strlen(reply)))
        }
    }

    private struct Reply: Decodable {
        struct Action: Decodable {
            enum Kind: String, Decodable { case select, restore, second, delay }
            let kind: Kind
            let id: Int64?
            let seconds: Double?
            let retry: Bool?

            var wire: [String: Any] {
                var action: [String: Any] = ["kind": kind.rawValue]
                action["id"] = id
                action["seconds"] = seconds
                return action
            }

            var command: Command? {
                switch kind {
                case .select, .restore: return .subtitles(action: .restore(id: id, remembered: kind == .restore))
                case .second: return .subtitles(action: .restoreSecondary(id: id))
                case .delay: return seconds.map { .setSubtitleDelay(seconds: $0) }
                }
            }
        }

        let actions: [Action]
        let delayPending: Bool
        let waits: Bool
    }

    private var bridge = Handle()
    /// The files of the films are read, written and removed here, one after the other.
    private let disk = DispatchQueue(label: "jellyfin-subtitle-files", qos: .userInitiated)
    private var waits = false
    private var delaySamples: Task<Void, Never>?

    var file: URL? {
        didSet {
            if oldValue != file { replace(with: Handle(file: file)) }
        }
    }

    func useLegacyFile(_ url: URL) { replace(with: Handle(file: url, legacy: true)) }

    private func replace(with handle: Handle) {
        stopSampling()
        waits = false
        bridge = handle
    }

    nonisolated static func digest(account: String, item: String, version: String?) -> String {
        let key: String? = Handle().call([
            "operation": "film_key", "account": account, "item": item, "edition": version ?? "",
        ])
        return key ?? ""
    }

    /// For a request that waits for the disk.
    func offMain<T: Decodable & Sendable>(_ request: [String: Any]) async -> T? {
        guard let data = try? JSONSerialization.data(withJSONObject: request) else { return nil }
        return await withCheckedContinuation { [bridge, disk] continuation in
            disk.async { continuation.resume(returning: bridge.call(data)) }
        }
    }

    /// Ends the opening at once, also one that still waits for the disk.
    func closeStored(_ opening: UInt64) {
        let _: Bool? = bridge.call(["operation": "close_stored", "opening": opening])
    }

    /// The viewer has signed out of the account. The core writes that down at once, as the app can be closed
    /// next, and removes the files on a thread of its own. Until they are gone it offers them to nobody.
    /// False when not even that could be written, as on a full disk.
    func removeStored(account: String) -> Bool {
        let noted: Bool? = bridge.call(["operation": "remove_stored", "account": account])
        return noted == true
    }

    /// What an earlier launch has left: files that were to go, and those of a write that broke off.
    func tidyStored(privateSession: Bool) async {
        let _: Bool? = await offMain(["operation": "reconcile_stored", "private_session": privateSession])
    }

    func choice(for film: String) -> Choice? { bridge.call(["operation": "choice", "key": film]) }

    func follow(at source: String) {
        let _: Bool? = bridge.call(["operation": "follow", "location": source])
    }

    func askedAway(_ request: Request, playback: JellyfinSubtitlePlayback) {
        let pending: Bool? = bridge.call([
            "operation": "asked_away", "request": request.json, "location": playback.location,
            "opening": playback.opening, "again": playback.again, "private_session": playback.privateSession,
        ])
        if let pending { waits = pending }
    }

    func clear() -> Bool {
        stopSampling()
        let cleared: Bool? = bridge.call(["operation": "clear"])
        if cleared == true { waits = false }
        return cleared == true
    }

    func settle(before command: Command, _ playing: () -> Playing?) {
        guard command.leavesFilm else { return }
        settle(playing)
    }

    func settle(_ playing: () -> Playing?) {
        stopSampling()
        guard waits else { return }
        var request: [String: Any] = ["operation": "settle"]
        request["now"] = playing()?.json()
        let _: Bool? = bridge.call(request)
    }

    @discardableResult
    func observe(_ now: Playing, after request: Request? = nil, timed: Bool = false,
                 send: (Command) -> Bool) -> Bool {
        guard let observation = now.json() else { return false }
        var wire: [String: Any] = ["operation": "observe", "now": observation, "timed": timed]
        wire["request"] = request?.json
        guard let reply: Reply = bridge.call(wire) else { return false }
        waits = reply.waits
        for action in reply.actions {
            if let command = action.command, !send(command), action.retry != true {
                let _: Bool? = bridge.call(["operation": "declined", "action": action.wire])
            }
        }
        return reply.delayPending
    }

    func sampleDelay(restart: Bool, _ poll: @escaping @MainActor () -> Bool) {
        if restart { stopSampling() }
        guard delaySamples == nil else { return }
        delaySamples = Task { @MainActor [weak self] in
            for _ in 0..<8 {
                try? await Task.sleep(for: .milliseconds(200))
                guard !Task.isCancelled else { return }
                if !poll() { break }
            }
            self?.delaySamples = nil
        }
    }

    func stopSampling() {
        delaySamples?.cancel()
        delaySamples = nil
    }
}

extension Command {
    /// The subtitles or the delay this command asks for, whoever sends it.
    var subtitleRequest: JellyfinSubtitleMemory.Request? {
        switch self {
        case .selectTrack(.subtitle, let id): return .track(id)
        case .subtitles(.selectSecondary(let id)): return .second(id)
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
             .playlist(.next), .playlist(.previous), .playlist(.jump), .history(.setPrivate(true)), .history(.clear),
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
        case .accepted, .applied, .noOp, .subtitles(.done), .subtitles(.unchanged):
            if case .file(let path) = request, let now = jellyfinPlaying(asksPlayer: false) {
                jellyfinStoredSubtitles.wasAdded(path, playback: now.playback)
            }
            updateJellyfinSubtitles(after: request)
        default: break
        }
    }

    @MainActor func updateJellyfinSubtitles(after request: JellyfinSubtitleMemory.Request? = nil) {
        guard let client else { return }
        guard let now = jellyfinPlaying(asksPlayer: request != nil) else {
            if let request,
               case .jellyfinSubtitlePlayback(let playback?)? = client.query(.jellyfinSubtitlePlayback(atEngine: false)),
               !playback.active {
                jellyfinSubtitleMemory.askedAway(request, playback: playback)
            }
            return
        }
        followStoredSubtitles(now, client: client)
        if observeJellyfinSubtitles(now, client: client, after: request) {
            jellyfinSubtitleMemory.sampleDelay(restart: request == .delay) { [weak self, weak client] in
                guard let self, let client, let now = jellyfinPlaying(asksPlayer: false) else { return false }
                return observeJellyfinSubtitles(now, client: client, timed: true)
            }
        }
    }

    @MainActor private func followStoredSubtitles(_ now: JellyfinSubtitleMemory.Playing, client: SessionClient) {
        var playback = now.playback
        playback.tracks = now.tracksOfPlayer
        jellyfinStoredSubtitles.follow(
            playback, film: now.film, edition: jellyfinLibrary.subtitleEdition(now.listing),
            serverFiles: Set(now.sidecars.map(\.url.path)),
            add: { [weak client] file in
                // Only a name of two or three letters is one for the engine.
                let known = (2...3).contains(file.language.utf8.count)
                    && file.language.allSatisfy { $0.isASCII && $0.isLowercase }
                switch client?.dispatch(.subtitles(action: .preloadJellyfin(
                    path: file.path, language: known ? file.language : "und", name: file.label,
                    sourceGeneration: playback.opening, kept: true, location: playback.location))) {
                case .applied?: return true
                case .noOp?: return nil // the film does not play yet
                default: return false
                }
            },
            changed: { [weak self] in self?.updateJellyfinSubtitles() },
            chosen: { [weak self] path in
                guard let self, let now = jellyfinPlaying(asksPlayer: false) else { return }
                let on = now.tracksOfPlayer.first { $0.file == path }?.id
                let copy = now.playback.tracks.first { $0.id == on }?.file
                let isOn = on != nil && on == now.playback.selected
                updateJellyfinSubtitles(after: isOn ? copy.map { .file($0) } : nil)
            })
    }

    @MainActor private func observeJellyfinSubtitles(_ now: JellyfinSubtitleMemory.Playing, client: SessionClient,
                                                    after request: JellyfinSubtitleMemory.Request? = nil, timed: Bool = false) -> Bool {
        jellyfinSubtitleMemory.observe(now, after: request, timed: timed) { command in
            restoringSubtitles = true
            defer { restoringSubtitles = false }
            switch client.dispatch(command) {
            case .accepted, .applied, .subtitles(.done), .subtitles(.unchanged): return true
            default: return false
            }
        }
    }

    @MainActor func jellyfinPlaying(asksPlayer: Bool) -> JellyfinSubtitleMemory.Playing? {
        guard let client, let source = client.store.snapshot.source, source.isJellyfinStream,
              case .jellyfinSubtitlePlayback(let playback?)? = client.query(.jellyfinSubtitlePlayback(atEngine: asksPlayer)),
              playback.active, playback.location == source.location,
              case .subtitleSettings(let settings)? = client.query(.subtitleSettings) else { return nil }
        let listing = jellyfinSubtitleListing.reply(for: playback.location, opening: playback.opening) { [weak self] in
            self?.updateJellyfinSubtitles()
        }
        jellyfinSubtitlePreloader.onChange = { [weak self] in self?.updateJellyfinSubtitles() }
        let film: JellyfinSubtitleMemory.Film = playback.privateSession ? .nobody : jellyfinLibrary.subtitleFilm(listing)
        var named = playback
        named.tracks = jellyfinStoredSubtitles.named(playback.tracks, film: film)
        return .init(
            playback: named,
            sidecars: jellyfinSubtitleFiles.sidecars(at: playback.location),
            listing: listing,
            loads: settings.autoLoadExternal ? (playback.privateSession ? "not_now" : "yes") : "no",
            failed: jellyfinSubtitlePreloader.failed,
            film: film,
            // Without a store for the film nothing comes from it.
            storedPending: jellyfinLibrary.subtitleEdition(listing) != nil
                && jellyfinStoredSubtitles.isPending(playback, film: film),
            tracksOfPlayer: playback.tracks
        )
    }
}
