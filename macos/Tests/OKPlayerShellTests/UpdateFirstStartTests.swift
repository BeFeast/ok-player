import XCTest
@testable import OKPlayerShell

/// A build that was installed at a quit has one attempt to get through its start.
final class UpdateFirstStartTests: XCTestCase {
    private var root = URL(fileURLWithPath: "/")
    private var folder: URL { root.appendingPathComponent(".okp-update-abc") }
    private var asked: [[String]] = []
    private var became: [(program: URL, environment: [String: String])] = []

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        asked = []
        became = []
    }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private func bundle(build: String = "42.8") throws -> Bundle {
        let contents = root.appendingPathComponent("OK Player.app/Contents")
        try? FileManager.default.removeItem(at: contents)
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        try PropertyListSerialization.data(fromPropertyList: [
            "CFBundleIdentifier": "invalid.example.\(UUID().uuidString)", "CFBundlePackageType": "APPL",
            "CFBundleVersion": build, "OKPSourceSHA": "abc",
        ], format: .xml, options: 0).write(to: contents.appendingPathComponent("Info.plist"))
        return try XCTUnwrap(Bundle(url: contents.deletingLastPathComponent()))
    }

    /// As the updater writes it.
    private func leaveNote(build: String = "42.8") throws {
        try JSONSerialization.data(withJSONObject: [
            "build": build, "source": "abc", "previous_build": "42.7", "previous_source": "def", "requirement": "r",
        ]).write(to: folder.appendingPathComponent(".previous"))
    }

    private func has(_ name: String) -> Bool { FileManager.default.fileExists(atPath: folder.appendingPathComponent(name).path) }

    private func start(_ bundle: Bundle, defaults: UserDefaults? = nil, canGoBack: Bool = true) -> UpdateFirstStart {
        let start = UpdateFirstStart(bundle: bundle, isFixture: true)
        start.begin(defaults: defaults, goBack: { _, arguments in
            self.asked.append(arguments)
            return canGoBack
        }, become: { self.became.append(($0, $1)) })
        return start
    }

    func testAStartThatIsThroughLeavesNothingToGoBackTo() throws {
        let bundle = try bundle()
        try leaveNote()
        let first = start(bundle)
        XCTAssertTrue(has(".tried"))
        XCTAssertTrue(has(".previous"), "until the start is through")
        first.succeeded()
        XCTAssertFalse(has(".previous"))
        // Also when the folder is still there at the next start.
        _ = start(bundle)
        XCTAssertEqual(asked, [])
        XCTAssertEqual(became.count, 0)
    }

    /// What the app calls when its window, its video layer and its profile are there.
    func testTheConfirmedStartOfTheAppIsTheOneThatIsThrough() throws {
        let bundle = try bundle()
        try leaveNote()
        PlayerUpdates.confirmStartup(of: start(bundle))
        XCTAssertFalse(has(".previous"))
        _ = start(bundle)
        XCTAssertEqual(asked, [])
    }

    func testAStartOfACheckIsNeitherAnAttemptNorAProof() throws {
        let bundle = try bundle()
        try leaveNote()
        for argument in ["--verify-scenario=x", "--verify-", "--smoke-test"] {
            let check = UpdateFirstStart(bundle: bundle, isFixture: true, arguments: ["ok-player", argument])
            check.begin(defaults: nil, goBack: { _, _ in XCTFail(argument); return false }, become: { _, _ in })
            XCTAssertFalse(has(".tried"), argument)
            check.succeeded()
            XCTAssertTrue(has(".previous"), argument)
        }
        // A film whose name only looks like it is a start of the viewer.
        UpdateFirstStart(bundle: bundle, isFixture: true, arguments: ["ok-player", "/films/--verify-me.mkv"]).begin(defaults: nil)
        XCTAssertTrue(has(".tried"))
    }

    func testAStartAfterOneThatFailedGoesBackAndRemembersTheBuild() throws {
        let bundle = try bundle()
        try leaveNote()
        let name = "OKPlayerTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        _ = start(bundle, defaults: defaults)
        XCTAssertNil(defaults.string(forKey: UpdateFirstStart.takenBackKey))
        // It crashed, or showed only a fault: nobody said that it is through.
        _ = start(bundle, defaults: defaults)
        XCTAssertEqual(asked, [["beta", "42.8", "abc", bundle.bundleURL.resolvingSymlinksInPath().path, String(getpid())]])
        XCTAssertEqual(became.map(\.program.lastPathComponent), ["ok-player"])
        XCTAssertEqual(became.first?.environment,
                       ["OKP_UPDATE_RESTART_ERROR": "Build 42.8 did not start. OK Player is back at build 42.7."])
        XCTAssertEqual(defaults.string(forKey: UpdateFirstStart.takenBackKey), "42.8")
    }

    func testABuildThatCannotGoBackStartsAgain() throws {
        let bundle = try bundle()
        try leaveNote()
        _ = start(bundle)
        _ = start(bundle, canGoBack: false).succeeded()
        XCTAssertEqual(asked.count, 1)
        XCTAssertEqual(became.count, 0)
        XCTAssertFalse(has(".previous"), "it went on, and this time it got through")
    }

    func testANoteForAnotherBuildIsNotFollowed() throws {
        let bundle = try bundle()
        try leaveNote(build: "42.9")
        for _ in 0..<2 { start(bundle).succeeded() }
        XCTAssertFalse(has(".tried"))
        XCTAssertTrue(has(".previous"))
        XCTAssertEqual(asked, [])
    }

    func testACopyInAnotherPlaceDoesNotLookAround() throws {
        let bundle = try bundle()
        try leaveNote()
        UpdateFirstStart(bundle: bundle, home: root.appendingPathComponent("home"), isFixture: false).begin(defaults: nil)
        XCTAssertFalse(has(".tried"))
    }

}
