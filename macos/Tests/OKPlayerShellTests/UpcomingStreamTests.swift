import XCTest
@testable import OKPlayerShell

final class UpcomingStreamTests: XCTestCase {
    private func card(_ reason: String, _ location: String) -> FailureCard {
        FailureCard(kind: .application, title: "No playable video found",
                    message: "This link does not point to a playable video stream.\nyt-dlp: [youtube] abcdefghijk: \(reason)",
                    detail: "", source: MediaSource(kind: .url, location: location), actions: [])
    }

    func testAPremiereIsNoFailure() throws {
        let stream = try XCTUnwrap(UpcomingStream(card("Premieres in 2 days", "https://www.youtube.com/watch?v=abcdefghijk&t=3")))
        XCTAssertTrue(stream.isPremiere)
        XCTAssertEqual(stream.video, "abcdefghijk")
        let live = try XCTUnwrap(UpcomingStream(card("This live event will begin in 3 hours.", "https://youtu.be/abcdefghijk")))
        XCTAssertFalse(live.isPremiere)
        XCTAssertNil(UpcomingStream(card("Private video", "https://youtu.be/abcdefghijk")))
        XCTAssertNil(UpcomingStream(card("Premieres in 2 days", "https://example.org/watch?v=abcdefghijk")))
        for text in [stream.text(.init()), stream.heading] {
            XCTAssertFalse(text.contains("yt-dlp") || text.lowercased().contains("playable"))
        }
    }

    func testTheStartIsReadAndCountedDown() {
        let start = UpcomingStream.start(inPage: #"{"scheduledStartTime":"1798963200","mainText":1}"#)
        XCTAssertEqual(start, Date(timeIntervalSince1970: 1_798_963_200))
        XCTAssertNil(UpcomingStream.start(inPage: "{}"))
        let left = { UpcomingStream.left(until: start!, now: start!.addingTimeInterval(-$0)) }
        XCTAssertEqual(left(93_780), "1 d 2 h 3 min")
        XCTAssertEqual(left(65), "1:05")
        XCTAssertNil(left(0))
    }
}
