import XCTest

/// The sounds and the subtitles of what plays on an Apple TV (#2029), with a finger on the screen.
/// UITests/verify-tracks.py starts a pretend Apple TV and runs this; without it, it is skipped.
final class TrackPickerTests: XCTestCase {
    private let app = XCUIApplication()

    private func keep(_ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    private func see(_ element: XCUIElement, _ what: String, line: UInt = #line) {
        let isThere = element.waitForExistence(timeout: 15)
        if !isThere { keep("missing") }
        XCTAssertTrue(isThere, what, line: line)
    }

    /// What the button says. It follows the player, which is asked once a second.
    private func wait(_ button: XCUIElement, says value: String, line: UInt = #line) {
        let said = expectation(for: NSPredicate(format: "value == %@", value), evaluatedWith: button)
        let result = XCTWaiter.wait(for: [said], timeout: 15)
        if result != .completed { keep("not \(value)") }
        XCTAssertEqual(result, .completed, "\(button.value ?? "nothing") and not \(value)", line: line)
    }

    private func row(_ name: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", name)).firstMatch
    }

    func testBothListsShowAndChangeWhatTheTVHasOn() throws {
        guard let player = ProcessInfo.processInfo.environment["OKP_TRACKS_PLAYER"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        continueAfterFailure = false
        app.launch()
        see(app.buttons["start-player"], "Home leads to the players")
        app.buttons["start-player"].tap()
        see(app.buttons["this-iphone"], "Settings")
        for _ in 1...3 where !app.buttons["add-by-address"].isHittable { app.swipeUp() }
        app.buttons["add-by-address"].tap()
        let address = app.textFields["address"]
        see(address, "a field for the address")
        address.tap()
        address.typeText(player + "\n")
        let code = app.textFields["code"]
        see(code, "a field for the code")
        code.typeText("KTWZBX")
        // Pairing ends on Home.
        see(app.buttons["home-play"], "what the TV has to go on with")
        app.tabBars.buttons["Movies"].tap()
        see(row("Northbound"), "the films of the TV")
        row("Northbound").tap()
        let audio = app.buttons["audio"], subtitles = app.buttons["subtitles"]
        if !audio.waitForExistence(timeout: 5) { app.buttons["mini-bar"].tap() }
        see(audio, "the list of the sounds")
        wait(audio, says: "Russian · Dubbed")
        wait(subtitles, says: "Off")
        keep("now playing")

        audio.tap()
        see(row("Hebrew"), "every sound is in the list")
        // The state has come several times meanwhile, and the menu is still open.
        sleep(3)
        XCTAssertTrue(row("Hebrew").exists)
        keep("the sounds")
        row("Hebrew").tap()
        wait(audio, says: "Russian · Dubbed, switching")
        keep("switching")
        wait(audio, says: "Hebrew")

        subtitles.tap()
        see(row("English · SDH"), "every track is in the list")
        keep("the subtitles")
        row("Hebrew · עברית").tap()
        wait(subtitles, says: "Hebrew · עברית")
        wait(audio, says: "Hebrew")
        keep("both are chosen")
    }
}
