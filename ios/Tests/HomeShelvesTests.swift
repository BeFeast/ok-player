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

    func testWhatWasBegunLastStandsLargeAndInNoRow() async {
        var begun = ["a", "b"]
        let home = HomeShelves { node in
            switch node {
            case "home": return self.folders("continue", "next", "recent")
            case "f.continue": return self.page("", begun)
            case "f.next": return self.page("", ["n"])
            default: return self.page("", ["a", "c"])
            }
        }
        XCTAssertNil(home.arrangement.lead)
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "a")
        XCTAssertEqual(home.arrangement.role, .resume)
        XCTAssertEqual(home.arrangement.heading, "Continue Watching")
        XCTAssertEqual(home.arrangement.rows.map { $0.items.map(\.id) }, [["b"], ["n"], ["c"]])

        // Nothing was begun. The next episode takes the place, and its row does not stay behind empty.
        begun = []
        await home.reload()
        XCTAssertEqual(home.arrangement.lead?.id, "n")
        XCTAssertEqual(home.arrangement.role, .next)
        XCTAssertEqual(home.arrangement.rows.map(\.role), [.recent])
    }
}
