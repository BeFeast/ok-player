import XCTest
@testable import RemoteKit

final class TVShortcutTests: XCTestCase {
    private func callbacks(_ shortcut: TVShortcut) throws -> [String: URL] {
        let name = "TV + кино & TV?"
        let url = try XCTUnwrap(shortcut.url(name: name))
        XCTAssertEqual(url.scheme, "shortcuts")
        XCTAssertEqual(url.host, "x-callback-url")
        XCTAssertEqual(url.path, "/run-shortcut")
        let items = try XCTUnwrap(URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems)
        XCTAssertEqual(items.count, 4)
        XCTAssertEqual(items.first?.value, name)
        XCTAssertFalse(url.absoluteString.contains("+"))
        return try Dictionary(uniqueKeysWithValues: items.dropFirst().map { ($0.name, try XCTUnwrap(URL(string: $0.value ?? ""))) })
    }

    func testOnlyOneReturnForTheCurrentAttempt() throws {
        for result in TVShortcut.Result.allCases {
            var shortcut = TVShortcut()
            let urls = try callbacks(shortcut)
            let url = try XCTUnwrap(urls["x-" + result.rawValue])
            XCTAssertNil(shortcut.receive(try XCTUnwrap(callbacks(TVShortcut())["x-success"])))
            XCTAssertEqual(shortcut.receive(url.appending(queryItems: [.init(name: "result", value: "ignored")])), result)
            XCTAssertNil(shortcut.receive(try XCTUnwrap(urls["x-success"])))
        }
    }

    func testExpiredOrMissingShortcutDoesNotPlay() throws {
        let now = ContinuousClock.now
        var shortcut = TVShortcut(now: now)
        XCTAssertNil(shortcut.url(name: "  "))
        let url = try XCTUnwrap(callbacks(shortcut)["x-success"])
        XCTAssertNil(shortcut.receive(url, now: now + .seconds(60)))
    }

    func testOnlyTheSelectedFilmAndStartMode() {
        let film = BrowseItem(id: "jellyfin.video.a", kind: .video, title: "A")
        let other = BrowseItem(id: "jellyfin.video.b", kind: .video, title: "A")
        var page = BrowsePage(title: "", layout: .list, items: [other])
        XCTAssertNil(TVSelection.request(for: film, in: page, start: .resume))
        page.items.append(film)
        for start in [PlayRequest.Start.beginning, .resume] {
            let request = TVSelection.request(for: film, in: page, start: start)
            XCTAssertEqual(request?.item, film.id)
            XCTAssertEqual(request?.start, start)
        }
        for status in [PlaybackStatus.opening, .playing, .paused, .error] {
            XCTAssertFalse(TVSelection.available(status))
        }
        XCTAssertTrue(TVSelection.available(.idle))
    }
}
