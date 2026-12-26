import Foundation

/// The playback clock and controls of the video on screen, without AVFoundation.
@MainActor
protocol TVTransport: AnyObject {
    /// Where playback is, or is going while it seeks.
    var position: Double { get }
    var duration: Double? { get }
    var paused: Bool { get }
    func setPaused(_ paused: Bool)
    func seek(to seconds: Double)
}

/// A library row as the core's `row` action returns it.
struct TVRow: Decodable, Equatable {
    let id: String
    let title: String
    let kind: String
    var series: String?
    var season: Int?
    var episode: Int?
    var year: Int?

    var item: TVItem {
        TVItem(id: id, title: title, kind: kind, folder: false, collection: nil,
               video: TVVideo(id: id, series: series, season: season, episode: episode, year: year))
    }
}

extension TVPlayback.FailureStage {
    /// The sentence on the TV and on the phone. Never a server's own text.
    var message: String {
        switch self {
        case .openStream: "Jellyfin could not open this video. Check the connection and try again."
        case .audioSession: "Apple TV could not start the audio session."
        case .timeout: "The video took too long to load."
        case .player, .playToEnd: "The video stream could not be played."
        }
    }
}

extension TVSession {
    static let replaced = "Something else was chosen on the Apple TV."

    /// Play a row a phone chose by its id. It replaces what plays.
    func playChosen(_ id: String, from start: Double, wanted: () -> Bool, failed: (String) -> Void) async {
        guard user != nil else { failed("Sign in to Jellyfin on the Apple TV."); return }
        let before = opens
        let asked = ContinuousClock.now
        let reply = await send(["action": "row", "id": id])
        guard wanted(), before == opens, user != nil else { failed(Self.replaced); return }
        guard reply.error == nil, let row = reply.items?.first else {
            failed("This list is out of date. Open it again.")
            return
        }
        present(row.item, from: start.isFinite ? max(0, start) : 0, asked: asked)
    }

    /// What a phone sees. The core finds the picture by the item.
    func remoteState() -> RemoteHostState {
        var state = RemoteHostState()
        guard let presentation else { return state }
        state.title = presentation.item.title
        state.item = presentation.item.video?.id
        if playback.phase == .failed {
            state.status = .error
            state.message = streamRefusal ?? (playback.failureStage ?? .player).message
            return state
        }
        // A pause to load more later on is still playing.
        guard let transport, playback.hasVideo || playback.phase != .loading else {
            state.status = .opening
            return state
        }
        state.status = transport.paused ? .paused : .playing
        state.position = transport.position
        state.duration = transport.duration
        state.canSeek = transport.duration != nil
        return state
    }

    func run(_ command: PhoneCommand) -> Bool {
        guard let presentation else { return false }
        if command == .stop {
            closeVideo(presentation)
            return true
        }
        guard let transport, playback.phase != .failed else { return false }
        switch command {
        case .play:
            release()
            transport.setPaused(false)
        case .pause: transport.setPaused(true)
        case .toggle:
            release()
            transport.setPaused(!transport.paused)
        case .seek(let seconds): return move(transport, to: seconds)
        case .skip(let seconds): return move(transport, to: transport.position + seconds)
        // The Siri Remote and the TV own the volume, and there is no window.
        case .stop, .next, .previous, .volume, .mute, .fullscreen: return false
        }
        return true
    }

    private func move(_ transport: TVTransport, to seconds: Double) -> Bool {
        guard seconds.isFinite, let duration = transport.duration else { return false }
        seek(transport, to: min(max(0, seconds), duration))
        return true
    }
}

/// Lets the shared remote control drive this app's session. Both live on the main thread.
final class TVRemotePlayer: RemotePlayer {
    private let session: TVSession
    private let share: (OpaquePointer) -> Void

    init(session: TVSession, share: @escaping (OpaquePointer) -> Void) {
        self.session = session
        self.share = share
    }

    var remoteOpenCount: UInt64 { MainActor.assumeIsolated { session.opens } }
    var remoteTrack: ObjectIdentifier? { nil }
    var remoteArtwork: RemoteArtworkImage? { nil }
    var remoteAccountConnected: Bool { false }
    func remoteState() -> RemoteHostState { MainActor.assumeIsolated { session.remoteState() } }
    func run(_ command: PhoneCommand) -> Bool { MainActor.assumeIsolated { session.run(command) } }
    func shareLibrary(with server: OpaquePointer) { share(server) }
    func remoteCookies(_ completion: @escaping (String?) -> Void) { completion(nil) }

    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void) {
        guard request.media.source == .jellyfin, let item = request.media.item else {
            failed("Apple TV cannot play this.")
            return
        }
        let start = request.resume ? request.media.position ?? 0 : 0
        Task { @MainActor [session] in
            await session.playChosen(item, from: start, wanted: wanted, failed: failed)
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
