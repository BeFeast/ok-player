import XCTest

/// Where the focus is after a film has played to its end (#1983). No arrow is pressed before that is looked at.
/// UITests/verify-end.py starts the server and runs these; without it they are skipped.
final class EndFocusTests: XCTestCase {
    private let app = XCUIApplication()
    private var port = ""

    override func setUpWithError() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_END_PORT"] else {
            throw XCTSkip("Run UITests/verify-end.py")
        }
        self.port = port
        continueAfterFailure = false
    }

    private var focused: String {
        // One snapshot: between two questions the focus can have moved on.
        func find(_ here: XCUIElementSnapshot) -> String? {
            if here.hasFocus, here.elementType == .button { return here.label }
            for child in here.children { if let found = find(child) { return found } }
            return nil
        }
        return (try? app.snapshot()).flatMap(find) ?? "nothing"
    }

    private func button(_ start: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", start)).firstMatch
    }

    private func press(_ button: XCUIRemote.Button) {
        XCUIRemote.shared.press(button)
        usleep(150_000)
    }

    private func assertFocus(_ start: String, _ why: String, within seconds: Double = 8, line: UInt = #line) {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end, !focused.hasPrefix(start) { usleep(200_000) }
        usleep(700_000)
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = why
        shot.lifetime = .keepAlways
        add(shot)
        XCTAssertTrue(focused.hasPrefix(start), "\(why): the focus is on \(focused), not on \(start)", line: line)
    }

    /// Home with "Last Local" first and ten seconds of it left.
    private func open(_ name: String) throws {
        let asked = expectation(description: "the server knows the case")
        URLSession.shared.dataTask(with: try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/__case/\(name)"))) { _, _, error in
            XCTAssertNil(error)
            asked.fulfill()
        }.resume()
        wait(for: [asked], timeout: 10)
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        XCTAssertTrue(button("Last Local").waitForExistence(timeout: 30))
        assertFocus("Last Local", "the first card of Home")
    }

    private func playToTheEnd(_ name: String) throws {
        try open(name)
        press(.playPause)
        // While the player covers Home, none of its cards has the focus.
        let covered = Date().addingTimeInterval(10)
        while Date() < covered, focused.hasPrefix("Last Local") { usleep(100_000) }
        XCTAssertFalse(focused.hasPrefix("Last Local"), "the film did not open")
    }

    /// The heading of Home names the card that has the focus, and the button opens it.
    private func check(_ name: String, _ title: String, _ key: XCUIRemote.Button, line: UInt = #line) throws {
        try playToTheEnd(name)
        assertFocus(title, "\(name), after the end", within: 30, line: line)
        XCTAssertTrue(app.staticTexts[title].exists, "the heading is not \(title)", line: line)
        press(key)
        if key == .select {
            let end = Date().addingTimeInterval(8)
            while Date() < end, !["Play", "Resume"].contains(focused) { usleep(200_000) }
            XCTAssertTrue(["Play", "Resume"].contains(focused), "\(name), the page of the film: the focus is on \(focused)", line: line)
            XCTAssertTrue(app.staticTexts[title].exists, "another page than that of \(title)", line: line)
        } else {
            let end = Date().addingTimeInterval(20)
            while Date() < end, focused.hasPrefix(title) { usleep(200_000) }
            XCTAssertFalse(focused.hasPrefix(title), "Play did nothing", line: line)
        }
    }

    // The server still lists the film, but the app knows that it is over and takes it out of the row.
    func testTheServerStillListsItSelect() throws { try check("stays", "Next Film", .select) }
    func testTheServerStillListsItPlay() throws { try check("stays", "Next Film", .playPause) }
    func testTheCardLeavesSelect() throws { try check("leaves", "Next Film", .select) }
    func testTheCardLeavesPlay() throws { try check("leaves", "Next Film", .playPause) }
    func testTheRowEmptiesSelect() throws { try check("empties", "Third Film", .select) }
    func testTheRowEmptiesPlay() throws { try check("empties", "Third Film", .playPause) }

    func testAViewerWhoMovesOnWhileHomeLoadsIsNotPulledBack() throws {
        try playToTheEnd("leavesslow")
        // Home is back with its old rows, and the server takes four seconds for the new ones.
        sleep(1)
        let end = Date().addingTimeInterval(25)
        while Date() < end, !focused.hasPrefix("Last Local") { usleep(100_000) }
        XCTAssertTrue(focused.hasPrefix("Last Local"), "Home did not return to the original card")
        press(.down)
        let moved = Date().addingTimeInterval(1)
        while Date() < moved, !focused.hasPrefix("Fourth Film") { usleep(50_000) }
        let chosen = focused
        guard chosen.hasPrefix("Fourth Film") else {
            XCTFail("Down did not move to Fourth Film in Recently Added. Focus is on \(chosen)")
            return
        }
        let place = app.buttons.matching(NSPredicate(format: "hasFocus == true")).firstMatch.frame
        sleep(7)
        XCTAssertEqual(focused, chosen, "pulled back while Home loaded")
        XCTAssertEqual(app.buttons.matching(NSPredicate(format: "hasFocus == true")).firstMatch.frame.minX, place.minX, accuracy: 60)
    }

    func testTheHomeButtonDuringTheFilmAndBack() throws {
        try playToTheEnd("leaves")
        sleep(3)
        press(.home)
        sleep(2)
        app.activate()
        sleep(2)
        XCTAssertFalse(focused.hasPrefix("Last Local"), "the film is no longer there")
        press(.menu)
        if !focused.hasPrefix("Next Film"), !focused.hasPrefix("Last Local") { usleep(800_000) }
        let end = Date().addingTimeInterval(8)
        while Date() < end, focused == "nothing" { usleep(200_000) }
        XCTAssertNotEqual(focused, "nothing", "no focus after the film was left with Menu")
    }

    /// Without an arrow the focus is there, and Select does something.
    private func assertAlive(_ start: String, _ why: String, line: UInt = #line) {
        assertFocus(start, why, within: 30, line: line)
        let now = focused
        press(.select)
        let change = Date().addingTimeInterval(12)
        // A card opens its page, and the button of the heading opens the player.
        while Date() < change, focused == now { usleep(200_000) }
        XCTAssertNotEqual(focused, now, "\(why): Select did nothing", line: line)
    }

    /// Out of the film in the middle of it. With the bar on the screen the first Menu only takes that away,
    /// and one too many would leave the app.
    private func leave() {
        sleep(3)
        for _ in 0..<2 where !button("Next Film").isHittable {
            press(.menu)
            usleep(1_500_000)
        }
    }

    /// The button in the heading, from the first card or from the second.
    private func startFromTheHeading(_ name: String, second: Bool = false, line: UInt = #line) throws {
        try open(name)
        if second {
            press(.right)
            assertFocus("Next Film", "the second card", line: line)
            press(.left)
            assertFocus("Last Local", "back on the first card", line: line)
        }
        press(.up)
        assertFocus("Resume", "the button of the heading", line: line)
        press(.select)
        let covered = Date().addingTimeInterval(10)
        while Date() < covered, focused.hasPrefix("Resume") { usleep(100_000) }
        XCTAssertFalse(focused.hasPrefix("Resume"), "the film did not open", line: line)
    }

    func testFromTheHeadingAtOnceToTheEnd() throws {
        try startFromTheHeading("leaves")
        assertAlive("Resume", "from the heading at once, after the end")
    }

    func testFromTheHeadingAfterACardToTheEnd() throws {
        try startFromTheHeading("leaves", second: true)
        assertAlive("Resume", "from the heading after a card, after the end")
    }

    func testFromTheHeadingLeftWithMenu() throws {
        try startFromTheHeading("stays")
        leave()
        assertAlive("Resume", "from the heading, left with Menu")
    }

    func testFromACardLeftWithMenu() throws {
        try playToTheEnd("stays")
        leave()
        assertAlive("Last Local", "from a card, left with Menu")
    }
}
