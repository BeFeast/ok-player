import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinMovieLoadingTests: XCTestCase {
    private let first = JellyfinPage(offset: 0, first: 1, last: 36, total: 393, previous: nil, next: 36)
    private let sea = JellyfinTitle(id: "a", title: "Sea", kind: "Movie", series: nil, overview: nil,
                                    year: 2026, season: nil, episode: nil, duration: 4800, position: 0,
                                    progress: 0, artwork: false)

    func testFirstPageIsUsableAndRevisitingDoesNotRestartTheScan() throws {
        var offsets: [Int] = []
        var deliver: ((JellyfinReply) -> Void)?
        var projected = [sea]
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "movies":
                offsets.append(request["offset"] as? Int ?? -1)
                deliver = reply
            case "discover": reply(JellyfinReply(items: projected))
            case "search": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected request")
            }
        }
        library.show(.movies)
        try XCTUnwrap(deliver)(JellyfinReply(items: [sea], page: first))
        XCTAssertEqual(library.items, [sea])
        XCTAssertTrue(library.loading)
        library.selection = sea
        XCTAssertEqual(library.selection, sea)
        library.selection = nil
        library.query = "Elsewhere"
        library.search()
        XCTAssertTrue(library.items.isEmpty)
        library.show(.movies)
        XCTAssertEqual(library.items, [sea])
        XCTAssertEqual(offsets, [0, 36])
        projected = []
        library.selectScope(.favorites)
        XCTAssertTrue(library.items.isEmpty)
        XCTAssertTrue(library.loading)
        let end = JellyfinPage(offset: 36, first: 37, last: 37, total: 37, previous: 0, next: nil)
        try XCTUnwrap(deliver)(JellyfinReply(items: [], page: end))
        XCTAssertFalse(library.loading)
        XCTAssertTrue(library.items.isEmpty)
    }

    func testLeavingAndReturningRetainsResultsWhileProjectingAndRejectsOldAccounts() throws {
        var pending: ((JellyfinReply) -> Void)?
        var pageCount = 0
        let library = JellyfinLibrary { [self] request, reply in
            switch request["action"] as? String {
            case "movies":
                pageCount += 1
                let page = JellyfinPage(offset: 0, first: 1, last: 1, total: 1, previous: nil, next: nil)
                reply(JellyfinReply(items: [sea], page: page))
            case "discover": pending = reply
            case "search": reply(JellyfinReply(items: []))
            case "logout": break
            default: XCTFail("Unexpected request")
            }
        }
        library.show(.movies)
        try XCTUnwrap(pending)(JellyfinReply(items: [sea]))
        library.query = "Elsewhere"
        library.search()
        XCTAssertTrue(library.items.isEmpty)
        library.show(.movies)
        XCTAssertEqual(pageCount, 1)
        XCTAssertEqual(library.items, [sea])
        library.signOut()
        try XCTUnwrap(pending)(JellyfinReply(items: [sea]))
        XCTAssertTrue(library.items.isEmpty)
        XCTAssertNil(library.page)
        library.show(.movies)
        XCTAssertTrue(library.items.isEmpty)
        XCTAssertEqual(pageCount, 2)
    }

    func testFilteredFirstPageResumesAndFailedPageRetriesOnlyThatOffset() throws {
        var offsets: [Int] = []
        var deliver: ((JellyfinReply) -> Void)?
        let library = JellyfinLibrary { [self] request, reply in
            switch request["action"] as? String {
            case "movies":
                offsets.append(request["offset"] as? Int ?? -1)
                deliver = reply
            case "discover": reply(JellyfinReply(items: [sea]))
            case "search": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected request")
            }
        }
        library.show(.movies)
        let initial = try XCTUnwrap(deliver)
        library.query = "Elsewhere"
        library.search()
        initial(JellyfinReply(items: [], page: first))
        XCTAssertEqual(offsets, [0])
        library.show(.movies)
        XCTAssertEqual(offsets, [0, 36])
        let second = JellyfinPage(offset: 36, first: 37, last: 72, total: 393, previous: 0, next: 72)
        try XCTUnwrap(deliver)(JellyfinReply(items: [sea], page: second))
        try XCTUnwrap(deliver)(JellyfinReply(error: "Offline"))
        XCTAssertEqual(library.items, [sea])
        XCTAssertFalse(library.loading)
        XCTAssertEqual(library.problem, "Offline")
        library.show(.movies)
        XCTAssertEqual(offsets, [0, 36, 72, 72])
        XCTAssertEqual(library.items, [sea])
    }

    func testNewArtworkVersionIgnoresLateImageAndRetriesFailedRequests() throws {
        var pending: [(JellyfinReply) -> Void] = []
        let library = JellyfinLibrary { request, reply in
            XCTAssertEqual(request["action"] as? String, "artworks")
            pending.append(reply)
        }
        var poster = JellyfinTitle(id: "sea", title: "Sea", kind: "Movie", series: nil, overview: nil, year: nil,
                                   season: nil, episode: nil, duration: 600, position: 0, progress: 0, artwork: true)
        poster.artworkTag = "first"
        library.posterAppeared(poster)
        poster.artworkTag = "replacement"
        library.posterAppeared(poster)
        let image = try XCTUnwrap(NSImage(systemSymbolName: "film", accessibilityDescription: nil)?.tiffRepresentation)
        let loaded = JellyfinReply(images: ["sea": image])
        try XCTUnwrap(pending.first)(loaded)
        XCTAssertNil(library.posters["sea"])
        XCTAssertEqual(pending.count, 2)
        try XCTUnwrap(pending.last)(JellyfinReply(images: [:]))
        library.posterAppeared(poster)
        XCTAssertEqual(pending.count, 3)
        try XCTUnwrap(pending.last)(loaded)
        XCTAssertNotNil(library.posters["sea"])
        library.posterAppeared(poster)
        XCTAssertEqual(pending.count, 3)
    }
}

extension JellyfinMovieLoadingTests {
    func testFirstVisiblePostersPrecedeTheNextNetworkPage() throws {
        var requests: [String] = []
        var project: ((JellyfinReply) -> Void)?
        let poster = JellyfinTitle(id: "sea", title: "Sea", kind: "Movie", series: nil, overview: nil,
                                   year: nil, season: nil, episode: nil, duration: 600, position: 0,
                                   progress: 0, artwork: true)
        let library = JellyfinLibrary { [self] request, reply in
            let action = request["action"] as? String ?? "unknown"
            requests.append(action)
            if action == "movies", request["offset"] as? Int == 0 {
                reply(JellyfinReply(items: [poster], page: first))
            }
            if action == "discover" { project = reply }
        }
        library.show(.movies)
        try XCTUnwrap(project)(JellyfinReply(items: [poster]))
        XCTAssertEqual(requests, ["movies", "discover", "artworks", "movies"])
        XCTAssertTrue(library.loading)
    }

    func testVisibleMovieBeyondThePrefetchRequestsItsOwnPoster() throws {
        var requested: [String] = []
        var project: ((JellyfinReply) -> Void)?
        let movies = (0..<7).map { index in
            JellyfinTitle(id: "film-\(index)", title: "Film \(index)", kind: "Movie", series: nil, overview: nil,
                          year: 2026, season: nil, episode: nil, duration: 600, position: 0, progress: 0, artwork: true)
        }
        let image = try XCTUnwrap(NSImage(systemSymbolName: "film", accessibilityDescription: nil)?.tiffRepresentation)
        let library = JellyfinLibrary { [self] request, reply in
            switch request["action"] as? String {
            case "movies":
                reply(JellyfinReply(items: movies, page: first))
            case "discover": project = reply
            case "artworks":
                let batch = request["ids"] as? [String] ?? []
                requested.append(contentsOf: batch)
                reply(JellyfinReply(images: Dictionary(uniqueKeysWithValues: batch.map { ($0, image) })))
            default: break
            }
        }
        library.show(.movies)
        try XCTUnwrap(project)(JellyfinReply(items: movies))
        XCTAssertEqual(requested, movies.prefix(6).map(\.id))
        XCTAssertNil(library.posters["film-6"])
        library.posterAppeared(movies[6])
        XCTAssertEqual(requested.last, "film-6")
        XCTAssertNotNil(library.posters["film-6"])
        let loaded = requested.count
        library.posterAppeared(movies[6])
        XCTAssertEqual(requested.count, loaded)
    }

    func testRemovedPosterCannotBeRestoredByAnOlderDownload() throws {
        var complete: ((JellyfinReply) -> Void)?
        let library = JellyfinLibrary { _, reply in complete = reply }
        var poster = JellyfinTitle(id: "a", title: "Sea", kind: "Movie", series: nil, overview: nil,
                                   year: nil, season: nil, episode: nil, duration: 600, position: 0,
                                   progress: 0, artwork: true)
        poster.artworkTag = "old"
        let image = try XCTUnwrap(NSImage(systemSymbolName: "film", accessibilityDescription: nil)?.tiffRepresentation)
        library.posterAppeared(poster)
        library.posterAppeared(sea)
        try XCTUnwrap(complete)(JellyfinReply(images: ["a": image]))
        XCTAssertNil(library.posters["a"])
    }

    func testQueueFromOpenDetailsKeepsSelectedFileAsCopiesArrive() throws {
        var merged = sea
        merged.copies = [JellyfinTitle(id: "b", title: "Sea", kind: "Movie", series: nil, overview: nil,
                                      year: 2026, season: nil, episode: nil, duration: 4800, position: 0,
                                      progress: 0, artwork: false)]
        var finish: ((JellyfinReply) -> Void)?
        var grouped = false
        var queued: String?
        let library = JellyfinLibrary { [self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility", "resume", "recent": reply(JellyfinReply(items: []))
            case "movies":
                if request["offset"] as? Int == 0 { reply(JellyfinReply(items: [sea], page: first)) }
                else { finish = reply }
            case "discover": reply(JellyfinReply(items: [grouped ? merged : sea]))
            case "queuerow": queued = request["id"] as? String
            default: XCTFail("Unexpected request")
            }
        }
        library.connect(password: "fixture")
        library.show(.movies)
        library.selection = sea
        grouped = true
        let end = JellyfinPage(offset: 36, first: 37, last: 37, total: 37, previous: 0, next: nil)
        try XCTUnwrap(finish)(JellyfinReply(items: merged.copies, page: end))
        let selected = try XCTUnwrap(library.selection)
        XCTAssertEqual(library.copies(for: selected).count, 2)
        library.queueNext(selected)
        XCTAssertEqual(queued, "a")
    }
}
