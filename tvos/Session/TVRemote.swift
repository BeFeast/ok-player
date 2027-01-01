import Foundation

/// The button over the opening titles. Another id each time it comes, so that a press from a phone that is
/// late finds nothing.
struct TVSkipIntro {
    let id = String(format: "%016llx", UInt64.random(in: 0...UInt64.max))
    /// Whether it was still there.
    let press: @MainActor () -> Bool
}

extension TVSession {
    /// What a phone sees. The core finds the picture by the item.
    func remoteState() -> RemoteHostState {
        let now = standing
        var state = RemoteHostState()
        switch now.status {
        case .idle: state.status = .idle
        case .opening: state.status = .opening
        case .playing: state.status = .playing
        case .paused: state.status = .paused
        case .error: state.status = .error
        }
        state.title = now.title
        state.item = now.item
        state.message = now.message
        state.position = now.position
        state.duration = now.duration
        state.canSeek = now.canSeek
        state.tracks = tracks.map(remoteTracks)
        state.skipIntro = skipIntro?.id
        state.users = (users?.list ?? []).map { user in
            .init(id: user.id, name: user.name, household: user.id == users?.primaryID, current: user.id == users?.current?.id,
                  phones: users?.phones(of: user.id) ?? [])
        }
        return state
    }

    private func remoteTracks(_ tracks: TVTracks) -> RemoteHostState.Tracks {
        let row = { (track: TVTrack) in RemoteHostState.Tracks.Track(id: track.id, name: track.name) }
        let shown = subtitlesOn.name.flatMap { name in tracks.subtitles.dropFirst().first { $0.name == name }?.id }
        let subtitles = shown ?? tracks.subtitles.first?.id
        return RemoteHostState.Tracks(
            audio: tracks.audio.map(row), subtitles: tracks.subtitles.map(row),
            audioOn: tracks.audioOn, subtitlesOn: subtitles,
            pending: soundChange?.wanted ?? (subtitlesOn.loading ? shown : nil),
            note: tracks.note, problem: trackProblem ?? subtitlesOn.problem)
    }

    func run(_ command: PhoneCommand) -> Bool {
        switch command {
        case .stop: return stop()
        case .play: return pause(false)
        case .pause: return pause(true)
        case .toggle: return pause(nil)
        case .seek(let seconds): return move(to: seconds)
        case .skip(let seconds): return skip(by: seconds)
        case .track(let id): return choose(track: id)
        case .skipIntro(let id):
            guard let skipIntro, skipIntro.id == id else { return false }
            return skipIntro.press()
        // The Siri Remote and the TV own the volume, and there is no window. A step to another episode
        // comes as a film that was chosen.
        case .next, .previous, .volume, .mute, .fullscreen: return false
        }
    }
}

/// Lets the shared remote control drive this app's session. Both live on the main thread.
final class TVRemotePlayer: RemotePlayer {
    private let session: TVSession
    private let household: TVHousehold
    private let share: (OpaquePointer) -> Void

    init(session: TVSession, household: TVHousehold, share: @escaping (OpaquePointer) -> Void) {
        self.session = session
        self.household = household
        self.share = share
    }

    func join(_ user: PhoneJoin) { MainActor.assumeIsolated { household.join(user) } }
    func use(_ wanted: PhoneUse) {
        Task { @MainActor [household] in await household.use(wanted.user) }
    }

    var remoteOpenCount: UInt64 { MainActor.assumeIsolated { session.opens } }
    var remoteTrack: ObjectIdentifier? { nil }
    var remoteArtwork: RemoteArtworkImage? { nil }
    var remoteAccountConnected: Bool { false }
    func remoteState() -> RemoteHostState { MainActor.assumeIsolated { session.remoteState() } }
    // Only the paired remote enters here. Never log command payloads or media identifiers.
    var logCommand: (String) -> Void = { NSLog("%@", $0) }

    func run(_ command: PhoneCommand) -> Bool {
        MainActor.assumeIsolated {
            let action: String
            switch command {
            case .play: action = "play"
            case .pause: action = "pause"
            case .toggle: action = "toggle"
            case .stop: action = "stop"
            case .seek: action = "seek"
            case .skip: action = "skip"
            case .track: action = "track"
            case .skipIntro: action = "skip-intro"
            case .next, .previous, .volume, .mute, .fullscreen: action = "unsupported"
            }
            let before = session.standing.status
            let accepted = session.run(command)
            let after = session.standing.status
            logCommand("source=phone-remote action=\(action) accepted=\(accepted) before=\(before) after=\(after)")
            return accepted
        }
    }
    func shareLibrary(with server: OpaquePointer) { share(server) }
    func remoteCookies(_ completion: @escaping (String?) -> Void) { completion(nil) }

    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void) {
        guard request.media.source == .jellyfin, let item = request.media.item else {
            failed("Apple TV cannot play this.")
            return
        }
        let resumes = request.resume
        let start = resumes ? request.media.position ?? 0 : 0
        let edition = resumes ? request.media.edition : nil
        Task { @MainActor [session] in
            await session.playChosen(item, from: start, resumes: resumes, edition: edition, wanted: wanted, failed: failed)
        }
    }
}

/// Where the paired phones survive. Apple TV may empty the caches of an app that is
/// closed, and that is the only place it lets an app write files.
protocol TVRemoteStore {
    func load() -> Data?
    func save(_ data: Data)
}

/// Keeps a copy of the remote control's three small files. The list of phones holds what a
/// phone signs with, and the identity is what a phone knows this Apple TV by: with another
/// one it looks like a stranger. So the copy belongs in the Keychain.
final class TVRemoteVault {
    static let files = ["settings.json", "remote/phones.json", "remote/identity.json"]
    let directory: URL
    private let store: TVRemoteStore
    private var kept: [String: Data]

    /// Puts back what is missing before anything reads it.
    init(directory: URL, store: TVRemoteStore) {
        self.directory = directory
        self.store = store
        kept = store.load().flatMap { try? JSONDecoder().decode([String: Data].self, from: $0) } ?? [:]
        for name in Self.files {
            let file = directory.appendingPathComponent(name)
            guard let data = kept[name], !FileManager.default.fileExists(atPath: file.path) else { continue }
            try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true,
                                                     attributes: [.posixPermissions: 0o700])
            FileManager.default.createFile(atPath: file.path, contents: data, attributes: [.posixPermissions: 0o600])
        }
    }

    /// Called whenever something may have changed; writes only a difference.
    func keep() {
        var now: [String: Data] = [:]
        for name in Self.files {
            now[name] = try? Data(contentsOf: directory.appendingPathComponent(name))
        }
        guard now != kept, !now.isEmpty, let data = try? JSONEncoder().encode(now) else { return }
        kept = now
        store.save(data)
    }
}
