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
    }

    private func openSettings(line: UInt = #line) {
        goHome(line: line)
        // A second tap on the tab leaves the page that was open.
        if !app.buttons["settings"].waitForExistence(timeout: 2) { app.tabBars.buttons["Home"].tap() }
        see(app.buttons["settings"], "Home has the way to Settings", line: line)
        app.buttons["settings"].tap()
        see(app.buttons["this-iphone"], "Settings offers this iPhone", line: line)
    }

    private func openMovies() { app.tabBars.buttons["Movies"].tap() }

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
        // Nothing is chosen yet. Both ways are one tap away, and nothing is set up on Home.
        see(app.buttons["start-own"], "Home offers this iPhone")
        XCTAssertFalse(app.buttons["add-by-address"].exists, "that is in Settings")
        app.buttons["start-player"].tap()
        see(app.buttons["this-iphone"], "Settings")
        XCTAssertFalse(app.switches["private-session"].exists, "there is no account yet")
        app.buttons["this-iphone"].tap()
        signIn()

        // Home has what was watched and what follows.
        see(app.staticTexts["Continue watching"], "what stands large")
        see(app.buttons["home-play"], "one tap goes on with a film")
        see(app.buttons["Last Local"], "the film that was begun")
        see(app.staticTexts["Up next"], "the row under it")
        see(item("The Answer"), "the episode after the last one")
        openMovies()
        assertFilms("Last Local", not: "Northbound")

        // A tap on a cover begins nothing. It shows what the film is.
        item("Last Local").tap()
        see(app.buttons["page-play"], "the page of the film")
        XCTAssertEqual(app.staticTexts["page-title"].label, "Last Local")
        see(app.buttons["page-beginning"], "it was begun, so there are two ways")
        app.buttons["page-close"].tap()
        XCTAssertFalse(app.buttons["mini-bar"].exists, "nothing plays")

        // A library without a tab stays on Home.
        goHome()
        for _ in 1...3 where !item("Home Videos").isHittable { app.swipeUp() }
        item("Home Videos").tap()
        see(item("Garden"), "a home video")

        openSettings()
        for name in ["own-libraries", "own-server"] { see(app.buttons[name], "\(name) is in Settings") }
        see(app.switches["private-session"], "so is the Private Session")
        pair()
        // A player from before Home still has Continue Watching.
        see(app.staticTexts["Continue watching"], "what an older player has to go on with")
        XCTAssertFalse(item("The Answer").exists, "it belongs to this iPhone")
        XCTAssertFalse(item("Home Videos").exists, "a library of this iPhone")
        openMovies()
        assertFilms("Northbound", not: "Last Local")

        for _ in 1...2 {
            openSettings()
            app.buttons["this-iphone"].tap()
            openMovies()
            assertFilms("Last Local", not: "Northbound")
            app.buttons["player-button"].tap()
            see(item("Desk Mac"), "the line above the tabs leads to Settings")
            item("Desk Mac").tap()
            openMovies()
            assertFilms("Northbound", not: "Last Local")
        }

        // The next start has Home at once. A sign-in over http is not kept, so this is asked of the player, and last.
        goHome()
        see(app.buttons["home-play"], "Home of the player")
        sleep(2)
        app.terminate()
        app.launch()
        XCTAssertTrue(app.buttons["home-play"].waitForExistence(timeout: 2), "the saved Home")
    }
}
