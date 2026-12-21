import XCTest
@testable import OKPlayerShell

/// Songs listed by a Jellyfin playlist or an ordinary folder start in the music
/// player. Authorization stays in the real library; the decoder is a double.
final class JellyfinPlaylistPlaybackTests: XCTestCase {
    private final class Decoder: MusicDecoding {
        var starts: [Int] = []
        var counts: [Int] = []
        var commands: [[String: Any]] = []
        var replies: [(MusicSnapshot?) -> Void] = []

        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) {
            starts.append(index)
            counts.append(count)
        }

        func stop(_ completion: @escaping () -> Void) { completion() }

        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) {
            commands.append(command)
            replies.append(reply)
        }

        func answer(index: Int, time: Double = 12, next: Int? = nil) throws {
            let reply = try XCTUnwrap(replies.first)
            replies.removeFirst()
            reply(MusicSnapshot(index: index, next: next, position: time, paused: false, failed: false,
                                finished: false, codec: "flac", prepared: nil, order: nil))
        }
    }

    private let decoder = Decoder()
    private var roots: [JellyfinNode] = []
    private var listings: [[String: Any]] = []
    private var pages: [(JellyfinReply) -> Void] = []
    private var songs: [[String]] = []
    private var grants: [(JellyfinReply) -> Void] = []

    private lazy var library: JellyfinLibrary = {
        let library = JellyfinLibrary { [unowned self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Listener"))
            case "visibility": reply(JellyfinReply(libraries: self.roots))
            case "resume", "recent", "history": reply(JellyfinReply(items: []))
            case "children":
                self.listings.append(request)
                self.pages.append(reply)
            case "playmusic":
                self.songs.append(["root", "parent", "id"].compactMap { request[$0] as? String })
                self.grants.append(reply)
            case "details", "backdrop", "artwork", "artworks", "videothumbnail", "home", "movies", "discover", "search":
                break
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request \(request)")
            }
        }
        library.musicSession.decoder = self.decoder
        library.musicSession.suspendPlayer = { .idle }
        return library
    }()

    private func node(_ id: String, _ kind: String, number: Int? = nil, collection: String? = nil) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind,
                                  "folder": !["Audio", "AudioBook", "Video"].contains(kind)]
        if let number { row["number"] = number }
        if let collection { row["collection"] = collection }
        if kind == "Video" {
            row["video"] = ["id": id, "title": id, "kind": "Video", "duration": 60, "position": 0,
                            "progress": 0, "artwork": false] as [String: Any]
        }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func deliver(_ reply: JellyfinReply) throws {
        let page = try XCTUnwrap(pages.first)
        pages.removeFirst()
        page(reply)
    }

    private func grant(_ id: String) throws {
        XCTAssertEqual(songs.last?.last, id)
        let reply = try XCTUnwrap(grants.first)
        grants.removeFirst()
        reply(JellyfinReply(stream: "okpjellyfin://test/Music.flac"))
    }

    /// Sign in and open Playlists › Road Trip with its first page loaded.
    private func openPlaylist(_ first: [JellyfinNode], nextOffset: Int?) throws -> (JellyfinNode, JellyfinNode) {
        let root = try node("playlists", "CollectionFolder", collection: "playlists")
        let playlist = try node("road-trip", "Playlist")
        roots = [root]
        library.username = "Listener"
        library.connect(password: "fixture")
        library.openLibrary(try XCTUnwrap(library.libraries.first))
        try deliver(JellyfinReply(entries: [playlist]))
        library.openFolder(playlist)
        try deliver(JellyfinReply(entries: first, nextOffset: nextOffset))
        XCTAssertTrue(library.directory?.node === playlist)
        return (try XCTUnwrap(library.libraries.first), playlist)
    }

    func testPlaylistSongLoadsTheRestThenQueuesOnlySongsInPlaylistOrder() throws {
        let later = try node("later", "Audio", number: 7)
        let clip = try node("clip", "Video")
        let opener = try node("opener", "Audio", number: 1)
        let chapter = try node("chapter", "AudioBook")
        let (root, playlist) = try openPlaylist([later, clip], nextOffset: 2)
        let page = try XCTUnwrap(library.directory)

        library.playTracks(in: page, from: later)
        XCTAssertTrue(library.musicLoading)
        XCTAssertTrue(songs.isEmpty, "A song must not start before the whole playlist is known")
        XCTAssertEqual(listings.last?["offset"] as? Int, 2)
        XCTAssertEqual(listings.last?["parent"] as? String, playlist.id)
        XCTAssertNil(listings.last?["music"], "A playlist is not a Music library album")
        try deliver(JellyfinReply(entries: [opener, chapter]))

        XCTAssertEqual(songs, [[root.id, playlist.id, later.id]])
        try grant(later.id)
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(decoder.starts, [0])
        XCTAssertEqual(decoder.counts, [3])
        XCTAssertTrue(library.musicTrack === later)
        XCTAssertTrue(library.musicAlbum === playlist)
        XCTAssertEqual(library.musicQueue.map(\.id), ["later", "opener", "chapter"])
        XCTAssertEqual(page.entries.map(\.id), ["later", "clip", "opener", "chapter"])

        // The decoder asks for its look-ahead through the same playlist grant.
        try decoder.answer(index: 0, next: 1)
        XCTAssertEqual(songs.last, [root.id, playlist.id, opener.id])
        try grant(opener.id)
        XCTAssertEqual(decoder.commands.last?["op"] as? String, "append")
        XCTAssertEqual(decoder.commands.last?["index"] as? Int, 1)
        XCTAssertTrue(library.musicSession.recentAlbums.isEmpty, "Home reopens albums only through Music")

        library.stepMusic(1)
        try grant(opener.id)
        XCTAssertEqual(decoder.starts, [0, 1])
        XCTAssertTrue(library.musicTrack === opener)

        // Leaving and reopening keeps the granted list instead of reloading page one.
        let requests = listings.count
        library.backToParent()
        library.openFolder(playlist)
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(listings.count, requests)

        // Videos in a mixed playlist still open their details.
        library.selectVideo(clip)
        XCTAssertEqual(library.selection, clip.video)
    }

    func testPlayStartsFromTheFirstSongAndUnlistedRowsAreRefused() throws {
        let first = try node("first", "Audio", number: 3)
        let second = try node("second", "Audio", number: 1)
        let (root, playlist) = try openPlaylist([first, second], nextOffset: nil)
        let page = try XCTUnwrap(library.directory)

        library.playTracks(in: page, from: try node("first", "Audio"))
        library.playTracks(in: page, from: try node("clip", "Video"))
        XCTAssertTrue(songs.isEmpty)
        XCTAssertFalse(library.musicLoading)

        // Play in the header and a row button both enter through playTracks/playMusic.
        library.playMusic(playlist, from: nil)
        XCTAssertEqual(songs, [[root.id, playlist.id, first.id]])
        try grant(first.id)
        XCTAssertEqual(library.musicQueue.map(\.id), ["first", "second"])
        XCTAssertTrue(library.musicTrack === first)

        library.playMusic(playlist, from: second)
        try grant(second.id)
        XCTAssertEqual(decoder.starts, [0, 1])

        library.signOut()
        XCTAssertNil(library.musicTrack)
        library.playTracks(in: page, from: first)
        XCTAssertEqual(songs.count, 2)
    }

    func testFailedPageReportsAnErrorInsteadOfPlayingAPartialList() throws {
        let only = try node("only", "Audio")
        _ = try openPlaylist([only], nextOffset: 1)
        let page = try XCTUnwrap(library.directory)
        library.playTracks(in: page, from: only)
        try deliver(JellyfinReply(error: "Could not read this folder."))
        XCTAssertTrue(songs.isEmpty)
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(library.musicError, "Could not read this folder.")
        XCTAssertNil(library.musicTrack)
    }
}
