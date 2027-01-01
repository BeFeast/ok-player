import XCTest
@testable import OKPlayerShell

/// A film that came to the server appears in the lists that are open, and moves nothing else (#1917).
final class JellyfinNewsTests: XCTestCase {
    private var number: UInt64 = 0
    private var asked: [[String: Any]] = []
    private var held: [String: [(JellyfinReply) -> Void]] = [:]
    /// The actions that the test answers itself.
    private var holds: Set<String> = ["children", "news"]
    private var later: [(delay: TimeInterval, work: () -> Void)] = []
    private var films: [JellyfinTitle] = []
    private var home = JellyfinHome(continuing: [], recent: [])
    private var root: JellyfinNode!
    private lazy var library: JellyfinLibrary = {
        let library = JellyfinLibrary { [unowned self] request, reply in
            let action = request["action"] as? String ?? ""
            asked.append(request)
            if holds.contains(action) { held[action, default: []].append(reply); return }
            switch action {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "recent": reply(JellyfinReply(items: [], home: home))
            case "discover": reply(JellyfinReply(items: films))
            case "movies":
                let page = JellyfinPage(offset: 0, first: 1, last: films.count, total: films.count, previous: nil, next: nil)
                reply(JellyfinReply(items: films, page: page))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.asksForNews = true
        library.newsNumber = { [unowned self] in number }
        library.later = { [unowned self] in later.append(($0, $1)) }
        return library
    }()

    private func film(_ id: String, key: String? = nil) -> JellyfinTitle {
        var film = JellyfinTitle(id: id, title: id, kind: "Movie", series: nil, overview: nil, year: 2026, season: nil,
                                 episode: nil, duration: 60, position: 0, progress: 0, artwork: false)
        film.movieKey = key
        return film
    }

    private func node(_ id: String, title: String? = nil, key: String? = nil, folder: Bool = false) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": title ?? id, "kind": folder ? "Folder" : "Movie", "folder": folder]
        if !folder {
            var video: [String: Any] = ["id": id, "title": title ?? id, "kind": "Movie", "duration": 60, "position": 0,
                                        "progress": 0, "artwork": false]
            video["movieKey"] = key
            row["video"] = video
        }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func connect() throws {
        root = try node("films", folder: true)
        library.connect(password: "fixture")
        XCTAssertEqual(library.user, "Viewer")
    }

    private func answer(_ action: String, _ reply: JellyfinReply) throws {
        var waiting = try XCTUnwrap(held[action])
        XCTAssertFalse(waiting.isEmpty, action)
        let first = waiting.removeFirst()
        held[action] = waiting
        first(reply)
    }

    private func count(_ action: String) -> Int { asked.filter { $0["action"] as? String == action }.count }
    private func last(_ action: String) -> [String: Any]? { asked.last { $0["action"] as? String == action } }

    private func list(_ rows: [JellyfinNode], next: Int? = nil, news: UInt64) throws {
        var reply = JellyfinReply(entries: rows, nextOffset: next)
        reply.news = news
        try answer("children", reply)
    }

    private func openLibrary(_ rows: [JellyfinNode], next: Int? = nil) throws -> JellyfinDirectory {
        library.openLibrary(root)
        try list(rows, next: next, news: 1)
        return try XCTUnwrap(library.directory)
    }

    private func news(_ number: UInt64, removed: [String] = [], added: [JellyfinFolderNews.Added] = [],
                      next: Int? = nil) -> JellyfinReply {
        var reply = JellyfinReply()
        reply.news = number
        reply.folderNews = [JellyfinFolderNews(root: "films", parent: "films", removed: removed, added: added,
                                               nextOffset: next)]
        return reply
    }

    private func look(_ number: UInt64) {
        self.number = number
        library.lookForNews()
    }

    func testTheAnswerOfTheCoreIsRead() throws {
        let text = #"{"news":7,"home":{"continuing":[],"recent":[],"films":[]},"movies":true,"moviesFrom":0,"#
            + #""folders":[{"root":"r","parent":"p","removed":["x"],"added":[{"after":null,"entry":"#
            + #"{"id":"n","title":"N","kind":"Folder","folder":true}}],"nextOffset":73}],"#
            + #""reread":[{"root":"r","parent":"q"}],"hiddenSet":4,"closed":[{"root":"r","id":"c"}],"queued":[]}"#
        let reply = try JSONDecoder().decode(JellyfinNewsReply.self, from: Data(text.utf8)).reply
        XCTAssertEqual(reply.news, 7)
        XCTAssertEqual(reply.movies, true)
        XCTAssertEqual(reply.moviesFrom, 0)
        XCTAssertEqual(reply.folderNews?.first?.key, JellyfinFolderKey(root: "r", parent: "p"))
        XCTAssertEqual(reply.folderNews?.first?.removed, ["x"])
        XCTAssertNil(reply.folderNews?.first?.added.first?.after)
        XCTAssertEqual(reply.folderNews?.first?.added.first?.entry.id, "n")
        XCTAssertEqual(reply.folderNews?.first?.nextOffset, 73)
        XCTAssertEqual(reply.reread, [JellyfinFolderKey(root: "r", parent: "q")])
        XCTAssertEqual(reply.hiddenSet, 4)
        XCTAssertEqual(reply.closed, [JellyfinClosedFolder(root: "r", id: "c")])
        XCTAssertNotNil(reply.home?.films)
    }

    func testTheServerIsAskedForNothingUntilTheNumberGrows() throws {
        try connect()
        XCTAssertEqual(last("visibility")?["live"] as? Bool, true)
        for _ in 0..<5 { library.lookForNews() }
        XCTAssertEqual(count("news"), 0)
        look(3)
        look(3)
        XCTAssertEqual(count("news"), 1, "one at a time")
        try answer("news", news(3))
        look(3)
        XCTAssertEqual(count("news"), 1)
        look(4)
        XCTAssertEqual(count("news"), 2)
        try answer("news", JellyfinReply(error: "Away"))
        XCTAssertNil(library.problem, "what is on screen stays good")
        look(4)
        XCTAssertEqual(count("news"), 2)

        library.observePlayback(SessionSnapshot(), privateSession: true)
        look(9)
        XCTAssertEqual(count("news"), 2, "private")
        library.signOut()
        look(10)
        XCTAssertEqual(count("news"), 2, "signed out")
    }

    func testANewFilmComesBetweenTheRowsAndMovesNothing() throws {
        try connect()
        let rows = try [node("ant"), node("cat"), node("dog")]
        let page = try openLibrary(rows, next: 36)
        page.anchor = "cat"
        page.filter = "c"
        page.filteredAnchor = "cat"
        library.selectVideo(rows[1])
        XCTAssertEqual(library.selection?.id, "cat")
        look(2)
        let folder = try XCTUnwrap((last("news")?["folders"] as? [[String: Any]])?.first)
        XCTAssertEqual(folder["since"] as? UInt64, 1)
        XCTAssertEqual(folder["root"] as? String, "films")
        XCTAssertEqual(folder["parent"] as? String, "films")
        try answer("news", news(2, added: [.init(after: nil, entry: node("aaa")), .init(after: "ant", entry: node("bee"))],
                                next: 38))
        XCTAssertEqual(page.entries.map(\.id), ["aaa", "ant", "bee", "cat", "dog"])
        XCTAssertTrue(page.entries[3] === rows[1])
        XCTAssertEqual(page.anchor, "cat")
        XCTAssertEqual(page.filteredAnchor, "cat")
        XCTAssertEqual(page.filter, "c")
        XCTAssertEqual(page.nextOffset, 38)
        XCTAssertEqual(library.selection?.id, "cat", "the open film stays open")
        XCTAssertFalse(page.loading)
        XCTAssertEqual(count("children"), 1, "the folder is not read again")

        look(3)
        XCTAssertEqual((last("news")?["folders"] as? [[String: Any]])?.first?["since"] as? UInt64, 2)
        try answer("news", news(3, removed: ["cat"], next: 37))
        XCTAssertEqual(page.entries.map(\.id), ["aaa", "ant", "bee", "dog"])
        XCTAssertEqual(page.anchor, "dog", "the next row takes its place")
    }

    /// A folder without news is not in the answer, and its rows are right for that number all the same.
    func testAFolderWithoutNewsIsRightForTheNewNumberToo() throws {
        try connect()
        let page = try openLibrary([node("ant")])
        look(5)
        var nothing = JellyfinReply()
        nothing.news = 5
        try answer("news", nothing)
        XCTAssertEqual(page.since, 5)
        XCTAssertEqual(page.entries.map(\.id), ["ant"])
    }

    /// The second file of a film has no row. The core names it all the same.
    func testANewRowCanComeBehindAFileThatHasNone() throws {
        try connect()
        let page = try openLibrary([node("one", key: "k"), node("two", key: "k"), node("zoo")])
        XCTAssertEqual(page.entries.map(\.id), ["one", "zoo"])
        look(2)
        try answer("news", news(2, added: [.init(after: "two", entry: node("van"))]))
        XCTAssertEqual(page.entries.map(\.id), ["one", "van", "zoo"])
        look(3)
        try answer("news", news(3, removed: ["one"]))
        XCTAssertEqual(page.entries.map(\.id), ["two", "van", "zoo"], "the other file is the film now")
        XCTAssertEqual(page.count, 3)
    }

    func testThePageThatTheViewerScrollsToWaitsForTheNews() throws {
        try connect()
        let page = try openLibrary([node("ant"), node("bee")], next: 2)
        look(2)
        library.loadMore(page)
        XCTAssertEqual(count("children"), 1)
        try answer("news", news(2, added: [.init(after: "ant", entry: node("asp"))], next: 3))
        XCTAssertEqual(last("children")?["offset"] as? Int, 3)
        try list([node("cat")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "asp", "bee", "cat"])
        XCTAssertNil(page.error)
    }

    func testAFolderWhosePageIsOnItsWayIsAskedForAfterwards() throws {
        try connect()
        let page = try openLibrary([node("ant")], next: 1)
        library.loadMore(page)
        look(2)
        XCTAssertEqual((last("news")?["folders"] as? [[String: Any]])?.count, 0)
        try answer("news", news(2))
        library.lookForNews()
        XCTAssertEqual(count("news"), 1, "it is still on its way")
        try list([node("bee")], news: 2)
        library.lookForNews()
        XCTAssertEqual(count("news"), 2)
        XCTAssertEqual((last("news")?["folders"] as? [[String: Any]])?.count, 1)
    }

    func testAFolderThatIsReadAgainStaysOnScreenUntilItsRowsAreHere() throws {
        try connect()
        let old = try [node("ant"), node("bee"), node("cat")]
        let page = try openLibrary(old, next: 3)
        page.anchor = "bee"
        look(2)
        var again = JellyfinReply()
        again.news = 2
        again.reread = [JellyfinFolderKey(root: "films", parent: "films")]
        try answer("news", again)
        XCTAssertEqual(last("children")?["offset"] as? Int, 0)
        library.loadMore(page)
        XCTAssertEqual(count("children"), 2, "no second reader")
        try list([node("ant"), node("asp")], next: 2, news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "bee", "cat"])
        XCTAssertFalse(page.loading)
        XCTAssertEqual(last("children")?["offset"] as? Int, 2)
        try list([node("bee"), node("cat")], next: 4, news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "asp", "bee", "cat"])
        XCTAssertTrue(page.entries[2] === old[1])
        XCTAssertEqual(page.anchor, "bee")
        XCTAssertEqual(page.since, 2)
        XCTAssertEqual(last("children")?["offset"] as? Int, 4, "the viewer was at the end of the list")
    }

    func testAFolderThatCannotBeReadAgainKeepsItsRowsAndIsTriedLater() throws {
        try connect()
        let page = try openLibrary([node("ant")])
        look(2)
        // This does not fit: the list has no such row.
        try answer("news", news(2, added: [.init(after: "nobody", entry: node("bee"))]))
        XCTAssertEqual(page.entries.map(\.id), ["ant"])
        try answer("children", JellyfinReply(error: "Away"))
        XCTAssertEqual(page.entries.map(\.id), ["ant"])
        XCTAssertNil(page.error)
        XCTAssertEqual(later.last?.delay, JellyfinLibrary.rereadPause)
        later.last?.work()
        try list([node("ant"), node("bee")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "bee"])
    }

    /// Rows that were read before other folders were hidden are not shown.
    func testWhatIsHiddenWhileAFolderIsReadAgainDoesNotAppear() throws {
        try connect()
        let page = try openLibrary([node("ant"), node("bee")])
        look(2)
        var again = JellyfinReply()
        again.news = 2
        again.reread = [JellyfinFolderKey(root: "films", parent: "films")]
        try answer("news", again)
        try list([node("hidden")], next: 1, news: 2)
        look(3)
        var hides = JellyfinReply()
        hides.news = 3
        hides.hiddenSet = 8
        try answer("news", hides)
        XCTAssertEqual(library.hiddenSet, 8)
        try list([node("bee")], news: 3)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "bee"])
        XCTAssertEqual(last("children")?["offset"] as? Int, 0, "from the start")
        try list([node("bee")], news: 3)
        XCTAssertEqual(page.entries.map(\.id), ["bee"])
    }

    func testAnOrderThatTheViewerChoseMeanwhileIsNotPatched() throws {
        try connect()
        library.openLibrary(root)
        var first = JellyfinReply(entries: [try node("ant")], nextOffset: nil)
        first.news = 1
        first.sortable = true
        try answer("children", first)
        let page = try XCTUnwrap(library.directory)
        look(2)
        let other = try XCTUnwrap(library.sortOptions(for: page).first { $0 != page.sort })
        library.selectSort(other, for: page)
        try answer("news", news(2, added: [.init(after: "ant", entry: node("bee"))]))
        XCTAssertTrue(page.entries.isEmpty)
        XCTAssertNil(page.since)
        try list([node("zoo")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["zoo"])
    }

    func testMoviesAreOrderedAnewWithoutAnEmptyList() throws {
        films = [film("ant"), film("cat")]
        try connect()
        library.show(.movies)
        XCTAssertEqual(library.items.map(\.id), ["ant", "cat"])
        holds.insert("discover")
        look(2)
        var reply = JellyfinReply()
        reply.news = 2
        reply.movies = true
        try answer("news", reply)
        XCTAssertEqual(library.items.map(\.id), ["ant", "cat"])
        XCTAssertFalse(library.loading, "the viewer has asked for nothing")
        try answer("discover", JellyfinReply(items: [film("ant"), film("bee"), film("cat")]))
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee", "cat"])
        XCTAssertEqual(count("movies"), 1, "the server is not asked for the films again")
    }

    func testMoviesThatAreReadAgainStayOnScreenMeanwhile() throws {
        films = [film("ant"), film("cat")]
        try connect()
        library.show(.movies)
        holds.insert("movies")
        look(2)
        var reply = JellyfinReply()
        reply.news = 2
        reply.movies = true
        reply.moviesFrom = 0
        try answer("news", reply)
        XCTAssertEqual(last("movies")?["offset"] as? Int, 0)
        films = [film("bee")]
        try answer("movies", JellyfinReply(items: [film("bee")], page: JellyfinPage(
            offset: 0, first: 1, last: 1, total: 3, previous: nil, next: 1)))
        XCTAssertEqual(library.items.map(\.id), ["ant", "cat"])
        films = [film("ant"), film("bee"), film("cat")]
        try answer("movies", JellyfinReply(items: [film("ant"), film("cat")], page: JellyfinPage(
            offset: 1, first: 2, last: 3, total: 3, previous: 0, next: nil)))
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee", "cat"])
        XCTAssertFalse(library.loading)
    }

    func testTonightKeepsItsPicks() throws {
        films = [film("ant")]
        try connect()
        library.show(.tonight)
        let projections = count("discover")
        look(2)
        var reply = JellyfinReply()
        reply.news = 2
        reply.movies = true
        try answer("news", reply)
        XCTAssertEqual(count("discover"), projections)
        films = [film("ant"), film("bee")]
        library.show(.movies)
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee"], "and Movies is not the old list")
    }

    func testHomeShowsTheFilmsThatWereAddedLast() throws {
        home = JellyfinHome(continuing: [], recent: [film("episode")], films: [film("ant")])
        try connect()
        XCTAssertEqual(last("recent")?["films"] as? Bool, true)
        XCTAssertEqual(library.recent.map(\.id), ["ant"])
        look(2)
        var reply = JellyfinReply(home: JellyfinHome(continuing: [], recent: [], films: [film("new"), film("ant")]))
        reply.news = 2
        try answer("news", reply)
        XCTAssertEqual(library.recent.map(\.id), ["new", "ant"])
        XCTAssertEqual(library.items.map(\.id), ["new", "ant"])
        XCTAssertTrue(library.newEpisodes.isEmpty, "no rail without episodes")
    }

    private func episode(_ id: String) -> JellyfinTitle {
        JellyfinTitle(id: id, title: id, kind: "Episode", series: "Old series", overview: nil, year: nil, season: 3,
                      episode: 1, duration: 60, position: 0, progress: 0, artwork: false)
    }

    func testANewEpisodeOfAnOldSeriesHasARailOfItsOwn() throws {
        home = JellyfinHome(continuing: [film("begun")], recent: [film("ant")], films: [film("ant")])
        try connect()
        XCTAssertTrue(library.newEpisodes.isEmpty)
        look(2)
        var reply = JellyfinReply(home: JellyfinHome(continuing: [film("begun")],
                                                     recent: [episode("s3e1"), film("ant"), episode("other")],
                                                     films: [film("ant")]))
        reply.news = 2
        try answer("news", reply)
        XCTAssertEqual(library.newEpisodes.map(\.id), ["s3e1", "other"], "in the order of the core")
        XCTAssertEqual(library.recent.map(\.id), ["ant"])
        library.selection = episode("s3e1")
        XCTAssertEqual(library.selection?.id, "s3e1", "its card opens")
        library.selection = nil

        // Its folder is hidden now, and the core does not list it any more.
        look(3)
        reply = JellyfinReply(home: JellyfinHome(continuing: [film("begun")], recent: [film("ant"), episode("other")],
                                                 films: [film("ant")]))
        reply.news = 3
        reply.hiddenSet = 5
        try answer("news", reply)
        XCTAssertEqual(library.newEpisodes.map(\.id), ["other"])
        library.selection = episode("s3e1")
        XCTAssertNil(library.selection, "an old menu does not open it")
        library.signOut()
        XCTAssertTrue(library.newEpisodes.isEmpty)
    }

    func testTheRailOfEpisodesSaysWhenItHasOtherVideosToo() throws {
        home = JellyfinHome(continuing: [], recent: [episode("s3e1")], films: [])
        try connect()
        XCTAssertEqual(library.newEpisodesTitle, "New episodes")
        let holiday = JellyfinTitle(id: "holiday", title: "holiday", kind: "Video", series: nil, overview: nil, year: nil,
                                    season: nil, episode: nil, duration: 60, position: 0, progress: 0, artwork: false)
        look(2)
        var reply = JellyfinReply(home: JellyfinHome(continuing: [], recent: [episode("s3e1"), holiday], films: []))
        reply.news = 2
        try answer("news", reply)
        XCTAssertEqual(library.newEpisodes.map(\.id), ["s3e1", "holiday"])
        XCTAssertEqual(library.newEpisodesTitle, "New episodes and videos")
    }

    /// A core that does not tell films apart: the one rail has all, and nothing is there twice.
    func testWithoutFilmsOfTheirOwnEverythingStaysInOneRail() throws {
        home = JellyfinHome(continuing: [], recent: [film("ant"), episode("s3e1")])
        try connect()
        XCTAssertEqual(library.recent.map(\.id), ["ant", "s3e1"])
        XCTAssertTrue(library.newEpisodes.isEmpty)
    }
}
