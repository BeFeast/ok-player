import AppKit
import XCTest
@testable import OKPlayerShell

final class ShortcutsSettingsTests: XCTestCase {
    func testHostedShortcutsVerificationRecognizesTheNegativeControl() throws {
        let arguments = [
            "--verify-scenario=settings-shortcuts.json", "--verify-fixture=movie.mp4",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=dark",
            "--verify-phase=edit",
        ]
        XCTAssertEqual(try XCTUnwrap(VerificationOptions(arguments: arguments)).control, "none")
        let control = try XCTUnwrap(VerificationOptions(arguments: arguments + ["--verify-negative-control"]))
        XCTAssertEqual(control.control, "shortcut_menu_refresh_disabled")
        XCTAssertEqual(control.phase, "edit")
    }

    func testPlaybackSettleWaitsForTheEngineClockAfterAnOptimisticResume() {
        var settle = PlaybackSettle(target: .playing)
        // The optimistic resume alone is only the anchor.
        XCTAssertFalse(settle.observe(status: .playing, timePos: 4.0, swaps: 10, now: 0))
        // A late pause echo of the earlier toggle (#1290) restarts the measurement.
        XCTAssertFalse(settle.observe(status: .paused, timePos: 4.0, swaps: 10, now: 0.1))
        XCTAssertFalse(settle.observe(status: .playing, timePos: 4.0, swaps: 10, now: 0.2))
        // The clock must advance and new frames must swap.
        XCTAssertFalse(settle.observe(status: .playing, timePos: 4.3, swaps: 11, now: 0.5))
        XCTAssertFalse(settle.observe(status: .playing, timePos: 4.1, swaps: 14, now: 0.6))
        XCTAssertTrue(settle.observe(status: .playing, timePos: 4.3, swaps: 14, now: 0.8))
    }

    func testPlaybackSettleNeedsAStillClockForPause() {
        var settle = PlaybackSettle(target: .paused)
        XCTAssertFalse(settle.observe(status: .paused, timePos: 2.0, swaps: 5, now: 0))
        // The engine has not applied the pause yet: the clock still moves.
        XCTAssertFalse(settle.observe(status: .paused, timePos: 2.1, swaps: 6, now: 0.4))
        XCTAssertFalse(settle.observe(status: .paused, timePos: 2.1, swaps: 6, now: 0.8))
        XCTAssertTrue(settle.observe(status: .paused, timePos: 2.1, swaps: 6, now: 1.0))
        // Any other status or a missing clock never settles.
        var missing = PlaybackSettle(target: .paused)
        XCTAssertFalse(missing.observe(status: .paused, timePos: nil, swaps: 0, now: 0))
        XCTAssertFalse(missing.observe(status: .paused, timePos: nil, swaps: 0, now: 5))
        XCTAssertFalse(missing.observe(status: .playing, timePos: 1, swaps: 0, now: 6))
    }

    @MainActor
    func testRecorderRetainsRejectedBindingAndUpdatesExistingMenuItemOnRetry() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-shortcuts-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            mpvOptions: [MpvOption(name: "vo", value: "null"), MpvOption(name: "ao", value: "null")],
            shellCommands: ["open-file", "media-info"]))
        defer { client.close() }

        let commands = PlayerCommands()
        guard case .shortcutTable(let rows)? = client.query(.shortcutTable) else {
            return XCTFail("Missing default shortcut table")
        }
        commands.connect(session: { client.dispatch($0) }, registry: { fullscreen in
            guard case .commandRegistry(let rows)? = client.query(.commandRegistry(fullscreen: fullscreen)) else {
                return []
            }
            return rows
        }, keys: ShortcutKeyMap(table: rows))
        let history = HistoryIntegration(
            session: HistorySessionLink(query: { client.query($0) }, dispatch: { client.dispatch($0) }),
            open: { _, _ in }, openFile: {})
        let historyItem = history.makeMenuItem()
        let menuBar = MenuBar(commands: commands, openRecent: nil, history: historyItem)
        menuBar.rebuild()
        let menu = try XCTUnwrap(menuBar.menus[.file])
        let openFile = try XCTUnwrap(menu.items.first { $0.playerCommandID == "open-file" })
        let mediaInfo = try XCTUnwrap(menu.items.first { $0.playerCommandID == "media-info" })
        XCTAssertEqual(openFile.keyEquivalent, "o")
        XCTAssertEqual(mediaInfo.keyEquivalent, "i")
        XCTAssertEqual(mediaInfo.keyEquivalentModifierMask, .command)

        let settings = PlayerSettings()
        settings.onShortcutsChanged = { rows in
            commands.replaceShortcuts(rows)
            menuBar.refreshShortcuts()
        }
        settings.connect(client)
        settings.show(page: .shortcuts, rememberFrame: false)
        defer { settings.close() }
        let window = try XCTUnwrap(settings.window)
        let pane = try XCTUnwrap(window.shortcutsPane)
        let primary = try XCTUnwrap(pane.recordButton(for: "open-file", slot: .primary))
        let mediaInfoPrimary = try XCTUnwrap(pane.recordButton(for: "media-info", slot: .primary))
        XCTAssertEqual(mediaInfoPrimary.title, "⌘I")
        func record(_ character: String, code: UInt16, modifiers: NSEvent.ModifierFlags = []) throws {
            let event = try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0,
                windowNumber: window.windowNumber, context: nil, characters: character,
                charactersIgnoringModifiers: character, isARepeat: false, keyCode: code))
            window.sendEvent(event)
        }

        primary.performClick(nil)
        XCTAssertTrue(window.firstResponder === primary)
        try record("y", code: 16, modifiers: .command)
        XCTAssertEqual(pane.rowProblem(for: "open-file"), "Cmd+Y is reserved by the History command.")
        XCTAssertEqual(openFile.keyEquivalent, "o")
        XCTAssertEqual(historyItem.keyEquivalent, "y")
        XCTAssertEqual(historyItem.keyEquivalentModifierMask, .command)
        try record("m", code: 46)
        XCTAssertEqual(primary.title, "Press keys")
        XCTAssertTrue(pane.rowProblem(for: "open-file")?.contains("Mute already uses M") == true)
        XCTAssertEqual(openFile.keyEquivalent, "o")
        try record("r", code: 15, modifiers: .command)
        XCTAssertNil(pane.rowProblem(for: "open-file"))
        XCTAssertEqual(primary.title, "⌘R")
        XCTAssertEqual(openFile.keyEquivalent, "r")
        XCTAssertEqual(openFile.keyEquivalentModifierMask, .command)
        XCTAssertEqual(mediaInfoPrimary.title, "⌘I")
        XCTAssertEqual(mediaInfo.keyEquivalent, "i")

        primary.performClick(nil)
        try record("\u{1b}", code: 53)
        XCTAssertEqual(primary.title, "⌘R")
        try XCTUnwrap(pane.resetButton(for: "open-file")).performClick(nil)
        XCTAssertEqual(openFile.keyEquivalent, "o")
        XCTAssertEqual(primary.title, "⌘O")

        let playback = try XCTUnwrap(menuBar.menus[.playback])
        let playPause = try XCTUnwrap(playback.items.first { $0.playerCommandID == "play-pause" })
        try XCTUnwrap(pane.recordButton(for: "play-pause", slot: .primary)).performClick(nil)
        try record("r", code: 15, modifiers: .command)
        XCTAssertEqual(playPause.keyEquivalent, "r")
        XCTAssertEqual(playPause.keyEquivalentModifierMask, .command)
    }

    @MainActor
    func testResetAllAsksBeforeItChangesAnyShortcut() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let pane = ShortcutsSettingsPane(rows: [])
        window.contentView = pane
        var edits: [ShortcutEdit] = []
        pane.onEdit = { edits.append($0) }
        var questions: [NSAlert] = []
        var answer: ((NSApplication.ModalResponse) -> Void)?
        pane.answerReset = { alert, done in
            questions.append(alert)
            answer = done
        }

        pane.resetAllButton.performClick(nil)
        XCTAssertEqual(edits, [])
        let question = try XCTUnwrap(questions.first)
        XCTAssertEqual(question.messageText, "Reset all shortcuts?")
        XCTAssertEqual(question.informativeText, "Every shortcut goes back to its default.")
        XCTAssertEqual(question.buttons.map(\.title), ["Cancel", "Reset All"])
        XCTAssertTrue(question.buttons[1].hasDestructiveAction)
        pane.resetAllButton.performClick(nil)
        XCTAssertEqual(questions.count, 1, "asked once at a time")
        try XCTUnwrap(answer)(.alertFirstButtonReturn)
        XCTAssertEqual(edits, [], "Cancel keeps every shortcut")

        pane.resetAllButton.performClick(nil)
        XCTAssertEqual(questions.count, 2)
        try XCTUnwrap(answer)(.alertSecondButtonReturn)
        XCTAssertEqual(edits, [.resetAll])
    }
}
