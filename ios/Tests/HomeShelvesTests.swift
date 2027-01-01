import XCTest
@testable import RemoteKit

@MainActor
final class HomeShelvesTests: XCTestCase {
    private func folder(_ role: String, source: String = "jellyfin") -> BrowseItem {
        BrowseItem(id: "f.\(role)", kind: .folder, title: role, source: source, role: role)
    }

    private func page(_ title: String = "", _ ids: [String], _ layout: BrowsePage.Layout = .posters) -> BrowsePage {
        BrowsePage(title: title, layout: layout, items: ids.map { BrowseItem(id: $0, kind: .video, title: $0) })
    }

    private func folders(_ roles: String...) -> BrowsePage { BrowsePage(title: "", layout: .list, items: roles.map { folder($0) }) }

    func testRowsComeInTheOrderOfThePlayerWithoutEmptyOnesAndRepeats() async {
        let home = HomeShelves { node in
            switch node {
            case "home": return self.folders("continue", "next", "recent", "suggested", "later")
            case "f.continue": return self.page("Continue watching", ["a"], .list)
            case "f.next": return self.page("", [])
            case "f.recent": return self.page("Recently added", ["a", "b"])
            case "f.suggested": return self.page("More like a", ["b", "c"])
            default: return self.page("", ["d"])
            }
        }
        XCTAssertEqual(home.standing, .loading, "before the first answer nothing is said to be empty")
        await home.reload()
        XCTAssertEqual(home.standing, .shown)
        XCTAssertEqual(home.shelves.map(\.title), ["Continue Watching", "Recently Added", "More like a", "later"])
        XCTAssertEqual(home.shelves.map { $0.items.map(\.id) }, [["a"], ["b"], ["c"], ["d"]])
        XCTAssertEqual(home.shelves.map(\.role), [.resume, .recent, .suggested, .other])
        XCTAssertTrue(home.gaps.isEmpty)
    }

    func testNothingAnywhereIsSaid() async {
        let home = HomeShelves { $0 == "home" ? self.folders("continue", "recent") : self.page("", []) }
        await home.reload()
        XCTAssertEqual(home.standing, .empty)
    }

    func testARowThatFailsIsNamedAndTheOthersStay() async {
        var fails = false
        let home = HomeShelves { node in
            if node == "home" { return self.folders("continue", "recent") }
            if fails, node == "f.continue" { throw RemoteProblem.unavailable("Jellyfin did not answer.") }
            return self.page("", [node ?? ""])
        }
        await home.reload()
        fails = true
        await home.reload()
        XCTAssertEqual(home.shelves.map(\.role), [.resume, .recent], "what was there stays on the screen")
        XCTAssertEqual(home.gaps, [.init(id: "f.continue", title: "Continue Watching", problem: .unavailable("Jellyfin did not answer."))])
        fails = false
        await home.reload()
        XCTAssertTrue(home.gaps.isEmpty)
    }

    func testWhenNothingLoadsTheReasonIsSaid() async {
        let signedOut = HomeShelves { node in
            if node == "home" { return self.folders("continue", "recent") }
            throw RemoteProblem.unavailable("Sign in to Jellyfin on the player.")
        }
        await signedOut.reload()
        XCTAssertEqual(signedOut.standing, .failed(.unavailable("Sign in to Jellyfin on the player.")))

        let away = HomeShelves { _ in throw RemoteProblem.unreachable("Desk") }
        await away.reload()
        XCTAssertEqual(away.standing, .failed(.unreachable("Desk")))
    }

    func testAPlayerFromBeforeHomeStillHasContinueWatching() async {
        for refusal: Error in [RemoteProblem.other("The player did not understand that."),
                               PlayerFault(status: 400, code: "bad_request", message: "")] {
            var asked: [String?] = []
            let home = HomeShelves { node in
                asked.append(node)
                switch node {
                case "home": throw refusal
                case nil: return BrowsePage(title: "", layout: .list, items: [self.folder("movies"), self.folder("continue"), self.folder("subscriptions", source: "youtube")])
                default: return self.page("Continue watching", ["a"])
                }
            }
            await home.reload()
            XCTAssertEqual(asked, ["home", nil, "f.continue"])
            XCTAssertEqual(home.shelves.map(\.title), ["Continue Watching"])
        }
    }

    /// The answer of the one who was chosen before comes after the change.
    func testALateAnswerOfAnotherPlayerIsThrownAway() async {
        var player = "one"
        let home = HomeShelves { node in
            let asked = player
            if node == "home" { return self.folders("continue") }
            if asked == "one" { try? await Task.sleep(for: .milliseconds(150)) }
            return self.page("", ["film of \(asked)"])
        }
        async let slow: Void = home.reload()
        try? await Task.sleep(for: .milliseconds(50))
        player = "two"
        home.clear()
        XCTAssertTrue(home.shelves.isEmpty)
        // The rows have the same ids everywhere.
        await home.reload()
        XCTAssertEqual(home.shelves.flatMap(\.items).map(\.id), ["film of two"])
        await slow
        XCTAssertEqual(home.shelves.flatMap(\.items).map(\.id), ["film of two"], "the late one belongs to the other")
    }

    func testASlowRowHoldsUpNoOther() async {
        let home = HomeShelves { node in
            if node == "home" { return self.folders("continue", "recent") }
            if node == "f.continue" { try? await Task.sleep(for: .milliseconds(200)) }
            return self.page("", [node ?? ""])
        }
        async let all: Void = home.reload()
        try? await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(home.shelves.map(\.role), [.recent])
        XCTAssertTrue(home.isLoading)
        await all
        XCTAssertEqual(home.shelves.map(\.role), [.resume, .recent])
    }

    func testWhatWasBegunLastStandsLargeAndTheRestIsUpNext() async {
        var begun = ["a", "b", "b2"]
        var next = ["n", "m"]
        let home = HomeShelves { node in
            switch node {
            case "home": return self.folders("continue", "next", "recent", "suggested")
            case "f.continue": return self.page("", begun)
            case "f.next": return self.page("", next)
            case "f.recent": return self.page("", ["a", "c"])
            default: return self.page("Because you watched a", ["s", "t"])
            }
        }
        XCTAssertNil(home.arrangement.lead)
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "a")
        XCTAssertEqual(home.arrangement.role, .resume)
        XCTAssertEqual(home.arrangement.upNext.map(\.id), ["n", "b", "b2", "m"], "the next episode first, then what was begun")
        XCTAssertEqual(home.arrangement.begun?.id, "f.continue")
        XCTAssertEqual(home.arrangement.rows.map { $0.items.map(\.id) }, [["c"], ["s", "t"]])

        // Nothing was begun. The next episode takes the place, and there is no more of it to see.
        begun = []
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "n")
        XCTAssertEqual(home.arrangement.role, .next)
        XCTAssertEqual(home.arrangement.upNext.map(\.id), ["m"])
        XCTAssertNil(home.arrangement.begun)

        // Nothing was watched. A suggestion stands large and in no row.
        next = []
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "s")
        XCTAssertEqual(home.arrangement.role, .suggested)
        XCTAssertEqual(home.arrangement.rows.map { $0.items.map(\.id) }, [["a", "c"], ["t"]])
    }

    private func file() -> URL { FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathComponent("home.json") }

    func testTheNextStartShowsTheLastHomeUntilThePlayerAnswers() async throws {
        let film = BrowseItem(id: "a", kind: .video, title: "Film", subtitle: "2008", source: "jellyfin", role: "movie",
                              duration: 6420, progress: 0.4, artwork: "/v1/artwork?id=a", overview: "About it", season: nil)
        let first = HomeShelves { $0 == "home" ? self.folders("continue") : BrowsePage(title: "T", layout: .videos, next: "2", items: [film]) }
        await first.reload()
        let file = file()
        HomeMemory(file: file).save(first.saved(server: "https://films.example"), "tv", user: "one")

        let (user, saved) = try XCTUnwrap(HomeMemory(file: file).last("tv"))
        XCTAssertEqual(user, "one")
        XCTAssertEqual(saved.server, "https://films.example")
        let gate = Waiting()
        let home = HomeShelves { node in
            await gate.wait()
            return node == "home" ? self.folders("continue") : self.page("", ["new"])
        }
        home.show(saved)
        XCTAssertEqual(home.standing, .shown)
        XCTAssertEqual(home.arrangement.lead, film, "everything about it is there")
        XCTAssertTrue(home.isSaved)
        async let all: Void = home.reload()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(home.arrangement.lead, film, "it stays while the player thinks")
        await gate.open()
        await all
        XCTAssertEqual(home.arrangement.lead?.id, "new")
        XCTAssertFalse(home.isSaved)
    }

    func testAPlayerThatDoesNotAnswerLeavesTheSavedHome() async {
        let first = HomeShelves { $0 == "home" ? self.folders("recent") : self.page("", ["a"]) }
        await first.reload()
        let home = HomeShelves { _ in throw RemoteProblem.unreachable("TV") }
        home.show(first.saved(server: nil)!)
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "a")
        XCTAssertTrue(home.isSaved, "it is still that of before")
    }

    func testEachAccountHasItsOwnHomeAndASignOutTakesItAlong() async throws {
        func saved(_ id: String) async -> HomeShelves.Saved? {
            let home = HomeShelves { $0 == "home" ? self.folders("recent") : self.page("", [id]) }
            await home.reload()
            return home.saved(server: nil)
        }
        let file = file()
        let memory = HomeMemory(file: file)
        await memory.save(saved("a"), "phone", user: "one")
        await memory.save(saved("b"), "phone", user: "two")
        await memory.save(saved("c"), "tv", user: nil)
        let (one, two) = await (saved("a"), saved("b"))
        XCTAssertEqual(memory.load("phone", user: "one"), one)
        XCTAssertEqual(memory.last("phone")?.saved, two)
        XCTAssertNil(memory.load("phone", user: "three"))
        XCTAssertNil(memory.load("phone", user: nil))
        memory.keep(only: ["one"], of: "phone")
        XCTAssertNil(HomeMemory(file: file).load("phone", user: "two"))
        XCTAssertNil(HomeMemory(file: file).last("phone"))
        XCTAssertNotNil(HomeMemory(file: file).load("phone", user: "one"))
        XCTAssertNotNil(HomeMemory(file: file).last("tv"))
        memory.forget("tv")
        XCTAssertNil(HomeMemory(file: file).last("tv"))
    }

    func testATitleSaysWhatItIsOnOneLine() {
        let episode = BrowseItem(id: "e", kind: .video, title: "Open Wide", subtitle: "Cold Plant · S1 E3", source: "jellyfin", role: "episode", duration: 3720, progress: 0.5)
        XCTAssertEqual(episode.headline, "Cold Plant")
        XCTAssertEqual(episode.facts, "S1 E3 · Open Wide")
        XCTAssertEqual(episode.left, "31 min left")
        let film = BrowseItem(id: "f", kind: .video, title: "A · B", subtitle: "2008", source: "jellyfin", role: "movie", duration: 6420, progress: 0.385)
        XCTAssertEqual(film.headline, "A · B")
        XCTAssertEqual(film.facts, "2008 · 1h 47m")
        XCTAssertEqual(film.left, "1h 06m left")
        let odd = BrowseItem(id: "o", kind: .video, title: "Special", subtitle: "Cold Plant", source: "jellyfin", role: "episode")
        XCTAssertEqual(odd.headline, "Special")
        XCTAssertEqual(odd.facts, "Cold Plant")
        XCTAssertNil(odd.left)
    }

    func testTheWidePictureComesFromTheServerOfTheTitle() {
        let film = BrowseItem(id: "jellyfin.video.0a1b", kind: .video, title: "F", source: "jellyfin", role: "movie")
        XCTAssertEqual(WideArtwork.addresses(of: film, server: "https://films.example/"), [
            "https://films.example/Items/0a1b/Images/Backdrop/0?format=Jpg&quality=85&maxWidth=1290",
            "https://films.example/Items/0a1b/Images/Primary?format=Jpg&quality=85&maxWidth=1290",
        ])
        XCTAssertEqual(WideArtwork.addresses(of: film, server: "http://192.0.2.1"), [], "only over a protected connection")
        XCTAssertEqual(WideArtwork.addresses(of: film, server: nil), [])
        let other = BrowseItem(id: "jellyfin.video.../x", kind: .video, title: "F", source: "jellyfin", role: "movie")
        XCTAssertEqual(WideArtwork.addresses(of: other, server: "https://films.example"), [])
    }
}

private actor Waiting {
    private var isOpen = false
    private var waiting: [CheckedContinuation<Void, Never>] = []
    func wait() async { if !isOpen { await withCheckedContinuation { waiting.append($0) } } }
    func open() {
        isOpen = true
        waiting.forEach { $0.resume() }
        waiting = []
    }
}
