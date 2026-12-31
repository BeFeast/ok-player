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
        // The date of another video comes first, and one without a date has none.
        let page = #"""
        {"liveStreamabilityRenderer":{"videoId":"zyxwvutsrqp","x":{"scheduledStartTime":"1700000000"}},
        "liveStreamabilityRenderer":{"videoId":"abcdefghijk","offlineSlate":{"scheduledStartTime":"1798963200"}},
        "liveStreamabilityRenderer":{"videoId":"nodatehere1","offlineSlate":{}},
        "a":{"videoId":"zyxwvutsrqp","scheduledStartTime":"1700000000"}}
        """#
        let start = UpcomingStream.start("abcdefghijk", inPage: page)
        XCTAssertNil(UpcomingStream.start("nodatehere1", inPage: page))
        XCTAssertEqual(start, Date(timeIntervalSince1970: 1_798_963_200))
        XCTAssertNil(UpcomingStream.start("abcdefghijk", inPage: "{}"))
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

    /// The card, with clocks and answers of the test.
    @MainActor private final class Stage {
        let overlay = StatusOverlay(frame: .init(x: 0, y: 0, width: 900, height: 700))
        let start = Date(timeIntervalSince1970: 1_798_963_200)
        var now: Date
        var uptime: TimeInterval = 5_000
        var isCurrent = true
        var tries: [String] = []
        /// What YouTube answers, one after another. The last one stays.
        var answers: [UpcomingStream.Details]
        var looks = 0

        init(_ answers: [UpcomingStream.Details?]) {
            now = start
            let known = UpcomingStream.Details(title: "Film", channel: "Channel", start: start)
            self.answers = answers.map { $0 ?? known }
            overlay.now = { [unowned self] in now }
            overlay.uptime = { [unowned self] in uptime }
            overlay.isCurrentFailure = { [unowned self] _ in isCurrent }
            overlay.onAction = { [unowned self] action, card in
                XCTAssertEqual(action, .retry)
                tries.append(card.source.location)
            }
            overlay.lookUp = { [unowned self] _, answer in
                looks += 1
                answer(self.answers.count > 1 ? self.answers.removeFirst() : self.answers[0])
            }
        }

        func pass(_ seconds: TimeInterval) {
            now += seconds
            uptime += seconds
            overlay.upcomingTick()
        }
    }

    @MainActor func testItIsTriedOnceAMinuteFromTheStartOn() {
        let stage = Stage([nil])
        let overlay = stage.overlay
        let first = card("Premieres in 5 seconds", "https://youtu.be/abcdefghijk")
        stage.now = stage.start.addingTimeInterval(-5)
        overlay.show(.failure(first))
        overlay.upcomingTick()
        XCTAssertEqual(stage.tries.count, 0, "before the start")
        stage.pass(5)
        stage.pass(1)
        XCTAssertEqual(stage.tries.count, 1)
        // It is not out yet, and the card comes back as it was, also when YouTube is silent now.
        stage.answers = [.init()]
        overlay.show(.progress("Loading"))
        overlay.show(.failure(first))
        XCTAssertEqual(overlay.upcomingDetails.start, stage.start)
        XCTAssertTrue(overlay.messageLabel.stringValue.contains("Film"))
        stage.pass(1)
        XCTAssertEqual(stage.tries.count, 1, "not without a pause")
        stage.pass(58)
        XCTAssertEqual(stage.tries.count, 2)
        // Another video does not wait for the minute of the first one.
        stage.answers = [.init(title: "Next", channel: nil, start: stage.start)]
        let second = card("Premieres in 1 second", "https://youtu.be/zyxwvutsrqp")
        overlay.show(.failure(second))
        XCTAssertFalse(overlay.messageLabel.stringValue.contains("Film"))
        overlay.upcomingTick()
        XCTAssertEqual(stage.tries.last, second.source.location)
        XCTAssertEqual(stage.tries.count, 3)
        // Playback has moved on, or the card is gone.
        stage.isCurrent = false
        stage.pass(600)
        stage.isCurrent = true
        overlay.show(.clear)
        stage.pass(600)
        XCTAssertEqual(stage.tries.count, 3)
    }

    @MainActor func testAStartThatDidNotComeIsAskedForAgain() {
        let stage = Stage([.init(), .init(), nil])
        stage.overlay.show(.failure(card("Premieres in 1 minute", "https://youtu.be/abcdefghijk")))
        XCTAssertEqual(stage.looks, 1)
        stage.pass(14)
        XCTAssertEqual(stage.looks, 1)
        stage.pass(1)
        XCTAssertEqual(stage.looks, 2)
        stage.pass(29)
        XCTAssertEqual(stage.looks, 2, "a longer pause")
        XCTAssertEqual(stage.tries.count, 0)
        stage.pass(1)
        XCTAssertEqual(stage.looks, 3)
        XCTAssertTrue(stage.overlay.messageLabel.stringValue.contains("Film"))
        XCTAssertEqual(stage.tries.count, 1, "it has started by now")
    }

    @MainActor func testAVideoWithoutAStartIsTriedNowAndThen() {
        let stage = Stage([.init()])
        stage.overlay.show(.failure(card("Premieres in 1 minute", "https://youtu.be/abcdefghijk")))
        stage.pass(599)
        XCTAssertEqual(stage.tries.count, 0)
        stage.pass(1)
        XCTAssertEqual(stage.tries.count, 1)
        stage.pass(599)
        XCTAssertEqual(stage.tries.count, 1)
        stage.pass(1)
        XCTAssertEqual(stage.tries.count, 2)
    }

    @MainActor func testAClockThatIsSetBackDoesNotDelayTheNextTry() {
        let stage = Stage([nil])
        stage.now = stage.start.addingTimeInterval(7_200)
        stage.overlay.show(.failure(card("Premieres in 1 second", "https://youtu.be/abcdefghijk")))
        stage.overlay.upcomingTick()
        XCTAssertEqual(stage.tries.count, 1)
        stage.now -= 3_600
        stage.pass(59)
        XCTAssertEqual(stage.tries.count, 1)
        stage.pass(1)
        XCTAssertEqual(stage.tries.count, 2)
    }

    @MainActor func testAfterASleepItIsTriedAtOnce() {
        let stage = Stage([nil])
        stage.overlay.show(.failure(card("Premieres in 1 second", "https://youtu.be/abcdefghijk")))
        stage.overlay.upcomingTick()
        XCTAssertEqual(stage.tries.count, 1)
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        XCTAssertEqual(stage.tries.count, 2)
    }
}
