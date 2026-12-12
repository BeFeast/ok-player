import AppKit
import XCTest
@testable import OKPlayerShell

final class PlayerChromeTests: XCTestCase {
    @MainActor
    func testTrackPickerFollowsTheWindowWhilePlaybackStaysDark() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 460),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let tracks = TrackPanel()
        let transport = TransportOverlay()
        let root = try XCTUnwrap(window.contentView)
        root.addSubview(transport)
        root.addSubview(tracks)
        for name in [NSAppearance.Name.darkAqua, .aqua, .darkAqua] {
            window.appearance = NSAppearance(named: name)
            tracks.update(kind: .audio, tracks: nil)
            tracks.isHidden = false
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(tracks.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]), name)
            XCTAssertEqual(transport.panel.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]), .darkAqua)
            XCTAssertTrue(tracks.showsEmptyAudio)
            // System window colours can contain translucent white in Dark Aqua.
            // The panel tint itself must stay on the correct side of the text.
            var resolved: NSColor?
            tracks.effectiveAppearance.performAsCurrentDrawingAppearance {
                resolved = tracks.fill.usingColorSpace(.sRGB)
            }
            let tint = try XCTUnwrap(resolved)
            XCTAssertGreaterThanOrEqual(tint.alphaComponent, 0.6)
            if name == .darkAqua {
                XCTAssertLessThan(tint.brightnessComponent, 0.3)
            } else {
                XCTAssertGreaterThan(tint.brightnessComponent, 0.85)
            }
        }
    }

    @MainActor
    func testAllPrimaryCommandsKeepTheirSymbolsAndShortcutTargets() throws {
        _ = NSApplication.shared
        let chord = MenuKeyEquivalent(key: "o", modifiers: .command)
        let item = NSMenuItem.playerCommand("open-file", title: "Open…", keyEquivalent: chord)
        XCTAssertNotNil(item.image)
        XCTAssertEqual(item.playerCommandID, "open-file")
        XCTAssertEqual(item.keyEquivalent, "o")
        XCTAssertEqual(item.keyEquivalentModifierMask, .command)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 510),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = try XCTUnwrap(window.contentView)
        let popover = CommandPopover(commands: PlayerCommands())
        let ids = ["play-pause", "audio-track", "subtitles", "chapters-up-next", "save-frame", "fullscreen"]
        let registry = try MenuFixtures.registry()
        let entries = try ids.map { id in
            CommandSurfaceEntry.command(row: try XCTUnwrap(registry.first { $0.id == id }))
        }
        popover.install(in: host)
        popover.query = { _, _ in CommandSurface(entries: entries, preferredWidth: 340, maxHeight: 480) }
        XCTAssertTrue(popover.show())
        defer { popover.dismiss() }
        for id in ids {
            let row = try XCTUnwrap(popover.commandButton(for: id))
            let symbol = try XCTUnwrap(row.subviews.compactMap { $0 as? NSImageView }.first { $0.image != nil })
            row.layoutSubtreeIfNeeded()
            XCTAssertGreaterThanOrEqual(row.bounds.height, 26)
            XCTAssertLessThanOrEqual(row.bounds.height, 32)
            XCTAssertTrue(row.hitTest(row.convert(NSPoint(x: symbol.frame.midX, y: symbol.frame.midY),
                                                  to: row.superview)) === row)
        }
    }

    @MainActor
    func testGoToTimeSheetUsesOneTitleAndKeepsTheTimeEditable() throws {
        _ = NSApplication.shared
        let sheet = GoToTimePanel(initialText: "00:01", hintText: "00:00–01:00", onSubmit: { _ in .jumped(target: 1, readout: "00:01") })
        XCTAssertEqual(sheet.window.titleVisibility, .hidden)
        XCTAssertEqual(sheet.timeField.controlSize, .large)
        XCTAssertTrue(sheet.timeField.isEditable)
        XCTAssertEqual(sheet.timeField.stringValue, "00:01")
        XCTAssertEqual(sheet.goButton.keyEquivalent, "\r")
        XCTAssertTrue(sheet.goButton.isBordered)
        XCTAssertEqual(sheet.cancelButton.keyEquivalent, "\u{1b}")
    }
}
