import Vision
import XCTest

/// Every subtitle track that the player offers is seen in the picture when it is chosen (#1797).
/// UITests/verify-subtitles.py starts a made-up server and runs this; without it the test is skipped.
final class SubtitleTests: XCTestCase {
    private let app = XCUIApplication()
    private var button: XCUIElement { app.buttons["player-subtitles"] }

    private func see(_ element: XCUIElement, _ what: String, line: UInt = #line) {
        XCTAssertTrue(element.waitForExistence(timeout: 20), what, line: line)
    }

    private func turnOn(_ toggle: XCUIElement, line: UInt = #line) {
        see(toggle, "a switch", line: line)
        toggle.switches.firstMatch.exists ? toggle.switches.firstMatch.tap() : toggle.tap()
    }

    /// The words in a picture of the screen, not what the app says about itself.
    private func words() throws -> String {
        let image = try XCTUnwrap(XCUIScreen.main.screenshot().image.cgImage)
        let request = VNRecognizeTextRequest()
        request.recognitionLanguages = ["en-US"]
        request.usesLanguageCorrection = false
        try VNImageRequestHandler(cgImage: image).perform([request])
        return (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }.joined(separator: " ")
    }

    private func choose(_ row: String, line: UInt = #line) {
        for _ in 0..<5 where !(button.exists && button.isHittable) {
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.3)).tap()
            _ = button.waitForExistence(timeout: 1)
        }
        XCTAssertTrue(button.exists && button.isHittable, "a touch brings the button of the subtitles", line: line)
        button.tap()
        let track = app.collectionViews.buttons[row]
        see(track, "\(row) is offered", line: line)
        track.tap()
    }

    /// `word` comes into the picture, and no word of another track is there with it.
    private func assertLine(_ word: String?, line: UInt = #line) throws {
        let all = ["ALPHA", "BRAVO", "CHARLIE"]
        var seen = ""
        for _ in 0..<12 {
            Thread.sleep(forTimeInterval: 1)
            seen = try words()
            if all.filter(seen.contains) == [word].compactMap({ $0 }) { return }
        }
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.lifetime = .keepAlways
        add(shot)
        XCTFail("expected \(word ?? "no line"), the picture says: \(seen)", line: line)
    }

    func testEveryTrackIsInThePicture() throws {
        guard let server = ProcessInfo.processInfo.environment["OKP_SUBTITLE_SERVER"] else {
            throw XCTSkip("Run UITests/verify-subtitles.py")
        }
        continueAfterFailure = false
        app.launch()
        see(app.buttons["start-own"], "the app starts at Home")
        app.buttons["start-own"].tap()
        let address = app.textFields["jellyfin-address"]
        see(address, "the sign-in form")
        address.tap()
        address.typeText(server)
        turnOn(app.switches.firstMatch)
        app.buttons["connect"].tap()
        turnOn(app.switches["Movies"])
        app.buttons["show-libraries"].tap()
        app.tabBars.buttons["Movies"].tap()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        see(film, "the film")
        film.tap()
        see(app.buttons["page-play"], "the page of the film")
        app.buttons["page-play"].tap()

        see(button, "the player offers the subtitles")
        choose("English")
        try assertLine("ALPHA")
        choose("English · Commentary")
        try assertLine("BRAVO")
        choose("Hebrew")
        try assertLine("CHARLIE")
        choose("Off")
        try assertLine(nil)
        choose("English")
        try assertLine("ALPHA")
    }
}
