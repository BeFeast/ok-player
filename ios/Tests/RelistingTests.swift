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
    /// For lists only, on top of that.
    var listPause: Duration = .zero
    /// How many lists it answers with a refusal, and with which.
    var notReady = 0
    /// How many titles it refuses because it has not signed in yet.
    var closed = 0
    private(set) var opened = 0
    var reason = "Jellyfin folders are still loading. Try again shortly."

    func startsAgain() {
        listed = []
        pages = []
    }

    func film(_ number: Int) -> BrowseItem {
        BrowseItem(id: "film.\(number)", kind: .video, title: "Film \(number)", artwork: "/v1/artwork?id=film.\(number)")
    }

    func browse(_ list: Relisting.List, _ cursor: String?) async throws -> BrowsePage {
        pages.append("\(Self.name(list)) \(cursor ?? "-")")
        try await Task.sleep(for: pause + listPause)
        if case .folder("season") = list, !listed.contains("season") { throw Self.refusal }
        try ready()
        switch list {
        case .folder(nil): return offer([BrowseItem(id: "shows", kind: .folder, title: "Shows"), BrowseItem(id: "movies", kind: .folder, title: "Movies")])
        // It names the folder it was opened from too.
        case .folder("shows"): return offer([BrowseItem(id: "season", kind: .folder, title: "Season"), BrowseItem(id: "shows", kind: .folder, title: "Shows")])
        case .folder("season"): return offer([film(100)])
        case .folder, .search:
            let first = Int(cursor ?? "0")!
            // A search finds other films than the folder has.
            var number = first
            if case .search = list { number += 500 }
            let films = (number..<number + Self.perPage).map(film)
            return offer(films, next: first + Self.perPage < 12 ? "\(first + Self.perPage)" : nil)
        }
    }

    func open(_ key: String) async throws -> String {
        try await Task.sleep(for: pause)
        opened += 1
        if closed > 0 {
            closed -= 1
            throw PlayerFault(status: 503, code: "unavailable", message: "Sign in to Jellyfin on the player.")
        }
        guard listed.contains(key), !bare.contains(key) else { throw Self.refusal }
        return key
    }

    private func ready() throws {
        guard notReady > 0 else { return }
        notReady -= 1
        throw PlayerFault(status: 503, code: "unavailable", message: reason)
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

private final class Moment: @unchecked Sendable { var now: TimeInterval = 100 }

@MainActor
final class RelistingTests: XCTestCase {
    private let moment = Moment()
    private let player = Shelves()
    /// A second takes ten milliseconds.
    private lazy var lists = Relisting(sleep: { try await Task.sleep(for: .milliseconds(Int($0 * 10))) }, now: { [moment] in moment.now })
    private let turns = Turns(2)

    private func browse(_ list: Relisting.List, _ cursor: String? = nil) async throws -> BrowsePage {
        try await lists.list(list, cursor: cursor) { try await self.player.browse($0, $1) }
    }

    private func open(_ key: String, waits: Bool = true) async throws -> String {
        try await lists.listed(key, waits: waits, ask: { try await self.player.browse($0, $1) }) {
            try await self.turns.take { try await self.player.open(key) }
        }
    }

    /// Throws instead of waiting forever.
    private func pagesAsked(_ count: Int) async throws {
        for _ in 0..<2000 {
            if player.pages.count >= count { return }
            try await Task.sleep(for: .milliseconds(1))
        }
        XCTFail("only \(player.pages) was asked for")
        throw CancellationError()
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

    func testCoversWaitForAPlayerThatStillReadsItsFoldersAndAskItAsOne() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = 3
        let came = await covers(page.items)
        XCTAssertEqual(came, page.items.compactMap(\.artwork))
        XCTAssertEqual(player.pages.count, 4)
    }

    func testAPlayerThatStaysBusyIsGivenUpAndAskedAnewAtTheNextLook() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = .max
        var came = await covers(page.items)
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.pages.count, Relisting.waits.count + 1)
        player.notReady = 0
        came = await covers(page.items)
        XCTAssertEqual(came.count, Shelves.perPage)
    }

    /// The same code, and waiting helps none of them.
    func testASignedOutPlayerIsNotWaitedFor() async throws {
        for reason in ["Sign in to Jellyfin on the player.", "Jellyfin is unavailable."] {
            lists.forget()
            let page = try await browse(.folder("movies"))
            player.startsAgain()
            player.reason = reason
            player.notReady = .max
            let came = await covers(page.items)
            XCTAssertEqual(came, [])
            XCTAssertEqual(player.pages, ["movies -"])
            player.notReady = 0
        }
    }

    func testCoversWaitForAPlayerThatHasNotSignedInYetAfterANewConnection() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        lists.connected()
        player.closed = page.items.count + 1
        player.notReady = 1
        player.reason = "Sign in to Jellyfin on the player."
        let came = await covers(page.items)
        XCTAssertEqual(came, page.items.compactMap(\.artwork))
    }

    func testThatAnswerIsFinalOnceThePlayerHadItsTime() async throws {
        let page = try await browse(.folder("movies"))
        lists.connected()
        moment.now += Relisting.waits.reduce(0, +)
        player.closed = .max
        let came = await covers(page.items)
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.opened, page.items.count)
    }

    func testAFolderInAFolderHasNoMoreTimeThanOne() async throws {
        _ = try await browse(.folder(nil))
        _ = try await browse(.folder("shows"))
        let season = try await browse(.folder("season"))
        player.startsAgain()
        player.notReady = .max
        let came = await covers(season.items)
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.pages.filter { $0 == "shows -" }.count, Relisting.waits.count + 1)
    }

    func testWaitingCoversLeaveTheTurnsToOthers() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = .max
        let waiting = page.items.compactMap(\.artwork).map { path in Task { try? await self.open(path) } }
        try await pagesAsked(1)
        let other = await turns.take { "another screen" }
        XCTAssertEqual(other, "another screen")
        XCTAssertLessThan(player.pages.count, Relisting.waits.count + 1, "it waited for the others")
        for one in waiting { _ = await one.value }
    }

    func testTheLastCoverThatLeavesTheScreenEndsTheAsking() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = .max
        let waiting = page.items.compactMap(\.artwork).map { path in Task { try? await self.open(path) } }
        try await pagesAsked(1)
        waiting.forEach { $0.cancel() }
        for one in waiting { _ = await one.value }
        let asked = player.pages.count
        XCTAssertLessThanOrEqual(asked, 2)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(player.pages.count, asked)
    }

    func testAFilmIsNotHeldBackByAPlayerThatIsNotReady() async throws {
        let page = try await browse(.folder("movies"))
        player.startsAgain()
        player.notReady = .max
        do {
            _ = try await open(page.items[0].id, waits: false)
            XCTFail("it opened")
        } catch let fault as PlayerFault {
            XCTAssertEqual(fault.message, player.reason)
        }
        XCTAssertEqual(player.pages, ["movies -"])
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
        player.listPause = .milliseconds(50)
        let listing = Task { try? await self.browse(.search(source: "jellyfin", text: "film")) }
        let cover = Task { try? await self.open(page.items[0].artwork!) }
        try await pagesAsked(2)
        lists.forget()
        _ = await (listing.value, cover.value)
        player.startsAgain()
        // What the search found came too late, and nothing of it is known either.
        let came = await covers(page.items + [player.film(500)])
        XCTAssertEqual(came, [])
        XCTAssertEqual(player.pages, [])
    }
}
