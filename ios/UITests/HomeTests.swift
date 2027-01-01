import XCTest

/// The way between watching on this iPhone and controlling a player (#1816), with a finger on the screen.
/// UITests/verify-home.py starts a made-up server and a pretend player and runs these; without it they are skipped.
final class HomeTests: XCTestCase {
    private let app = XCUIApplication()
    private var server = ""
    private var player = ""

    override func setUpWithError() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let server = environment["OKP_HOME_SERVER"], let player = environment["OKP_HOME_PLAYER"] else {
            throw XCTSkip("Run UITests/verify-home.py")
        }
        (self.server, self.player) = (server, player)
        continueAfterFailure = false
        app.launch()
    }

    private func item(_ start: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", start)).firstMatch
    }

    private func see(_ element: XCUIElement, _ what: String, line: UInt = #line) {
        let isThere = element.waitForExistence(timeout: 15)
        if !isThere {
            let shot = XCTAttachment(screenshot: app.screenshot())
            shot.name = "missing"
            shot.lifetime = .keepAlways
            add(shot)
        }
        XCTAssertTrue(isThere, what, line: line)
    }

    private func goHome(line: UInt = #line) {
        let home = app.tabBars.buttons["Home"]
        see(home, "Home is in sight", line: line)
        home.tap()
        see(app.buttons["this-iphone"], "Home offers this iPhone", line: line)
    }

    /// The list of the one that is chosen, and nothing of the other.
    private func assertFilms(_ here: String, not there: String, line: UInt = #line) {
        see(item(here), "\(here) is listed", line: line)
        XCTAssertFalse(item(there).exists, "\(there) belongs to the other", line: line)
    }

    private func signIn() {
        let address = app.textFields["jellyfin-address"]
        see(address, "the sign-in form")
        address.tap()
        address.typeText(server)
        let allow = app.switches.firstMatch
        see(allow, "an unencrypted address has to be allowed")
        allow.switches.firstMatch.exists ? allow.switches.firstMatch.tap() : allow.tap()
        app.buttons["connect"].tap()
        for name in ["Movies", "Shows", "Home Videos"] {
            let library = app.switches[name]
            see(library, "\(name) is offered")
            library.switches.firstMatch.exists ? library.switches.firstMatch.tap() : library.tap()
        }
        XCTAssertFalse(app.switches["Songs"].exists, "a phone cannot play music")
        app.buttons["show-libraries"].tap()
    }

    private func pair() {
        // It stands below the players and this iPhone.
        for _ in 1...3 where !app.buttons["add-by-address"].isHittable { app.swipeUp() }
        app.buttons["add-by-address"].tap()
        let address = app.textFields["address"]
        see(address, "a field for the address")
        address.tap()
        address.typeText(player + "\n")
        let code = app.textFields["code"]
        see(code, "a field for the code")
        code.typeText("KTWZBX")
    }

    func testFromTheLibraryToAPlayerAndBack() {
        // The app starts at Home, and the sign-in form does not lock anybody in.
        see(app.buttons["this-iphone"], "the app starts at Home")
        app.buttons["this-iphone"].tap()
        see(app.textFields["jellyfin-address"], "the sign-in form")
        goHome()
        app.buttons["this-iphone"].tap()
        signIn()
        assertFilms("Last Local", not: "Northbound")

        // A library without a tab is two taps away.
        goHome()
        item("Home Videos").tap()
        see(item("Garden"), "a home video")

        goHome()
        app.tabBars.buttons["Home"].tap()
        pair()
        assertFilms("Northbound", not: "Last Local")
        goHome()
        XCTAssertFalse(item("Home Videos").exists, "a library of this iPhone")

        for _ in 1...2 {
            app.buttons["this-iphone"].tap()
            assertFilms("Last Local", not: "Northbound")
            app.buttons["player-button"].tap()
            see(item("Desk Mac"), "the line above the tabs leads to Home")
            item("Desk Mac").tap()
            assertFilms("Northbound", not: "Last Local")
            goHome()
        }
    }
}
