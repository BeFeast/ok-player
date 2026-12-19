import XCTest
@testable import OKPlayerShell

/// Library orders are server-side: the shell sends a mode, restarts the list
/// from offset zero when it changes, and drops pages of the replaced order.
final class JellyfinLibrarySortTests: XCTestCase {
    private var roots: [JellyfinNode] = []
    private var requests: [[String: Any]] = []
    private var pending: [(JellyfinReply) -> Void] = []
    private var profiles: [String: String] = [:]
    private var signedIn = ""
    private var defaults: UserDefaults!
    private var suite = ""

    private lazy var library: JellyfinLibrary = {
        let library = JellyfinLibrary { [unowned self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: request["username"] as? String))
            case "visibility":
                // Deliberately also offered in a private session: the shell must not use it.
                reply(JellyfinReply(libraries: self.roots, preferenceProfile: self.profiles[self.signedIn]))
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
        library.sortStore = JellyfinSortStore(defaults: self.defaults)
        return library
    }()

    override func setUp() {
        super.setUp()
        suite = "JellyfinLibrarySortTests." + UUID().uuidString
        defaults = UserDefaults(suiteName: suite)
        profiles = ["Ada": "profile-ada", "Bea": "profile-bea"]
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func node(_ id: String, kind: String = "Folder", collection: String? = nil) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind, "folder": kind != "Audio"]
        if let collection { row["collection"] = collection }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func login(_ name: String = "Ada") throws {
        roots = [try node("films", kind: "CollectionFolder", collection: "movies"),
                 try node("records", kind: "CollectionFolder", collection: "music")]
        signedIn = name
        library.username = name
        library.connect(password: "fixture")
        XCTAssertEqual(library.libraries.count, 2)
    }

    private func root(_ id: String) throws -> JellyfinNode {
        try XCTUnwrap(library.libraries.first(where: { $0.id == id }))
    }

    private func deliver(_ response: JellyfinReply) throws {
        let reply = try XCTUnwrap(pending.first)
        pending.removeFirst()
        reply(response)
    }

    private func rows(_ prefix: String, _ count: Int, kind: String = "Folder") throws -> [JellyfinNode] {
        try (0..<count).map { try node(prefix + String($0), kind: kind) }
    }

    func testMusicAlbumsDefaultToArtistYearAndAlbumTracksNeverSendAnOrder() throws {
        try login()
        library.openLibrary(try root("records"))
        let grid = try XCTUnwrap(library.musicGrid)
        XCTAssertEqual(requests.last?["sort"] as? String, "album_artist_year")
        XCTAssertEqual(requests.last?["music"] as? Bool, true)
        XCTAssertEqual(library.sortOptions(for: grid), [], "no picker before the core confirms an order")
        let album = try node("dawn", kind: "MusicAlbum")
        try deliver(JellyfinReply(entries: [album], sortable: true))
        XCTAssertEqual(library.sortOptions(for: grid), JellyfinSort.music)
        library.openAlbum(album)
        XCTAssertEqual(requests.last?["parent"] as? String, "dawn")
        XCTAssertNil(requests.last?["sort"])
        try deliver(JellyfinReply(entries: try rows("song", 2, kind: "Audio"), sortable: false))
        let page = try XCTUnwrap(library.directory)
        XCTAssertEqual(page.entries.map(\.id), ["song0", "song1"])
        XCTAssertEqual(library.sortOptions(for: page), [])
    }

    func testChangingOrderMidLoadRestartsAtZeroAndDropsTheReplacedPages() throws {
        try login()
        library.openLibrary(try root("films"))
        let page = try XCTUnwrap(library.directory)
        XCTAssertEqual(requests.last?["sort"] as? String, "title")
        try deliver(JellyfinReply(entries: try rows("t", 36), nextOffset: 36, sortable: true))
        library.loadMore(page)
        XCTAssertEqual(requests.last?["offset"] as? Int, 36)
        XCTAssertTrue(page.loading)

        library.selectSort(.year, for: page)
        XCTAssertEqual(page.sort, .year)
        XCTAssertEqual(requests.last?["offset"] as? Int, 0)
        XCTAssertEqual(requests.last?["sort"] as? String, "year")
        XCTAssertTrue(page.entries.isEmpty)
        // The second title page arrives after the switch and must not mix in.
        try deliver(JellyfinReply(entries: try rows("late", 4), sortable: true))
        XCTAssertTrue(page.entries.isEmpty)
        XCTAssertTrue(page.loading)
        try deliver(JellyfinReply(entries: try rows("y", 36), nextOffset: 36, sortable: true))
        XCTAssertEqual(page.entries.map(\.id), (0..<36).map { "y\($0)" })
        library.loadMore(page)
        XCTAssertEqual(requests.last?["offset"] as? Int, 36)
        XCTAssertEqual(requests.last?["sort"] as? String, "year")
        try deliver(JellyfinReply(entries: try rows("z", 4), sortable: true))
        XCTAssertEqual(page.entries.count, 40)
        XCTAssertEqual(Set(page.entries.map(\.id)).count, 40)
        XCTAssertNil(page.nextOffset)
        // Album-artist modes belong to Music and are refused for this library.
        library.selectSort(.albumArtistYear, for: page)
        XCTAssertEqual(page.sort, .year)
        XCTAssertEqual(requests.count, 4)
    }

    func testReorderingAlbumsKeepsTheOpenAlbumAndItsTrackOrderPlayable() throws {
        try login()
        library.openLibrary(try root("records"))
        let grid = try XCTUnwrap(library.musicGrid)
        let albums = try rows("album", 3, kind: "MusicAlbum")
        try deliver(JellyfinReply(entries: albums, sortable: true))
        library.openAlbum(albums[1])
        try deliver(JellyfinReply(entries: try rows("song", 3, kind: "Audio")))
        let tracks = try XCTUnwrap(library.directory)
        library.selectSort(.albumArtistNewest, for: grid)
        XCTAssertEqual(requests.last?["sort"] as? String, "album_artist_newest")
        XCTAssertNotNil(library.albumPage(albums[1]), "the open album stays reachable while reloading")
        try deliver(JellyfinReply(entries: [try node("album2", kind: "MusicAlbum"), try node("album1", kind: "MusicAlbum")],
                                  sortable: true))
        XCTAssertEqual(grid.entries.map(\.id), ["album2", "album1"])
        XCTAssertTrue(grid.entries[1] === albums[1], "the reordered row keeps the object the queue holds")
        XCTAssertTrue(library.directory === tracks)
        XCTAssertEqual(tracks.entries.map(\.id), ["song0", "song1", "song2"])
    }

    func testOrderIsSavedPerLibraryAndPerProfile() throws {
        try login("Ada")
        library.openLibrary(try root("films"))
        let films = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))
        library.selectSort(.dateAdded, for: films)
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))
        XCTAssertEqual(JellyfinSortStore(defaults: defaults).sort(profile: "profile-ada", library: "films"), .dateAdded)
        XCTAssertNil(JellyfinSortStore(defaults: defaults).sort(profile: "profile-ada", library: "records"))

        library.signOut()
        try login("Bea")
        XCTAssertEqual(library.preferredSort(for: try root("films")), .title)
        library.openLibrary(try root("films"))
        XCTAssertEqual(requests.last?["sort"] as? String, "title")
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))

        library.signOut()
        try login("Ada")
        XCTAssertEqual(library.preferredSort(for: try root("films")), .dateAdded)
        XCTAssertEqual(library.preferredSort(for: try root("records")), .albumArtistYear)
        library.openLibrary(try root("films"))
        XCTAssertEqual(requests.last?["sort"] as? String, "date_added")
    }

    func testPrivateSessionKeepsTheOrderInMemoryOnlyAndForgetsItOnReturn() throws {
        try login("Ada")
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertTrue(library.privateSession)
        library.openLibrary(try root("films"))
        let page = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))
        library.selectSort(.year, for: page)
        XCTAssertEqual(requests.last?["sort"] as? String, "year")
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))
        XCTAssertEqual(library.preferredSort(for: try root("films")), .year)
        XCTAssertNil(defaults.dictionary(forKey: JellyfinSortStore.key))

        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertFalse(library.privateSession)
        XCTAssertEqual(library.preferredSort(for: try root("films")), .title)
        XCTAssertNil(defaults.dictionary(forKey: JellyfinSortStore.key))
    }

    func testSignOutClearsTheSessionChoiceWithoutAProfileKey() throws {
        profiles = [:]
        try login("Ada")
        library.openLibrary(try root("films"))
        let page = try XCTUnwrap(library.directory)
        try deliver(JellyfinReply(entries: try rows("f", 2), sortable: true))
        library.selectSort(.year, for: page)
        XCTAssertEqual(library.preferredSort(for: try root("films")), .year)
        XCTAssertNil(defaults.dictionary(forKey: JellyfinSortStore.key))
        library.signOut()
        try login("Ada")
        XCTAssertEqual(library.preferredSort(for: try root("films")), .title)
    }
}
