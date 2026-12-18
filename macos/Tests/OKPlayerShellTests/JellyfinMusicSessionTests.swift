import XCTest
@testable import OKPlayerShell

final class JellyfinMusicSessionTests: XCTestCase {
    private func node(_ id: String, _ kind: String) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind, "folder": kind != "Audio"]
        if kind == "CollectionFolder" { row["collection"] = "music" }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    func testPlayWaitsForCompleteAlbumAndNavigatingElsewhereDoesNotRetargetIt() throws {
        let root = try node("Studio", "CollectionFolder")
        let a = try node("Morning", "MusicAlbum")
        let b = try node("Evening", "MusicAlbum")
        let intro = try node("Intro", "Audio")
        let song = try node("Fields", "Audio")
        let other = try node("Clouds", "Audio")
        var complete: ((JellyfinReply) -> Void)?
        var play: ((JellyfinReply) -> Void)?
        var requested: [String] = []
        var requests = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "resume", "recent", "history": reply(JellyfinReply(items: []))
            case "children":
                requests += 1
                XCTAssertEqual(request["music"] as? Bool, true)
                XCTAssertEqual(request["root"] as? String, root.id)
                switch request["parent"] as? String ?? "" {
                case root.id: reply(JellyfinReply(entries: [a, b]))
                case b.id: reply(JellyfinReply(entries: [other]))
                default:
                    if request["offset"] as? Int == 0 { reply(JellyfinReply(entries: [intro], nextOffset: 1)) }
                    else { complete = reply }
                }
            case "playmusic":
                requested = ["root", "parent", "id"].compactMap { request[$0] as? String }
                play = reply
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected music request")
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        let grid = try XCTUnwrap(library.musicGrid)
        library.playMusic(a, from: nil)
        XCTAssertTrue(library.musicLoading)
        XCTAssertNil(play)
        library.openAlbum(b)
        try XCTUnwrap(complete)(JellyfinReply(entries: [song]))
        XCTAssertTrue(library.directory?.node === b)
        XCTAssertEqual(requested, [root.id, a.id, intro.id])
        try XCTUnwrap(play)(JellyfinReply(error: "Unavailable"))
        XCTAssertEqual(library.musicError, "Unavailable")
        XCTAssertFalse(library.musicLoading)
        library.openAlbum(a)
        XCTAssertEqual(library.directory?.entries.map(\.id), [intro.id, song.id])
        library.backToParent()
        XCTAssertTrue(library.musicGrid === grid)
        XCTAssertEqual(requests, 4)

        library.playMusic(a, from: other)
        XCTAssertEqual(requested, [root.id, a.id, intro.id])
        library.playMusic(a, from: song)
        XCTAssertEqual(requested, [root.id, a.id, song.id])
        library.dismiss()
        try XCTUnwrap(play)(JellyfinReply(stream: "okpjellyfin://discarded/Music.flac"))
        XCTAssertNil(library.musicTrack)
        XCTAssertFalse(library.musicLoading)
        library.playMusic(a, from: song)
        library.signOut()
        try XCTUnwrap(play)(JellyfinReply(stream: "okpjellyfin://discarded/Music.flac"))
        XCTAssertNil(library.musicTrack)
        XCTAssertNil(library.musicGrid)
        XCTAssertTrue(library.musicQueue.isEmpty)
    }
}
