import XCTest
@testable import TVSession

final class ShelfTests: XCTestCase {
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

    func testLatestUsesGroupedHomeAndDoesNotResumeAtTheEnd() throws {
        let reply = try JSONDecoder().decode(TVCard.Latest.self, from: Data(#"""
        {"items":[{"id":"other"}],"home":{"recent":[{"id":"a","title":"Arrival","series":"Space","season":1,"episode":2,
        "seriesPoster":{"id":"show"},"duration":60,"position":60,"artwork":false}]}}
        """#.utf8))
        let card = try XCTUnwrap(reply.cards.first)
        XCTAssertEqual(card.subtitle, "Space · S1 E2")
        XCTAssertEqual(card.posterID, "show")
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
}
