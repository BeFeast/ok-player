import XCTest

/// Where the focus is after a page has loaded (#1666), with the Siri Remote's buttons.
/// UITests/verify-focus.py starts the server and runs these; without it they are skipped.
final class ReturnFocusTests: XCTestCase {
    private let app = XCUIApplication()
    private let longList = ProcessInfo.processInfo.environment["OKP_FOCUS_LONG"] == "1"

    private var focused: String {
        let button = app.buttons.matching(NSPredicate(format: "hasFocus == true")).firstMatch
        return (try? button.snapshot())?.label ?? "nothing"
    }

    private func button(_ start: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", start)).firstMatch
    }

    private func press(_ button: XCUIRemote.Button, _ times: Int = 1) {
        for _ in 0..<times {
            XCUIRemote.shared.press(button)
            usleep(120_000)
        }
    }

    /// The focus settles there, and stays.
    private func assertFocus(_ start: String, _ why: String, line: UInt = #line) {
        let end = Date().addingTimeInterval(6)
        while Date() < end, !focused.hasPrefix(start) { usleep(200_000) }
        usleep(700_000)
        if !focused.hasPrefix(start) {
            let shot = XCTAttachment(screenshot: app.screenshot())
            shot.name = "not-on-\(start)"
            shot.lifetime = .keepAlways
            add(shot)
        }
        XCTAssertTrue(focused.hasPrefix(start), "\(why): the focus is on \(focused), not on \(start)", line: line)
    }

    /// Down the list, by the numbers in its names.
    private func walk(to name: String, line: UInt = #line) {
        let number = { (label: String) in Int(label.split(separator: " ").dropFirst().first?.prefix(3) ?? "") }
        for _ in 0..<70 {
            let now = focused
            if now.hasPrefix(name) { return }
            guard let from = number(now), let to = number(name) else { break }
            let rows = (to - 1) / 4 - (from - 1) / 4
            if rows != 0 {
                press(rows > 0 ? .down : .up, min(4, abs(rows)))
            } else {
                press(from < to ? .right : .left)
            }
            usleep(300_000)
        }
        XCTFail("no way to \(name), the focus is on \(focused)", line: line)
    }

    private func loadMore(after last: String, line: UInt = #line) {
        walk(to: last, line: line)
        press(.down)
        assertFocus("Load More", "below the last row", line: line)
        press(.select)
    }

    private func open(_ show: String, line: UInt = #line) {
        walk(to: show, line: line)
        press(.select)
    }

    override func setUpWithError() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_FOCUS_PORT"] else {
            throw XCTSkip("Run UITests/verify-focus.py")
        }
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        XCTAssertTrue(button("Last Local").waitForExistence(timeout: 30))
        assertFocus("Last Local", "the first Home card")
        XCTAssertFalse(button("Hidden child").exists)
        press(.select)
        assertFocus("Play", "the action on the film page")
        press(.menu)
        assertFocus("Last Local", "Back from the movie")
        press(.up)
        if focused.hasPrefix("Play") { press(.up) }
        for _ in 0..<3 where !focused.hasPrefix("Libraries") { press(.left) }
        assertFocus("Libraries", "open the library picker")
        press(.select)
        XCTAssertTrue(button("Movies").waitForExistence(timeout: 10))
        XCTAssertFalse(button("Hidden child").exists)
        let moves: [XCUIRemote.Button] = longList ? Array(repeating: .down, count: 26)
            : [.down, .left, .left, .down, .down]
        for way in moves where !focused.hasPrefix("Shows") {
            press(way)
            usleep(400_000)
        }
        assertFocus("Shows", "the library column")
    }

    private func enterShows() {
        press(.select)
        XCTAssertTrue(button("Show 001").waitForExistence(timeout: 10))
        assertFocus("Shows", "a library is chosen beside its list")
        press(.right)
        assertFocus("Show 0", "in the list")
    }

    func testLoadMoreGoesOnAtTheNewRowsAndBackReturnsToTheFolder() {
        enterShows()
        for name in ["Show 033", "Show 034", "Show 035", "Show 036"] {
            walk(to: name)
            press(.down)
            assertFocus("Load More", "reachable from \(name)")
            press(.up)
            assertFocus(name, "return to the same column")
        }
        loadMore(after: "Show 036")
        assertFocus("Show 037", "the first new row")
        loadMore(after: "Show 072")
        assertFocus("Show 073", "the first new row")
        open("Show 090")
        assertFocus("Season 001", "the first row of the folder")
        press(.menu)
        assertFocus("Show 090", "Menu returns")
        open("Show 091")
        assertFocus("Season 001", "the first row of the folder")
        press(.up)
        assertFocus("Back", "above the list")
        press(.select)
        assertFocus("Show 091", "Back returns")
    }

    func testAnEmptyFolderHasTheFocusOnBack() {
        enterShows()
        open("Show 002")
        XCTAssertTrue(app.staticTexts["No visible items here."].waitForExistence(timeout: 10))
        assertFocus("Back", "nothing to choose")
        press(.select)
        assertFocus("Show 002", "Back returns")
    }

    func testRightKeepsTheLoadingPageAndUpReachesBack() {
        enterShows()
        open("Show 003")
        XCTAssertTrue(button("Back").waitForExistence(timeout: 2))
        press(.right)
        press(.up)
        assertFocus("Back", "Right stays in the empty grid and Up reaches Back")
        XCTAssertFalse(button("Season 001").exists)
        XCTAssertTrue(button("Season 001").waitForExistence(timeout: 10))
        assertFocus("Back", "the page respects the viewer's move")
    }

    func testAViewerWhoGoesElsewhereWhileAPageLoadsKeepsTheFocus() {
        enterShows()
        if longList {
            walk(to: "Show 003")
            // Left goes to the library at the same height, not to the one that is open.
            for _ in 0..<4 where focused.hasPrefix("Show ") { press(.left) }
            for _ in 0..<20 where !focused.hasPrefix("Shows") { press(.down) }
            assertFocus("Shows", "the active library is last")
            press(.up, 14)
            XCTAssertTrue(focused.hasPrefix("Extra"))
            for _ in 0..<2 where !focused.hasPrefix("Show ") { press(.right) }
            walk(to: "Show 003")
            XCTAssertFalse(button("Shows").isHittable, "the active library must start off screen")
        }
        open("Show 003")
        XCTAssertTrue(button("Back").waitForExistence(timeout: 2))
        press(.left)
        // A focus transition can briefly leave no button selected. Wait only
        // for that gap, while the server still holds the first season page.
        let deadline = Date().addingTimeInterval(1)
        var chosen = focused
        while chosen == "nothing", Date() < deadline {
            usleep(50_000)
            chosen = focused
        }
        XCTAssertTrue(chosen.hasPrefix("Shows"), "on \(chosen)")
        XCTAssertFalse(button("Season 001").exists, "the page still loads")
        XCTAssertTrue(button("Season 001").waitForExistence(timeout: 10))
        assertFocus(chosen, "it opened after the viewer had left")

        press(.menu)
        assertFocus("Show 003", "Menu returns")
        open("Show 004")
        loadMore(after: "Season 036")
        press(.up, 2)
        let row = focused
        XCTAssertTrue(row.hasPrefix("Season 03"), "on \(row)")
        XCTAssertFalse(button("Season 037").exists, "the page still loads")
        sleep(4)
        assertFocus(row, "it came after the viewer had left")
        walk(to: "Season 040")
    }

    func testLoadMoreThatFailsKeepsTheFocusAndCanBePressedAgain() {
        enterShows()
        open("Show 005")
        loadMore(after: "Season 036")
        let message = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Could not reach Jellyfin'")).firstMatch
        XCTAssertTrue(message.waitForExistence(timeout: 20))
        assertFocus("Load More", "it failed")
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = "load-more-failed"
        shot.lifetime = .keepAlways
        add(shot)
        press(.select)
        assertFocus("Season 037", "the first new row")
        XCTAssertFalse(message.exists)
    }

    func testAClosedVideoReturnsToItsRow() {
        press(.up)
        assertFocus("Movies", "the library column")
        press(.select)
        XCTAssertTrue(button("Last Local").waitForExistence(timeout: 10))
        press(.right)
        assertFocus("Last Local", "in the list")
        press(.playPause)
        // The server has no film to send. Only the way back counts here.
        XCTAssertTrue(button("Back to Library").waitForExistence(timeout: 20), "the player covers the library")
        press(.menu)
        assertFocus("Last Local", "the video has closed")
    }
}

extension ReturnFocusTests {
    private func fixture(_ path: String, expectedEpisode: Int? = nil) throws {
        let port = try XCTUnwrap(ProcessInfo.processInfo.environment["OKP_FOCUS_PORT"])
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/\(path)"))
        let ready = expectation(description: path)
        URLSession.shared.dataTask(with: url) { data, response, _ in
            defer { ready.fulfill() }
            XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
            if let expectedEpisode {
                let result = try? JSONDecoder().decode([String: Int].self, from: data ?? Data())
                XCTAssertEqual(result?["episode"], expectedEpisode, "no video segment for the selected episode")
            }
        }.resume()
        wait(for: [ready], timeout: 5)
    }

    private func season(_ count: Int) throws {
        try fixture("__size/\(count)")
        enterShows()
        open("Show 001")
        assertFocus("Season 001", "in the show")
        let start = ProcessInfo.processInfo.systemUptime
        XCUIRemote.shared.press(.select)
        XCTAssertTrue(button("Episode 001").waitForExistence(timeout: 10))
        print("Season \(count) first card in \(ProcessInfo.processInfo.systemUptime - start) seconds")
        assertFocus("Episode 001", "in the season")
    }

    private func episode(_ n: Int) -> String { String(format: "Episode %03d", n) }

    private func details(_ n: Int) {
        press(.select)
        assertFocus("Play", "the episode details")
        press(.menu)
        assertFocus(episode(n), "return from episode details")
        XCTAssertTrue(button(episode(n)).isHittable)
    }

    private func playback(_ n: Int) throws {
        press(.playPause)
        let until = Date().addingTimeInterval(10)
        while Date() < until && focused.hasPrefix(episode(n)) { usleep(150_000) }
        XCTAssertFalse(focused.hasPrefix(episode(n)))
        sleep(5)
        try fixture("__streamed/", expectedEpisode: n)
        XCTAssertFalse(button("Back to Library").exists, "playback failed")
        press(.menu)
        assertFocus(episode(n), "return to the playing episode")
        XCTAssertTrue(button(episode(n)).isHittable)
    }

    // Only episode stills use bright green on the test server. Check the screen
    // rather than the presence of a button, which also exists without its image.
    private func assertArtwork(_ name: String) throws {
        let shot = app.screenshot()
        let attachment = XCTAttachment(screenshot: shot)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        let image = try XCTUnwrap(shot.image.cgImage)
        let context = try XCTUnwrap(CGContext(data: nil, width: 160, height: 90, bitsPerComponent: 8,
                                              bytesPerRow: 640, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        context.draw(image, in: CGRect(x: 0, y: 0, width: 160, height: 90))
        let bytes = try XCTUnwrap(context.data).assumingMemoryBound(to: UInt8.self)
        let green = stride(from: 0, to: 160 * 90 * 4, by: 4).filter {
            bytes[$0] < 80 && bytes[$0 + 1] > 160 && bytes[$0 + 2] < 80
        }
        XCTAssertGreaterThan(green.count, 200, name)
    }

    private func reach(_ count: Int) throws {
        try season(count)
        for n in stride(from: 4, through: count, by: 3) {
            if n == 37 {
                press(.right, 2)
                assertFocus(episode(36), "last card before Load More")
                try assertArtwork("before-load-more")
            }
            press(.down)
            if (n - 1).isMultiple(of: 36) {
                assertFocus("Load More", "next page of episodes")
                try assertArtwork("on-load-more-\(n - 1)")
                press(.select)
            }
            assertFocus(episode(n), "first column of row \(n / 3 + 1)")
        }
        let column = (count - 1) % 3
        for _ in 0..<column { press(.right) }
        assertFocus(episode(count), "last episode of \(count)")
        XCTAssertTrue(button(episode(count)).isHittable)
        try playback(count)
        details(count)
        for _ in 0..<column { press(.left) }
        for n in stride(from: count - column - 3, through: 1, by: -3) {
            press(.up)
            assertFocus(episode(n), "back up the season")
        }
        if count == 25 {
            press(.up)
            assertFocus("Back", "above the season")
            try assertArtwork("on-back")
        }
    }

    func testGridOne() throws { try reach(1) }
    func testGridNine() throws { try reach(9) }
    func testGridTen() throws { try reach(10) }
    func testGridEleven() throws { try reach(11) }
    func testGridTwelve() throws { try reach(12) }
    func testGridTwentyFive() throws { try reach(25) }
    func testGridHundred() throws { try reach(100) }

    private func movies(_ count: Int) throws {
        try fixture("__movies/\(count)")
        press(.up)
        assertFocus("Movies", "movie library")
        press(.select)
        XCTAssertTrue(button("Film 001").waitForExistence(timeout: 10))
        press(.right)
        assertFocus("Film 001", "first movie")
    }

    func testGridMovies() throws {
        try movies(9)
        press(.down)
        assertFocus("Film 005", "second row")
        press(.down)
        assertFocus("Film 009", "single movie in last row")
    }

    private func holdDownToLastMovie(_ count: Int) throws {
        try movies(count)
        for start in stride(from: 1, through: count, by: 36) {
            let end = min(start + 35, count)
            let lastRow = String(format: "Film %03d", end - 3)
            let goal = end == count ? lastRow : "Load More"
            for _ in 0..<12 {
                XCUIRemote.shared.press(.down, forDuration: 1.2)
                usleep(350_000)
                if focused.hasPrefix(goal) { break }
            }
            assertFocus(goal, "holding Down through movie \(end)")
            if end < count {
                press(.select)
                assertFocus(String(format: "Film %03d", end + 1), "next page")
            }
        }
        press(.right, 3)
        let last = String(format: "Film %03d", count)
        assertFocus(last, "last movie")
        XCTAssertTrue(button(last).isHittable)
    }

    func testGridMoviesSixty() throws { try holdDownToLastMovie(60) }
    func testGridMoviesTwoHundred() throws { try holdDownToLastMovie(200) }

    private func reachSeven() throws {
        try season(10)
        press(.down)
        assertFocus("Episode 004", "second row")
        press(.down)
        assertFocus("Episode 007", "third row")
    }

    func testGridDetails() throws {
        try reachSeven()
        details(7)
    }

    func testGridReturn() throws {
        try reachSeven()
        try playback(7)
    }
}
