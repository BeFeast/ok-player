import AppKit
import XCTest
@testable import OKPlayerShell

/// Exercise the window input hook and the actual AppKit view hierarchy without
/// ordering the window on screen or entering a button's modal tracking loop.
final class TransportIslandTests: XCTestCase {
    private var window: PlayerWindow!
    private var root: NSView!
    private var video: NSView!
    private var osc: TransportOverlay!
    private var timer: ManualHideTimer!
    private var commands: [Command] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 1190, height: 580)
        window = PlayerWindow(contentRect: frame, styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        root = try XCTUnwrap(window.contentView)
        video = NSView(frame: root.bounds)
        root.addSubview(video)
        timer = ManualHideTimer()
        osc = TransportOverlay(hideTimer: timer)
        osc.frame = root.bounds
        osc.focusReturn = video
        root.addSubview(osc)
        let reply = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = reply.result else { return XCTFail("Missing transport") }
        osc.query = { _ in view }
        osc.dispatch = { [unowned self] in self.commands.append($0) }
        window.onPlayerInput = { [unowned self] in self.osc.handleWindowInput($0) }
        show(.playing)
    }

    override func tearDown() {
        window?.close()
        super.tearDown()
    }

    private func show(_ status: Status) {
        osc.sessionChanged(SessionSnapshot(status: status, source: MediaSource(kind: .local, location: "film.mkv"),
                                           duration: 4000))
        root.layoutSubtreeIfNeeded()
        osc.panel.alphaValue = 1
        commands.removeAll()
    }

    // All test points use the panel's coordinates, including the ones outside it.
    private func hit(_ point: NSPoint) -> NSView? {
        root.hitTest(osc.panel.convert(point, to: root.superview))
    }

    private func center(_ control: NSView) -> NSPoint {
        control.convert(NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: osc.panel)
    }

    private func consumed(_ type: NSEvent.EventType, at point: NSPoint, count: Int = 1) throws -> Bool {
        let location = osc.panel.convert(point, to: nil)
        func make(_ at: NSPoint) throws -> NSEvent {
            try XCTUnwrap(NSEvent.mouseEvent(with: type, location: at, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 0, clickCount: count, pressure: type == .leftMouseUp ? 0 : 1))
        }
        var event = try make(location)
        if event.window == nil { event = try make(window.convertPoint(toScreen: location)) }
        var reachedBackground = false
        window.onBackgroundInput = { _ in reachedBackground = true; return true }
        defer { window.onBackgroundInput = nil }
        window.sendEvent(event)
        return !reachedBackground
    }

    func testGapsOwnTheWholeClickWhilePlayingAndPaused() throws {
        for width: CGFloat in [1190, 440] {
            window.setContentSize(NSSize(width: width, height: 360))
            video.frame = root.bounds
            osc.frame = root.bounds
            for status in [Status.playing, .paused] {
                show(status)
                let play = osc.playButton.frame
                let gaps = [
                    NSPoint(x: play.minX - 8, y: play.midY),
                    NSPoint(x: play.maxX + 8, y: play.midY),
                    NSPoint(x: play.midX, y: (play.maxY + osc.scrubber.frame.minY) / 2),
                    NSPoint(x: 4, y: osc.panel.bounds.midY),
                ]
                for point in gaps {
                    XCTAssertTrue(hit(point) === osc.panel, "Gap at \(point) at width \(width)")
                    XCTAssertTrue(try consumed(.leftMouseDown, at: point))
                    XCTAssertTrue(try consumed(.leftMouseUp, at: point))
                }
                XCTAssertTrue(commands.isEmpty)
            }
        }
    }

    func testFadeRetainsThePressUntilReleaseButFullyHiddenIslandLetsVideoThrough() throws {
        let gap = NSPoint(x: osc.playButton.frame.maxX + 8, y: osc.playButton.frame.midY)
        let outside = NSPoint(x: gap.x, y: osc.panel.bounds.maxY + 16)
        timer.elapse()
        XCTAssertFalse(osc.isRevealed)
        // Model a frame midway through the fade even with Reduce Motion on.
        osc.panel.alphaValue = 0.4
        XCTAssertTrue(hit(gap) === osc.panel)
        XCTAssertTrue(hit(outside) === video)
        XCTAssertTrue(try consumed(.leftMouseDown, at: gap))
        timer.elapse()
        osc.panel.alphaValue = 0
        XCTAssertTrue(try consumed(.leftMouseDragged, at: outside))
        XCTAssertTrue(try consumed(.leftMouseUp, at: outside))
        XCTAssertTrue(hit(gap) === video)
        XCTAssertFalse(try consumed(.leftMouseDown, at: gap))
        XCTAssertTrue(hit(gap) === video)
        XCTAssertFalse(try consumed(.leftMouseUp, at: gap))
        XCTAssertTrue(commands.isEmpty)
    }

    func testFirstPressRevealsVolumeWithoutStealingMuteOrPassingTheGapToVideo() throws {
        let mute = center(osc.muteButton)
        let gap = NSPoint(x: osc.muteButton.frame.maxX + 1, y: mute.y)
        let outside = NSPoint(x: mute.x, y: osc.panel.bounds.maxY + 16)
        for status in [Status.playing, .paused] {
            show(status)
            XCTAssertTrue(osc.volumeReadout.unit.isHidden)
            XCTAssertFalse(try consumed(.leftMouseDown, at: mute))
            XCTAssertFalse(osc.volumeReadout.unit.isHidden)
            XCTAssertFalse(try consumed(.leftMouseUp, at: mute))
            osc.muteButton.performClick(nil)
            XCTAssertTrue(try consumed(.leftMouseDown, at: gap, count: 2))
            XCTAssertTrue(try consumed(.leftMouseUp, at: outside, count: 2))
            XCTAssertTrue(osc.volumeReadout.unit.isHidden)
            XCTAssertFalse(try consumed(.leftMouseDown, at: outside))
            XCTAssertFalse(try consumed(.leftMouseUp, at: outside))
            XCTAssertEqual(commands, [.toggleMute])
        }
    }

    func testExactVolumeOwnsTheClickAcrossFieldEditorInstallation() throws {
        let field = osc.volumeReadout
        for target in [field, field.unit] as [NSView] {
            _ = try consumed(.mouseMoved, at: center(osc.volumeSlider))
            let point = center(target)
            XCTAssertTrue(hit(point) === target)
            XCTAssertTrue(try consumed(.leftMouseDown, at: point))
            let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
            XCTAssertEqual(editor.selectedRange(), NSRange(location: 0, length: (editor.string as NSString).length))
            XCTAssertTrue(try consumed(.leftMouseUp, at: point))
            XCTAssertTrue(window.makeFirstResponder(nil))
            XCTAssertTrue(commands.isEmpty)
        }
    }

    func testVideoCornersAndControlsKeepTheirOwnClicks() throws {
        let bounds = osc.panel.bounds
        for point in [NSPoint(x: 1, y: 1), NSPoint(x: bounds.maxX - 1, y: bounds.maxY - 1),
                      NSPoint(x: bounds.midX, y: bounds.maxY + 10)] {
            XCTAssertTrue(hit(point) === video)
            for count in 1...2 {
                XCTAssertFalse(try consumed(.leftMouseDown, at: point, count: count))
                XCTAssertFalse(try consumed(.leftMouseUp, at: point, count: count))
            }
        }
        let controls: [NSView] = [osc.playButton, osc.scrubber, osc.muteButton, osc.volumeSlider, osc.queueButton]
        for control in controls {
            let point = center(control)
            let target = try XCTUnwrap(hit(point))
            XCTAssertTrue(target === control || target.isDescendant(of: control))
            XCTAssertFalse(try consumed(.leftMouseDown, at: point))
            XCTAssertFalse(try consumed(.leftMouseUp, at: point))
        }
        XCTAssertTrue(commands.isEmpty)
        var openedQueue = false
        osc.onQueue = { openedQueue = true }
        osc.playButton.performClick(nil)
        osc.muteButton.performClick(nil)
        osc.queueButton.performClick(nil)
        XCTAssertEqual(commands, [.togglePause, .toggleMute])
        XCTAssertTrue(openedQueue)
    }
}
