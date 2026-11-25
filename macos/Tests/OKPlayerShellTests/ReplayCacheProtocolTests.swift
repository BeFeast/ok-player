import AppKit
import XCTest
@testable import OKPlayerShell

final class ReplayCacheProtocolTests: XCTestCase {
    static let covered = [
        "command-set-enabled.json",
        "command-set-limit.json",
        "command-cancel-download.json",
        "command-clear.json",
        "query-replay-cache.json",
        "query-reply-replay-cache.json",
        "event-replay-cache-changed.json",
    ]

    func testReplayCacheGoldenFixturesRoundTrip() throws {
        let commands: [String: Command] = [
            "replay_cache/command-set-enabled.json": .replayCache(action: .setEnabled(enabled: false)),
            "replay_cache/command-set-limit.json": .replayCache(action: .setLimit(maxBytes: 1_073_741_824)),
            "replay_cache/command-cancel-download.json": .replayCache(action: .cancelDownload),
            "replay_cache/command-clear.json": .replayCache(action: .clear),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let query = QueryEnvelope(query: .replayCache)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "replay_cache/query-replay-cache.json"), query)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(query),
            try GoldenFixtures.object("replay_cache/query-replay-cache.json")
        )

        let reply = try GoldenFixtures.decode(QueryReply.self, "replay_cache/query-reply-replay-cache.json")
        guard case .replayCache(let view) = reply.result else {
            return XCTFail("Expected replayCache reply")
        }
        XCTAssertTrue(view.enabled)
        XCTAssertFalse(view.privateSession)
        XCTAssertEqual(view.status, .ready)
        XCTAssertEqual(view.entryCount, 2)
        XCTAssertEqual(view.pinnedCount, 1)
        XCTAssertEqual(view.usedBytes, 1_048_576)
        XCTAssertEqual(view.capacityBytes, 5_368_709_120)
        XCTAssertEqual(view.activeSourceState, .playingCached)
        XCTAssertEqual(view.limitOptions.count, 4)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(reply),
            try GoldenFixtures.object("replay_cache/query-reply-replay-cache.json")
        )

        let batch = try GoldenFixtures.decode(EventBatch.self, "replay_cache/event-replay-cache-changed.json")
        XCTAssertEqual(batch.events, [.replayCacheChanged])
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(batch),
            try GoldenFixtures.object("replay_cache/event-replay-cache-changed.json")
        )
    }

    @MainActor
    func testReplayCacheSettingsPaneRendersStateAndFiresActions() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "replay_cache/query-reply-replay-cache.json")
        guard case .replayCache(let view) = reply.result else {
            return XCTFail("Expected replayCache fixture")
        }
        let pane = ReplayCacheSettingsPane(view: view)
        XCTAssertEqual(pane.enabledSwitch.state, .on)
        XCTAssertEqual(pane.statusBadgeLabel.stringValue, "Replay ready for History")
        XCTAssertEqual(pane.coverageLabel.stringValue, "Playing from replay cache")
        XCTAssertEqual(pane.usageLabel.stringValue, "1 MiB of 5 GiB · 2 items, 1 active")
        XCTAssertFalse(pane.cancelButton.isEnabled)
        XCTAssertEqual(pane.limitPopUp.selectedItem?.title, "5 GiB")

        var toggled: [Bool] = []
        var limits: [UInt64] = []
        var cancels = 0
        var clears = 0
        pane.onToggleEnabled = { toggled.append($0) }
        pane.onSelectLimit = { limits.append($0) }
        pane.onCancelDownload = { cancels += 1 }
        pane.onClearCache = { clears += 1 }

        pane.enabledSwitch.state = .off
        _ = NSApp.sendAction(pane.enabledSwitch.action!, to: pane.enabledSwitch.target, from: pane.enabledSwitch)
        pane.limitPopUp.selectItem(withTitle: "1 GiB")
        _ = NSApp.sendAction(pane.limitPopUp.action!, to: pane.limitPopUp.target, from: pane.limitPopUp)
        pane.clearButton.performClick(nil)

        var downloadingView = view
        downloadingView.status = .downloading
        downloadingView.statusLabel = "Saving replay — 40%"
        downloadingView.downloading = true
        downloadingView.downloadPercent = 40
        downloadingView.canCancel = true
        pane.show(downloadingView, problem: nil)
        XCTAssertTrue(pane.cancelButton.isEnabled)
        pane.cancelButton.performClick(nil)

        XCTAssertEqual(toggled, [false])
        XCTAssertEqual(limits, [1_073_741_824])
        XCTAssertEqual(clears, 1)
        XCTAssertEqual(cancels, 1)
    }
}
