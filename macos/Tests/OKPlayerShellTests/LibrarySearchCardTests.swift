import XCTest
@testable import OKPlayerShell

final class LibrarySearchCardTests: XCTestCase {
    private let film = JellyfinTitle(id: "library", title: "Example", kind: "Movie", series: nil,
                                      overview: nil, year: 2025, season: nil, episode: nil, duration: 7200,
                                      position: 1200, progress: 1.0 / 6, artwork: false, multiple: true,
                                      verifiedPath: "/media/Example.mkv")
    private let file = LocalCatalogItem(path: "/media/Example.mkv", filename: "Example.mkv",
                                         title: "Example", kind: .movie, year: 2025, lookupTitle: nil)

    func testVerifiedMatchCollectsBothCatalogueLinksAndLeavesTheTwoObservationsIntact() throws {
        let candidate = HistoryCandidate(id: String(repeating: "b", count: 64), title: film.title,
                                         category: .movie, position: 1200, duration: 7200, finished: false,
                                         updatedAtUnix: 1_700_000_000, equivalentPaths: [file.path])
        var local = try HistoryFixtures.localEntry()
        local.source = file.source
        local.group = "copies:" + candidate.id
        var remote = local
        remote.remoteId = candidate.id
        remote.source = MediaSource(kind: .url, location: "jellyfin:" + candidate.id)
        remote.position = 1200
        let cards = LibrarySearchCard.collect(watched: [local, remote], server: [film], files: [file],
                                              candidates: [candidate], guest: false) { _ in self.film }
        XCTAssertEqual(cards.count, 1)
        XCTAssertEqual(cards.first?.cluster?.entries, [local, remote])
        XCTAssertEqual(cards.first?.server, [film])
        XCTAssertEqual(cards.first?.files, [file])
    }

    func testNeitherAnUntrustedPathNorAClaimFromAnotherSessionJoinsSearchResults() throws {
        let candidate = HistoryCandidate(id: String(repeating: "b", count: 64), title: film.title,
                                         category: .movie, position: 1200, duration: 7200, finished: false,
                                         updatedAtUnix: 1_700_000_000, equivalentPaths: [file.path])
        let unverified = LibrarySearchCard.collect(watched: [], server: [film], files: [file],
                                                   candidates: [], guest: false) { _ in self.film }
        XCTAssertEqual(unverified.count, 2)
        let stale = LibrarySearchCard.collect(watched: [], server: [film], files: [file],
                                              candidates: [candidate], guest: false) { _ in nil }
        XCTAssertEqual(stale.count, 2)
        let guest = LibrarySearchCard.collect(watched: [try HistoryFixtures.localEntry()], server: [film],
                                              files: [file], candidates: [candidate], guest: true) { _ in
            XCTFail("A guest must never resolve the previous profile")
            return nil
        }
        XCTAssertEqual(guest.count, 2)
        XCTAssertTrue(guest.allSatisfy { $0.cluster == nil })
    }
}
