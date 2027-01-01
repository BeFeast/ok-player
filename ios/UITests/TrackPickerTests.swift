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

    /// Scrolls a list to its end. Its last row has to be above the panel with what plays, where a finger gets it.
    private func reachEnd(_ name: String, _ list: String, line: UInt = #line) {
        let last = row(name), panel = app.buttons["mini-bar"]
        func isClear() -> Bool { last.exists && last.isHittable && last.frame.maxY <= panel.frame.minY }
        for _ in 1...15 where !isClear() { app.swipeUp() }
        keep("the end of \(list)")
        XCTAssertTrue(panel.exists, "something plays", line: line)
        XCTAssertTrue(last.exists, "the last row of \(list)", line: line)
        XCTAssertLessThanOrEqual(last.frame.maxY, panel.frame.minY, "the last row of \(list) is under the panel", line: line)
        XCTAssertTrue(last.isHittable, "the last row of \(list)", line: line)
    }

    /// A row that is half under the title can be "hit" already, and the tap goes to the title.
    private func scrollBack(to row: XCUIElement, below title: XCUIElement) {
        for _ in 1...20 where !(row.exists && row.isHittable && row.frame.minY >= title.frame.maxY) { app.swipeDown() }
    }

    private func checkTheEndsOfAllLists() throws {
        try openFilm()
        if app.buttons["Close"].exists { app.buttons["Close"].tap() }
        see(app.buttons["mini-bar"], "the panel with what plays")
        reachEnd("The Orchard Keeper", "the films")

        app.tabBars.buttons["TV Shows"].tap()
        see(row("Harbour Lights"), "the shows")
        reachEnd("Room for Two", "the shows")
        scrollBack(to: row("Harbour Lights"), below: app.navigationBars.firstMatch)
        row("Harbour Lights").tap()
        see(row("Season 1"), "the seasons")
        row("Season 1").tap()
        see(row("1. Arrivals"), "the episodes")
        reachEnd("7. Homecoming", "the episodes")
        row("7. Homecoming").tap()
        see(app.buttons["page-play"], "the last episode opens")
        XCTAssertEqual(app.staticTexts["page-title"].label, "7. Homecoming")
        app.buttons["page-close"].tap()

        app.tabBars.buttons["Search"].tap()
        let field = app.searchFields.firstMatch
        see(field, "the search")
        field.tap()
        field.typeText("the")
        see(row("The Night Desk"), "what was found")
        let keyboard = app.keyboards.firstMatch
        see(keyboard, "the keyboard; turn the hardware keyboard of the Simulator off")
        XCTAssertFalse(app.buttons["mini-bar"].exists, "the panel takes no room from what was found")
        XCTAssertTrue(row("The Night Desk").isHittable)
        XCTAssertLessThan(row("The Night Desk").frame.minY + 80, keyboard.frame.minY, "a row can be read over the keyboard")
        keep("search with the keyboard")
        field.typeText("\n")
        see(app.buttons["mini-bar"], "the panel is back")
        reachEnd("The Orchard Keeper", "what was found")

        app.tabBars.buttons["Home"].tap()
        reachEnd("Family Tapes", "Home")
        row("Family Tapes").tap()
        see(row("The quietest train"), "a library without a tab")
        reachEnd("How a lighthouse lens works", "a library without a tab")
    }

    func testTheLastRowOfEveryListIsAboveThePanel() throws {
        try checkTheEndsOfAllLists()
    }

    func testTheLastRowOfEveryListIsAboveThePanelWithLargeText() throws {
        app.launchArguments += ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityL"]
        try checkTheEndsOfAllLists()
    }

    /// Home begins an episode without ever having opened its show.
    func testEveryEpisodeIsWithinReachAlsoFromHome() throws {
        try openFilm()
        XCTAssertFalse(app.buttons["episodes"].exists, "a film has none")
        XCTAssertFalse(app.buttons["Next"].isEnabled)
        app.buttons["Close"].tap()
        app.tabBars.buttons["Home"].tap()
        see(app.buttons["home-play"], "the episode that was begun")
        app.buttons["home-play"].tap()
        let title = app.staticTexts["title"], next = app.buttons["Next"], previous = app.buttons["Previous"]
        func plays(_ name: String, line: UInt = #line) {
            let there = expectation(for: NSPredicate(format: "label == %@", name), evaluatedWith: title)
            let result = XCTWaiter.wait(for: [there], timeout: 15)
            if result != .completed { keep("not \(name)") }
            XCTAssertEqual(result, .completed, "\(title.exists ? title.label : "nothing") plays and not \(name)", line: line)
        }
        /// The buttons wait until the episode is open.
        func step(_ button: XCUIElement, line: UInt = #line) {
            let ready = expectation(for: NSPredicate(format: "isEnabled == true"), evaluatedWith: button)
            XCTAssertEqual(XCTWaiter.wait(for: [ready], timeout: 15), .completed, "the episode is open", line: line)
            button.tap()
        }
        func opened(_ other: XCUIElement) { XCTAssertEqual(XCTWaiter.wait(for: [expectation(for: NSPredicate(format: "isEnabled == true"), evaluatedWith: other)], timeout: 15), .completed) }
        plays("3. What the Tide Left")
        see(app.buttons["episodes"], "the way to the other episodes")
        step(next)
        plays("4. Old Friends")
        step(previous)
        plays("3. What the Tide Left")

        app.buttons["episodes"].tap()
        let on = app.buttons["episode-on"]
        see(on, "the one that plays is marked")
        XCTAssertTrue(on.label.hasPrefix("3. What the Tide Left") && on.isHittable, "and in sight")
        keep("the episodes")
        func find(_ place: Int, _ name: String) -> XCUIElement {
            app.buttons.matching(NSPredicate(format: "identifier == 'episode' AND label BEGINSWITH %@ AND label CONTAINS %@", name, "season \(place)")).firstMatch
        }
        for _ in 1...10 where !find(1, "7. Homecoming").isHittable { app.swipeUp() }
        find(1, "7. Homecoming").tap()
        plays("7. Homecoming")
        // Over the end of the season.
        step(next)
        plays("1. Arrivals")
        step(previous)
        plays("7. Homecoming")

        app.buttons["episodes"].tap()
        see(on, "the list follows")
        for _ in 1...15 where !find(3, "7. Homecoming").isHittable { app.swipeUp() }
        find(3, "7. Homecoming").tap()
        sleep(2)
        plays("7. Homecoming")
        opened(previous)
        XCTAssertFalse(next.isEnabled, "the last one of the show")
        keep("the last episode")
        app.buttons["episodes"].tap()
        see(on, "the list")
        scrollBack(to: find(1, "1. Arrivals"), below: app.buttons["episodes-done"])
        find(1, "1. Arrivals").tap()
        plays("1. Arrivals")
        opened(next)
        XCTAssertFalse(previous.isEnabled, "the first one of the show")
    }

    func testSkipIntroComesAndGoesWithTheButtonOfTheTV() throws {
        try openFilm()
        app.buttons["Close"].tap()
        app.tabBars.buttons["TV Shows"].tap()
        see(row("Harbour Lights"), "the shows")
        row("Harbour Lights").tap()
        see(row("Season 2"), "the seasons")
        row("Season 2").tap()
        see(row("1. Arrivals"), "the episodes")
        row("1. Arrivals").tap()
        see(app.buttons["page-play"], "the page of the episode")
        app.buttons["page-play"].tap()
        let skip = app.buttons["skip-intro"], position = app.descendants(matching: .any)["position"].firstMatch
        see(position, "the controls")
        XCTAssertFalse(skip.exists, "the titles have not begun")
        see(skip, "the TV shows its button")
        keep("skip intro")
        skip.tap()
        let gone = expectation(for: NSPredicate(format: "exists == false"), evaluatedWith: skip)
        XCTAssertEqual(XCTWaiter.wait(for: [gone], timeout: 5), .completed)
        sleep(1)
        XCTAssertGreaterThanOrEqual(seconds(position), 45, "at the end of the titles")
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
