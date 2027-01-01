import XCTest

/// verify-intro.py supplies both the film and a record of momentary offers between UI snapshots.
final class SkipIntroTests: XCTestCase {
    private let app = XCUIApplication()
    private var port = ""
    private var skip: XCUIElement { app.buttons["Skip intro"].firstMatch }

    private func read(_ path: String) async throws -> Data {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/\(path)"))
        let (data, response) = try await URLSession.shared.data(from: url)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        return data
    }

    private func events() async throws -> [[String]] {
        let data = try await read("__events")
        return try JSONDecoder().decode([[String]].self, from: data)
    }

    @MainActor
    private func play(_ name: String) async throws {
        guard let port = ProcessInfo.processInfo.environment["OKP_INTRO_PORT"] else {
            throw XCTSkip("Run UITests/verify-intro.py")
        }
        continueAfterFailure = false
        self.port = port
        app.terminate()
        _ = try await read("__case/\(name)")
        app.launchEnvironment["OKP_INTRO_PORT"] = port
        app.launchArguments = ["-OKPTestServer", "http://127.0.0.1:\(port)"]
        app.launch()
        let film = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Last Local'")).firstMatch
        XCTAssertTrue(film.waitForExistence(timeout: 30))
        let settled = Date().addingTimeInterval(5)
        while !film.hasFocus && Date() < settled { try await Task.sleep(for: .milliseconds(150)) }
        XCTAssertTrue(film.hasFocus)
        XCUIRemote.shared.press(.playPause)
    }

    @MainActor
    private func checkSkip(_ name: String, back: Bool) async throws {
        try await play(name)
        XCTAssertTrue(skip.waitForExistence(timeout: 35))
        XCTAssertTrue(skip.hasFocus)
        let before = try await events()
        XCUIRemote.shared.press(.select)
        let until = Date().addingTimeInterval(12)
        var jump: Double?
        repeat {
            try await Task.sleep(for: .milliseconds(150))
            let samples = try await events()
            jump = samples.dropFirst(before.count).first { $0.first == "jump" }.flatMap { Double($0[1]) }
        } while jump == nil && Date() < until
        XCTAssertEqual(try XCTUnwrap(jump), 24.375, accuracy: 0.5)
        XCTAssertFalse(skip.exists)
        if back {
            XCUIRemote.shared.press(.left)
            XCTAssertTrue(skip.waitForExistence(timeout: 10))
        }
    }

    @MainActor
    private func checkAbsent(_ name: String, from start: Double = 0) async throws {
        try await play(name)
        let until = Date().addingTimeInterval(35)
        var samples = [[String]]()
        repeat {
            XCTAssertFalse(skip.exists)
            try await Task.sleep(for: .milliseconds(250))
            samples = try await events()
        } while Date() < until && !samples.contains { $0.first == "playing" && (Double($0[1]) ?? 0) >= start + 4 }
        print("Intro samples: \(samples)")
        let times = samples.filter { $0.first == "playing" }.compactMap { Double($0[1]) }
        XCTAssertGreaterThanOrEqual(try XCTUnwrap(times.last), start + 4)
        XCTAssertGreaterThan(try XCTUnwrap(times.last) - (times.first ?? 0), 2)
        XCTAssertFalse(samples.contains { $0.first == "offer" }, "Even a transient offer can take focus")
        XCTAssertFalse(samples.contains { $0.first == "early" }, "The core was polled before video was available")
        XCTAssertTrue(samples.contains { $0.first == "marks" })
    }

    @MainActor func testFromZero() async throws { try await checkSkip("zero", back: false) }
    @MainActor func testLaterAndBack() async throws { try await checkSkip("middle", back: true) }
    @MainActor func testResume() async throws { try await checkAbsent("resume", from: 60) }
    @MainActor func testEmpty() async throws { try await checkAbsent("empty") }
    @MainActor func testError() async throws { try await checkAbsent("error") }
}
