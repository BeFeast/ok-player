import XCTest
@testable import RemoteKit

/// A player that answers only for what it listed since it started, as OK Player does.
@MainActor
private final class Shelves {
    static let perPage = 4
    private(set) var pages: [String] = []
    private var listed: Set<String> = []
    /// Titles whose picture the player does not have.
    var bare: Set<String> = []
    var pause: Duration = .zero
    /// How many questions it answers with that it is not ready.
    var notReady = 0

    func startsAgain() {
        listed = []
        pages = []
    }

    func film(_ number: Int) -> BrowseItem {
        BrowseItem(id: "film.\(number)", kind: .video, title: "Film \(number)", artwork: "/v1/artwork?id=film.\(number)")
    }

    func browse(_ list: Relisting.List, _ cursor: String?) async throws -> BrowsePage {
        pages.append("\(Self.name(list)) \(cursor ?? "-")")
        try await Task.sleep(for: pause)
        try ready()
        switch list {
        case .folder(nil): return offer([BrowseItem(id: "shows", kind: .folder, title: "Shows"), BrowseItem(id: "movies", kind: .folder, title: "Movies")])
        // It names the folder it was opened from too.
        case .folder("shows"): return offer([BrowseItem(id: "season", kind: .folder, title: "Season"), BrowseItem(id: "shows", kind: .folder, title: "Shows")])
        case .folder("season"):
            guard listed.contains("season") else { throw Self.refusal }
            return offer([film(100)])
        case .folder, .search:
            let first = Int(cursor ?? "0")!
            let films = (first..<first + Self.perPage).map(film)
            return offer(films, next: first + Self.perPage < 12 ? "\(first + Self.perPage)" : nil)
        }
    }

    func open(_ key: String) async throws -> String {
        try await Task.sleep(for: pause)
        try ready()
        guard listed.contains(key), !bare.contains(key) else { throw Self.refusal }
        return key
    }

    private func ready() throws {
        guard notReady > 0 else { return }
        notReady -= 1
        throw PlayerFault(status: 503, code: "unavailable", message: "Jellyfin folders are still loading. Try again shortly.")
    }

    private static func name(_ list: Relisting.List) -> String {
        switch list {
        case .folder(let node): return node ?? "top"
        case .search(_, let text): return "search \(text)"
        }
    }

    private func offer(_ items: [BrowseItem], next: String? = nil) -> BrowsePage {
        for item in items { listed.formUnion([item.id, item.artwork].compactMap { $0 }) }
        return BrowsePage(title: "", layout: .posters, next: next, items: items)
    }

    private static let refusal = PlayerFault(status: 404, code: "not_found", message: "This list is out of date. Open it again.")
}

@MainActor
final class RelistingTests: XCTestCase {
    private let player = Shelves()
    private let lists = Relisting(sleep: { try await Task.sleep(for: .milliseconds(Int($0))) })

    private func browse(_ list: Relisting.List, _ cursor: String? = nil) async throws -> BrowsePage {
        try await lists.list(list, cursor: cursor) { try await self.player.browse($0, $1) }
    }

    private func open(_ key: String) async throws -> String {
        try await lists.listed(key, ask: { try await self.player.browse($0, $1) }) {
            try await self.lists.patiently { try await self.player.open(key) }
        }
    }

    /// The covers on the screen are asked for at once. Returns those that came.
    private func covers(_ items: [BrowseItem]) async -> [String] {
        let asked = items.compactMap(\.artwork).map { path in Task { try? await self.open(path) } }
        var came: [String] = []
        for one in asked { if let path = await one.value { came.append(path) } }
        return came
    }

    func testCoversComeAfterThePlayerStartedAgainAndTheListIsReadOnce() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.pause = .milliseconds(5)
        let came = await covers(page.items)
        XCTAssertEqual(came, page.items.compactMap(\.artwork))
        XCTAssertEqual(player.pages, ["movies -"])
    }

    func testCoversWaitForAPlayerThatStillReadsItsLibrary() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.pause = .milliseconds(2)
        player.notReady = page.items.count + 3
        let came = await covers(page.items)
        XCTAssertEqual(came, page.items.compactMap(\.artwork))
    }

    func testAPlayerThatStaysAwayIsNotAskedForever() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = .max
        let came = await covers(page.items)
        XCTAssertEqual(came, [])
    }

    func testCoversOfALaterPageComeToo() async throws {
        var page = try await browse(.folder("movies"))
        var all = page.items
        while let next = page.next {
            page = try await browse(.folder("movies"), next)
            all += page.items
        }
        XCTAssertEqual(all.count, 12)
        player.startsAgain()
        player.pause = .milliseconds(5)
        let came = await covers(all)
        XCTAssertEqual(came, all.compactMap(\.artwork))
        XCTAssertEqual(player.pages, ["movies -", "movies 4", "movies 8"])
    }

    func testEachStartOfThePlayerIsMadeUpFor() async throws {
        let page = try await browse(.search(source: "jellyfin", text: "film"))
        for _ in 0..<3 {
            player.startsAgain()
            let came = await covers(page.items)
            XCTAssertEqual(came.count, Shelves.perPage)
            XCTAssertEqual(player.pages, ["search film -"])
        }
    }

    func testAFilmAndAFolderInsideAFolderOpenAsWell() async throws {
        _ = try await browse(.folder(nil))
        _ = try await browse(.folder("shows"))
        let season = try await browse(.folder("season"))
        player.startsAgain()
        let opened = try await open(season.items[0].id)
        XCTAssertEqual(opened, "film.100")
        XCTAssertEqual(player.pages, ["season -", "shows -", "season -"])
    }

    func testAPictureThatIsNotThereIsNotAskedForWithTheWholeListEachTime() async throws {
        let page = try await browse(.folder("movies"))
        player.bare = ["/v1/artwork?id=film.1"]
        for _ in 0..<3 {
            let came = await covers(page.items)
            XCTAssertEqual(came.count, Shelves.perPage - 1)
        }
        XCTAssertEqual(player.pages, ["movies -", "movies -"])
    }

    func testAnotherPlayerIsNotAskedForTheListsOfTheFirst() async throws {
        let page = try await browse(.folder("movies"))
        lists.forget()
        player.startsAgain()
        let came = await covers(page.items)
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.pages, [])
    }

    func testALateAnswerOfTheFirstPlayerIsNotWrittenDownForTheSecond() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.pause = .milliseconds(20)
        let listing = Task { try? await self.browse(.search(source: "jellyfin", text: "film")) }
        let cover = Task { try? await self.open(page.items[0].artwork!) }
        while player.pages.count < 2 { try await Task.sleep(for: .milliseconds(1)) }
        lists.forget()
        _ = await (listing.value, cover.value)
        player.startsAgain()
        let came = await covers(page.items)
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.pages, [])
    }
}
