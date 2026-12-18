import AppKit
import XCTest
@testable import OKPlayerShell

final class SubtitleCueSyncTests: XCTestCase {
    func testSyncCommandsEncodeTheCueAndSourceWithoutSendingAPlayheadOrDelay() throws {
        let context = SubtitleCueContext(sourceGeneration: 9, trackId: 4)
        let commands: [(SubtitleAction, String)] = [
            (.syncCue(cueIndex: 17, context: context),
             #"{"sync_cue":{"cue_index":17,"context":{"source_generation":9,"track_id":4}}}"#),
            (.undoCueSync(context: context),
             #"{"undo_cue_sync":{"context":{"source_generation":9,"track_id":4}}}"#),
            (.driftAnchor(cueIndex: 17, context: context, first: false),
             #"{"drift_anchor":{"cue_index":17,"context":{"source_generation":9,"track_id":4},"first":false}}"#),
        ]
        for (action, json) in commands {
            let expected = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? NSDictionary)
            XCTAssertEqual(try GoldenFixtures.encodedObject(action), expected)
            XCTAssertEqual(try SessionJSON.makeDecoder().decode(SubtitleAction.self, from: Data(json.utf8)), action)
        }
    }

    @MainActor
    func testSearchLeavesThePlayerAvailableForSeekingBetweenAnchors() throws {
        _ = NSApplication.shared
        let host = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 800, height: 540),
                            styleMask: [.titled], backing: .buffered, defer: false)
        host.isReleasedWhenClosed = false
        defer { host.close() }
        let controls = TrackControls()
        controls.window = host
        controls.openSubtitleSearch()
        let panel = try XCTUnwrap(controls.searchPanel)
        XCTAssertNil(host.attachedSheet)
        XCTAssertTrue(panel.parent === host)
        panel.queryField.stringValue = "clock"
        controls.openSubtitleSearch()
        XCTAssertEqual(controls.searchPanel?.queryField.stringValue, "clock")
        panel.close()
        XCTAssertNil(controls.searchPanel)
        XCTAssertNil(panel.parent)
    }

    @MainActor
    func testDriftMarksTheChosenLinesAndNeverOverwritesAnExistingFile() throws {
        _ = NSApplication.shared
        let panel = SubtitleSearchPanel()
        let context = SubtitleCueContext(sourceGeneration: 4, trackId: 1)
        let hit = SubtitleCueMatchView(cueIndex: 27, context: context, startSeconds: 25,
                                      timestampLabel: "0:25", text: "My line")
        panel.performSearch = { _ in SubtitleSearchView(available: true, status: "1 matching cue", matches: [hit]) }
        let reply = try SessionJSON.makeDecoder().decode(
            SubtitleActionResult.self, from: Data(#"{"retimed_srt":{"text":"Corrected"}}"#.utf8)
        )
        let path = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".srt")
        defer { try? FileManager.default.removeItem(at: path) }
        panel.chooseCopy = { choose in choose(path) }
        var actions: [SubtitleAction] = []
        panel.performSync = { action in
            actions.append(action)
            if actions.count == 1 { return .done(message: "A marked", settings: .default) }
            return reply
        }
        panel.runSearch()
        let control = try XCTUnwrap(panel.anchorControls.first)
        control.a.performClick(nil)
        XCTAssertEqual(panel.statusLabel.stringValue, "A marked")
        XCTAssertFalse(FileManager.default.fileExists(atPath: path.path))
        control.b.performClick(nil)
        XCTAssertEqual(actions, [.driftAnchor(cueIndex: 27, context: context, first: true),
                                 .driftAnchor(cueIndex: 27, context: context, first: false)])
        XCTAssertEqual(try String(contentsOf: path, encoding: .utf8), "Corrected")
        try Data("Original".utf8).write(to: path)
        control.b.performClick(nil)
        XCTAssertEqual(try String(contentsOf: path, encoding: .utf8), "Original")
        XCTAssertTrue(panel.statusLabel.stringValue.contains("Could not save"))
    }

    @MainActor
    func testSyncTargetsTheChosenHitWithoutJumpingAndRepeatKeepsUndoAvailable() throws {
        _ = NSApplication.shared
        let panel = SubtitleSearchPanel()
        let context = SubtitleCueContext(sourceGeneration: 9, trackId: 4)
        let hits = [
            SubtitleCueMatchView(cueIndex: 5, context: context, startSeconds: 12,
                                 timestampLabel: "0:12", text: "Line one"),
            SubtitleCueMatchView(cueIndex: 17, context: context, startSeconds: 60,
                                 timestampLabel: "1:00", text: "Line two"),
        ]
        var actions: [SubtitleAction] = []
        var result = SubtitleActionResult.done(message: "Subtitle delay: +1500 ms", settings: .default)
        panel.performSearch = { _ in SubtitleSearchView(available: true, status: "2 matching cues", matches: hits) }
        panel.onSelectMatch = { _ in XCTFail("Sync must not seek") }
        panel.onClose = { XCTFail("Keep the panel open for undo") }
        panel.performSync = { action in
            actions.append(action)
            return result
        }
        panel.queryField.stringValue = "line"
        panel.runSearch()
        XCTAssertFalse(panel.undoSyncButton.isEnabled)
        XCTAssertEqual(panel.syncButtons.map(\.keyEquivalent), ["1", "2"])
        let second = try XCTUnwrap(panel.syncButtons.last)
        XCTAssertEqual(second.keyEquivalentModifierMask, .command)
        XCTAssertTrue(second.accessibilityLabel()?.contains("Line two") == true)
        second.performClick(nil)
        XCTAssertEqual(actions, [.syncCue(cueIndex: 17, context: context)])
        XCTAssertEqual(panel.statusLabel.stringValue, "Subtitle delay: +1500 ms")
        XCTAssertTrue(panel.undoSyncButton.isEnabled)

        result = .unchanged(message: "Subtitle delay: +1500 ms", settings: .default)
        second.performClick(nil)
        XCTAssertTrue(panel.undoSyncButton.isEnabled)
        result = .failed(message: "Delay refused")
        panel.undoSyncButton.performClick(nil)
        XCTAssertEqual(panel.statusLabel.stringValue, "Delay refused")
        XCTAssertTrue(panel.undoSyncButton.isEnabled)
        result = .done(message: "Subtitle delay: -250 ms", settings: .default)
        panel.undoSyncButton.performClick(nil)
        XCTAssertEqual(actions.last, .undoCueSync(context: context))
        XCTAssertFalse(panel.undoSyncButton.isEnabled)
        XCTAssertEqual(panel.statusLabel.stringValue, "Subtitle delay: -250 ms")
    }

    @MainActor
    func testReplacingSearchResultsDisarmsOldButtonsAndShowsStaleTrackRefusal() throws {
        _ = NSApplication.shared
        let panel = SubtitleSearchPanel()
        var hit = SubtitleCueMatchView(cueIndex: 1, context: SubtitleCueContext(sourceGeneration: 1, trackId: 2),
                                       startSeconds: 5, timestampLabel: "0:05", text: "First")
        panel.performSearch = { _ in SubtitleSearchView(available: true, status: "1 matching cue", matches: [hit]) }
        var actions: [SubtitleAction] = []
        panel.performSync = { action in
            actions.append(action)
            return .unavailable(message: "Search the current track again.")
        }
        panel.runSearch()
        let oldButton = try XCTUnwrap(panel.syncButtons.first)
        hit.context.sourceGeneration = 2
        hit.text = "Second"
        panel.runSearch()
        oldButton.performClick(nil)
        XCTAssertTrue(actions.isEmpty)
        try XCTUnwrap(panel.syncButtons.first).performClick(nil)
        XCTAssertEqual(actions, [.syncCue(cueIndex: 1, context: hit.context)])
        XCTAssertEqual(panel.statusLabel.stringValue, "Search the current track again.")
        XCTAssertFalse(panel.undoSyncButton.isEnabled)
    }
}
