import XCTest
@testable import RemoteKit

final class TVShortcutTests: XCTestCase {
    func testOnlyAPlayerThatMayBeClosedIsOfferedToBeOpened() {
        for closed in [RemoteProblem.unreachable("TV"), .notListening("TV")] { XCTAssertTrue(closed.mayBeClosed) }
        for other in [RemoteProblem.localNetworkDenied, .pairAgain("TV"), .anotherDevice("TV"), .updatePlayer("TV"), .updateNeeded("TV"),
                      .busy("TV"), .wrongPlayer, .unavailable(""), .noPlayers, .searchFailed] { XCTAssertFalse(other.mayBeClosed) }
    }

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

extension TVShortcutTests {
    @MainActor func testWaitingForSignInRetriesOnlyTheSearch() async throws {
        let film = BrowseItem(id: "jellyfin.video.a", kind: .video, title: "A")
        var searches = 0
        var plays = 0
        let starting = PlayerFault(status: 503, code: "unavailable", message: "Not ready")
        do {
            try await TVSelection.start(film, from: .resume, valid: { true }, search: {
                searches += 1
                if searches < 3 { throw starting }
                return BrowsePage(title: "", layout: .list, items: [film])
            }, state: { .idle }, play: { _ in plays += 1; throw starting }, wait: {})
            XCTFail("The play error must reach the caller")
        } catch let error as PlayerFault { XCTAssertEqual(error, starting) }
        XCTAssertEqual(searches, 3)
        XCTAssertEqual(plays, 1)
    }

    @MainActor func testCancelledOrExpiredLibraryWaitNeverSendsPlay() async throws {
        for cancel in [true, false] {
            var valid = true
            var now = ContinuousClock.now
            var searches = 0
            let film = BrowseItem(id: "jellyfin.video.a", kind: .video, title: "A")
            do {
                try await TVSelection.start(film, from: .resume, valid: { valid }, search: {
                    searches += 1
                    throw PlayerFault(status: 503, code: "unavailable", message: "Not ready")
                }, state: { XCTFail(); return .idle }, play: { _ in XCTFail() }, wait: {
                    if cancel { valid = false } else { now += .seconds(30) }
                }, now: { now })
                XCTFail()
            } catch is CancellationError { XCTAssertTrue(cancel) }
            catch let fault as PlayerFault { XCTAssertFalse(cancel); XCTAssertEqual(fault.status, 503) }
            XCTAssertEqual(searches, 1)
        }
    }
}

extension TVShortcutTests {
    @MainActor func testOnlyAnExplicitRemoteSelectionMayReplacePlayback() async throws {
        let film = BrowseItem(id: "jellyfin.video.a", kind: .video, title: "A")
        var plays = 0
        for replace in [false, true] {
            do {
                try await TVSelection.start(film, from: .resume, replaces: replace, valid: { true }, search: {
                    BrowsePage(title: "", layout: .list, items: [film])
                }, state: { .playing }, play: { _ in plays += 1 })
                XCTAssertTrue(replace)
            } catch TVSelection.Failure.busy { XCTAssertFalse(replace) }
        }
        XCTAssertEqual(plays, 1)
    }

    @MainActor func testWakeWithoutAFilmWaitsForTheRoot() async throws {
        var reads = 0
        let result = try await TVSelection.ready(valid: { true }, read: {
            reads += 1
            if reads == 1 { throw PlayerFault(status: 503, code: "unavailable", message: "Starting") }
            return BrowsePage(title: "Root", layout: .list, items: [])
        }, wait: {})
        XCTAssertEqual(reads, 2)
        XCTAssertEqual(result.title, "Root")
        XCTAssertEqual(TVShortcut.defaultName, "OK TV")
    }
}

extension TVShortcutTests {
    func testOnlyPhoneSelectionsDependOnThePhoneLibrary() {
        XCTAssertTrue(TVSelection.permits(phonePolicy: nil, current: 2, isPrivate: false))
        XCTAssertTrue(TVSelection.permits(phonePolicy: 1, current: 1, isPrivate: false))
        XCTAssertFalse(TVSelection.permits(phonePolicy: 1, current: 2, isPrivate: false))
        XCTAssertFalse(TVSelection.permits(phonePolicy: 1, current: 1, isPrivate: true))
    }
}
