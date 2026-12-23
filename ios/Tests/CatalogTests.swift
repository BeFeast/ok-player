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
        XCTAssertEqual(tabs[0].shelf?.id, "go")
        XCTAssertEqual(tabs[2].folders.map(\.id), ["subs", "later"])
        XCTAssertEqual(tabs[3].folders.map(\.id), ["radio"])
    }

    func testContinueWatchingIsNeverLost() {
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue"), folder("tv", "jellyfin", "shows")]).first?.shelf?.id, "go")
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue")]).map(\.shelf?.id), ["go"])
        XCTAssertEqual(Catalog.tabs([folder("go", "jellyfin", "continue"), folder("x", "o", nil)]).map(\.kind), [.more])
        XCTAssertTrue(Catalog.tabs([]).isEmpty)
    }

    func testSearchSourcesComeFromTheFolders() {
        XCTAssertEqual(Catalog.searchSources([folder("a", "jellyfin", nil), folder("b", "youtube", nil), folder("c", "jellyfin", nil)]).map(\.id),
                       ["jellyfin", "youtube"])
    }

    private func page(_ ids: [String], next: String?) -> BrowsePage {
        BrowsePage(title: "", layout: .posters, next: next, items: ids.map { BrowseItem(id: $0, kind: .video, title: $0) })
    }

    func testPagesAreJoinedWithoutRepeats() async {
        let list = PagedList { cursor in cursor == nil ? self.page(["a", "b"], next: "2") : self.page(["b", "c"], next: nil) }
        await list.loadIfNeeded()
        XCTAssertTrue(list.hasMore)
        await list.loadMore()
        XCTAssertEqual(list.items.map(\.id), ["a", "b", "c"])
        XCTAssertFalse(list.hasMore)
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

    func testTimeText() {
        XCTAssertEqual([0, 5, 303, 3729, .nan].map(TimeText.clock), ["0:00", "0:05", "5:03", "1:02:09", "0:00"])
    }
}
