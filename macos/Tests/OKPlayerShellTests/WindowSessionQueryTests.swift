import Foundation
import XCTest
@testable import OKPlayerShell

/// The window queries over the real okp_session_* C ABI: the window fit and the
/// click rules the shell uses are okp-core's answers, and the Swift models read
/// and write the golden documents Rust pins.
final class WindowSessionQueryTests: XCTestCase {
    /// The golden documents of the window queries.
    static let fixtures: Set<String> = [
        "query-window-fit.json", "query-initial-window-fit.json", "query-reply-window-fit.json",
        "query-video-click.json", "query-reply-video-click.json",
    ]

    private var root: URL!
    private var client: SessionClient!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-window-query-\(UUID().uuidString)")
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        client = try SessionClient(config: config)
    }

    override func tearDownWithError() throws {
        client.close()
        client = nil
        try? FileManager.default.removeItem(at: root)
    }

    // MARK: Core fit result to window frame

    func testA4KVideoOnARetinaLaptopGetsCoresFrame() {
        let frame = client.windowFit(video: VideoGeometry(width: 3840, height: 2160, displayAspect: 16 / 9),
                                     backingScale: 2, visibleFrame: CGRect(x: 0, y: 0, width: 1512, height: 945),
                                     minSize: CGSize(width: 420, height: 280))
        XCTAssertEqual(frame, CGRect(x: 45, y: 73, width: 1421, height: 799))
    }

    func testAVideoIsShownAtOneVideoPixelPerDevicePixelAndNeverBelowTheMinimum() {
        let laptop = CGRect(x: 0, y: 0, width: 1512, height: 945)
        let minimum = CGSize(width: 420, height: 280)
        XCTAssertEqual(client.windowFit(video: VideoGeometry(width: 1280, height: 720, displayAspect: 16 / 9),
                                        backingScale: 2, visibleFrame: laptop, minSize: minimum),
                       CGRect(x: 436, y: 292, width: 640, height: 360))
        // 320x180 points would be below the window's minimum: it grows with the aspect.
        XCTAssertEqual(client.windowFit(video: VideoGeometry(width: 640, height: 360, displayAspect: 16 / 9),
                                        backingScale: 2, visibleFrame: laptop, minSize: minimum),
                       CGRect(x: 507, y: 332, width: 498, height: 280))
    }

    func testTheFrameStaysOnAScreenLeftOfTheMainOneAboveTheDock() throws {
        let screen = CGRect(x: -1920, y: 70, width: 1920, height: 1010)
        let frame = try XCTUnwrap(client.windowFit(video: VideoGeometry(width: 1920, height: 1080, displayAspect: 16 / 9),
                                                   backingScale: 1, visibleFrame: screen,
                                                   minSize: CGSize(width: 420, height: 280)))
        XCTAssertTrue(screen.contains(frame), "\(frame) is not inside \(screen)")
    }

    func testTheControlBarsRoomIsAddedSoTheVideoAreaKeepsTheVideosSize() {
        // The preview's bar takes 48 points under the video.
        XCTAssertEqual(client.windowFit(video: VideoGeometry(width: 640, height: 360, displayAspect: 16 / 9),
                                        backingScale: 1, visibleFrame: CGRect(x: 0, y: 0, width: 1512, height: 945),
                                        minSize: CGSize(width: 420, height: 280), chrome: CGSize(width: 0, height: 48)),
                       CGRect(x: 436, y: 268, width: 640, height: 408))
    }

    func testNoInitialFitIsOwedBeforeAnythingIsOpened() {
        XCTAssertNil(client.initialWindowFit(backingScale: 2,
                                             visibleFrame: CGRect(x: 0, y: 0, width: 1512, height: 945),
                                             minSize: CGSize(width: 420, height: 280),
                                             chrome: CGSize(width: 0, height: 48)))
    }

    func testNothingIsFittedWithoutAVideoSize() {
        XCTAssertNil(client.windowFit(video: VideoGeometry(width: 0, height: 0, displayAspect: 0), backingScale: 2,
                                      visibleFrame: CGRect(x: 0, y: 0, width: 1512, height: 945),
                                      minSize: CGSize(width: 420, height: 280)))
    }

    func testTheOSCPlannerKeepsTheTimeLabelsAndFoldsSpeedAtTheFloor() throws {
        let slots = [
            OscSlotMeasure(id: "play", minWidth: 34, required: false),
            OscSlotMeasure(id: "elapsed", minWidth: 54, required: true),
            OscSlotMeasure(id: "timeline", minWidth: 56, required: false),
            OscSlotMeasure(id: "duration", minWidth: 62, required: true),
            OscSlotMeasure(id: "speed", minWidth: 68, required: false),
            OscSlotMeasure(id: "overflow", minWidth: 34, required: false),
        ]
        let wide = try XCTUnwrap(client.oscLayout(width: 760, slots: slots))
        let floor = try XCTUnwrap(client.oscLayout(width: 330, slots: slots))
        XCTAssertTrue(wide.placements.allSatisfy(\.visible))
        XCTAssertEqual(floor.placements.filter { !$0.visible }.map(\.id), ["speed"])
        let visible = floor.placements.filter(\.visible)
        XCTAssertEqual(visible.map(\.id), ["play", "elapsed", "timeline", "duration", "overflow"])
        let last = try XCTUnwrap(visible.last)
        XCTAssertEqual(floor.padStart + last.x + last.width + floor.padEnd, 330)
    }

    // MARK: Single click versus double click

    func testTheSessionClassifiesClicksWithCoresRules() {
        XCTAssertEqual(client.videoClickIntent(clickCount: 1), .schedulePlayPause)
        XCTAssertEqual(client.videoClickIntent(clickCount: 2), .cancelPlayPauseAndToggleFullscreen)
        XCTAssertEqual(client.videoClickIntent(clickCount: 3), .ignore)
        XCTAssertEqual(client.videoClickIntent(clickCount: Int.max), .ignore)
    }

    func testReleasesWithoutMediaCanOnlyRequestFullscreen() {
        XCTAssertFalse(client.releaseVideoClick(count: 1))
        XCTAssertTrue(client.releaseVideoClick(count: 2))
        XCTAssertFalse(client.releaseVideoClick(count: 3))
        XCTAssertFalse(client.releaseVideoClick(count: 0))
        client.close()
        XCTAssertFalse(client.releaseVideoClick(count: 2))
    }

    func testFirstReleaseCommitsAndSecondRestoresPlayingOrPausedWithLibmpv() throws {
        // Ten seconds of silent PCM, 8 kHz unsigned mono. The test session
        // uses null audio and video outputs and a fresh profile.
        let file = root.appendingPathComponent("silence.wav")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        var wave = Data()
        func append(_ value: UInt32) {
            var field = value.littleEndian
            withUnsafeBytes(of: &field) { wave.append(contentsOf: $0) }
        }
        wave.append(contentsOf: "RIFF".utf8)
        append(80_036)
        wave.append(contentsOf: "WAVEfmt ".utf8)
        append(16)
        wave.append(contentsOf: [1, 0, 1, 0])
        append(8_000)
        append(8_000)
        wave.append(contentsOf: [1, 0, 8, 0])
        wave.append(contentsOf: "data".utf8)
        append(80_000)
        wave.append(Data(repeating: 128, count: 80_000))
        try wave.write(to: file)

        let store = client.store
        func expectStatus(_ target: Status, step: String, action: () -> Void) throws -> TimeInterval {
            let reached = expectation(description: "\(step) reached \(target)")
            let before = store.snapshot.timePos ?? 0
            let clock = ProcessInfo.processInfo
            var firstStatus: TimeInterval?
            var complete = false
            client.onBatch = { _ in
                let snapshot = store.snapshot
                guard !complete, snapshot.source?.location == file.path, snapshot.status == target,
                      let duration = snapshot.duration, abs(duration - 10) < 0.1,
                      let position = snapshot.timePos else { return }
                if firstStatus == nil { firstStatus = clock.systemUptime }
                // A playing snapshot can be optimistic. Require a running
                // decoder before the first pause and after each resume.
                guard target != .playing || position > before + 0.05 else { return }
                complete = true
                reached.fulfill()
            }
            defer { client.onBatch = nil }
            let start = clock.systemUptime
            action()
            let dispatched = clock.systemUptime
            let outcome = XCTWaiter.wait(for: [reached], timeout: 4)
            let statusMs = firstStatus.map { ($0 - start) * 1000 } ?? -1
            print("OKP_CLICK \(step) dispatch_ms=\((dispatched - start) * 1000) status_ms=\(statusMs)",
                  "status=\(store.snapshot.status) before=\(before) position=\(store.snapshot.timePos ?? -1)")
            guard outcome == .completed else {
                throw SessionClientError(description: "\(step) failed to reach \(target) (\(outcome))")
            }
            return try XCTUnwrap(firstStatus) - start
        }
        _ = try expectStatus(.playing, step: "open") {
            client.dispatch(.open(source: MediaSource(kind: .local, location: file.path)))
        }
        let sequence: [(Int, Status)] = [(1, .paused), (2, .playing), (1, .paused), (1, .playing), (2, .paused)]
        for (index, step) in sequence.enumerated() {
            let (count, target) = step
            let latency = try expectStatus(target, step: "release-\(index + 1)-count-\(count)") {
                XCTAssertEqual(client.releaseVideoClick(count: count), count == 2)
            }
            // Bound the first status change, excluding file open and the
            // subsequent decoder progress check. A two-second stall used to
            // pass the four-second completion timeout (#1204).
            XCTAssertLessThan(latency, 1.0, "Click \(count) took \(latency)s to reach \(target)")
        }
    }

    // MARK: Golden documents

    func testTheWindowFitQueriesAndTheirReplyRoundTrip() throws {
        let screen = WindowRect(x: 0, y: 0, width: 1512, height: 945)
        let minimum = WindowSize(width: 420, height: 280)
        let bar = WindowSize(width: 0, height: 48)
        let query = QueryEnvelope(query: .windowFit(video: WindowSize(width: 3840, height: 2160), backingScale: 2,
                                                    visibleFrame: screen, minSize: minimum, chrome: bar))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "query-window-fit.json"), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object("query-window-fit.json"))
        let initial = QueryEnvelope(query: .initialWindowFit(backingScale: 2, visibleFrame: screen, minSize: minimum,
                                                             chrome: bar))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "query-initial-window-fit.json"), initial)
        XCTAssertEqual(try GoldenFixtures.encodedObject(initial),
                       try GoldenFixtures.object("query-initial-window-fit.json"))
        let reply = try GoldenFixtures.decode(QueryReply.self, "query-reply-window-fit.json")
        XCTAssertEqual(reply.result, .windowFit(frame: WindowRect(x: 45, y: 49, width: 1421, height: 847)))
    }

    func testTheVideoClickQueryAndReplyRoundTrip() throws {
        let query = QueryEnvelope(query: .videoClick(pressCount: 2))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "query-video-click.json"), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object("query-video-click.json"))
        let reply = try GoldenFixtures.decode(QueryReply.self, "query-reply-video-click.json")
        XCTAssertEqual(reply.result, .videoClick(intent: .cancelPlayPauseAndToggleFullscreen))
    }

    func testAFitWithNothingToFitDecodesAsNoFrame() throws {
        let text = #"{"schema_version":1,"result":{"window_fit":{"frame":null}}}"#
        let reply = try SessionJSON.makeDecoder().decode(QueryReply.self, from: Data(text.utf8))
        XCTAssertEqual(reply.result, .windowFit(frame: nil))
    }
}
