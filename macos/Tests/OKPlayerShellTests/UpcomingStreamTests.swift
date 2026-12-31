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

    func testTheTitleAndTheChannelAreReadFromThePage() {
        let page = #"{"title":"Another","videoDetails":{"videoId":"abcdefghijk","title":"A \"film\" \u0026 more","lengthSeconds":"0","author":"The channel","isPrivate":false}}"#
        let about = UpcomingStream.about("abcdefghijk", inPage: page)
        XCTAssertEqual(about.title, "A \"film\" & more")
        XCTAssertEqual(about.channel, "The channel")
        XCTAssertNil(UpcomingStream.about("zyxwvutsrqp", inPage: page).title)
    }

    @MainActor func testItIsTriedOnceAMinuteFromTheStartOn() {
        let overlay = StatusOverlay(frame: .init(x: 0, y: 0, width: 900, height: 700))
        let start = Date(timeIntervalSince1970: 1_798_963_200)
        var now = start.addingTimeInterval(-5)
        var isCurrent = true
        var tries: [String] = []
        overlay.asksYouTube = false
        overlay.now = { now }
        overlay.isCurrentFailure = { _ in isCurrent }
        overlay.onAction = { action, card in
            XCTAssertEqual(action, .retry)
            tries.append(card.source.location)
        }
        let first = card("Premieres in 5 seconds", "https://youtu.be/abcdefghijk")
        let details = UpcomingStream.Details(title: "Film", channel: "Channel", start: start)
        overlay.show(.failure(first))
        overlay.upcomingDetails = details
        overlay.upcomingTick()
        XCTAssertEqual(tries.count, 0, "before the start")
        now = start
        overlay.upcomingTick()
        overlay.upcomingTick()
        XCTAssertEqual(tries.count, 1)
        // It is not out yet, and the card comes back as it was.
        overlay.show(.progress("Loading"))
        overlay.show(.failure(first))
        XCTAssertEqual(overlay.upcomingDetails, details)
        XCTAssertTrue(overlay.messageLabel.stringValue.contains("Film"))
        overlay.upcomingTick()
        XCTAssertEqual(tries.count, 1, "not without a pause")
        now = start.addingTimeInterval(60)
        overlay.upcomingTick()
        XCTAssertEqual(tries.count, 2)
        // Another video does not wait for the minute of the first one.
        let second = card("Premieres in 1 second", "https://youtu.be/zyxwvutsrqp")
        overlay.show(.failure(second))
        XCTAssertNil(overlay.upcomingDetails.start)
        overlay.upcomingDetails = details
        overlay.upcomingTick()
        XCTAssertEqual(tries.last, second.source.location)
        XCTAssertEqual(tries.count, 3)
        // Playback has moved on, or the card is gone.
        now = start.addingTimeInterval(600)
        isCurrent = false
        overlay.upcomingTick()
        isCurrent = true
        overlay.show(.clear)
        overlay.upcomingTick()
        XCTAssertEqual(tries.count, 3)
    }
}
