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

    private func launch() {
        suite = UUID().uuidString
        app.launchEnvironment = ["OKP_UPDATE_SUITE": suite, "OKP_UPDATE_BUILD": "101"]
        app.launch()
    }

    private func landscape() async throws {
        try await Task.sleep(for: .seconds(1))
        XCTAssertGreaterThan(app.frame.width, app.frame.height)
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
        launch()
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
        launch()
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
        app.launchArguments = ["--play-on=\(stamp)"]
        app.launch()
        // A fresh launch opens Home. The player must appear without a tap on Movies.
        XCTAssertTrue(video.waitForExistence(timeout: 25))
    }
}
