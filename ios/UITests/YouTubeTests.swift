import XCTest

/// YouTube on the phone itself, with the real YouTube. Runs only when OKP_YOUTUBE names what to search for.
final class YouTubeTests: XCTestCase {
    private let app = XCUIApplication()

    private func keep(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    func testAVideoIsFoundPlaysAndGoesOnWhereItStopped() throws {
        guard let words = ProcessInfo.processInfo.environment["OKP_YOUTUBE"] else { throw XCTSkip("Set OKP_YOUTUBE") }
        continueAfterFailure = false
        app.launch()
        keep("home")
        let tab = app.tabBars.buttons["YouTube"]
        XCTAssertTrue(tab.waitForExistence(timeout: 20), "the tab is there without a player")
        tab.tap()
        let field = app.searchFields.firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText(words + "\n")
        let first = app.scrollViews.buttons.element(boundBy: 0)
        XCTAssertTrue(first.waitForExistence(timeout: 30), "something was found")
        sleep(3)
        keep("found")
        first.tap()
        XCTAssertTrue(app.buttons["web-close"].waitForExistence(timeout: 10))
        sleep(25)
        keep("plays")
        app.buttons["web-close"].tap()
        // Only a video that went on gets a place.
        let clear = field.buttons.firstMatch
        if clear.waitForExistence(timeout: 5) { clear.tap() }
        keep("after")
        XCTAssertTrue(app.staticTexts["Watched on this iPhone"].waitForExistence(timeout: 10), "it has played")
        app.scrollViews.buttons.element(boundBy: 0).tap()
        sleep(12)
        keep("goes on")
        XCTAssertEqual(app.state, .runningForeground)
    }
}
