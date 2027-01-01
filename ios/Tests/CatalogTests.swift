import XCTest
@testable import RemoteKit

@MainActor
final class CatalogTests: XCTestCase {
    private func folder(_ id: String, _ source: String, _ role: String?) -> BrowseItem {
        BrowseItem(id: id, kind: .folder, title: id, source: source, role: role)
    }

    func testTabsFollowTheRoles() {
        let tabs = Catalog.tabs([folder("subs", "youtube", "subscriptions"), folder("tv", "jellyfin", "shows"),
                                 folder("go", "jellyfin", "continue"), folder("films", "jellyfin", "movies"),
                                 folder("later", "youtube", "new-role"), folder("radio", "other", "stations")])
        XCTAssertEqual(tabs.map(\.kind), [.movies, .shows, .youtube, .more])
        XCTAssertEqual(tabs.map(\.shelf?.id), ["go", "go", nil, nil])
        XCTAssertEqual(tabs[2].folders.map(\.id), ["subs", "later"])
        XCTAssertEqual(tabs[3].folders.map(\.id), ["radio"])
    }

    func testContinueWatchingIsNeverLost() {
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue"), folder("tv", "jellyfin", "shows")]).first?.shelf?.id, "go")
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue")]).map(\.shelf?.id), ["go"])
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue"), folder("x", "o", nil)]).map(\.kind), [.more])
        XCTAssertTrue(Catalog.tabs([]).isEmpty)
    }

    private func onShelf(_ items: String) throws -> [[String]] {
        let page = try JSONDecoder().decode(BrowsePage.self, from: Data(#"{"title":"Continue watching","layout":"list","items":[\#(items)]}"#.utf8))
        let tabs = Catalog.tabs([folder("go", "jellyfin", "continue"), folder("films", "jellyfin", "movies"), folder("tv", "jellyfin", "shows")])
        XCTAssertEqual(tabs.map(\.kind), [.movies, .shows])
        return tabs.map { $0.onShelf(page.items).map(\.id) }
    }

    func testAnEpisodeIsGoneOnWithUnderTVShowsAndAFilmUnderMovies() throws {
        XCTAssertEqual(try onShelf(#"""
            {"id":"e","type":"video","source":"jellyfin","role":"episode","title":"Chapter 3","subtitle":"56 Days · S1 E3","progress":0.3},
            {"id":"f","type":"video","source":"jellyfin","role":"movie","title":"Americana","subtitle":"2025","progress":0.6},
            {"id":"bare","type":"video","source":"jellyfin","role":"episode","title":"Pilot"},
            {"id":"year","type":"video","source":"jellyfin","role":"episode","title":"Pilot","subtitle":"1923"}
            """#), [["f"], ["e", "bare", "year"]])
    }

    /// The TV may have an older version than this phone.
    func testAnOlderPlayerThatDoesNotNameEpisodesIsSortedByTheLineUnderTheTitle() throws {
        XCTAssertEqual(try onShelf(#"""
            {"id":"e","type":"video","source":"jellyfin","title":"Chapter 3","subtitle":"56 Days · S1 E3"},
            {"id":"f","type":"video","source":"jellyfin","title":"Americana","subtitle":"2025"},
            {"id":"special","type":"video","source":"jellyfin","title":"Extra","subtitle":"Episode 4"},
            {"id":"undated","type":"video","source":"jellyfin","title":"Low Tide"}
            """#), [["f", "undated"], ["e", "special"]])
    }

    func testSearchSourcesComeFromTheFolders() {
        XCTAssertEqual(Catalog.searchSources([folder("a", "jellyfin", nil), folder("b", "youtube", nil), folder("c", "jellyfin", nil)]).map(\.id),
                       ["jellyfin", "youtube"])
    }

    private func page(_ ids: [String], next: String?, missing: String? = nil) -> BrowsePage {
        BrowsePage(title: "", layout: .posters, next: next, items: ids.map { BrowseItem(id: $0, kind: .video, title: $0) }, missing: missing)
    }

    func testPagesAreJoinedWithoutRepeats() async {
        let list = PagedList { cursor in cursor == nil ? self.page(["a", "b"], next: "2") : self.page(["b", "c"], next: nil) }
        await list.loadIfNeeded()
        XCTAssertTrue(list.hasMore)
        await list.loadMore()
        XCTAssertEqual(list.items.map(\.id), ["a", "b", "c"])
        XCTAssertFalse(list.hasMore)
    }

    func testPagesWithoutItemsDoNotEndAList() async {
        var asked: [String?] = []
        let list = PagedList { cursor in
            asked.append(cursor)
            switch cursor {
            case nil: return self.page([], next: "2")
            case "2": return self.page([], next: "3")
            case "3": return self.page(["a"], next: "4")
            case "4": return self.page(["a"], next: "5")
            default: return self.page(["b"], next: nil)
            }
        }
        await list.reload()
        XCTAssertEqual(list.items.map(\.id), ["a"])
        XCTAssertTrue(list.hasMore)
        await list.loadMore()
        XCTAssertEqual(list.items.map(\.id), ["a", "b"])
        XCTAssertFalse(list.hasMore)
        XCTAssertEqual(asked, [nil, "2", "3", "4", "5"])
    }

    func testWhatAPassedPageLeftOutIsToldUntilATryFindsEverything() async {
        var isWhole = false
        let list = PagedList { cursor in
            if isWhole { return self.page(["a", "b"], next: nil) }
            switch cursor {
            case nil: return self.page([], next: "2")
            case "2": return self.page([], next: "3", missing: "Could not check 2 collections.")
            default: return self.page(["b"], next: nil)
            }
        }
        await list.reload()
        XCTAssertEqual(list.items.map(\.id), ["b"])
        XCTAssertEqual(list.notice, "Could not check 2 collections.")
        isWhole = true
        await list.reload()
        XCTAssertEqual(list.items.map(\.id), ["a", "b"])
        XCTAssertNil(list.notice)
    }

    func testANoticeStaysWithFurtherPagesAndCountsForNoneOfThemAlone() async {
        var fails = false
        let list = PagedList { cursor in
            if fails { throw PlayerFault(status: 503, code: "unavailable", message: "Busy.") }
            switch cursor {
            case nil: return self.page(["a"], next: "2", missing: "Could not check 1 collection.")
            case "2": return self.page(["b"], next: "3")
            default: return self.page(["c"], next: nil, missing: "Could not check 1 collection.")
            }
        }
        await list.reload()
        await list.loadMore()
        XCTAssertEqual(list.notice, "Could not check 1 collection.")
        fails = true
        await list.loadMore()
        XCTAssertEqual(list.notice, "Could not check 1 collection.", "the list is still the one it was about")
        fails = false
        await list.loadMore()
        XCTAssertEqual(list.items.map(\.id), ["a", "b", "c"])
        XCTAssertEqual(list.notice, "Some entries could not be checked. Try again.", "it was not one collection but two")
        list.clear()
        XCTAssertNil(list.notice)
    }

    /// A player that never comes to an end is not asked for ever, and the viewer can go on.
    func testAListOfEmptyPagesStopsAfterAWhileAndCanGoOn() async {
        var pages = 0
        let list = PagedList { _ in
            pages += 1
            return self.page(pages == 30 ? ["a"] : [], next: "\(pages)")
        }
        await list.reload()
        XCTAssertEqual(pages, 21)
        XCTAssertTrue(list.isLoaded)
        XCTAssertTrue(list.items.isEmpty)
        XCTAssertTrue(list.hasMore)
        await list.loadMore()
        XCTAssertEqual(list.items.map(\.id), ["a"])

        let same = PagedList { _ in self.page([], next: "1") }
        await same.reload()
        XCTAssertFalse(same.hasMore, "the same page again leads nowhere")
    }

    func testAFailedReloadKeepsWhatIsOnScreen() async {
        var fails = false
        let list = PagedList { _ in
            if fails { throw PlayerFault(status: 503, code: "unavailable", message: "Sign in to YouTube.") }
            return self.page(["a"], next: nil)
        }
        await list.reload()
        fails = true
        await list.reload()
        XCTAssertEqual(list.items.map(\.id), ["a"])
        XCTAssertEqual(list.problem, .unavailable("Sign in to YouTube."))
    }

    func testAnOldSearchCannotReplaceANewerOne() async {
        let list = PagedList { _ in self.page([], next: nil) }
        async let slow: Void = list.replace { _ in
            try? await Task.sleep(for: .milliseconds(150))
            return self.page(["old"], next: nil)
        }
        try? await Task.sleep(for: .milliseconds(30))
        await list.replace { _ in self.page(["new"], next: nil) }
        await slow
        XCTAssertEqual(list.items.map(\.id), ["new"])
    }

    func testArtworkComesOnlyFromThePlayerOrHTTPS() {
        XCTAssertEqual(ArtworkSource("/v1/artwork?id=1"), .player(path: "/v1/artwork?id=1"))
        XCTAssertEqual(ArtworkSource("https://pictures.example/a.jpg"), .web(URL(string: "https://pictures.example/a.jpg")!))
        for value in [nil, "", "http://pictures.example/a.jpg", "/v1/state", "file:///etc/hosts"] { XCTAssertNil(ArtworkSource(value)) }
    }

    func testWhatIsLeft() {
        XCTAssertEqual(TimeText.left(duration: 7080, progress: 0.38), "1 h 13 min left")
        XCTAssertEqual(TimeText.stopped(duration: 7080, progress: 2712.0 / 7080), "Stopped at 45:12 · 1 h 13 min left")
        XCTAssertNil(TimeText.stopped(duration: nil, progress: 0.5))
        XCTAssertEqual(TimeText.left(duration: 7200, progress: 0.5), "1 h left")
        XCTAssertEqual(TimeText.left(duration: 600, progress: 0.99), "1 min left")
        for (duration, progress) in [(nil, 0.5), (600, nil), (600, 0), (600, 1), (0, 0.5)] as [(Double?, Double?)] {
            XCTAssertNil(TimeText.left(duration: duration, progress: progress))
        }
    }

    func testAFilmHasAPageAndAWebVideoPlaysAtOnce() throws {
        func item(_ more: String) throws -> BrowseItem {
            try JSONDecoder().decode(BrowseItem.self, from: Data(#"{"id":"a","title":"A","type":"video"\#(more)}"#.utf8))
        }
        let film = try item(#","source":"jellyfin","overview":"A ferry.","progress":0.4"#)
        XCTAssertEqual(film.overview, "A ferry.")
        XCTAssertTrue(film.hasPage && film.isBegun)
        let older = try item(#","source":"jellyfin""#)
        XCTAssertNil(older.overview)
        XCTAssertTrue(older.hasPage && !older.isBegun)
        XCTAssertFalse(try item(#","source":"youtube""#).hasPage)
        XCTAssertFalse(BrowseItem(id: "f", kind: .folder, title: "F").hasPage)
    }

    func testLength() {
        XCTAssertEqual([7080, 7200, 2640, 30, nil].map(TimeText.length), ["1 h 58 min", "2 h", "44 min", nil, nil])
    }

    func testTimeText() {
        XCTAssertEqual([0, 5, 303, 3729, .nan].map(TimeText.clock), ["0:00", "0:05", "5:03", "1:02:09", "0:00"])
    }
}
