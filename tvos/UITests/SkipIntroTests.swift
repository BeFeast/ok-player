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
    private func capture(_ name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    /// Some AVKit overlays are absent from the accessibility tree. An offer only
    /// starts the check: a single Select without navigation must cause a real jump.
    @MainActor
    private func selectIntro(_ name: String, after count: Int) async throws {
        let deadline = Date().addingTimeInterval(35)
        var samples = try await events()
        while !samples.dropFirst(count).contains(where: { $0.first == "offer" }), Date() < deadline {
            try await Task.sleep(for: .milliseconds(150))
            samples = try await events()
        }
        print("Before Select: \(samples)")
        XCTAssertTrue(samples.dropFirst(count).contains { $0.first == "offer" }, "No new offer from the core")
        // At startup the transport bar covers the action until about second six.
        // A rewind also shows the bar. Do not steer focus to dismiss it.
        if name == "zero" {
            let limit = Date().addingTimeInterval(15)
            while Date() < limit {
                let clock = try await events()
                if clock.contains(where: { $0.first == "playing" && (Double($0[1]) ?? 0) >= 7 }) { break }
                try await Task.sleep(for: .milliseconds(150))
            }
        } else {
            try await Task.sleep(for: .milliseconds(count == 0 ? 1500 : 5500))
        }
        capture("\(name)-before-select")
        if skip.exists { XCTAssertTrue(skip.hasFocus) }
        let before = try await events()
        let position = try XCTUnwrap(before.last { $0.first == "playing" }.flatMap { Double($0[1]) })
        XCTAssertLessThan(position, 23, "The film must still be inside the intro before Select")
        XCUIRemote.shared.press(.select)
        let until = Date().addingTimeInterval(12)
        var jump: Double?
        repeat {
            try await Task.sleep(for: .milliseconds(150))
            samples = try await events()
            jump = samples.dropFirst(before.count).first { $0.first == "jump" }.flatMap { Double($0[1]) }
        } while jump == nil && Date() < until
        print("After Select: \(samples.dropFirst(before.count))")
        try await Task.sleep(for: .milliseconds(750))
        capture("\(name)-after-select")
        XCTAssertEqual(try XCTUnwrap(jump, "One Select did not seek"), 24.375, accuracy: 0.5)
        XCTAssertFalse(skip.exists)
    }

    @MainActor
    private func checkSkip(_ name: String, back: Bool) async throws {
        try await play(name)
        try await selectIntro(name, after: 0)
        if back {
            let count = try await events().count
            XCUIRemote.shared.press(.left)
            try await selectIntro("rewound", after: count)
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
