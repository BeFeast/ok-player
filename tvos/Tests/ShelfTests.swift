import XCTest
@testable import TVSession

final class ShelfTests: XCTestCase {
    func testEpisodeArtworkSurvivesLoadMoreBackAndRestoration() {
        var artwork = TVEpisodeArtwork()
        artwork.update(folder: "season", episodeIndex: 35)
        artwork.update(folder: "season", episodeIndex: nil) // Load More
        XCTAssertTrue(artwork.includes(11))
        XCTAssertTrue(artwork.includes(10))
        XCTAssertFalse(artwork.includes(0))
        artwork.update(folder: "season", episodeIndex: 18)
        artwork.update(folder: "season", episodeIndex: nil) // Back
        XCTAssertTrue(artwork.includes(6))
        XCTAssertFalse(artwork.includes(11))
        artwork.update(folder: "season", episodeIndex: 6) // restored E7
        XCTAssertTrue(artwork.includes(2))
        XCTAssertFalse(artwork.includes(6))
        artwork.update(folder: "other season", episodeIndex: nil)
        XCTAssertTrue(artwork.includes(0))
        XCTAssertFalse(artwork.includes(2))
    }

    func testContinueUsesTheCoreOrderAndTimeInSeconds() throws {
        let page = try JSONDecoder().decode(TVCard.ContinuePage.self, from: Data(#"""
        {"items":[{"id":"jellyfin.video.a","title":"High Tide","progress":0.25,"duration":3600,"artwork":"/v1/artwork?id=jellyfin.a"},
                  {"id":"jellyfin.folder.b.c","title":"Show"},
                  {"id":"jellyfin.video.d","title":"Arrival","subtitle":"Space · S1 E2"}]}
        """#.utf8))
        XCTAssertEqual(page.cards.map(\.id), ["a", "d"])
        XCTAssertEqual(page.cards.first?.position, 900)
        XCTAssertTrue(try XCTUnwrap(page.cards.first).resume)
        XCTAssertFalse(try XCTUnwrap(page.cards.last).hasImage)
    }

    func testLatestUsesTheFilmShelfAndDoesNotResumeAtTheEnd() throws {
        let reply = try JSONDecoder().decode(TVCard.Latest.self, from: Data(#"""
        {"items":[{"id":"other"}],"home":{"recent":[{"id":"e","title":"Episode"}],"films":[{"id":"a","title":"Arrival","year":2024,
        "duration":60,"position":60,"artwork":false}]}}
        """#.utf8))
        let card = try XCTUnwrap(reply.cards.first)
        XCTAssertEqual(card.subtitle, "2024")
        XCTAssertEqual(card.id, "a")
        XCTAssertFalse(card.resume)
        XCTAssertFalse(card.hasImage)
    }

    func testReturningToDetailsKeepsTheSynopsisAndClearsFinishedPlayback() {
        let shown = TVCard(id: "a", title: "Arrival", overview: "At sea.", duration: 1200, position: 60)
        let row = TVCard(id: "a", title: "Arrival", position: 120)
        let paused = shown.refreshed(with: row, finished: false)
        XCTAssertEqual(paused.overview, "At sea.")
        XCTAssertEqual(paused.duration, 1200)
        XCTAssertEqual(paused.position, 120)
        XCTAssertFalse(paused.refreshed(with: nil, finished: true).resume)
        XCTAssertFalse(paused.refreshed(with: row, finished: true).resume)
        XCTAssertTrue(paused.refreshed(with: nil, finished: false).resume)
    }

    func testPlaybackDecoderDoesNotDependOnHomeFormat() throws {
        let answer = try JSONDecoder().decode(TVReply.self, from: Data(#"{"home":7,"images":false,"user":"Ada"}"#.utf8))
        XCTAssertEqual(answer.user, "Ada")
    }

    func testFinishedBannerChangesBeforeRecentFilmsReplyAndStaysCurrent() {
        let ended = TVCard(id: "a", title: "Arrival", duration: 1200, position: 1190)
        let next = TVCard(id: "b", title: "Sea", duration: 1200, position: 30)
        let pending = TVShelves(previous: ["a", "b"], continuing: [next], recent: [])
        XCTAssertEqual(pending.banner(for: ended.id), next)
        XCTAssertFalse(pending.details(for: ended).resume)
        let late = TVShelves(previous: ["a", "b"], continuing: [next], recent: [ended, next])
        XCTAssertEqual(late.recent.map(\.id), ["a"])
        XCTAssertEqual(late.banner(for: next.id), next)
        XCTAssertEqual(late.banner(for: ended.id)?.position, 0)
        XCTAssertTrue(late.details(for: next).resume)
    }

    func testSecondRefreshCannotRestoreStaleResumeButRewatchingCan() {
        let stale = TVCard(id: "a", title: "Arrival", duration: 1200, position: 1190)
        let first = TVShelves(previous: ["a"], continuing: [], recent: [stale])
        let second = TVShelves(previous: [], continuing: [], recent: [stale], removed: first.removed)
        XCTAssertEqual(second.banner(for: "a")?.position, 0)
        XCTAssertFalse(second.details(for: stale).resume)
        let replay = TVCard(id: "a", title: "Arrival", duration: 1200, position: 40)
        let third = TVShelves(previous: [], continuing: [replay], recent: [stale], removed: second.removed)
        XCTAssertTrue(third.removed.isEmpty)
        XCTAssertEqual(third.banner(for: "a"), replay)
        XCTAssertEqual(third.details(for: stale).position, 40)
    }

    func testEmptyContinueClearsBannerWithoutLosingOtherRecentPositions() {
        let other = TVCard(id: "b", title: "Sea", position: 30)
        let empty = TVShelves(previous: ["a"], continuing: [], recent: [])
        XCTAssertNil(empty.banner(for: "a"))
        let latest = TVShelves(previous: ["a"], continuing: [], recent: [other])
        XCTAssertEqual(latest.banner(for: "a"), other)
        XCTAssertTrue(latest.details(for: other).resume)
    }
}

extension ShelfTests {
    func testHeroPlaybackReturnsToItsButtonEvenAfterVisitingAnotherCard() {
        let cards = [TVCard(id: "a", title: "A"), TVCard(id: "b", title: "B")]
        for origin in [nil, "recent:b"] {
            XCTAssertEqual(TVShelves.playbackFocus(fromHero: true, hasHero: true, origin: origin,
                                                  continuing: [], recent: cards), "hero")
            XCTAssertEqual(TVShelves.playbackFocus(fromHero: true, hasHero: false, origin: origin,
                                                  continuing: [], recent: cards), "recent:a")
        }
    }

    func testReturnKeepsTheCardEvenWhenItIsNotFirst() {
        let first = TVCard(id: "a", title: "A")
        let origin = TVCard(id: "b", title: "B")
        let page = TVShelves(previous: ["b"], continuing: [first, origin], recent: [])
        XCTAssertEqual(page.returnCard(for: "continue:b"), origin)
        XCTAssertEqual(page.returnCard(for: "recent:b"), origin)
    }

    func testReturnAfterFinishingStaysOnTheFirstRemainingContinueCard() {
        let finished = TVCard(id: "a", title: "A")
        let next = TVCard(id: "b", title: "B")
        let page = TVShelves(previous: ["a", "b"], continuing: [next], recent: [finished])
        XCTAssertEqual(page.returnCard(for: "continue:a"), next)
        XCTAssertEqual(page.returnCard(for: "recent:a"), finished)
    }

    func testReturnFallsThroughToTheFirstCardWhenTheRowEmpties() {
        let first = TVCard(id: "b", title: "B")
        let finished = TVCard(id: "a", title: "A")
        let page = TVShelves(previous: ["a"], continuing: [], recent: [first, finished])
        XCTAssertEqual(page.returnCard(for: "continue:a"), first)
        XCTAssertNil(TVShelves(previous: ["a"], continuing: [], recent: []).returnCard(for: "continue:a"))
    }
}
