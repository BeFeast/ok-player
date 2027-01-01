import AppKit
import XCTest
@testable import OKPlayerShell

final class SkipIntroTests: XCTestCase {
    private func key(_ code: UInt16, _ flags: NSEvent.ModifierFlags = [], repeats: Bool = false) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                                       windowNumber: 0, context: nil, characters: "\r",
                                       charactersIgnoringModifiers: "\r", isARepeat: repeats, keyCode: code))
    }

    private func layer(_ size: NSSize = NSSize(width: 1280, height: 720))
        -> (SkipIntroLayer, root: NSView, controls: NSView) {
        let root = NSView(frame: NSRect(origin: .zero, size: size))
        let osc = NSView(frame: root.bounds), controls = NSView(frame: NSRect(x: 16, y: 14, width: 1248, height: 104))
        root.addSubview(osc)
        osc.addSubview(controls)
        let layer = SkipIntroLayer()
        layer.install(in: root, above: osc, controls: controls)
        return (layer, root, controls)
    }

    func testItIsThereOnlyWhileTheCoreOffersIt() {
        let (layer, _, _) = layer()
        XCTAssertTrue(layer.button.isHidden)
        layer.offered = true
        XCTAssertFalse(layer.button.isHidden)
        layer.offered = false
        XCTAssertTrue(layer.button.isHidden)
    }

    func testItStaysWithTheControlsHiddenAndClearOfThemWhenTheyCome() {
        let (layer, root, controls) = layer()
        layer.offered = true
        root.layoutSubtreeIfNeeded()
        // Three lines of subtitles at their ordinary size reach up to a quarter of the picture.
        XCTAssertEqual(layer.button.frame.minY, 180)
        XCTAssertEqual(layer.button.frame.maxX, 1280 - 24)
        layer.controlsChanged(shown: true)
        root.layoutSubtreeIfNeeded()
        XCTAssertFalse(layer.button.isHidden)
        XCTAssertGreaterThan(layer.button.frame.minY, controls.frame.maxY + 100)
    }

    func testASidePanelMovesItAndASmallWindowHasNoRoom() {
        let (layer, root, _) = layer()
        layer.offered = true
        layer.panelWidth = 366
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(layer.button.frame.maxX, 1280 - 366 - 24)
        XCTAssertNil(SkipIntroPlace(window: NSSize(width: 500, height: 400), controls: nil, panel: 366))
        XCTAssertNil(SkipIntroPlace(window: NSSize(width: 480, height: 180), controls: 118, panel: 0))
        root.setFrameSize(NSSize(width: 500, height: 400))
        XCTAssertTrue(layer.button.isHidden)
        root.setFrameSize(NSSize(width: 1280, height: 720))
        XCTAssertFalse(layer.button.isHidden)
        layer.allowed = false
        XCTAssertTrue(layer.button.isHidden)
    }

    func testOnePressByMouseOrReturnSkipsOnce() throws {
        let (layer, _, _) = layer()
        var skips = 0
        layer.button.onSkip = { skips += 1 }
        XCTAssertFalse(layer.button.handleKey(try key(36), focus: nil), "nothing is offered")
        layer.button.performClick(nil)
        XCTAssertEqual(skips, 0)
        layer.offered = true
        layer.button.performClick(nil)
        XCTAssertEqual(skips, 1)
        XCTAssertTrue(layer.button.acceptsFirstMouse(for: nil))
        let video = NSView()
        layer.button.video = video
        XCTAssertTrue(layer.button.handleKey(try key(36), focus: video))
        XCTAssertTrue(layer.button.handleKey(try key(76), focus: layer.button))
        XCTAssertEqual(skips, 3)
        // Held down it does not press again, and the key goes nowhere else.
        XCTAssertTrue(layer.button.handleKey(try key(36, repeats: true), focus: nil))
        XCTAssertEqual(skips, 3)
    }

    func testReturnBelongsToAFocusedControlAndWithACommandKeyToTheMenus() throws {
        let (layer, _, _) = layer()
        layer.button.onSkip = { XCTFail("skipped") }
        layer.offered = true
        for other in [NSButton(), NSTextView(), NSTableView(), NSView()] {
            XCTAssertFalse(layer.button.handleKey(try key(36), focus: other), "\(other)")
        }
        XCTAssertFalse(layer.button.handleKey(try key(36, .command), focus: nil))
        XCTAssertFalse(layer.button.handleKey(try key(49), focus: nil))
    }

    /// The real way of a key through the window. Settings let the viewer give Return to any command.
    func testReturnThatTheViewerGaveToACommandRunsTheCommand() throws {
        _ = NSApplication.shared
        let window = PlayerWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
                                  styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView), osc = NSView(frame: root.bounds)
        root.addSubview(osc)
        let layer = SkipIntroLayer()
        layer.install(in: root, above: osc, controls: NSView())
        layer.offered = true
        var skips = 0, commands: [Command] = []
        layer.button.onSkip = { skips += 1 }
        let player = PlayerCommands()
        let playPause = RegistryCommand(id: "play-pause", group: .playbackNavigation, menu: .playback,
                                        label: "Play / Pause", available: true, enabled: true, checked: false)
        player.connect(session: { commands.append($0); return .applied }, registry: { _ in [playPause] },
                       keys: ShortcutKeyMap(table: [], repeating: []))
        let router = PlayerInputRouter(commands: player, context: CommandPopover(commands: player))
        window.inputRouter = router
        window.onPlayerInput = { [weak window] in layer.button.handleKey($0, focus: window?.firstResponder) }

        window.sendEvent(try key(36))
        XCTAssertEqual(skips, 1)
        XCTAssertEqual(commands, [])

        player.replaceShortcuts([ShortcutRow(action: "play-pause", label: "Play / Pause", command: "play-pause",
                                             primary: ShortcutChord(key: "Return", modifiers: ShortcutModifiers(),
                                                                    label: "Return"))])
        window.sendEvent(try key(36))
        XCTAssertEqual(skips, 1, "the viewer's own key comes first")
        XCTAssertEqual(commands, [.invokeCommand(id: "play-pause")])
    }
}
