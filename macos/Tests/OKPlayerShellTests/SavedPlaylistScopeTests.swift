import AppKit
import XCTest
@testable import OKPlayerShell

final class SavedPlaylistScopeTests: XCTestCase {
    @MainActor
    func testSignOutPurgesPriorAndUpcomingEditionsWithoutRestartingLocalPlayback() throws {
        let fixture = try Fixture()
        defer { fixture.close() }
        let app = fixture.app
        XCTAssertEqual(app.upNext.panel.list.rows.map(\.title), ["Concert", "Song", "Film", "Clip", "Song"])
        app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.commands, [.playlist(action: .remove(index: 2)), .playlist(action: .remove(index: 0))])
        XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Clip", "Song"])
        XCTAssertEqual(fixture.live.currentIndex, 0)
        XCTAssertEqual(app.client?.store.snapshot.timePos, 77)
        fixture.assertCachesFollowQueue()
        XCTAssertEqual(app.upNext.panel.list.activation(ofRow: 1), .playlist(action: .jump(index: 1)))
    }

    @MainActor
    func testRefreshKeepsGrantsUntilTheFilterChangesDuringYouTubePlayback() throws {
        let fixture = try Fixture(current: 3)
        defer { fixture.close() }
        let library = fixture.app.jellyfinLibrary
        library.refresh()
        XCTAssertEqual(fixture.visibilityRequests, 1)
        XCTAssertTrue(fixture.commands.isEmpty)
        XCTAssertEqual(fixture.live.items.count, 5)
        library.setShowAdult(true)
        XCTAssertEqual(fixture.visibilityRequests, 2)
        XCTAssertEqual(fixture.live.items.map(\.title), ["Song", "Clip", "Song"])
        XCTAssertEqual(fixture.live.currentIndex, 1)
        fixture.assertCachesFollowQueue()
    }

    @MainActor
    func testRevocationDuringANewerOpenNeverEditsTheReplacementQueueByOldIndex() throws {
        let fixture = try Fixture(current: 2)
        defer { fixture.close() }
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 880, height: 520))
        fixture.app.attachLibrary(to: host)
        fixture.app.navigation.opening()
        let opened = fixture.app.navigation.openCount
        // The new playlist arrived in the session but the window hasn't
        // drained the corresponding event yet.
        fixture.live = upNextPlaylist(["A.wav", "B.wav", "C.wav"], current: 1)
        fixture.app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.app.navigation.openCount, opened)
        XCTAssertTrue(fixture.commands.isEmpty)
        fixture.assertCachesFollowQueue()
    }

    @MainActor
    func testRevocationStopsAnActiveJellyfinEditionAndClearsTheHiddenPanel() throws {
        let fixture = try Fixture(current: 2)
        defer { fixture.close() }
        fixture.app.jellyfinLibrary.signOut()
        XCTAssertEqual(fixture.commands, [.close])
        XCTAssertTrue(fixture.live.items.isEmpty)
        fixture.assertCachesFollowQueue()
    }
}

/// A real controller and hidden AppKit panel. Only server replies and the
/// session's queue commands are substituted, without any network or media.
@MainActor
private final class Fixture {
    let app: PlayerApp
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    var live: PlaylistState
    var commands: [Command] = []
    var visibilityRequests = 0

    init(current: Int = 1) throws {
        _ = NSApplication.shared
        app = PlayerApp()
        let song = PlaylistEntry(source: MediaSource(kind: .local, location: "/Music/Song.flac"), title: "Song")
        let concert = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://first/Music.flac"), title: "Concert")
        let film = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://last/Jellyfin.mkv"), title: "Film")
        let clip = PlaylistEntry(source: MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=fixture0001"), title: "Clip")
        live = PlaylistState(items: [concert, song, film, clip, song], currentIndex: current)
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let client = try SessionClient(config: config)
        app.client = client
        app.jellyfinLibrary = JellyfinLibrary { [weak self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                self?.visibilityRequests += 1
                let profile = request["show_adult"] as? Bool == true ? "all" : "filtered"
                reply(JellyfinReply(viewing: true, playlistProfile: profile))
            default: reply(JellyfinReply(items: []))
            }
        }
        app.upNext.query = { [weak self] query in
            guard let self else { return nil }
            switch query {
            case .playlist: return .playlist(playlist: live)
            case .queueView: return .queueView(view: upNextView(live))
            default: return nil
            }
        }
        app.upNext.dispatch = { [weak self] command in
            guard let self else { return .noOp }
            commands.append(command)
            switch command {
            case .playlist(.remove(let index)):
                guard live.items.indices.contains(index), let current = live.currentIndex, current != index else { return .noOp }
                live.items.remove(at: index)
                if index < current { live.currentIndex = current - 1 }
            case .close: live = PlaylistState()
            default: XCTFail("Unexpected playback command")
            }
            return .applied
        }
        app.browser.playlists.connect(app, directory: root)
        app.jellyfinLibrary.viewingChanged = { [weak self] in self?.app.browser.playlists.syncScope() }
        app.jellyfinLibrary.connect(password: "fixture")
        let snapshot = SessionSnapshot(status: .playing, source: live.items[current].source, timePos: 77)
        client.store.replace(with: snapshot)
        client.store.replace(playlist: live)
        app.playlist.state = live
        app.browser.chrome.playlist = live
        app.upNext.sessionChanged(playlist: live, snapshot: snapshot)
    }

    func assertCachesFollowQueue(file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(app.client?.store.playlist, live, file: file, line: line)
        XCTAssertEqual(app.playlist.state, live, file: file, line: line)
        XCTAssertEqual(app.browser.chrome.playlist, live, file: file, line: line)
        XCTAssertEqual(app.upNext.panel.list, upNextView(live), file: file, line: line)
    }

    func close() {
        app.client?.close()
        try? FileManager.default.removeItem(at: root)
    }
}
