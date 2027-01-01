import XCTest

/// Where the lines of the subtitles stand after a sleep (#1796), measured in a picture of the screen.
/// UITests/verify-lines.py starts the server with a black film and runs this; without it, it is skipped.
final class SubtitlePlaceTests: XCTestCase {
    private let app = XCUIApplication()

    func testTheLinesAreAtTheBottomAfterAChoiceAndASleep() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_LINES_PORT"] else {
            throw XCTSkip("Run UITests/verify-lines.py")
        }
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        XCTAssertTrue(film.hasFocus)
        pressRemote(.playPause)
        _ = try lineAlone("the film plays")

        // The transport bar, the button of the subtitles above it, and the second track.
        openList("Subtitles", with: "Off", in: app)
        for _ in 0..<5 where !focus(in: app).hasPrefix("English · Commentary") { pressRemote(.down) }
        XCTAssertTrue(focus(in: app).hasPrefix("English · Commentary"), "the focus is on \(focus(in: app))")
        pressRemote(.select)
        pressRemote(.playPause)
        let chosen = try lineAlone("after the choice")
        XCTAssertGreaterThan(chosen, 0.9, "without the bar the line is at the bottom")

        pressRemote(.home)
        sleep(2)
        app.activate()
        sleep(4)
        // It is paused, and the line is there without a loading mark.
        XCTAssertEqual(try lineAlone("paused after the sleep"), chosen, accuracy: 0.03)
        pressRemote(.playPause)
        // The bar of the wake has gone.
        sleep(6)
        XCTAssertEqual(try lineAlone("after the sleep"), chosen, accuracy: 0.03, "the line is where it was before the sleep")
    }
}
