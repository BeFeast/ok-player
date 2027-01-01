import XCTest

/// Both lists of the player with the buttons of the Siri Remote.
/// UITests/verify-tracks.py starts the server and runs this; without it, it is skipped.
final class TrackMenuTests: XCTestCase {
    private let app = XCUIApplication()

    private func press(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(600_000)
    }

    private var focused: String {
        app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).firstMatch.label
    }

    private func keep(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    /// From the picture: the transport bar, the row of buttons above it, and one of them.
    private func open(_ list: String) {
        press(.select)
        press(.up)
        for way in [XCUIRemote.Button.left, .left, .left, .right, .right, .right] where !focused.hasPrefix(list) { press(way) }
        XCTAssertTrue(focused.hasPrefix(list), "the focus is on \(focused)")
        press(.select)
    }

    private func choose(_ row: String, from rows: [String]) {
        for name in rows {
            XCTAssertTrue(app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch.exists, name)
        }
        for _ in rows where !focused.hasPrefix(rows[0]) || focused.hasPrefix(rows[0] + " ·") { press(.up) }
        for _ in rows where !focused.hasPrefix(row) { press(.down) }
        XCTAssertTrue(focused.hasPrefix(row), "the focus is on \(focused)")
        press(.select)
    }

    func testASoundAndSubtitlesAreChosenWithTheRemote() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        XCTAssertTrue(film.hasFocus)
        press(.playPause)
        sleep(8)

        open("Subtitles")
        keep("the subtitles")
        choose("English · SDH", from: ["Off", "English", "English · SDH"])
        press(.playPause)
        sleep(6)
        open("Audio")
        keep("the sounds")
        choose("Hebrew · Commentary", from: ["English", "Hebrew · Commentary"])
        // Another stream opens at the same place.
        sleep(12)
        keep("after the choice")
        open("Audio")
        keep("the other sound is marked")
        press(.menu)
        sleep(6)
        open("Subtitles")
        keep("the subtitles are still marked")
        press(.menu)
    }
}
