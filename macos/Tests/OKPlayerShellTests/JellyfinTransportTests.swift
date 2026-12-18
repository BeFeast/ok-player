import AppKit
import MediaPlayer
import XCTest
@testable import OKPlayerShell

final class JellyfinTransportTests: XCTestCase {
    private final class Decoder: MusicDecoding {
        var commands: [[String: Any]] = []
        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) {}
        func stop(_ completion: @escaping () -> Void) { completion() }
        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) {
            commands.append(command)
        }
    }

    func testAlbumOwnsRemoteDockAndPlaybackUntilItStops() throws {
        _ = NSApplication.shared
        let decoder = Decoder()
        let library = JellyfinLibrary()
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data(
            #"{"id":"1","title":"Song","kind":"Audio","folder":false,"duration":42}"#.utf8))
        let page = JellyfinDirectory(song)
        page.entries = [song]
        let music = library.musicSession
        music.decoder = decoder
        music.playing = page
        music.root = page
        music.track = song
        music.position = 12
        let remote = FakeRemoteCommandSource()
        var movie: [Command] = []
        let system = SystemIntegration(session: { movie.append($0); return .applied }, open: { _ in },
            nowPlayingCenter: RecordingNowPlayingCenter(), remoteSource: remote,
            power: FakePowerAssertions(), recentList: FakeRecentDocumentList(), artwork: nil)
        system.library = library
        system.start()
        defer { system.shutdown() }
        system.update(SessionSnapshot(status: .paused, source: MediaSource(kind: .local, location: "Movie.mov")))
        XCTAssertEqual(system.publishedNowPlaying?.title, "Song")
        XCTAssertEqual(remote.offeredSteps.last?.next, false)
        XCTAssertEqual(remote.offeredSteps.last?.previous, true)
        XCTAssertEqual(remote.fire(.nextTrack), .noSuchContent)
        XCTAssertEqual(remote.fire(.previousTrack), .success)
        XCTAssertEqual(decoder.commands.last?["seconds"] as? Double, 0)
        XCTAssertEqual(remote.fire(.play), .success)
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, false)
        XCTAssertEqual(remote.fire(.pause), .success)
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, true)
        XCTAssertEqual(remote.fire(.skipBackward(seconds: 10)), .success)
        XCTAssertEqual(decoder.commands.last?["seconds"] as? Double, 2)
        XCTAssertEqual(remote.fire(.changePlaybackPosition(seconds: 52)), .success)
        XCTAssertEqual(decoder.commands.last?["seconds"] as? Double, 42)
        XCTAssertEqual(remote.fire(.changePlaybackRate(rate: 2)), .commandFailed)
        XCTAssertEqual(system.makeDockMenu().items.first?.title, "Pause")
        XCTAssertEqual(system.run(.togglePause), .applied)
        XCTAssertEqual(decoder.commands.last?["op"] as? String, "toggle")
        let row = RegistryCommand(id: "play-pause", group: .playbackNavigation, menu: .playback,
                                  label: "Play", available: true, enabled: false, checked: false, shortcut: nil)
        XCTAssertTrue(library.projectAlbum(row).enabled)
        XCTAssertEqual(library.projectAlbum(row).label, "Pause")
        XCTAssertEqual(library.runMusicTransport(try XCTUnwrap(library.albumRoute("seek-forward"))), .applied)
        XCTAssertEqual(decoder.commands.last?["seconds"] as? Double, 17)
        XCTAssertTrue(movie.isEmpty)

        music.stop()
        system.refreshTransport()
        XCTAssertEqual(library.projectAlbum(row), row)
        XCTAssertEqual(system.makeDockMenu().items.first?.title, "Play")
        XCTAssertEqual(remote.fire(.play), .success)
        XCTAssertEqual(movie, [.setPaused(paused: false)])
    }
}
