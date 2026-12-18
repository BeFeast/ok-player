import XCTest
@testable import OKPlayerShell

final class JellyfinLibraryPathTests: XCTestCase {
    private var roots: [JellyfinNode] = []
    private var requests: [[String: Any]] = []
    private var pending: [(JellyfinReply) -> Void] = []
    private var homeLoads = 0
    private var libraryPlay: String?
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility": reply(JellyfinReply(libraries: self.roots))
        case "resume":
            self.homeLoads += 1
            reply(JellyfinReply(items: []))
        case "recent", "history", "search": reply(JellyfinReply(items: []))
        case "children", "details":
            self.requests.append(request)
            self.pending.append(reply)
        case "playmusic":
            self.libraryPlay = request["root"] as? String
            reply(JellyfinReply(error: "No decoder in this test."))
        case "logout": reply(JellyfinReply())
        default: XCTFail("Unexpected request")
        }
    }

    private func node(_ id: String, _ kind: String = "Folder", music: Bool = false) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": "Collection", "kind": kind, "folder": kind != "Audio"]
        if music { row["collection"] = "music" }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func connect(_ libraries: [JellyfinNode]) {
        roots = libraries
        library.connect(password: "fixture")
    }

    private func deliver(_ response: JellyfinReply) throws {
        let reply = try XCTUnwrap(pending.first)
        pending.removeFirst()
        reply(response)
    }

    func testTwentiethLibraryRestoresNestedPathAcrossOverviewAndPlayerReturn() throws {
        let libraries = try (1...20).map { try node("root-\($0)") }
        connect(libraries)
        library.openLibrary(libraries[19])
        let root = try XCTUnwrap(library.directory)
        let child = try node("child")
        try deliver(JellyfinReply(entries: [child]))
        root.anchor = child.id
        library.openFolder(child)
        let nested = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: [try node("one")], nextOffset: 36))
        nested.anchor = "one"
        nested.filter = "Coll"
        library.loadMore(nested)
        library.openLibrary(libraries[0])
        let other = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: [try node("two")], nextOffset: 72))
        try deliver(JellyfinReply(entries: [try node("other")]))
        other.anchor = "other"
        library.loadMore(nested)
        XCTAssertTrue(pending.isEmpty)
        XCTAssertEqual(other.entries.map(\.id), ["other"])
        library.openLibrary(libraries[19])
        library.openLibrary(libraries[19])
        library.dismiss()
        library.revisitHome()
        XCTAssertEqual(homeLoads, 1)
        XCTAssertTrue(library.directory === nested)
        XCTAssertEqual(library.directory?.anchor, "one")
        XCTAssertEqual(library.directory?.filter, "Coll")
        XCTAssertEqual(library.directory?.entries.map(\.id), ["one", "two"])
        XCTAssertFalse(nested.loading)
        library.loadMore(nested)
        XCTAssertEqual(requests.last?["offset"] as? Int, 72)
        try deliver(JellyfinReply(entries: []))
        library.show(.home)
        XCTAssertNil(library.directory)
        library.openLibrary(libraries[0])
        XCTAssertTrue(library.directory === other)
        XCTAssertEqual(library.directory?.anchor, "other")
        library.openLibrary(libraries[19])
        XCTAssertTrue(library.directory === nested)
        library.backToParent()
        XCTAssertTrue(library.directory === root)
        XCTAssertEqual(library.directory?.anchor, child.id)
        library.backToParent()
        XCTAssertNil(library.directory)
        library.openLibrary(libraries[19])
        XCTAssertTrue(library.directory === root)
        XCTAssertEqual(requests.count, 5)
    }

    func testReturningBeforeFirstPageDoesNotDuplicateRequestOrLoseRetry() throws {
        let a = try node("a"), b = try node("b")
        connect([a, b])
        library.openLibrary(a)
        let first = try XCTUnwrap(library.directory)
        library.openLibrary(b)
        library.openLibrary(a)
        library.loadMore(first)
        XCTAssertEqual(pending.count, 2)
        try deliver(JellyfinReply(entries: [try node("one")]))
        try deliver(JellyfinReply(error: "Offline"))
        XCTAssertEqual(library.directory?.entries.map(\.id), ["one"])
        library.query = "Sea"
        library.search()
        library.openLibrary(b)
        let second = try XCTUnwrap(library.directory)
        XCTAssertEqual(second.error, "Offline")
        XCTAssertFalse(second.loading)
        library.loadMore(second)
        try deliver(JellyfinReply(entries: [try node("two")]))
        XCTAssertEqual(requests.compactMap { $0["root"] as? String }, ["a", "b", "b"])
        XCTAssertEqual(second.entries.map(\.id), ["two"])
    }

    func testSwitchFromDetailsRejectsPreviousReplyForTheSameMovie() throws {
        let a = try node("a"), b = try node("b")
        let data = """
        {"id":"film","title":"Sea","kind":"Movie","folder":false,"video":{
        "id":"film","title":"Sea","kind":"Movie","duration":90,"position":0,"progress":0,"artwork":false}}
        """
        let film = try JSONDecoder().decode(JellyfinNode.self, from: Data(data.utf8))
        connect([a, b])
        library.openLibrary(a)
        try deliver(JellyfinReply(entries: [film]))
        library.openLibrary(b)
        try deliver(JellyfinReply(entries: [film]))
        library.selectVideo(film)
        library.loadDetails(try XCTUnwrap(film.video))
        library.openLibrary(a)
        XCTAssertNil(library.selection)
        XCTAssertTrue(library.directory?.node === a)
        library.selectVideo(film)
        try deliver(JellyfinReply(error: "Abandoned details"))
        XCTAssertFalse(library.detailsFailed)
        XCTAssertEqual(library.selection?.id, film.id)
    }

    func testAlbumFinishesUnderOriginalRootWhileBrowsingAnotherMusicGrid() throws {
        let studio = try node("studio", music: true), live = try node("live", music: true)
        let album = try node("album", "MusicAlbum")
        connect([studio, live])
        library.openLibrary(studio)
        let grid = try XCTUnwrap(library.musicGrid)
        try deliver(JellyfinReply(entries: [album]))
        grid.anchor = album.id
        library.openAlbum(album)
        let detail = try XCTUnwrap(library.directory)
        library.playMusic(album, from: nil)
        library.openLibrary(live)
        try deliver(JellyfinReply(entries: [try node("song", "Audio")], nextOffset: 1))
        try deliver(JellyfinReply(entries: [try node(album.id, "MusicAlbum")]))
        XCTAssertEqual(requests.compactMap { $0["root"] as? String }, ["studio", "studio", "live", "studio"])
        try deliver(JellyfinReply(entries: [try node("second", "Audio")]))
        XCTAssertEqual(libraryPlay, studio.id)
        XCTAssertTrue(library.directory?.node === live)
        library.openLibrary(studio)
        XCTAssertTrue(library.directory === detail)
        XCTAssertEqual(library.directory?.entries.map(\.id), ["song", "second"])
        library.backToParent()
        XCTAssertTrue(library.directory === grid)
        XCTAssertEqual(grid.anchor, album.id)
    }

    func testRevocationAndAccountChangesReleaseHiddenPathsEvenWithOutstandingRequests() throws {
        let a = try node("a"), b = try node("b")
        connect([a, b])
        library.openLibrary(a)
        weak var hidden = library.directory
        library.openLibrary(b)
        XCTAssertNotNil(hidden)
        try deliver(JellyfinReply(error: "Access denied", accessDenied: true))
        XCTAssertNil(hidden)
        XCTAssertTrue(library.libraries.isEmpty)
        XCTAssertNil(library.directory)
        try deliver(JellyfinReply(entries: [try node("late")]))
        library.refresh()
        library.openLibrary(a)
        weak var refreshing = library.directory
        library.openLibrary(b)
        library.setShowAdult(true)
        XCTAssertNil(refreshing)
        library.openLibrary(a)
        weak var regular = library.directory
        library.openLibrary(b)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(regular)
        library.openLibrary(a)
        weak var guest = library.directory
        library.openLibrary(b)
        library.signOut()
        XCTAssertNil(guest)
        connect([a, b])
        library.openLibrary(a)
        while pending.count > 1 {
            try deliver(JellyfinReply(error: "Old session", expired: true))
        }
        try deliver(JellyfinReply(entries: [try node("new")]))
        XCTAssertEqual(library.directory?.entries.map(\.id), ["new"])
        XCTAssertNil(library.problem)
    }
}
