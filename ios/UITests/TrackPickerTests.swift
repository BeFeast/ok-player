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

    /// Pairs, unless an earlier test did, and opens the controls of a film.
    private func openFilm() throws {
        guard let player = ProcessInfo.processInfo.environment["OKP_TRACKS_PLAYER"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        continueAfterFailure = false
        app.launch()
        if !app.buttons["home-play"].waitForExistence(timeout: 5) { pair(with: player) }
        app.tabBars.buttons["Movies"].tap()
        see(row("Northbound"), "the films of the TV")
        row("Northbound").tap()
        see(app.buttons["page-play"], "the page of the film")
        app.buttons["page-play"].tap()
        if !app.buttons["audio"].waitForExistence(timeout: 5) { app.buttons["mini-bar"].tap() }
    }

    private func pair(with player: String) {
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
    }

    private func seconds(_ element: XCUIElement) -> Int {
        (element.value as? String ?? "").split(separator: ":").reduce(0) { $0 * 60 + (Int($1) ?? 0) }
    }

    func testAFingerBelowThePictureSeeksOnceAndCanGoBack() throws {
        try openFilm()
        let position = app.descendants(matching: .any)["position"].firstMatch, back = app.buttons["seek-back"]
        see(position, "the position")
        // Seeking waits until the film is open.
        sleep(6)
        let before = seconds(position)
        let start = position.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.5))
        start.press(forDuration: 0.05, thenDragTo: start.withOffset(CGVector(dx: 120, dy: 0)), withVelocity: .slow, thenHoldForDuration: 0.3)
        see(back, "the way back")
        keep("after a seek")
        let after = seconds(position)
        XCTAssertGreaterThan(after, before + 60)
        sleep(3)
        XCTAssertLessThan(abs(seconds(position) - after), 10, "the player is where the finger left it")
        back.tap()
        sleep(2)
        XCTAssertLessThan(abs(seconds(position) - before), 30, "back where it was")
        XCTAssertFalse(back.exists)

        // Up first, so slowly that the same way sideways is only seconds.
        let slow = seconds(position)
        let high = start.withOffset(CGVector(dx: 10, dy: -170))
        start.press(forDuration: 0.05, thenDragTo: high, withVelocity: .slow, thenHoldForDuration: 0.3)
        XCTAssertLessThan(abs(seconds(position) - slow), 120)
        XCTAssertTrue(app.buttons["audio"].exists, "a drag up does not close the controls")

        // A drag down still closes the sheet.
        start.press(forDuration: 0.05, thenDragTo: start.withOffset(CGVector(dx: 0, dy: 400)), withVelocity: .fast, thenHoldForDuration: 0)
        XCTAssertTrue(app.buttons["mini-bar"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.buttons["audio"].exists)
    }

    func testBothListsShowAndChangeWhatTheTVHasOn() throws {
        try openFilm()
        let audio = app.buttons["audio"], subtitles = app.buttons["subtitles"]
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
