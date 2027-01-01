import AVFoundation
import Foundation
import RemoteKit

/// The Jellyfin library of this phone: the sign-in, the lists and the player of the video.
@MainActor
final class OwnLibrary {
    /// Everybody who has signed in on this phone.
    let users: TVUsers
    let session: TVSession
    let video: OwnVideo
    let player: OwnPlayer

    init() {
        let connection = TVConnection(keepsPlaces: true)
        let users = TVUsers(items: TVKeychainItems(service: "com.befeast.okplayer.remote.jellyfin"))
        let session = TVSession(store: users,
                                device: TVDevice(name: "iPhone", own: .init(places: Self.places())), send: connection.send)
        session.showsHDR = { AVPlayer.eligibleForHDRPlayback }
        let calls = OwnCalls(session: session, connection: connection)
        self.users = users
        self.session = session
        video = OwnVideo(session: session) { try? await calls.artwork(path: $0) }
        player = OwnPlayer(calls: calls)
    }

    /// Places in films say what was watched.
    private static func places() -> URL { .inNoBackup("Places") }
}

extension URL {
    /// A folder of the app for what is to stay on this phone.
    static func inNoBackup(_ name: String) -> URL {
        var folder = URL.applicationSupportDirectory.appending(path: name, directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true,
                                                 attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? folder.setResourceValues(values)
        return folder
    }
}

/// Answers the calls of the remote control's protocol inside the app.
@MainActor
final class OwnCalls: PlayerCalls {
    private let session: TVSession
    private let connection: TVConnection

    init(session: TVSession, connection: TVConnection) {
        self.session = session
        self.connection = connection
    }

    func state() async throws -> PlayerState { current() }

    private func current() -> PlayerState {
        let now = session.standing
        let video = session.presentation?.item.video
        let item = now.title.map { title in
            NowPlayingItem(title: title, subtitle: subtitle(video), artwork: now.item.map(Self.artwork(of:)))
        }
        let status: PlaybackStatus = switch now.status {
        case .idle: .idle
        case .opening: .opening
        case .playing: .playing
        case .paused: .paused
        case .error: .error
        }
        return PlayerState(status: status, item: item, position: now.position, duration: now.duration, fullscreen: true,
                           can: .init(seek: now.canSeek), message: now.message)
    }

    static func artwork(of item: String) -> String { "/v1/artwork?id=jellyfin.\(item.replacingOccurrences(of: "-", with: ""))" }

    private func subtitle(_ video: TVVideo?) -> String? {
        guard let video else { return nil }
        guard let series = video.series else { return video.year.map(String.init) }
        return video.season.flatMap { season in video.episode.map { "\(series) · S\(season) E\($0)" } } ?? series
    }

    func browse(node: String?, cursor: String?) async throws -> BrowsePage {
        try await list(["browse": ["node": node, "cursor": cursor].compactMapValues { $0 }])
    }

    func search(source: String, text: String, cursor: String?) async throws -> BrowsePage {
        try await list(["search": ["text": text, "cursor": cursor].compactMapValues { $0 }])
    }

    func artwork(path: String) async throws -> Data {
        struct Picture: Decodable { var jpeg: Data }
        return try await ask(["artwork": ["path": path]], as: Picture.self).jpeg
    }

    func command(_ command: PlayerCommand) async throws -> PlayerState {
        switch command.action {
        case .play:
            session.playAgain()
        case .pause: _ = session.pause(true)
        case .stop: _ = session.stop()
        case .seek(let seconds): _ = session.move(to: seconds)
        case .skip(let seconds): _ = session.skip(by: seconds)
        // This iPhone names neither tracks nor the button to itself: its player has a list of its own.
        case .next, .previous, .volume, .mute, .fullscreen, .track, .skipIntro: break
        }
        return current()
    }

    func play(_ request: PlayRequest) async throws -> PlayerState {
        struct Chosen: Decodable { var item: String }
        let chosen = try await ask(["choose": ["item": request.item]], as: Chosen.self)
        var refusal: String?
        await session.playChosen(chosen.item, from: 0, resumes: request.start == .resume, wanted: { true }) { refusal = $0 }
        if let refusal { throw PlayerFault(status: 409, code: "refused", message: refusal) }
        return current()
    }

    private func list(_ question: [String: Any]) async throws -> BrowsePage { try await ask(question, as: BrowsePage.self) }

    private struct Refusal: Decodable {
        struct Inner: Decodable { var code: String; var message: String }
        var error: Inner
    }

    /// Nothing is asked before the libraries were chosen, and an answer from before another choice is thrown away.
    private func ask<Answer: Decodable>(_ question: [String: Any], as type: Answer.Type) async throws -> Answer {
        guard session.isOpen else { throw RemoteProblem.unavailable("Sign in to Jellyfin and choose the libraries for this iPhone.") }
        let policy = session.policies
        guard let data = await connection.ask(library: question) else { throw RemoteProblem.other("Jellyfin did not answer.") }
        guard session.isOpen, policy == session.policies else { throw CancellationError() }
        if let refusal = try? JSONDecoder().decode(Refusal.self, from: data) {
            if refusal.error.code == "unavailable" {
                await session.checkSignIn()
                // The form is on the screen instead of the lists now.
                guard session.isOpen else { throw CancellationError() }
            }
            throw PlayerFault(status: 0, code: refusal.error.code, message: refusal.error.message)
        }
        return try JSONDecoder().decode(type, from: data)
    }
}
