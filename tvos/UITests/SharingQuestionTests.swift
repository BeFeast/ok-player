import XCTest

/// The question before anything of a viewer goes to the server (#2046). Who presses Select twice by habit has
/// not read it, so the focus is on Cancel. UITests/verify-focus.py starts the server and runs this.
final class SharingQuestionTests: XCTestCase {
    private let app = XCUIApplication()
    private let item = "Sync playback progress"

    private var focused: XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).firstMatch
    }

    private func press(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(400_000)
    }

    private func move(_ way: XCUIRemote.Button, to name: String, line: UInt = #line) {
        for _ in 0..<12 where !(focused.exists && focused.label.hasPrefix(name)) { press(way) }
        XCTAssertTrue(focused.exists && focused.label.hasPrefix(name), "no way to \(name)", line: line)
    }

    private func openMenuAtTheItem(line: UInt = #line) {
        press(.up)
        move(.right, to: "Viewer", line: line)
        press(.select)
        move(.down, to: item, line: line)
    }

    private func isOn() -> Bool { focused.isSelected || focused.value as? String == "1" }

    private func keep(_ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    func testTwoPressesInARowShareNothing() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_FOCUS_PORT"] else {
            throw XCTSkip("Run UITests/verify-focus.py")
        }
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        XCTAssertTrue(app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch.waitForExistence(timeout: 30))
        openMenuAtTheItem()
        XCTAssertFalse(isOn(), "off until somebody wants it")
        press(.select)
        XCTAssertTrue(app.buttons["Allow"].waitForExistence(timeout: 5), "the question")
        keep("the question")
        XCTAssertTrue(app.buttons["Cancel"].hasFocus, "the focus begins on Cancel")
        XCTAssertFalse(app.buttons["Allow"].hasFocus)
        press(.select)
        XCTAssertFalse(app.buttons["Allow"].exists)
        openMenuAtTheItem()
        XCTAssertFalse(isOn(), "the second press was no consent")

        // Whoever wants it gets it.
        press(.select)
        XCTAssertTrue(app.buttons["Allow"].waitForExistence(timeout: 5))
        for way in [XCUIRemote.Button.down, .right, .up, .left] where !app.buttons["Allow"].hasFocus { press(way) }
        XCTAssertTrue(app.buttons["Allow"].hasFocus)
        press(.select)
        openMenuAtTheItem()
        keep("allowed")
        XCTAssertTrue(isOn())
    }
}
