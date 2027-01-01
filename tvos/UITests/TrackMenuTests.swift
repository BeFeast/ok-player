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

    /// What the server hears from now on belongs to this test.
    private func begin(_ name: String) throws {
        _ = try Data(contentsOf: XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/__case/\(name)")))
    }

    private struct State: Decodable {
        /// The parts of the film that were asked for since it was last opened.
        var parts: Int
        /// How often the film began to be heard.
        var heard: Int
        /// Where it stood when it last said that it is paused, since it was last opened.
        var paused: Double?
    }

    private func state() throws -> State {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/__state"))
        return try JSONDecoder().decode(State.self, from: Data(contentsOf: url))
    }

    private func plays() throws -> Bool {
        let before = try looks()
        usleep(1_500_000)
        return try looks() > before
    }

    /// Another sound for a paused film: the same picture with its line, no loading mark, and not a moment of playing.
    func testAnotherSoundWhilePausedLeavesThePictureWithItsLine() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        try begin("paused")
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        pressRemote(.playPause)
        sleep(7)
        openList("Subtitles", with: "Off", in: app)
        chooseRow("English", of: ["Off", "English", "English · SDH"], in: app)
        if try plays() { pressRemote(.playPause) }
        XCTAssertFalse(try plays())
        openList("Audio Language", with: "Hebrew · Commentary", paused: true, in: app)
        XCTAssertFalse(try plays())
        let before = try looks()
        chooseRow("Hebrew · Commentary", of: ["English", "Hebrew · Commentary"], in: app)
        sleep(6)
        XCTAssertGreaterThan(try lineAlone("paused with the other sound"), 0.6)
        XCTAssertEqual(try looks(), before, "it has not played for a moment")
    }

    /// Play right after another sound was chosen, while the picture is still on its way or moves by itself.
    func testPlayWinsWhileAPausedFilmOpensWithAnotherSound() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        try begin("play")
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        pressRemote(.playPause)
        sleep(7)
        let sounds = ["English", "Hebrew · Commentary"]
        for (round, wait) in [UInt32(200_000), 600_000, 1_000_000].enumerated() {
            if try plays() { pressRemote(.playPause) }
            XCTAssertFalse(try plays())
            openList("Audio Language", with: sounds[1], paused: true, in: app)
            chooseRow(sounds[(round + 1) % 2], of: sounds, in: app)
            let heard = try state().heard
            for _ in 0..<100 where try state().parts == 0 { usleep(50_000) }
            XCTAssertGreaterThan(try state().parts, 0)
            usleep(wait)
            pressRemote(.playPause)
            sleep(3)
            keepPicture("played after \(wait / 1000) ms")
            XCTAssertTrue(try plays(), "Play after \(wait / 1000) ms")
            XCTAssertGreaterThan(try state().heard, heard)
        }
    }

    /// Nobody asked for a sound in the room. Another sound opens the film again, paused.
    func testAFilmThatOpensPausedTwentyTimesIsNeverHeard() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        try begin("twenty")
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        pressRemote(.playPause)
        sleep(7)
        if try plays() { pressRemote(.playPause) }
        XCTAssertFalse(try plays())
        let (place, heard) = (try XCTUnwrap(state().paused), try state().heard)
        XCTAssertGreaterThan(heard, 0, "the test hears the film at all")
        let sounds = ["English", "Hebrew · Commentary"]
        for round in 1...20 {
            openList("Audio Language", with: sounds[1], paused: true, in: app)
            chooseRow(sounds[round % 2], of: sounds, in: app)
            for _ in 0..<200 where try state().paused == nil { usleep(50_000) }
            sleep(3)
            let now = try state()
            XCTAssertEqual(now.heard, heard, "round \(round)")
            XCTAssertEqual(try XCTUnwrap(now.paused), place, accuracy: 0.5, "round \(round)")
            XCTAssertFalse(try plays(), "round \(round)")
        }
    }

    /// `--pause-after`, for a check in a room where nobody asked for a film.
    func testTheAppPausesByItselfAfterTheLimit() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        try begin("limit")
        continueAfterFailure = false
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)", "--pause-after=5"]
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        for _ in 0..<20 where !film.hasFocus { usleep(200_000) }
        pressRemote(.playPause)
        sleep(15)
        XCTAssertFalse(try plays(), "it paused by itself")
        // Four looks in a second.
        let first = try looks()
        XCTAssertTrue((4...24).contains(first), "\(first) looks")
        pressRemote(.playPause)
        sleep(10)
        XCTAssertFalse(try plays(), "and again")
        XCTAssertTrue((4...24).contains(try looks() - first))
    }

    func testASoundAndSubtitlesAreChosenWithTheRemote() throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_TRACKS_PORT"] else {
            throw XCTSkip("Run UITests/verify-tracks.py")
        }
        self.port = port
        try begin("remote")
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
        if !played { _ = try lineAlone("paused with the other sound") }
        if !played { pressRemote(.playPause) }
        sleep(8)
        XCTAssertTrue(try plays())

        openList("Audio Language", with: sounds[1], in: app)
        keepPicture("the other sound is marked")
    }
}
