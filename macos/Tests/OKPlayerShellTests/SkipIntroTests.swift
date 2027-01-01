import AppKit
import XCTest
@testable import OKPlayerShell

final class SkipIntroTests: XCTestCase {
    override func setUp() {
        super.setUp()
        _ = NSApplication.shared // it delivers the action of a click
    }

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
        layer.ask = { _, seconds, _, _ in seconds < 90 ? 90.5 : -1 }
        return (layer, root, controls)
    }

    private func at(_ seconds: Double, _ status: Status = .playing, _ location: String = "okpjellyfin://a/Film",
                    length: Double? = 1400) -> SessionSnapshot {
        SessionSnapshot(status: status, source: MediaSource(kind: .url, location: location),
                        timePos: seconds, duration: length)
    }

    func testItIsThereOnlyWhileTheCoreOffersIt() {
        let (layer, _, _) = layer()
        XCTAssertTrue(layer.button.isHidden)
        layer.sessionChanged(at(40))
        XCTAssertFalse(layer.button.isHidden)
        layer.sessionChanged(at(95))
        XCTAssertTrue(layer.button.isHidden)
    }

    func testItStaysInOnePlaceClearOfSubtitlesAndControlsWhetherTheyAreShownOrNot() {
        let (layer, root, controls) = layer()
        layer.sessionChanged(at(40))
        root.layoutSubtreeIfNeeded()
        let frame = layer.button.frame
        // Two raised lines end about 100 points above the controls, three others at a quarter of the picture.
        XCTAssertGreaterThan(frame.minY, controls.frame.maxY + 100)
        XCTAssertGreaterThan(frame.minY, 180)
        XCTAssertEqual(frame.maxX, 1280 - 24)
        for hidden in [true, false, true] {
            controls.isHidden = hidden
            layer.sessionChanged(at(41))
            root.layoutSubtreeIfNeeded()
            XCTAssertFalse(layer.button.isHidden)
            XCTAssertEqual(layer.button.frame, frame, "the pointer is on its way to it, or on it")
        }
    }

    /// Half of a small window: there is no room beside the panel, and nothing to press under it.
    func testAPanelThatLeavesNoRoomTakesTheButtonAndItsKeyAway() throws {
        let (layer, root, controls) = layer(NSSize(width: 360, height: 400))
        controls.frame = NSRect(x: 8, y: 14, width: 344, height: 104)
        let panel = NSView(frame: NSRect(x: 360 - 14 - 194, y: 100, width: 194, height: 290))
        root.addSubview(panel)
        layer.sidePanels = { [panel] }
        layer.sessionChanged(at(40))
        XCTAssertTrue(layer.button.isHidden)
        XCTAssertFalse(layer.button.handleKey(try key(36), focus: nil))
        panel.isHidden = true
        layer.update()
        XCTAssertFalse(layer.button.isHidden)
    }

    /// The first click takes the button away, and the second would be one on the video: full screen.
    func testTheRestOfADoubleClickDoesNotReachTheVideo() throws {
        _ = NSApplication.shared
        let window = PlayerWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
                                  styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView), osc = NSView(frame: root.bounds)
        root.addSubview(osc)
        let layer = SkipIntroLayer()
        layer.ask = { _, _, _, _ in 90.5 }
        layer.install(in: root, above: osc, controls: NSView())
        layer.sessionChanged(at(40))
        var skips = 0, reached: [Int] = []
        layer.dispatch = { _ in skips += 1 }
        window.onPlayerInput = { event in
            if layer.button.takesRestOfClick(event) { return true }
            reached.append(event.clickCount)
            return true
        }
        func send(_ type: NSEvent.EventType, _ count: Int) throws {
            window.sendEvent(try XCTUnwrap(NSEvent.mouseEvent(
                with: type, location: NSPoint(x: 20, y: 20), modifierFlags: [], timestamp: 0,
                windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: count, pressure: 1)))
        }
        try send(.leftMouseDown, 2)
        XCTAssertEqual(reached, [2], "a double click of the video is its own")
        layer.button.pressedByMouse()
        XCTAssertEqual(skips, 1)
        for (type, count) in [(NSEvent.EventType.leftMouseDown, 2), (.leftMouseUp, 2), (.leftMouseDown, 3)] {
            try send(type, count)
        }
        XCTAssertEqual(reached, [2])
        try send(.leftMouseDown, 1)
        try send(.leftMouseDown, 2)
        XCTAssertEqual(reached, [2, 1, 2], "the next click is an ordinary one again")
        XCTAssertEqual(skips, 1)
    }

    func testItIsAskedOnlyForAnOpenJellyfinFilm() {
        let (layer, _, _) = layer()
        for none in [at(40, .opening), at(40, .ended), at(40, .playing, "https://a/film.mkv"), SessionSnapshot()] {
            layer.ask = { _, _, _, _ in XCTFail("asked"); return 90.5 }
            layer.sessionChanged(none)
            XCTAssertTrue(layer.button.isHidden)
        }
        var length = -1.0
        layer.ask = { _, _, told, _ in length = told; return -1 }
        layer.sessionChanged(at(40, .paused, length: nil))
        XCTAssertEqual(length, 0, "an unknown length is told as 0")
    }

    func testMarksThatComeLateShowTheButtonWhileTheFilmIsPaused() {
        let (layer, _, _) = layer()
        var answer = -1.0
        layer.ask = { _, _, _, _ in answer }
        layer.sessionChanged(at(40, .paused))
        XCTAssertTrue(layer.button.isHidden)
        answer = 90.5
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.6))
        XCTAssertFalse(layer.button.isHidden)
    }

    func testAPressGoesExactlyWhereTheCoreSaysAndNowhereWithoutAnAnswer() {
        let (layer, _, _) = layer()
        var commands: [Command] = [], presses = 0
        layer.dispatch = { commands.append($0) }
        layer.ask = { _, _, _, pressed in if pressed { presses += 1 }; return 90.5 }
        layer.sessionChanged(at(40))
        layer.button.performClick(nil)
        XCTAssertEqual(commands, [.seek(seconds: 90.5, mode: .absolute, precision: .exact)])
        XCTAssertEqual(presses, 1)
        layer.ask = { _, _, _, pressed in pressed ? -1 : 90.5 }
        layer.sessionChanged(at(41))
        layer.button.performClick(nil)
        XCTAssertEqual(commands.count, 1)
    }

    func testASidePanelMovesItAndASmallWindowHasNoRoom() {
        let (layer, root, _) = layer()
        layer.sessionChanged(at(40))
        let panel = NSView(frame: NSRect(x: 1280 - 366, y: 100, width: 352, height: 500))
        root.addSubview(panel)
        layer.sidePanels = { [panel] }
        layer.update()
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(layer.button.frame.maxX, 1280 - 366 - 24)
        XCTAssertNil(SkipIntroPlace(window: NSSize(width: 500, height: 400), controls: 118, panel: 366))
        XCTAssertNil(SkipIntroPlace(window: NSSize(width: 480, height: 180), controls: 118, panel: 0))
        panel.setFrameOrigin(NSPoint(x: 500 - 366, y: 100))
        root.setFrameSize(NSSize(width: 500, height: 400))
        XCTAssertTrue(layer.button.isHidden)
        panel.setFrameOrigin(NSPoint(x: 1280 - 366, y: 100))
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
        layer.sessionChanged(at(40))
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
        layer.sessionChanged(at(40))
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
        layer.ask = { _, _, _, _ in 90.5 }
        layer.install(in: root, above: osc, controls: NSView())
        layer.sessionChanged(at(40))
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
        window.isQuietKey = { [weak window] in layer.button.wants($0, focus: window?.firstResponder) }
        var reported = 0
        window.onKeyDown = { reported += 1 }

        window.sendEvent(try key(36))
        XCTAssertEqual(skips, 1)
        XCTAssertEqual(commands, [])
        XCTAssertEqual(reported, 0, "the controls stay hidden")

        player.replaceShortcuts([ShortcutRow(action: "play-pause", label: "Play / Pause", command: "play-pause",
                                             primary: ShortcutChord(key: "Return", modifiers: ShortcutModifiers(),
                                                                    label: "Return"))])
        window.sendEvent(try key(36))
        XCTAssertEqual(skips, 1, "the viewer's own key comes first")
        XCTAssertEqual(commands, [.invokeCommand(id: "play-pause")])
        XCTAssertEqual(reported, 1, "a shortcut brings up the controls as before")
    }

    /// The press takes the button away, and the key may still be down.
    func testReturnSkipsWithoutTheControlsAndOtherKeysBringThemUp() throws {
        let window = PlayerWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 720),
                                  styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView), osc = NSView(frame: root.bounds)
        root.addSubview(osc)
        let layer = SkipIntroLayer()
        layer.ask = { _, seconds, _, _ in seconds < 90 ? 90.5 : -1 }
        layer.install(in: root, above: osc, controls: NSView())
        var seeks = 0, reported = 0, taken = true
        layer.dispatch = { _ in seeks += 1 }
        window.onPlayerInput = { [weak window] in
            taken && layer.button.handleKey($0, focus: window?.firstResponder)
        }
        window.isQuietKey = { [weak window] in layer.button.wants($0, focus: window?.firstResponder) }
        window.onKeyDown = { reported += 1 }

        layer.sessionChanged(at(40))
        window.sendEvent(try key(49))
        XCTAssertEqual(reported, 1, "another key")
        window.sendEvent(try key(36))
        XCTAssertTrue(layer.button.isHidden)
        window.sendEvent(try key(36, repeats: true))
        XCTAssertEqual(seeks, 1)
        XCTAssertEqual(reported, 1, "neither the press nor its repeats")

        window.sendEvent(try key(36))
        XCTAssertEqual(reported, 2, "with nothing to skip it is a key like the others")
        window.sendEvent(try key(36, repeats: true))
        XCTAssertEqual(reported, 3)

        layer.sessionChanged(at(40))
        taken = false
        window.sendEvent(try key(36))
        XCTAssertEqual(seeks, 1)
        XCTAssertEqual(reported, 4, "the button did not get it")
    }
}
