import XCTest
@testable import OKPlayerShell

final class JellyfinDirectoryTests: XCTestCase {
    private var roots: [JellyfinNode] = []
    private var privacy: [Bool] = []
    private var requests: [[String: Any]] = []
    private var pending: [(JellyfinReply) -> Void] = []
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: request["username"] as? String))
        case "visibility":
            let guest = request["private_session"] as? Bool == true
            XCTAssertEqual(request["libraries"] as? Bool, true)
            XCTAssertEqual(request["viewing"] == nil, guest)
            self.privacy.append(guest)
            reply(JellyfinReply(libraries: self.roots))
        case "resume", "recent", "history": reply(JellyfinReply(items: []))
        case "movies": reply(JellyfinReply(items: [], page: JellyfinPage(
            offset: 0, first: 0, last: 0, total: 0, previous: nil, next: nil)))
        case "discover", "search": reply(JellyfinReply(items: []))
        case "children":
            self.requests.append(request)
            self.pending.append(reply)
        case "logout": reply(JellyfinReply())
        default: XCTFail("Unexpected request")
        }
    }

    private func folder(_ id: String, title: String? = nil) throws -> JellyfinNode {
        let row: [String: Any] = ["id": id, "title": title ?? id, "kind": "Folder", "folder": true]
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func film() throws -> JellyfinNode {
        let json = """
        {"id":"film","title":"Sea","kind":"Movie","folder":false,"video":{
            "id":"film","title":"Sea","kind":"Movie","duration":600,"position":0,"progress":0,"artwork":false}}
        """
        return try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    private func login(_ name: String = "Viewer") throws -> JellyfinNode {
        roots = [try folder("root", title: "Collection")]
        library.configureHistory(directory: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        library.username = name
        library.connect(password: "fixture")
        return try XCTUnwrap(library.libraries.first)
    }

    private func deliver(_ response: JellyfinReply) throws {
        let reply = try XCTUnwrap(pending.first)
        pending.removeFirst()
        reply(response)
    }

    func testMenuOpensServerRootsFromMoviesAndRejectsOldMenuItemsAfterLogin() throws {
        let old = try login()
        library.show(.movies)
        library.openLibrary(old)
        XCTAssertTrue(library.directory?.node === old)
        try deliver(JellyfinReply(entries: [try folder("episode")]))
        library.backToParent()
        XCTAssertNil(library.directory)
        XCTAssertEqual(library.shelf, .home)
        library.signOut()
        let current = try login("Other")
        library.query = "Sea"
        library.search()
        library.openLibrary(old)
        XCTAssertNil(library.directory)
        XCTAssertEqual(library.searchTerm, "Sea")
        library.openLibrary(current)
        XCTAssertTrue(library.directory?.node === current)
        XCTAssertTrue(library.searchTerm.isEmpty)
        XCTAssertEqual(requests.count, 2)
    }

    func testFolderKeepsOneRowAcrossPagesAndBothFilesUntilLeaving() throws {
        func file(_ id: String) throws -> JellyfinNode {
            let json = """
            {"id":"\(id)","title":"Sea","kind":"Movie","folder":false,"video":{
                "id":"\(id)","title":"Sea","kind":"Movie","movieKey":"same",
                "duration":600,"position":0,"progress":0,"artwork":false}}
            """
            return try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
        }
        library.openLibrary(try login())
        let page = try XCTUnwrap(library.directory)
        let first = try file("a"), second = try file("b")
        try deliver(JellyfinReply(entries: [first], nextOffset: 36))
        library.loadMore(page)
        try deliver(JellyfinReply(entries: [first, second]))
        XCTAssertEqual(page.entries.map(\.id), ["a"])
        let item = try XCTUnwrap(second.video)
        XCTAssertEqual(library.copies(for: item).map(\.id), ["a", "b"])
        library.selection = item
        XCTAssertEqual(library.selection?.id, "b")
        library.backToParent()
        library.selection = item
        XCTAssertNil(library.selection)
    }

    func testMoreRequiresAnExplicitRequestAndKeepsOnlyTheFirstRowForEachID() throws {
        library.openFolder(try login())
        let page = try XCTUnwrap(library.directory)
        let first = try folder("one")
        try deliver(JellyfinReply(entries: [first], nextOffset: 36))
        XCTAssertEqual(requests.count, 1)
        XCTAssertFalse(page.loading)
        library.loadMore(page)
        library.loadMore(page)
        XCTAssertTrue(page.loading)
        try deliver(JellyfinReply(entries: [try folder("one"), try folder("two"), try folder("two")]))
        library.loadMore(page)
        XCTAssertEqual(requests.compactMap { $0["offset"] as? Int }, [0, 36])
        XCTAssertEqual(page.entries.map(\.id), ["one", "two"])
        XCTAssertTrue(page.entries.first === first)
        XCTAssertNil(page.nextOffset)
    }

    func testBackRestoresTheParentAndAnOldResponseCannotPopulateAReopenedFolder() throws {
        library.openFolder(try login())
        let parent = try XCTUnwrap(library.directory)
        let child = try folder("album")
        try deliver(JellyfinReply(entries: [child]))
        parent.anchor = child.id
        library.openFolder(child)
        let abandoned = try XCTUnwrap(library.directory)
        library.backToParent()
        XCTAssertTrue(library.directory === parent)
        XCTAssertEqual(parent.anchor, child.id)
        library.openFolder(child)
        try deliver(JellyfinReply(entries: [try folder("late")]))
        XCTAssertTrue(abandoned.entries.isEmpty)
        XCTAssertEqual(library.directory?.loading, true)
        try deliver(JellyfinReply(entries: [try folder("current")]))
        XCTAssertEqual(library.directory?.entries.map(\.id), ["current"])
        XCTAssertEqual(requests.compactMap { $0["parent"] as? String }, ["root", "album", "album"])
        XCTAssertTrue(requests.allSatisfy { $0["root"] as? String == "root" })
    }

    func testSameIDsInAnotherAccountCannotReactivateOldControlsOrExpireTheNewLogin() throws {
        let oldRoot = try login()
        library.openFolder(oldRoot)
        let oldPage = try XCTUnwrap(library.directory)
        let oldFolder = try folder("album"), oldVideo = try film()
        try deliver(JellyfinReply(entries: [oldFolder, oldVideo], nextOffset: 36))
        library.openFolder(oldFolder)
        library.backToParent()
        library.openFolder(oldFolder)
        let oldChild = try XCTUnwrap(library.directory)
        library.signOut()
        XCTAssertTrue(library.folders.isEmpty && library.libraries.isEmpty)
        let currentRoot = try login("Second")
        library.openFolder(oldRoot)
        XCTAssertNil(library.directory)
        library.openFolder(currentRoot)
        try deliver(JellyfinReply(error: "Previous login expired", expired: true))
        try deliver(JellyfinReply(entries: [oldVideo]))
        XCTAssertEqual(library.user, "Second")
        XCTAssertNil(library.problem)
        XCTAssertTrue(oldChild.entries.isEmpty)
        XCTAssertEqual(library.directory?.loading, true)
        let currentVideo = try film()
        try deliver(JellyfinReply(entries: [try folder("album"), currentVideo], nextOffset: 36))
        library.loadMore(oldPage)
        library.openFolder(oldFolder)
        library.selectVideo(oldVideo)
        XCTAssertNil(library.selection)
        XCTAssertTrue(library.directory?.node === currentRoot)
        XCTAssertTrue(pending.isEmpty)
        library.selectVideo(currentVideo)
        XCTAssertEqual(library.selection?.id, "film")
    }

    func testPrivateTransitionRequestsFreshRootsAndRejectsThePreviousPage() throws {
        library.openFolder(try login())
        let old = try XCTUnwrap(library.directory)
        roots = [try folder("root")]
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(library.directory)
        library.openFolder(try XCTUnwrap(library.libraries.first))
        try deliver(JellyfinReply(entries: [try film()]))
        XCTAssertTrue(old.entries.isEmpty)
        XCTAssertEqual(library.directory?.loading, true)
        try deliver(JellyfinReply(entries: [try folder("public")]))
        XCTAssertEqual(library.directory?.entries.map(\.id), ["public"])
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertNil(library.directory)
        XCTAssertEqual(privacy, [false, true, false])
    }

    func testRetryKeepsThePreviousRowsAndRepeatsTheFailedOffset() throws {
        library.openFolder(try login())
        let page = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: [try folder("one")], nextOffset: 36))
        library.loadMore(page)
        try deliver(JellyfinReply(error: "Offline"))
        XCTAssertEqual(page.error, "Offline")
        XCTAssertFalse(page.loading)
        XCTAssertEqual(page.entries.map(\.id), ["one"])
        library.loadMore(page)
        XCTAssertNil(page.error)
        try deliver(JellyfinReply(entries: [try folder("two")]))
        XCTAssertEqual(requests.compactMap { $0["offset"] as? Int }, [0, 36, 36])
        XCTAssertEqual(page.entries.map(\.id), ["one", "two"])
    }

    func testDeniedAccessClearsTheTreeUntilRefreshReturnsRenamedRoots() throws {
        let root = try login()
        library.openFolder(root)
        let page = try XCTUnwrap(library.directory)
        let video = try film()
        try deliver(JellyfinReply(entries: [video], nextOffset: 36))
        library.loadMore(page)
        library.selectVideo(video)
        XCTAssertNotNil(library.selection)
        try deliver(JellyfinReply(error: "Access denied", accessDenied: true))
        XCTAssertTrue(library.folders.isEmpty && library.libraries.isEmpty)
        XCTAssertNil(library.selection)
        XCTAssertEqual(library.problem, "Access denied")
        library.loadMore(page)
        library.openFolder(root)
        XCTAssertTrue(pending.isEmpty)
        roots = [try folder("root", title: "Renamed")]
        library.refresh()
        XCTAssertEqual(library.libraries.map(\.title), ["Renamed"])
        XCTAssertNil(library.problem)
        XCTAssertEqual(library.user, "Viewer")
    }
}
