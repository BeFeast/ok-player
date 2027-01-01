import XCTest

@MainActor
final class UpdateTests: XCTestCase {
    private let app = XCUIApplication()
    private var server = ""
    private var suite = ""

    private struct Answer: Decodable {
        var id: String?
        var status: String?
        var playOn: Int?
    }

    private func read(_ path: String) async throws -> Answer {
        let url = try XCTUnwrap(URL(string: server + "/" + path))
        let (data, _) = try await URLSession.shared.data(from: url)
        return try JSONDecoder().decode(Answer.self, from: data)
    }

    private func wait(_ id: String, for status: String) async throws -> Answer {
        for _ in 0..<100 {
            let answer = try await read("__response")
            if answer.id == id && answer.status == status { return answer }
            try await Task.sleep(for: .milliseconds(250))
        }
        throw UpdateError.missingResponse(status)
    }

    private enum UpdateError: Error { case missingResponse(String) }

    private func turnOn(_ toggle: XCUIElement) {
        XCTAssertTrue(toggle.waitForExistence(timeout: 20))
        toggle.switches.firstMatch.exists ? toggle.switches.firstMatch.tap() : toggle.tap()
    }

    private func launch(reconnect: Bool = false) {
        suite = UUID().uuidString
        app.launchEnvironment = ["OKP_UPDATE_SUITE": suite, "OKP_UPDATE_BUILD": "101"]
        app.launchArguments = []
        if reconnect {
            app.launchEnvironment["OKP_TEST_RECONNECT"] = server
            app.launchEnvironment["OKP_TEST_MOVIES"] = ProcessInfo.processInfo.environment["OKP_TEST_MOVIES"]
        }
        app.launch()
    }

    private func landscape() async throws {
        try await Task.sleep(for: .seconds(1))
        XCTAssertGreaterThan(app.frame.width, app.frame.height)
    }

    private func remotePosition() throws -> Int {
        let slider = app.sliders["Position"]
        XCTAssertTrue(slider.waitForExistence(timeout: 8))
        let time = try XCTUnwrap(slider.value as? String)
        let parts = try time.split(separator: ":").map { try XCTUnwrap(Int($0)) }
        XCTAssertGreaterThanOrEqual(parts.count, 2)
        return parts.reduce(0) { $0 * 60 + $1 }
    }

    func testRemotePlaybackSurvivesPhoneReplacement() async throws {
        let environment = ProcessInfo.processInfo.environment
        guard let address = environment["OKP_UPDATE_SERVER"], let player = environment["OKP_UPDATE_PLAYER"] else {
            throw XCTSkip("Run verify-update.py with --phone-helper")
        }
        server = address
        continueAfterFailure = false
        defer { app.terminate() }
        launch()
        let add = app.buttons["add-by-address"]
        XCTAssertTrue(add.waitForExistence(timeout: 15))
        add.tap()
        let field = app.textFields["address"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText(player + "\n")
        let code = app.textFields["code"]
        XCTAssertTrue(code.waitForExistence(timeout: 10))
        code.typeText("KTWZBX")
        let movie = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Northbound'")).firstMatch
        XCTAssertTrue(movie.waitForExistence(timeout: 20))
        movie.tap()
        let before = try remotePosition()
        let request = try await read("__request/" + suite)
        let id = try XCTUnwrap(request.id)
        let answer = try await wait(id, for: "go")
        XCTAssertNil(answer.playOn)
        app.terminate()
        try await Task.sleep(for: .seconds(3))
        app.launchEnvironment["OKP_UPDATE_ID"] = id
        app.launchEnvironment["OKP_UPDATE_BUILD"] = "102"
        app.launch()
        let bar = app.buttons["mini-bar"]
        XCTAssertTrue(bar.waitForExistence(timeout: 20))
        XCTAssertTrue(bar.label.contains("Northbound"))
        bar.tap()
        XCTAssertGreaterThanOrEqual(try remotePosition(), before + 17)
        XCTAssertEqual(app.buttons["play-pause"].label, "Pause")
        app.buttons["Close"].tap()
        XCTAssertTrue(app.buttons["this-iphone"].waitForExistence(timeout: 10))
        app.buttons["this-iphone"].tap()
        app.terminate()
        try await replaceLocalFilm(rememberHost: true)
    }

    func testKeyboardLandscapeCancelAndRestore() async throws {
        guard let address = ProcessInfo.processInfo.environment["OKP_UPDATE_SERVER"] else {
            throw XCTSkip("Run verify-update.py")
        }
        server = address
        continueAfterFailure = false
        defer {
            app.terminate()
            XCUIDevice.shared.orientation = .portrait
        }
        launch()
        let local = app.buttons["this-iphone"]
        XCTAssertTrue(local.waitForExistence(timeout: 20))
        local.tap()
        let field = app.textFields["jellyfin-address"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText(server)
        let cancel = app.buttons["Cancel"].firstMatch
        let keyboard = try await read("__request/" + suite)
        _ = try await wait(XCTUnwrap(keyboard.id), for: "shown")
        XCTAssertTrue(cancel.waitForExistence(timeout: 4))
        XCTAssertTrue(cancel.isHittable)
        cancel.tap()
        _ = try await wait(XCTUnwrap(keyboard.id), for: "cancelled")
        XCTAssertEqual(field.value as? String, server)
        turnOn(app.switches.firstMatch)
        app.buttons["connect"].tap()
        turnOn(app.switches["Movies"])
        app.buttons["show-libraries"].tap()
        let movie = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(movie.waitForExistence(timeout: 20))
        // A separate suite models a new update window without waiting an hour.
        app.terminate()
        launch(reconnect: true)
        XCTAssertTrue(app.tabBars.buttons["Movies"].waitForExistence(timeout: 15))
        app.tabBars.buttons["Movies"].tap()
        XCTAssertTrue(movie.waitForExistence(timeout: 20))
        movie.tap()
        let video = app.buttons["player-subtitles"]
        XCTAssertTrue(video.waitForExistence(timeout: 20))
        XCUIDevice.shared.orientation = .landscapeLeft
        try await landscape()
        let request = try await read("__request/" + suite)
        _ = try await wait(XCTUnwrap(request.id), for: "shown")
        XCTAssertTrue(cancel.waitForExistence(timeout: 4))
        try await landscape()
        XCTAssertTrue(cancel.isHittable)
        XCTAssertEqual(cancel.label, "Cancel")
        cancel.tap()
        _ = try await wait(XCTUnwrap(request.id), for: "cancelled")
        try await landscape()
        app.terminate()
        XCUIDevice.shared.orientation = .portrait
        try await replaceLocalFilm(rememberHost: false)
    }

    private func replaceLocalFilm(rememberHost: Bool) async throws {
        let movie = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        let video = app.buttons["player-subtitles"]
        launch(reconnect: true)
        XCTAssertTrue(app.tabBars.buttons["Movies"].waitForExistence(timeout: 15))
        app.tabBars.buttons["Movies"].tap()
        XCTAssertTrue(movie.waitForExistence(timeout: 20))
        movie.tap()
        XCTAssertTrue(video.waitForExistence(timeout: 20))
        let install = try await read("__request/" + suite)
        let id = try XCTUnwrap(install.id)
        let answer = try await wait(id, for: "go")
        let stamp = try XCTUnwrap(answer.playOn)
        app.terminate()
        app.launchEnvironment["OKP_UPDATE_ID"] = id
        app.launchEnvironment["OKP_UPDATE_BUILD"] = "102"
        app.launchEnvironment["OKP_TEST_FAIL_RESTORE"] = "1"
        if rememberHost { app.launchEnvironment["OKP_TEST_REMEMBER_HOST"] = "1" }
        app.launchArguments = ["--play-on=\(stamp)"]
        app.launch()
        // A fresh launch opens Home. The player must appear without a tap on Movies.
        XCTAssertTrue(video.waitForExistence(timeout: 25))
        let url = try XCTUnwrap(URL(string: server + "/__trace"))
        let (data, _) = try await URLSession.shared.data(from: url)
        let lines = try JSONDecoder().decode([String].self, from: data)
        XCTAssertEqual(lines.filter { $0.contains("tvrestore simulated failure") }.count, 1)
        XCTAssertTrue(lines.contains { $0.contains("tvrestore success=true") })
        XCTAssertEqual(lines.contains { $0.contains("remembered host") }, rememberHost)
    }
}
