import XCTest
@testable import OKPlayerShell

final class JellyfinDirectoryTests: XCTestCase {
    private var roots: [JellyfinNode] = []
    private var privacy: [Bool] = []
    private var requests: [[String: Any]] = []
    private var pending: [(JellyfinReply) -> Void] = []
    private var hidden = JellyfinReply(error: "not asked for here")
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
        case "folders": reply(self.hidden)
        case "opened": break
        case "children", "find":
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

    private func film(grouped: Bool = false) throws -> JellyfinNode {
        let json = """
        {"id":"film","title":"Sea","kind":"Movie","folder":false,"video":{
            "id":"film","title":"Sea","kind":"Movie","movieKey":\(grouped ? "\"sea\"" : "null"),"duration":600,"position":0,"progress":0,"artwork":false}}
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

    private func title(_ id: String, _ name: String) throws -> JellyfinTitle {
        try JSONDecoder().decode(JellyfinTitle.self, from: Data("""
        {"id":"\(id)","title":"\(name)","kind":"Video","duration":60,"position":0,"progress":0,"artwork":false}
        """.utf8))
    }

    private func finds() -> [[String]] {
        requests.filter { $0["action"] as? String == "find" }
            .map { [$0["root"], $0["parent"], $0["query"]].map { $0 as? String ?? "" } }
    }

    /// A folder with one folder and a film, `Sea`, in it.
    private func openFolder() throws -> JellyfinDirectory {
        library.openLibrary(try login())
        try deliver(JellyfinReply(entries: [try folder("below", title: "Seaside"), try film()]))
        return try XCTUnwrap(library.directory)
    }

    func testReloadLeavesThePlayingQueueIntact() throws {
        library.openLibrary(try login())
        let song = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"song","title":"Song","kind":"Audio","folder":false}
        """.utf8))
        try deliver(JellyfinReply(entries: [song], missing: "Unchecked", reloadFolder: true))
        let page = try XCTUnwrap(library.directory)
        library.musicSession.playing = page
        let count = requests.count
        library.loadMore(page, retry: 0)
        XCTAssertEqual(requests.count, count)
        XCTAssertEqual(library.musicSession.queue.map { $0.id }, ["song"])
        library.musicSession.playing = nil
        library.loadMore(page, retry: 0)
        XCTAssertEqual(requests.count, count + 1)
    }

    func testReloadRebuildsMovieFilesFromTheFirstPage() throws {
        library.openLibrary(try login())
        try deliver(JellyfinReply(entries: [try folder("below")], nextOffset: 36))
        let page = try XCTUnwrap(library.directory)
        library.loadMore(page)
        try deliver(JellyfinReply(entries: [], missing: "Unchecked", reloadFolder: true))
        library.loadMore(page, retry: 36)
        XCTAssertEqual(requests.last?["offset"] as? Int, 0)
        XCTAssertNil(requests.last?["retry"])
        try deliver(JellyfinReply(entries: [try film(grouped: true)]))
        let video = try XCTUnwrap(page.entries.first?.video)
        XCTAssertEqual(page.files(of: video), [video])
        XCTAssertFalse(page.reloadFolder)
        XCTAssertTrue(page.missingPages.isEmpty)
        library.selectVideo(try XCTUnwrap(page.entries.first))
        XCTAssertEqual(library.selection?.id, "film")
    }

    func testRetryAddsOnlyRecoveredCollectionsWithoutRestoringWithdrawnRows() throws {
        func node(_ n: Int) throws -> JellyfinNode {
            let data = Data("""
            {"id":"\(n)","title":"Set \(n)","kind":"BoxSet","folder":true,"folderIndex":\(n)}
            """.utf8)
            return try JSONDecoder().decode(JellyfinNode.self, from: data)
        }
        library.openLibrary(try login())
        try deliver(JellyfinReply(entries: try (0..<36).map(node), nextOffset: 36))
        let page = try XCTUnwrap(library.directory)
        library.loadMore(page)
        try deliver(JellyfinReply(entries: try [36, 38, 39].map(node), missing: "One unchecked collection"))
        _ = page.withdraw { $0.id == "2" }
        library.loadMore(page, retry: 36)
        XCTAssertEqual(requests.last?["offset"] as? Int, 36)
        XCTAssertEqual(requests.last?["retry"] as? Bool, true)
        try deliver(JellyfinReply(entries: [try node(37)]))
        XCTAssertEqual(page.entries.map(\.id), (0..<40).filter { $0 != 2 }.map { String($0) })
        XCTAssertTrue(page.missingPages.isEmpty)
        XCTAssertNil(page.nextOffset)
    }

    /// ok-player#1761
    func testTheFilterAlsoFindsWhatIsInTheFoldersBelow() throws {
        let page = try openFolder()
        page.filter = " s"
        library.find(in: page)
        XCTAssertTrue(finds().isEmpty, "one letter is not looked for")
        page.filter = " sea "
        library.find(in: page)
        library.find(in: page)
        XCTAssertEqual(finds(), [["root", "root", "sea"]], "once for each text")
        XCTAssertEqual(page.shown.map(\.id), ["below", "film"])
        XCTAssertEqual(page.currentFound?.searching, true)
        try deliver(JellyfinReply(items: [try title("film", "Sea"), try title("deep", "Sea at night")]))
        XCTAssertEqual(page.shown.map(\.id), ["below", "film", "deep"], "what the page lists comes once, and first")
        XCTAssertEqual(page.entries.map(\.id), ["below", "film"])
        let deep = try XCTUnwrap(page.shown.last)
        library.selectVideo(deep)
        XCTAssertEqual(library.selection?.id, "deep")
        XCTAssertTrue(library.copies(for: try XCTUnwrap(deep.video)).isEmpty)
        library.selection = nil
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page.shown.count, 3, "back from the film")
        page.pick(deep, through: false, in: page.shown)
        page.filter = "side"
        XCTAssertEqual(page.shown.map(\.id), ["below"], "what was found is about the text before")
        XCTAssertEqual(page.playlistPicks.map(\.id), ["deep"])
    }

    /// ok-player#1761
    func testAnAnswerAboutAnotherTextIsDroppedAndAnErrorCanBeTriedAgain() throws {
        let page = try openFolder()
        page.filter = "sea"
        library.find(in: page)
        page.filter = "seal"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("old", "Sea")]))
        XCTAssertTrue(page.shown.isEmpty)
        XCTAssertEqual(page.currentFound?.searching, true)
        try deliver(JellyfinReply(error: "Offline"))
        XCTAssertEqual(page.currentFound?.error, "Offline")
        library.find(in: page)
        XCTAssertEqual(finds().count, 2)
        library.find(in: page, again: true)
        XCTAssertNil(page.currentFound?.error)
        try deliver(JellyfinReply(items: [try title("seal", "Seal")]))
        XCTAssertEqual(page.shown.map(\.id), ["seal"])
    }

    /// ok-player#1761
    func testAFolderHasAFilterOfItsOwnAndBackFindsAgainWhatTheCoreLetGo() throws {
        let page = try openFolder()
        page.filter = "sea"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("deep", "Sea at night")]))
        library.openFolder(try XCTUnwrap(page.shown.first))
        let below = try XCTUnwrap(library.directory)
        XCTAssertEqual(below.filter, "")
        below.filter = "sea"
        library.find(in: below)
        XCTAssertEqual(finds().count, 1, "the folder has not been listed yet")
        below.filter = ""
        try deliver(JellyfinReply(entries: []))
        library.backToParent()
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page.filter, "sea")
        XCTAssertEqual(page.shown.map(\.id), ["below", "film", "deep"], "nothing else was looked for")
        library.openFolder(try XCTUnwrap(page.entries.first))
        let again = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: []))
        again.filter = "night"
        library.find(in: again)
        try deliver(JellyfinReply(items: [try title("deep", "Sea at night")]))
        library.backToParent()
        XCTAssertNil(page.currentFound, "the core knows only the last search")
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("deep", "Sea at night")]))
        XCTAssertEqual(page.shown.map(\.id), ["below", "film", "deep"])
        XCTAssertEqual(finds(), [["root", "root", "sea"], ["root", "below", "night"], ["root", "root", "sea"]])
    }

    /// ok-player#1761
    func testARefusedFolderTakesWhatWasFoundWithIt() throws {
        library.openLibrary(try login())
        try deliver(JellyfinReply(entries: [try folder("below"), try folder("other")], nextOffset: 36))
        let page = try XCTUnwrap(library.directory)
        page.filter = "sea"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("deep", "Sea")]))
        XCTAssertEqual(page.shown.map(\.id), ["deep"])
        library.openFolder(try XCTUnwrap(page.entries.first))
        try deliver(JellyfinReply(error: "Access denied", accessDenied: true,
                                  closed: [JellyfinClosedFolder(root: "root", id: "below")]))
        XCTAssertTrue(library.directory === page)
        XCTAssertTrue(page.shown.isEmpty)
        library.find(in: page)
        XCTAssertEqual(finds().count, 2, "it is looked for again")
    }

    /// ok-player#1761
    func testOtherHiddenFoldersAskForTheSearchAgain() throws {
        hidden = JellyfinReply(folders: "loading", hiddenSet: 0)
        library.asksForFolders = true
        let page = try openFolder()
        page.filter = "sea"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("deep", "Sea"), try title("adult", "Sea")]))
        hidden = JellyfinReply(folders: "ready", hiddenSet: 1)
        let asked = expectation(description: "the search is sent again")
        func look() {
            if finds().count == 2 { asked.fulfill() } else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.02, execute: look) }
        }
        look()
        wait(for: [asked], timeout: 20)
        XCTAssertEqual(page.shown.map(\.id), ["below", "film", "deep", "adult"], "it stays until the answer")
        try deliver(JellyfinReply(items: [try title("deep", "Sea")]))
        XCTAssertEqual(page.shown.map(\.id), ["below", "film", "deep"])
    }

    /// Runs the main loop until the core was asked for the hidden folders and has said `reply`.
    private func hide(_ reply: JellyfinReply, until done: @escaping () -> Bool) {
        hidden = reply
        let told = expectation(description: "the hidden folders are known")
        func look() {
            if done() { told.fulfill() } else { DispatchQueue.main.asyncAfter(deadline: .now() + 0.02, execute: look) }
        }
        look()
        wait(for: [told], timeout: 20)
    }

    /// ok-player#1761
    func testOtherHiddenFoldersWhileTheFolderIsSortedAnewLeaveNothingOfTheSearch() throws {
        hidden = JellyfinReply(folders: "loading", hiddenSet: 0)
        library.asksForFolders = true
        library.openLibrary(try login())
        try deliver(JellyfinReply(entries: [try folder("below"), try film()], sortable: true))
        let page = try XCTUnwrap(library.directory)
        page.filter = "sea"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("adult", "Sea")]))
        library.selectSort(try XCTUnwrap(library.sortOptions(for: page).first { $0 != page.sort }), for: page)
        XCTAssertEqual(page.nextOffset, 0)
        XCTAssertEqual(page.shown.map(\.id), ["adult"])
        hide(JellyfinReply(folders: "ready", hiddenSet: 1)) { page.found == nil }
        XCTAssertTrue(page.shown.isEmpty)
        XCTAssertEqual(finds().count, 1)
        try deliver(JellyfinReply(entries: [try folder("below"), try film()], sortable: true))
        library.find(in: page)
        XCTAssertEqual(finds().count, 2)
    }

    /// ok-player#1761
    func testARepeatedSearchThatFailsShowsNothingOfTheOneBefore() throws {
        hidden = JellyfinReply(folders: "loading", hiddenSet: 0)
        library.asksForFolders = true
        let page = try openFolder()
        page.filter = "sea"
        library.find(in: page)
        try deliver(JellyfinReply(items: [try title("adult", "Sea")]))
        hide(JellyfinReply(folders: "ready", hiddenSet: 1)) { self.finds().count == 2 }
        try deliver(JellyfinReply(error: "Offline"))
        XCTAssertEqual(page.shown.map(\.id), ["below", "film"])
        XCTAssertEqual(page.currentFound?.error, "Offline")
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

    func testDeniedAccessClosesTheLibraryAndRefreshReturnsRenamedRoots() throws {
        let root = try login()
        library.openFolder(root)
        let page = try XCTUnwrap(library.directory)
        let video = try film()
        try deliver(JellyfinReply(entries: [video], nextOffset: 36))
        library.loadMore(page)
        library.selectVideo(video)
        XCTAssertNotNil(library.selection)
        try deliver(JellyfinReply(error: "Access denied", accessDenied: true))
        XCTAssertTrue(library.folders.isEmpty)
        XCTAssertTrue(library.libraries.first === root)
        XCTAssertNil(library.selection)
        XCTAssertEqual(library.problem, "Access denied")
        library.loadMore(page)
        XCTAssertTrue(pending.isEmpty)
        roots = [try folder("root", title: "Renamed")]
        library.refresh()
        XCTAssertEqual(library.libraries.map(\.title), ["Renamed"])
        XCTAssertNil(library.problem)
        XCTAssertEqual(library.user, "Viewer")
    }
}
