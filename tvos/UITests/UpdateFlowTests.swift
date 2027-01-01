import XCTest

@MainActor
final class UpdateFlowTests: XCTestCase {
    private let app = XCUIApplication()
    private var port = ""
    private let suite = UUID().uuidString
    private let remote = XCUIRemote.shared
    private var cancel: XCUIElement { app.buttons["Cancel"].firstMatch }

    private struct Message: Decodable {
        var id: String?
        var status: String?
        var pid: Int32?
        var at: Int?
        var retryAt: Int?
        var playOn: Int?
    }

    private func read(_ route: String) async throws -> Data {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/\(route)"))
        let (data, response) = try await URLSession.shared.data(from: url)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        return data
    }

    private func ask() async throws -> String {
        let data = try await read("__request/" + suite)
        return try XCTUnwrap(JSONDecoder().decode(Message.self, from: data).id)
    }

    private func response(_ id: String, _ status: String, timeout: Double = 8) async throws -> Message {
        let end = Date().addingTimeInterval(timeout)
        var reply = Message()
        repeat {
            try await Task.sleep(for: .milliseconds(200))
            let data = try await read("__response")
            reply = try JSONDecoder().decode(Message.self, from: data)
            if reply.id == id && reply.status == status { return reply }
        } while Date() < end
        XCTFail("Expected \(status), received \(reply.status ?? "none")")
        return reply
    }

    private func clock(_ event: String, after second: Double = 0) async throws -> Double {
        let end = Date().addingTimeInterval(25)
        repeat {
            let data = try await read("__events")
            let events = try JSONDecoder().decode([[String]].self, from: data)
            if let time = events.last(where: { $0.first == event })?.last.flatMap(Double.init), time >= second {
                return time
            }
            try await Task.sleep(for: .milliseconds(200))
        } while Date() < end
        print("Update trace:", String(decoding: try await read("__trace"), as: UTF8.self))
        XCTFail("No \(event) sample after \(second)")
        return 0
    }

    private enum Source { case idle, card, details, resume, episode }

    private func open(_ source: Source) async throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_UPDATE_PORT"] else {
            throw XCTSkip("Run verify-update.py")
        }
        self.port = port
        continueAfterFailure = false
        addTeardownBlock { @MainActor [app] in app.terminate() }
        let scenario = source == .episode ? "episode" : (source == .resume ? "resume" : "zero")
        _ = try await read("__case/" + scenario)
        app.launchEnvironment = ["OKP_INTRO_PORT": port, "OKP_UPDATE_SUITE": suite,
                                 "OKP_UPDATE_BUILD": "101"]
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        let title = source == .episode ? "The Signal" : "Last Local"
        let card = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", title)).firstMatch
        XCTAssertTrue(card.waitForExistence(timeout: 25))
        let end = Date().addingTimeInterval(5)
        while !card.hasFocus && Date() < end { try await Task.sleep(for: .milliseconds(150)) }
        XCTAssertTrue(card.hasFocus)
        if source == .idle { return }
        if source == .details || source == .episode {
            remote.press(.select)
            XCTAssertTrue(app.buttons[source == .episode ? "Resume" : "Play"].firstMatch.waitForExistence(timeout: 5))
            remote.press(.select)
        } else {
            remote.press(.playPause)
        }
        _ = try await clock("playing", after: source == .resume || source == .episode ? 61 : 7)
    }

    private func decline(_ key: XCUIRemote.Button, source: Source) async throws {
        try await open(source)
        let id = try await ask()
        _ = try await response(id, "shown")
        XCTAssertTrue(cancel.waitForExistence(timeout: 3))
        XCTAssertTrue(cancel.hasFocus)
        remote.press(key)
        let answer = try await response(id, "cancelled")
        XCTAssertEqual(try XCTUnwrap(answer.retryAt) - XCTUnwrap(answer.at), 3600)
        try await Task.sleep(for: .milliseconds(600))
        if source == .idle {
            XCTAssertTrue(app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch.hasFocus)
        } else {
            remote.press(.select)
            let jump = try await clock("jump")
            XCTAssertEqual(jump, 24.375, accuracy: 0.5)
            _ = try await clock("playing", after: 25)
        }
        let another = try await ask()
        let deferred = try await response(another, "cancelled")
        XCTAssertEqual(deferred.retryAt, answer.retryAt)
        XCTAssertFalse(cancel.exists)
    }

    /// `subtitles`: chosen before the update. They and the picture are on the screen after it, without Play.
    private func install(_ source: Source, paused: Bool, subtitles: Bool = false) async throws {
        try await open(source)
        if subtitles {
            openList("Subtitles", with: "Off", in: app)
            chooseRow("English", of: ["Off", "English", "English · Commentary"], in: app)
            _ = try await read("__clear")
            try await Task.sleep(for: .milliseconds(1500))
            let data = try await read("__events")
            let plays = try JSONDecoder().decode([[String]].self, from: data).contains { $0.first == "playing" }
            if plays { remote.press(.playPause) }
            _ = try await clock("paused")
        } else if paused {
            remote.press(.playPause)
            _ = try await clock("paused")
        }
        let id = try await ask()
        let shown = try await response(id, "shown")
        XCTAssertTrue(cancel.waitForExistence(timeout: 3))
        let go = try await response(id, "go", timeout: 24)
        XCTAssertGreaterThanOrEqual(try XCTUnwrap(go.at) - XCTUnwrap(shown.at), 15)
        XCTAssertEqual(go.playOn, paused ? nil : go.at)
        let before = try await clock("paused")
        remote.press(.menu)
        try await Task.sleep(for: .seconds(2))
        XCTAssertEqual(app.state, .runningForeground)
        _ = try await response(id, "go")
        app.terminate()
        _ = try await read("__clear")
        app.launchEnvironment["OKP_UPDATE_ID"] = id
        app.launchEnvironment["OKP_UPDATE_BUILD"] = "102"
        if let stamp = go.playOn { app.launchArguments.append("--play-on=\(stamp)") }
        app.launch()
        let after = try await clock(paused ? "paused" : "playing")
        print("Update trace:", String(decoding: try await read("__trace"), as: UTF8.self))
        XCTAssertEqual(after, before, accuracy: 2)
        if paused {
            try await Task.sleep(for: .seconds(2))
            let later = try await clock("paused")
            XCTAssertEqual(later, after, accuracy: 0.5)
            let data = try await read("__events")
            XCTAssertFalse(try JSONDecoder().decode([[String]].self, from: data).contains { $0.first == "playing" })
            if subtitles { _ = try lineAlone("paused after the update") }
        } else {
            _ = try await clock("playing", after: after + 2)
        }
    }

    private func leaveWithSystemButton(_ key: XCUIRemote.Button, duringCountdown: Bool) async throws {
        try await open(.card)
        let id = try await ask()
        let ready = try await response(id, duringCountdown ? "shown" : "go", timeout: 24)
        let before = try await clock(duringCountdown ? "playing" : "paused")
        if key == .menu { remote.press(.menu, forDuration: 1.2) } else { remote.press(key) }
        let expired = try await response(id, "expired")
        XCTAssertEqual(expired.pid, ready.pid)
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: 3) || app.state == .runningBackgroundSuspended)
        _ = try await read("__clear")
        app.activate()
        let returned = try await clock("paused")
        XCTAssertEqual(returned, before, accuracy: 2)
        XCTAssertFalse(cancel.exists)
        let trace = try JSONDecoder().decode([String].self, from: await read("__trace"))
        XCTAssertEqual(trace.filter { $0.contains("start build=") }.count, 1)
        app.terminate()
        app.launch()
        let card = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(card.waitForExistence(timeout: 25))
        try await Task.sleep(for: .seconds(3))
        XCTAssertFalse(cancel.exists)
        _ = try await response(id, "expired")
    }

    func testHomeRevokesGoAndRelaunchDoesNotRepeatIt() async throws {
        try await leaveWithSystemButton(.home, duringCountdown: false)
    }
    func testLongMenuDuringCountdown() async throws { try await leaveWithSystemButton(.menu, duringCountdown: true) }
    func testLongMenuDuringInstall() async throws { try await leaveWithSystemButton(.menu, duringCountdown: false) }
    func testSelectDuringIntro() async throws { try await decline(.select, source: .card) }
    func testMenuDuringIntro() async throws { try await decline(.menu, source: .card) }
    func testMenuOnHome() async throws { try await decline(.menu, source: .idle) }
    func testPlaying() async throws { try await install(.card, paused: false) }
    func testFromDetails() async throws { try await install(.details, paused: false) }
    func testFromResume() async throws { try await install(.resume, paused: false) }
    func testEpisodeDetails() async throws { try await install(.episode, paused: false) }
    func testPaused() async throws { try await install(.card, paused: true) }
    func testPausedWithSubtitles() async throws { try await install(.card, paused: true, subtitles: true) }
}
