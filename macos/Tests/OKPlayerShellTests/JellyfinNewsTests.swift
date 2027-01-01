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
    private var viewing = false
    private var profile: String?
    private var history: [JellyfinTitle] = []
    private let decoder = Decoder()

    private final class Decoder: MusicResuming {
        func freeze() -> MusicFreeze { .reply(nil) }
        func openPaused(_ stream: String, index: Int, count: Int, position: Double, volume: Double) { opened.append(index) }
        private(set) var opened: [Int] = []
        private(set) var stops = 0
        private var replies: [(MusicSnapshot?) -> Void] = []
        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) { opened.append(index) }
        func stop(_ completion: @escaping () -> Void) { stops += 1; completion() }
        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) { replies.append(reply) }
        func discard(_ stream: String) {}

        func isReady(_ index: Int, of count: Int) throws {
            let reply = try XCTUnwrap(replies.last)
            replies = []
            reply(MusicSnapshot(index: index, next: nil, position: 5, paused: true, failed: false, finished: false,
                                codec: "flac", order: Array(0..<count)))
        }

        func plays(_ index: Int, of count: Int, next: Int?) throws {
            // The commands before it are of a song that is over.
            let reply = try XCTUnwrap(replies.last)
            replies = []
            reply(MusicSnapshot(index: index, next: next, position: 3, paused: false, failed: false, finished: false,
                                codec: "flac", order: Array(0..<count)))
        }
    }
    private lazy var library: JellyfinLibrary = {
        let library = JellyfinLibrary { [unowned self] request, reply in
            let action = request["action"] as? String ?? ""
            asked.append(request)
            if holds.contains(action) { held[action, default: []].append(reply); return }
            switch action {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root], viewing: viewing, playlistProfile: profile))
            case "history": reply(JellyfinReply(items: history))
            case "playmusic": reply(JellyfinReply(stream: "okpjellyfin://" + (request["id"] as? String ?? "")))
            case "recent": reply(JellyfinReply(items: [], home: home))
            case "discover": reply(JellyfinReply(items: films))
            case "movies":
                let page = JellyfinPage(offset: 0, first: 1, last: films.count, total: films.count, previous: nil, next: nil)
                reply(JellyfinReply(items: films, page: page))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.asksForNews = true
        library.musicSession.decoder = decoder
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

    private func movies(_ ids: [String], from offset: Int = 0, total: Int, next: Int? = nil) -> JellyfinReply {
        JellyfinReply(items: ids.map { film($0) }, page: JellyfinPage(
            offset: offset, first: offset + 1, last: offset + ids.count, total: total, previous: nil, next: next))
    }

    private func moviesNews(_ number: UInt64, anew: Bool = false) -> JellyfinReply {
        var reply = JellyfinReply()
        reply.news = number
        reply.movies = true
        reply.moviesFrom = anew ? 0 : nil
        return reply
    }

    private func again(_ number: UInt64) -> JellyfinReply {
        var reply = JellyfinReply()
        reply.news = number
        reply.reread = [JellyfinFolderKey(root: "films", parent: "films")]
        return reply
    }

    private func song(_ id: String) throws -> JellyfinNode {
        let row: [String: Any] = ["id": id, "title": id, "kind": "Audio", "folder": false]
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func namedFolders() -> Int { (last("news")?["folders"] as? [[String: Any]])?.count ?? -1 }

    /// The decoder counts the songs, and the core grants them by the rows that it has read.
    func testAListThatMusicPlaysFromStaysAsItIsUntilTheMusicIsOver() throws {
        try connect()
        let songs = try [song("a"), song("b"), song("c")]
        let page = try openLibrary(songs)
        library.playTracks(in: page, from: songs[1])
        XCTAssertEqual(decoder.opened, [1])
        look(2)
        XCTAssertEqual(namedFolders(), 0, "the list that plays is left alone")
        var nothing = JellyfinReply()
        nothing.news = 2
        try answer("news", nothing)
        try decoder.plays(1, of: 3, next: 2)
        XCTAssertEqual(library.musicTrack?.id, "b")
        XCTAssertEqual(last("playmusic")?["id"] as? String, "c")
        library.lookForNews()
        XCTAssertEqual(count("news"), 1)

        library.musicSession.stop()
        library.lookForNews()
        XCTAssertEqual(namedFolders(), 1, "now it catches up")
        try answer("news", news(2, removed: ["c"], added: [.init(after: nil, entry: song("0"))]))
        XCTAssertEqual(page.entries.map(\.id), ["0", "a", "b"])
    }

    /// The song was started while the news were on their way.
    func testNewsThatComeAfterTheStartDoNotChangeTheListThatPlays() throws {
        for removes in [false, true] {
            held = [:]
            number = 0
            try connect()
            let songs = try [song("a"), song("b"), song("c")]
            let page = try openLibrary(songs)
            look(2)
            XCTAssertEqual(namedFolders(), 1)
            library.playTracks(in: page, from: songs[1])
            try answer("news", removes ? news(2, removed: ["c"])
                       : news(2, added: [.init(after: nil, entry: song("0"))]))
            XCTAssertEqual(page.entries.map(\.id), ["a", "b", "c"])
            try decoder.plays(1, of: 3, next: 2)
            XCTAssertEqual(library.musicTrack?.id, "b")
            XCTAssertEqual(last("playmusic")?["id"] as? String, "c")
            XCTAssertNil(library.musicSession.error)
            XCTAssertEqual(count("children"), removes ? 3 : 1)
            library.musicSession.stop()
            library.lookForNews()
            try answer("news", again(2))
            try list([song("a"), song("b")], news: 2)
            XCTAssertEqual(page.entries.map(\.id), ["a", "b"])
            library.signOut()
        }
    }

    /// The list has more pages, and the news move the place where the next one begins.
    func testAStartTakesTheNewsOfItsListAlong() throws {
        try connect()
        let songs = try [song("a"), song("b")]
        let page = try openLibrary(songs, next: 2)
        look(2)
        library.playTracks(in: page, from: songs[1])
        XCTAssertEqual(count("children"), 1)
        try answer("news", news(2, added: [.init(after: nil, entry: song("0"))], next: 3))
        XCTAssertEqual(last("children")?["offset"] as? Int, 3)
        try list([song("c")], news: 2)
        XCTAssertNil(library.musicSession.error)
        XCTAssertEqual(decoder.opened, [2])
        XCTAssertEqual(library.musicTrack?.id, "b")
        XCTAssertEqual(library.musicQueue.map(\.id), ["0", "a", "b", "c"])
    }

    func testAStartWaitsWhenItsListHasToBeReadAgain() throws {
        try connect()
        let songs = try [song("a"), song("b")]
        let page = try openLibrary(songs, next: 2)
        look(2)
        library.playTracks(in: page, from: songs[1])
        try answer("news", news(2, added: [.init(after: "nobody", entry: song("0"))], next: 3))
        XCTAssertEqual(last("children")?["offset"] as? Int, 0)
        try list([song("0"), song("a"), song("b"), song("c")], news: 2)
        XCTAssertNil(library.musicSession.error)
        XCTAssertEqual(decoder.opened, [2])
        XCTAssertEqual(library.musicTrack?.id, "b")
    }

    func testAListThatWasClosedWhileItPlayedCatchesUpAfterTheMusic() throws {
        try connect()
        let road = try node("road", folder: true)
        _ = try openLibrary([road])
        library.openFolder(road)
        let songs = try [song("a"), song("b")]
        try list(songs, news: 1)
        let page = try XCTUnwrap(library.directory)
        library.playTracks(in: page, from: nil)
        library.backToParent()
        look(2)
        XCTAssertEqual(namedFolders(), 1, "the library")
        var nothing = JellyfinReply()
        nothing.news = 2
        try answer("news", nothing)
        library.openFolder(road)
        XCTAssertTrue(library.directory === page)
        library.lookForNews()
        XCTAssertEqual(count("news"), 1, "it plays")
        library.musicSession.stop()
        library.lookForNews()
        XCTAssertEqual(count("news"), 2)
        XCTAssertEqual(namedFolders(), 2)
    }

    /// The queue came back with the player. Its list and the library around it follow the server as well.
    @MainActor
    func testAListThatCameBackWithThePlayerTakesNews() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let config = SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                   dataDir: folder.appendingPathComponent("data").path, configDir: folder.path,
                                   cacheDir: folder.appendingPathComponent("cache").path, hwdec: "no",
                                   mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let ids = (1...4).map { String(repeating: String($0), count: 32) }
        let account = String(repeating: "a", count: 64)
        let album = AlbumReturn(profile: account, path: Array(ids.prefix(2)), songs: Array(ids.suffix(2)), index: 1,
                                position: 5, parked: false, canReturn: false)
        try JSONEncoder().encode(album).write(to: folder.appendingPathComponent("album-resume.json"))
        let client = try SessionClient(config: config)
        defer { client.close() }
        (viewing, profile) = (true, account)
        root = try node(ids[0], folder: true)
        library.connectMusicRecovery(client)
        library.connect(password: "fixture")
        try list([node(ids[1], folder: true)], news: 1)
        try list([song(ids[2]), song(ids[3])], news: 1)
        XCTAssertEqual(decoder.opened, [1])
        try decoder.isReady(1, of: 2)
        XCTAssertEqual(library.musicTrack?.id, ids[3])
        library.openAlbum(try XCTUnwrap(library.musicAlbum))
        XCTAssertEqual(library.folders.map(\.node.id), Array(ids.prefix(2)))

        look(2)
        XCTAssertEqual(namedFolders(), 1, "the library, and not the list that plays")
        var nothing = JellyfinReply()
        nothing.news = 2
        try answer("news", nothing)
        library.musicSession.stop()
        library.lookForNews()
        XCTAssertEqual(namedFolders(), 2)
    }

    /// Play was pressed while the list is read again, and it has no more pages afterwards.
    func testAStartDuringTheReadingOfItsListGoesOn() throws {
        try connect()
        let songs = try [song("a"), song("b"), song("c")]
        let page = try openLibrary(songs, next: 3)
        look(2)
        try answer("news", again(2))
        library.playTracks(in: page, from: songs[1])
        XCTAssertTrue(library.musicLoading)
        XCTAssertEqual(decoder.opened, [])
        try list([song("b"), song("c")], news: 2)
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(decoder.opened, [0], "the same song, at its new place")
        XCTAssertEqual(library.musicTrack?.id, "b")
    }

    /// The list had all its pages before, so nothing but the start itself waits for the reading.
    func testAStartDuringTheReadingOfAWholeListGoesOn() throws {
        try connect()
        let songs = try [song("a"), song("b"), song("c")]
        let page = try openLibrary(songs)
        look(2)
        try answer("news", again(2))
        library.playTracks(in: page, from: songs[1])
        XCTAssertTrue(library.musicLoading)
        XCTAssertEqual(decoder.opened, [], "the core does not grant all of its songs yet")
        try list([song("b"), song("c")], news: 2)
        XCTAssertFalse(library.musicLoading)
        XCTAssertNil(library.musicSession.error)
        XCTAssertEqual(decoder.opened, [0], "the same song, at its new place")
        XCTAssertEqual(library.musicTrack?.id, "b")
    }

    /// What could not be checked in the new reading has to be read from the start, as in the first one.
    func testAListThatIsReadAgainSaysWhetherItHasToBeReloaded() throws {
        try connect()
        let page = try openLibrary([node("ant"), node("bee")])
        look(2)
        try answer("news", again(2))
        var partial = JellyfinReply(entries: [try node("ant")], missing: "Unchecked", reloadFolder: true)
        partial.news = 2
        partial.nextOffset = 1
        try answer("children", partial)
        XCTAssertFalse(page.reloadFolder, "its rows are not on the screen yet")
        try list([node("bee")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "bee"])
        XCTAssertTrue(page.reloadFolder, "the first page said so, and not the last one")
        library.loadMore(page, retry: 0)
        XCTAssertEqual(last("children")?["offset"] as? Int, 0)
        XCTAssertNil(last("children")?["retry"])
        partial.nextOffset = nil
        try answer("children", partial)
        XCTAssertTrue(page.reloadFolder)

        look(3)
        try answer("news", again(3))
        try list([node("ant"), node("bee")], news: 3)
        XCTAssertFalse(page.reloadFolder)
        XCTAssertTrue(page.missingPages.isEmpty)
    }

    /// The queue is a list of its own when the folder has more than songs.
    func testReloadWaitsForTheMusicOfAMixedList() throws {
        try connect()
        library.openLibrary(root)
        let first = try song("a")
        var partial = JellyfinReply(entries: [try node("road", folder: true), first], missing: "Unchecked",
                                    reloadFolder: true)
        partial.news = 1
        try answer("children", partial)
        let page = try XCTUnwrap(library.directory)
        library.playTracks(in: page, from: first)
        XCTAssertEqual(decoder.opened, [0])
        XCTAssertFalse(library.musicSession.playing === page)
        library.loadMore(page, retry: 0)
        XCTAssertEqual(count("children"), 1)
        XCTAssertEqual(page.entries.map(\.id), ["road", "a"])
        library.musicSession.stop()
        library.loadMore(page, retry: 0)
        XCTAssertEqual(count("children"), 2)
    }

    func testAStartDuringAReadingThatFailsSaysSo() throws {
        try connect()
        let page = try openLibrary([song("a")], next: 1)
        look(2)
        try answer("news", again(2))
        library.playTracks(in: page, from: nil)
        try answer("children", JellyfinReply(error: "Away"))
        XCTAssertFalse(library.musicLoading)
        XCTAssertEqual(library.musicSession.error, "Away")
        XCTAssertEqual(page.entries.map(\.id), ["a"])
    }

    func testThePageAfterAFailedReadingDoesNotEndTheWaitForIt() throws {
        try connect()
        let page = try openLibrary([node("ant")], next: 1)
        look(2)
        try answer("news", again(2))
        try answer("children", JellyfinReply(error: "Away"))
        library.loadMore(page)
        try list([node("cat")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "cat"])
        try XCTUnwrap(later.last).work()
        XCTAssertEqual(last("children")?["offset"] as? Int, 0)
        try list([node("ant"), node("bee"), node("cat")], news: 2)
        XCTAssertEqual(page.entries.map(\.id), ["ant", "bee", "cat"])
    }

    /// The viewer comes back from a film: its badge and a new film arrive at the same time.
    func testTheHistoryDoesNotTakeANewFilmOutOfMovies() throws {
        films = [film("ant"), film("cat")]
        viewing = true
        try connect()
        library.show(.movies)
        holds.insert("discover")
        let before = count("discover")
        look(2)
        try answer("news", moviesNews(2))
        history = [film("cat")]
        library.refreshViewingHistory()
        XCTAssertEqual(library.viewingHistory.map(\.id), ["cat"])
        XCTAssertEqual(count("discover"), before + 1)
        try answer("discover", JellyfinReply(items: [film("ant"), film("bee"), film("cat")]))
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee", "cat"])
        // And later a badge is put in its place again.
        history = [film("ant")]
        library.refreshViewingHistory()
        XCTAssertEqual(count("discover"), before + 2)
    }

    /// The last page came while the viewer was elsewhere. The long list does not become a short one.
    func testTheFirstPagesDoNotReplaceALongListThatIsReadAgain() throws {
        try connect()
        holds.insert("movies")
        library.show(.movies)
        films = [film("a")]
        try answer("movies", movies(["a"], total: 5, next: 1))
        library.show(.home)
        try answer("movies", movies(["b", "c", "d", "e"], from: 1, total: 5))
        films = ["a", "b", "c", "d", "e"].map { film($0) }
        library.show(.movies)
        XCTAssertEqual(library.items.count, 5)
        look(2)
        try answer("news", moviesNews(2, anew: true))
        films = [film("0"), film("a")]
        try answer("movies", movies(["0", "a"], total: 6, next: 2))
        XCTAssertEqual(library.items.count, 5)
        films = ["0", "a", "b", "c", "d", "e"].map { film($0) }
        try answer("movies", movies(["b", "c", "d", "e"], from: 2, total: 6))
        XCTAssertEqual(library.items.count, 6)
    }

    func testMoviesThatCouldNotBeReadAgainAreTriedUntilTheyAre() throws {
        films = [film("ant"), film("cat")]
        try connect()
        library.show(.movies)
        holds.insert("movies")
        look(2)
        try answer("news", moviesNews(2, anew: true))
        for _ in 0..<2 {
            later = []
            try answer("movies", JellyfinReply(error: "Away"))
            XCTAssertEqual(library.items.map(\.id), ["ant", "cat"])
            XCTAssertNil(library.problem, "the list on screen is good")
            XCTAssertFalse(library.loading)
            XCTAssertEqual(later.map { $0.delay }, [JellyfinLibrary.rereadPause])
            later.first?.work()
            XCTAssertEqual(last("movies")?["offset"] as? Int, 0)
        }
        films = [film("ant"), film("bee"), film("cat")]
        try answer("movies", movies(["ant", "bee", "cat"], total: 3))
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee", "cat"])
    }

    func testTonightKeepsItsPicksWhenAllFilmsAreReadAgain() throws {
        films = [film("ant")]
        try connect()
        library.show(.tonight)
        holds.insert("movies")
        let before = count("discover")
        look(2)
        try answer("news", moviesNews(2, anew: true))
        films = [film("bee"), film("ant")]
        try answer("movies", movies(["ant", "bee"], total: 2))
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertEqual(count("discover"), before)
        XCTAssertFalse(library.loading)

        // The viewer asks for others while the films are read.
        look(3)
        try answer("news", moviesNews(3, anew: true))
        library.minutes = 180
        library.project()
        XCTAssertEqual(library.items.map(\.id), ["bee", "ant"])
        films = [film("bee"), film("ant"), film("cat")]
        try answer("movies", movies(["ant", "bee", "cat"], total: 3))
        XCTAssertEqual(library.items.map(\.id), ["bee", "ant", "cat"], "from all films")
    }

    func testAnotherTimeForTonightIsAnotherList() {
        let before = library.gridOrder
        library.minutes += 30
        XCTAssertNotEqual(library.gridOrder, before)
    }

    /// The core knows only the films that it has read again so far.
    func testAPartOfTheFilmsIsNotShownAsAllOfThem() throws {
        films = [film("ant"), film("cat")]
        try connect()
        library.show(.movies)
        holds.insert("movies")
        look(2)
        try answer("news", moviesNews(2, anew: true))
        films = [film("ant")]
        try answer("movies", movies(["ant"], total: 3, next: 1))
        XCTAssertFalse(library.loading, "all of them are on screen")
        library.selectOrder(.title)
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertTrue(library.loading)
        try answer("movies", JellyfinReply(error: "Away"))
        XCTAssertTrue(library.loading, "still a part")
        films = [film("ant"), film("bee"), film("cat")]
        try XCTUnwrap(later.last).work()
        try answer("movies", movies(["ant", "bee", "cat"], total: 3))
        XCTAssertEqual(library.items.map(\.id), ["ant", "bee", "cat"])
        XCTAssertFalse(library.loading)
    }

    func testTheMessageAboutTheFilmsGoesWhenTheyCome() throws {
        films = [film("ant")]
        try connect()
        library.show(.movies)
        library.show(.home)
        holds.insert("movies")
        look(2)
        try answer("news", moviesNews(2, anew: true))
        library.show(.tonight)
        try answer("movies", JellyfinReply(error: "Away"))
        XCTAssertEqual(library.problem, "Away")
        try XCTUnwrap(later.last).work()
        try answer("movies", movies(["ant"], total: 1))
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertNil(library.problem)
    }

    func testAHiddenFilmLeavesMoviesThatAreNotReadToTheirEnd() throws {
        try connect()
        holds.insert("movies")
        library.show(.movies)
        films = [film("ant"), film("asp")]
        try answer("movies", movies(["ant", "asp"], total: 9, next: 2))
        try answer("movies", JellyfinReply(error: "Away"))
        XCTAssertEqual(library.items.map(\.id), ["ant", "asp"])
        look(2)
        var hides = JellyfinReply()
        hides.news = 2
        hides.hiddenSet = 3
        films = [film("ant")]
        try answer("news", hides)
        XCTAssertEqual(library.items.map(\.id), ["ant"])
    }

    func testAHiddenFilmLeavesThePageOfAnotherOne() throws {
        films = [film("ant")]
        try connect()
        library.show(.movies)
        holds.insert("similar")
        library.selection = film("ant")
        library.loadSimilar(film("ant"))
        try answer("similar", JellyfinReply(items: [film("asp"), film("bee")]))
        XCTAssertEqual(library.similar.map(\.id), ["asp", "bee"])
        look(2)
        var hides = JellyfinReply()
        hides.news = 2
        hides.hiddenSet = 3
        try answer("news", hides)
        XCTAssertTrue(library.similar.isEmpty)
        XCTAssertEqual(library.selection?.id, "ant", "the open page stays")
        try answer("similar", JellyfinReply(items: [film("bee")]))
        XCTAssertEqual(library.similar.map(\.id), ["bee"])
    }

    func testASearchThatFailedAfterAHidingIsTriedOnceMore() throws {
        try connect()
        holds.insert("search")
        library.query = "a"
        library.search()
        try answer("search", JellyfinReply(items: [film("ant"), film("asp")]))
        look(2)
        var hides = JellyfinReply()
        hides.news = 2
        hides.hiddenSet = 3
        try answer("news", hides)
        try answer("search", JellyfinReply(error: "Away"))
        XCTAssertEqual(later.map { $0.delay }, [JellyfinLibrary.rereadPause])
        later.first?.work()
        try answer("search", JellyfinReply(items: [film("ant")]))
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertNil(library.problem)
        XCTAssertEqual(later.count, 1)
    }

    /// A title that is hidden now leaves an open search at once, also when the server does not answer.
    func testAHiddenTitleLeavesTheSearchBeforeTheServerAnswers() throws {
        try connect()
        holds.insert("search")
        library.query = "a"
        library.search()
        try answer("search", JellyfinReply(items: [film("ant"), film("asp")]))
        XCTAssertEqual(library.items.map(\.id), ["ant", "asp"])
        look(2)
        var hides = JellyfinReply()
        hides.news = 2
        hides.hiddenSet = 3
        try answer("news", hides)
        XCTAssertTrue(library.items.isEmpty)
        library.selection = film("asp")
        XCTAssertNil(library.selection)
        try answer("search", JellyfinReply(error: "Away"))
        XCTAssertTrue(library.items.isEmpty)
        XCTAssertEqual(library.problem, "Away")
        XCTAssertFalse(library.loading)
    }

    func testAHiddenFilmLeavesMoviesBeforeAllFilmsAreReadAgain() throws {
        films = [film("ant"), film("asp")]
        try connect()
        library.show(.movies)
        holds.insert("movies")
        look(2)
        var hides = moviesNews(2, anew: true)
        hides.hiddenSet = 3
        films = [film("ant")]
        try answer("news", hides)
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertEqual(last("movies")?["offset"] as? Int, 0)
    }

    func testARailStaysAtItsCard() {
        let old = ["a", "b", "c", "d"]
        XCTAssertEqual(JellyfinRail.place(nil, from: old, to: ["n"] + old), "n", "at its beginning the new one shows")
        XCTAssertEqual(JellyfinRail.place("a", from: old, to: ["n"] + old), "n")
        XCTAssertEqual(JellyfinRail.place("c", from: old, to: ["n"] + old), "c")
        XCTAssertEqual(JellyfinRail.place("c", from: old, to: ["a", "b", "d"]), "d", "the next one takes its place")
        XCTAssertEqual(JellyfinRail.place("d", from: old, to: ["a", "b", "c"]), "c")
        XCTAssertEqual(JellyfinRail.place("a", from: old, to: ["b", "c", "d"]), "b")
        XCTAssertNil(JellyfinRail.place("c", from: old, to: []))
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
