import XCTest

/// Both lists of the player with the buttons of the Siri Remote.
/// UITests/verify-tracks.py starts the server and runs this; without it, it is skipped. It also judges which sound
/// was asked for and from which second it plays.
final class TrackMenuTests: XCTestCase {
    private let app = XCUIApplication()
    private var port = ""

    /// How often the player has said that it plays.
    private func looks() throws -> Int {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/__looks"))
        return try JSONDecoder().decode([Int].self, from: Data(contentsOf: url))[0]
    }

    private func plays() throws -> Bool {
        let before = try looks()
        usleep(1_500_000)
        return try looks() > before
    }

    func testASoundAndSubtitlesAreChosenWithTheRemote() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        XCTAssertTrue(film.hasFocus)
        pressRemote(.playPause)
        sleep(8)

        openList("Subtitles", with: "Off", in: app)
        keepPicture("the subtitles")
        chooseRow("English · SDH", of: ["Off", "English", "English · SDH"], in: app)
        if try !plays() { pressRemote(.playPause) }
        // The bar leaves the screen only while the film plays.
        sleep(8)
        XCTAssertTrue(try plays())

        let sounds = ["English", "Hebrew · Commentary"]
        openList("Audio Language", with: sounds[1], in: app)
        keepPicture("the sounds")
        // Opening the bar can pause the film. Another sound leaves that as it is.
        let played = try plays()
        chooseRow(sounds[1], of: sounds, in: app)
        sleep(12)
        keepPicture("after the choice")
        XCTAssertEqual(try plays(), played, "the film goes on as it was")
        if !played { pressRemote(.playPause) }
        sleep(8)
        XCTAssertTrue(try plays())

        openList("Audio Language", with: sounds[1], in: app)
        keepPicture("the other sound is marked")
    }
}
