import XCTest

/// The lists in the transport bar of the player. tvOS opens one as soon as the focus is on its button, and
/// puts the focus on a row, so the name of the button alone does not tell where the focus is.
extension XCTestCase {
    func pressRemote(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(600_000)
    }

    func focus(in app: XCUIApplication) -> String {
        app.descendants(matching: .any).matching(NSPredicate(format: "hasFocus == true")).firstMatch.label
    }

    func shows(_ label: String, in app: XCUIApplication) -> Bool {
        app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", label)).firstMatch.exists
    }

    func keepPicture(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    /// From the picture to the list of exactly this name, open. `row` is in this list and in no other one.
    func openList(_ name: String, with row: String, in app: XCUIApplication, line: UInt = #line) {
        pressRemote(.select)
        pressRemote(.up)
        var seen: [String] = []
        for way in [nil] + Array(repeating: XCUIRemote.Button.left, count: 4) + Array(repeating: .right, count: 6) {
            if let way { pressRemote(way) }
            let at = focus(in: app)
            seen.append(at)
            if at == name, !shows(row, in: app) { pressRemote(.select) }
            if shows(name, in: app), shows(row, in: app) { return }
        }
        keepPicture("no list \(name)")
        XCTFail("no list \(name) with \(row), the focus went over \(seen)", line: line)
    }

    /// `rows` of the open list from the top. A track that loads has more behind its name.
    func chooseRow(_ row: String, of rows: [String], in app: XCUIApplication, line: UInt = #line) {
        for name in rows { XCTAssertTrue(shows(name, in: app), name, line: line) }
        for _ in rows where focus(in: app) != rows[0] { pressRemote(.up) }
        for _ in rows where focus(in: app) != row { pressRemote(.down) }
        XCTAssertEqual(focus(in: app), row, line: line)
        pressRemote(.select)
    }
}
