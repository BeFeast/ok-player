import XCTest

/// Presses the Siri Remote the way a person on the sofa does. Loopback only.
final class RemoteSwitchTests: XCTestCase {
    private let app = XCUIApplication()

    private func press(_ button: XCUIRemote.Button, until done: () -> Bool, _ what: String) {
        for _ in 0..<8 where !done() {
            XCUIRemote.shared.press(button)
            _ = app.wait(for: .notRunning, timeout: 0.6)
        }
        XCTAssertTrue(done(), what)
    }

    func testTheSwitchIsOffTurnsOnWithTheRemoteAndStaysOnAfterARelaunch() {
        continueAfterFailure = false
        app.launch()
        let open = app.buttons["Phone Remote"]
        XCTAssertTrue(open.waitForExistence(timeout: 20))
        press(.up, until: { open.hasFocus }, "the button is reachable")
        XCUIRemote.shared.press(.select)
        let on = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'On, but' OR label BEGINSWITH 'On while'")).firstMatch
        let off = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Choose films'")).firstMatch
        XCTAssertTrue(off.waitForExistence(timeout: 5), "off by default")
        // One press: the switch has the focus without looking for it.
        XCUIRemote.shared.press(.select)
        XCTAssertTrue(on.waitForExistence(timeout: 5), "the first press turns it on")
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "phone-remote"
        shot.lifetime = .keepAlways
        add(shot)

        XCUIRemote.shared.press(.menu)
        XCTAssertTrue(app.staticTexts["Connect to Jellyfin"].waitForExistence(timeout: 5), "Back returns to the app")
        app.terminate()
        app.launch()
        XCTAssertTrue(open.waitForExistence(timeout: 20))
        press(.up, until: { open.hasFocus }, "the button is reachable")
        XCUIRemote.shared.press(.select)
        XCTAssertTrue(app.buttons["Done"].waitForExistence(timeout: 5))
        XCTAssertTrue(on.waitForExistence(timeout: 5), "still on")
    }
}
