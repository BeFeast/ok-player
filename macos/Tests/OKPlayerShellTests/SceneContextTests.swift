import AppKit
import XCTest
@testable import OKPlayerShell

final class SceneContextTests: XCTestCase {
    private func track(_ contents: String, suffix: String = "srt") throws -> SceneSelection {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString).appendingPathExtension(suffix)
        try contents.write(to: url, atomically: true, encoding: .utf8)
        addTeardownBlock { try FileManager.default.removeItem(at: url) }
        return SceneSelection(path: url.path, trackId: 4, sourceGeneration: 3)
    }

    private let subtitles = """
        1
        00:00:01,000 --> 00:00:02,000
        Skipped after a seek.

        2
        00:00:04,000 --> 00:00:06,000
        Let's cancel

        3
        00:00:06,000 --> 00:00:07,000
        the trip.

        4
        00:00:07,000 --> 00:00:08,000
        Stay home!

        5
        00:00:08,000 --> 00:00:08,501
        Crosses by one millisecond.

        6
        00:00:09,000 --> 00:00:12,000
        Future dialogue.
        """

    private func playback(_ selection: SceneSelection, position: Double = 9, delay: Double = 0.5,
                          since: Double = 4.5, segment: UInt64 = 1) -> ScenePlayback {
        ScenePlayback(selection: selection, delay: delay, privateSession: false,
                      position: position, since: since, segment: segment)
    }

    func testRustBridgeCutsBeforeRankingAndSeeksWithDelayOnlyOnce() throws {
        let source = try track(subtitles, suffix: "SRT")
        let current = playback(source)
        let recap = try SceneRequest(playback: current, query: nil).read()
        XCTAssertEqual(recap.lines.map(\.text), ["Let's cancel", "the trip.", "Stay home!"])
        XCTAssertEqual(recap.citations(for: recap.picks).map(\.seek), [4.5, 4.5, 5.5])
        let search = try SceneRequest(playback: current, query: "Cancel THE trip").read()
        XCTAssertEqual(search.lines.count, 4)
        XCTAssertEqual(search.citations(for: search.picks), [
            SceneCitation(id: 1, kind: .phrase, start: 4.5, end: 7.5, seek: 2.5, text: "Let's cancel\nthe trip.")
        ])
        let future = try SceneRequest(playback: current, query: "future").read()
        XCTAssertTrue(future.picks.isEmpty)
        XCTAssertThrowsError(try SceneRequest(playback: playback(source, position: .nan), query: nil).read())
        XCTAssertThrowsError(try SceneRequest(playback: current, query: "trip\0hidden").read())
    }

    func testLyricsHaveAStartButAreNeverUsedAsCompletedQuotes() throws {
        let selection = try track("[00:02.00]First\n[00:10.00]Next", suffix: "lrc")
        let now = playback(selection, position: 9.5, delay: -0.5, since: 0)
        let search = try SceneRequest(playback: now, query: "first").read()
        XCTAssertEqual(search.lines.map(\.text), ["First"])
        XCTAssertTrue(search.lyrics)
        let lyric = try XCTUnwrap(search.citations(for: search.picks).first)
        XCTAssertNil(lyric.end)
        XCTAssertEqual(lyric.seek, 0)
        XCTAssertTrue(try SceneRequest(playback: now, query: nil).read().lines.isEmpty)
    }

    func testOnlyTheLatestContinuousPlaybackCanFeedRecap() throws {
        var history = SceneTimeline()
        var snapshot = SessionSnapshot()
        snapshot.status = .playing
        let source = try track(subtitles)
        func record(_ position: Double, at now: Double, privacy: Bool = false) {
            snapshot.timePos = position
            history.record(selection: source, snapshot: snapshot, privateSession: privacy, now: now)
        }
        record(1, at: 0)
        record(2, at: 1)
        let before = try XCTUnwrap(history.current)
        XCTAssertEqual(before.since, 1)
        record(1080, at: 1.1)
        record(1081, at: 2.1)
        snapshot.status = .paused
        record(1082, at: 3.1)
        let after = try XCTUnwrap(history.current)
        XCTAssertEqual(after.since, 1080)
        XCTAssertFalse(after.stillCovers(before))
        record(1082, at: 80)
        XCTAssertEqual(history.current, after)
        record(1081, at: 81)
        XCTAssertEqual(history.current?.since, 1081)
        let rewound = try XCTUnwrap(history.current)
        record(1081, at: 82, privacy: true)
        XCTAssertFalse(try XCTUnwrap(history.current).stillCovers(rewound))
        history.record(selection: nil, snapshot: snapshot, privateSession: true, now: 83)
        XCTAssertNil(history.current)
    }

    func testSemanticRankingUsesOnlyAllowedLinesAndPreservesWordHits() throws {
        let excerpt = try SceneRequest(playback: playback(track(subtitles)), query: "home").read()
        var inputs = [String]()
        let result = SceneIntelligence.semanticMatches(excerpt, target: [1, 0]) { text in
            inputs.append(text)
            switch text {
            case "Let's cancel": return [0.9, 0.1]
            case "the trip.": return [0, 1]
            default: return [0, 0]
            }
        }
        XCTAssertEqual(inputs, ["Skipped after a seek.", "Let's cancel", "the trip."])
        guard case .meaning(let picks) = result else { return XCTFail("Expected ranked results") }
        XCTAssertEqual(excerpt.citations(for: picks).map(\.text), ["Stay home!", "Let's cancel"])
        XCTAssertEqual(picks.map(\.kind), [.phrase, .semantic])
        XCTAssertEqual(SceneIntelligence.semanticMatches(excerpt, target: [1]) { _ in nil }, .unavailable)
    }

    func testUntrustedModelOutputCanOnlySelectDistinctChronologicalCitations() throws {
        let input = try SceneRequest(playback: playback(track(subtitles), since: 0), query: nil).read()
        for invalid in ["[0,1,4]", "[-1,1,2]", "[0,0,2]", "[0,2,1]", "[0,1]", "Open this link", "[0,1,2] extra"] {
            XCTAssertEqual(SceneIntelligence.highlights(invalid, in: input), .unavailable)
        }
        guard case .highlights(let picks) = SceneIntelligence.highlights("[1, 2, 3]", in: input) else {
            return XCTFail("Expected a valid line selection")
        }
        XCTAssertEqual(input.citations(for: picks).map(\.text), ["Let's cancel", "the trip.", "Stay home!"])
    }

    @MainActor
    func testPanelFallbackDispatchesExactSeekAndIgnoresReplacedOrStaleResults() async throws {
        _ = NSApplication.shared
        let selection = try track(subtitles)
        var current: ScenePlayback? = playback(selection)
        var commands: [Command] = []
        let model = ScenesModel(readPlayback: { current }, send: { commands.append($0); return true },
                                refine: { _, _ in .unavailable })
        let panel = ScenesWindow(model: model)
        defer { panel.close() }
        model.query = "cancel the trip"
        model.search()
        await model.work?.value
        XCTAssertTrue(model.detail.contains("Word search only"))
        let hit = try XCTUnwrap(panel.model.citations.first)
        let revision = model.revision
        model.recap()
        await model.work?.value
        XCTAssertFalse(model.jump(to: hit, revision: revision))
        XCTAssertEqual(model.citations.count, 3)
        let last = try XCTUnwrap(model.citations.last)
        XCTAssertTrue(model.jump(to: last, revision: model.revision))
        XCTAssertEqual(commands, [.seek(seconds: 5.5, mode: .absolute, precision: .exact)])
        model.recap()
        await model.work?.value
        current = playback(selection, delay: 1)
        XCTAssertFalse(model.jump(to: last, revision: model.revision))
        XCTAssertTrue(model.citations.isEmpty)
        XCTAssertEqual(commands.count, 1)
        current = nil
        model.refresh()
        XCTAssertFalse(model.canRead)
        XCTAssertEqual(model.query, "")
    }

    @MainActor
    func testInFlightResultCannotSurviveSourceReplacementAndResumeOffersReplay() async throws {
        let first = try track(subtitles)
        let second = try track(subtitles)
        var current = playback(first)
        var commands: [Command] = []
        let model = ScenesModel(readPlayback: { current }, send: { commands.append($0); return true },
                                refine: { _, _ in .unavailable })
        model.query = "trip"
        model.search()
        let old = model.work
        current = playback(second, position: 93, since: 93, segment: 2)
        model.refresh()
        await old?.value
        XCTAssertTrue(model.citations.isEmpty)
        XCTAssertFalse(model.isBusy)
        model.recap()
        XCTAssertTrue(model.canReplay)
        XCTAssertTrue(model.goBack())
        XCTAssertEqual(commands, [.seek(seconds: 63, mode: .absolute, precision: .exact)])
    }

    @MainActor
    func testPrimaryTrackIsRecheckedBeforePublishingEvenIfTheNextBatchHasNotArrived() async throws {
        let current = try playback(track(subtitles))
        var selected: SceneSelection? = current.selection
        let model = ScenesModel(readPlayback: { current }, send: { _ in XCTFail("Unexpected jump"); return false },
                                verify: { selected == $0 }, refine: { _, _ in .unavailable })
        model.query = "trip"
        model.search()
        let inFlight = try XCTUnwrap(model.work)
        selected = nil
        await inFlight.value
        XCTAssertTrue(model.citations.isEmpty)
        XCTAssertFalse(model.isBusy)
        XCTAssertEqual(model.query, "")
    }
}
