import AppKit
import XCTest
@testable import OKPlayerShell

final class PlayerChromeTests: XCTestCase {
    func testVideoNavigationContrastOverBlackAndWhiteFrames() throws {
        // Bound the sRGB composite even if the blur contributes no contrast.
        func linear(_ value: Double) -> Double {
            value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
        }
        for dark in [false, true] {
            let tint = try XCTUnwrap(VideoNavigation.controlTint(dark: dark).usingColorSpace(.sRGB))
            let alpha = Double(tint.alphaComponent)
            XCTAssertLessThan(alpha, 1)
            let ink = dark ? 1.0 : 0.0
            for frame in [0.0, 1.0] {
                let background = linear(Double(tint.redComponent) * alpha + frame * (1 - alpha))
                XCTAssertGreaterThanOrEqual((max(ink, background) + 0.05) / (min(ink, background) + 0.05), 4.5)
            }
        }
    }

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
        transport.frame = root.bounds
        root.addSubview(transport)
        tracks.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(tracks)
        NSLayoutConstraint.activate([
            tracks.centerXAnchor.constraint(equalTo: root.centerXAnchor),
            tracks.bottomAnchor.constraint(equalTo: transport.panel.topAnchor, constant: -4),
        ])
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
    func testPlaybackCommandsShareOneRowAndStayIndividuallyClickable() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 510),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = try XCTUnwrap(window.contentView)
        let popover = CommandPopover(commands: PlayerCommands())
        let ids = ["play-pause", "subtitles", "audio-track", "chapters-up-next", "save-frame", "fullscreen"]
        let registry = try MenuFixtures.registry()
        let entries = try ids.map { id in
            CommandSurfaceEntry.command(row: try XCTUnwrap(registry.first { $0.id == id }))
        }
        popover.install(in: host)
        popover.query = { _, _ in CommandSurface(entries: entries, preferredWidth: 340, maxHeight: 480) }
        XCTAssertTrue(popover.show())
        defer { popover.dismiss() }
        host.layoutSubtreeIfNeeded()
        let search = try XCTUnwrap(popover.subviews.compactMap { $0 as? NSSearchField }.first)
        XCTAssertTrue(search.isBezeled)
        XCTAssertTrue(popover.bounds.contains(search.frame))
        let buttons = try ids.map { try XCTUnwrap(popover.commandButton(for: $0)) }
        for (index, button) in buttons.enumerated() {
            XCTAssertEqual(button.frame.midY, buttons[0].frame.midY)
            XCTAssertGreaterThanOrEqual(button.frame.width, 62)
            if index > 0 { XCTAssertGreaterThanOrEqual(button.frame.minX, buttons[index - 1].frame.maxX + 3.99) }
            let label = try XCTUnwrap(button.subviews.compactMap { $0 as? NSImageView }.first { $0.image != nil })
            let point = NSPoint(x: label.frame.midX, y: label.frame.midY)
            XCTAssertTrue(button.hitTest(button.convert(point, to: button.superview)) === button)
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
