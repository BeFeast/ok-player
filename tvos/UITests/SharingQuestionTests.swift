import XCTest

/// The question before anything of a viewer goes to the server (#2046). UITests/verify-focus.py starts the
/// server and runs this.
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

    /// The button of a menu and its rows have the focus without a name: what is written inside the frame.
    private var written: String {
        let all = app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).allElementsBoundByIndex
        if let named = all.first(where: { !$0.label.isEmpty }) { return named.label }
        guard let f = all.first?.frame else { return "" }
        return (app.staticTexts.allElementsBoundByIndex + app.buttons.allElementsBoundByIndex).first { !$0.label.isEmpty && f.insetBy(dx: -2, dy: -2).contains(CGPoint(x: $0.frame.midX, y: $0.frame.midY)) }?.label ?? ""
    }

    private func move(_ way: XCUIRemote.Button, to name: String, line: UInt = #line) {
        for _ in 0..<12 where !written.hasPrefix(name) { press(way) }
        XCTAssertTrue(written.hasPrefix(name), "no way to \(name), the focus is on \(written)", line: line)
    }

    private func openMenuAtTheItem(line: UInt = #line) {
        for _ in 0..<8 where !["Viewer", "Phone Remote", "Libraries"].contains(where: written.hasPrefix) { press(.up) }
        move(.right, to: "Viewer", line: line)
        press(.select)
        // An open menu begins on its first row and tells nobody where the focus is, so the rows above are counted.
        XCTAssertTrue(row.waitForExistence(timeout: 5), "the menu", line: line)
        let top = row.frame.minY
        let above = app.descendants(matching: .any).matching(NSPredicate(format: "label == 'Add User' OR label BEGINSWITH 'Always Start with'"))
            .allElementsBoundByIndex.map(\.frame.minY).filter { $0 < top }
        for _ in Set(above) { press(.down) }
        keep("the row")
    }

    private var row: XCUIElement { app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", item)).firstMatch }

    private func isOn() -> Bool { row.isSelected || row.value as? String == "1" }

    private func has(_ name: String) -> Bool { app.buttons.matching(NSPredicate(format: "label == %@ AND hasFocus == true", name)).count > 0 }

    private func keep(_ name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    func testOnlyAllowSharesAnything() throws {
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
        XCTAssertTrue(app.buttons["Allow"].firstMatch.waitForExistence(timeout: 5), "the question")
        keep("the question")
        let names = Set(app.alerts.firstMatch.buttons.allElementsBoundByIndex.map(\.label))
        XCTAssertEqual(names, ["Cancel", "Allow"])
        for way in [XCUIRemote.Button.up, .left, .down, .right] where !has("Cancel") { press(way) }
        XCTAssertTrue(has("Cancel"))
        press(.select)
        XCTAssertFalse(app.buttons["Allow"].firstMatch.exists)
        openMenuAtTheItem()
        XCTAssertFalse(isOn(), "Cancel is a no")

        press(.select)
        XCTAssertTrue(app.buttons["Allow"].firstMatch.waitForExistence(timeout: 5))
        press(.menu)
        sleep(1)
        XCTAssertFalse(app.buttons["Allow"].firstMatch.exists, "Menu closes the question")
        XCTAssertEqual(app.state, .runningForeground)
        openMenuAtTheItem()
        XCTAssertFalse(isOn(), "and is a no as well")

        // Whoever wants it gets it.
        press(.select)
        XCTAssertTrue(app.buttons["Allow"].firstMatch.waitForExistence(timeout: 5))
        for way in [XCUIRemote.Button.down, .right, .up, .left] where !has("Allow") { press(way) }
        XCTAssertTrue(has("Allow"))
        press(.select)
        openMenuAtTheItem()
        keep("allowed")
        XCTAssertTrue(isOn())
    }
}
