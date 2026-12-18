import AppKit
import XCTest
@testable import OKPlayerShell

/// The same offscreen controls and field editor used by the video window.
final class VideoVolumeTests: XCTestCase {
    private final class Video: NSView {
        override var acceptsFirstResponder: Bool { true }
    }

    private var window: NSWindow!
    private var osc: TransportOverlay!
    private var video: Video!
    private var timer: ManualHideTimer!
    private var reply: TransportView!
    private var commands: [Command] = []
    private let state = SessionSnapshot(status: .playing, source: MediaSource(kind: .local, location: "Film.mkv"))

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = decoded.result else { return XCTFail("Expected transport") }
        reply = view
        timer = ManualHideTimer()
        osc = TransportOverlay(hideTimer: timer)
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 260),
                          styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let root = try XCTUnwrap(window.contentView)
        video = Video(frame: root.bounds)
        root.addSubview(video)
        osc.frame = root.bounds
        root.addSubview(osc)
        osc.focusReturn = video
        osc.query = { [unowned self] _ in self.reply }
        osc.dispatch = { [unowned self] in self.commands.append($0) }
        osc.sessionChanged(state)
        root.layoutSubtreeIfNeeded()
    }

    override func tearDown() {
        osc.removeFromSuperview()
        window.close()
        super.tearDown()
    }

    private func mouse(_ type: NSEvent.EventType, in view: NSView, at point: NSPoint? = nil) throws -> NSEvent {
        let local = point ?? NSPoint(x: view.bounds.midX, y: view.bounds.midY)
        return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: view.convert(local, to: nil),
                                               modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                                               context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
    }

    private func hover(_ view: NSView, at point: NSPoint? = nil) throws {
        osc.mouseMoved(with: try mouse(.mouseMoved, in: view, at: point))
    }

    func testReadoutTracksTheWholeGroupWithoutMovingControlsAtEitherWidth() throws {
        let field = osc.volumeReadout
        let controls: [NSView] = [osc.muteButton, osc.volumeSlider, field, field.unit, osc.queueButton]
        for width in [1280, 440] {
            window.setContentSize(NSSize(width: CGFloat(width), height: 260))
            let root = try XCTUnwrap(window.contentView)
            osc.frame = root.bounds
            root.layoutSubtreeIfNeeded()
            try hover(video)
            XCTAssertTrue(field.unit.isHidden)
            XCTAssertFalse(osc.volumeSlider.isHiddenOrHasHiddenAncestor)
            XCTAssertFalse(osc.muteButton.isHiddenOrHasHiddenAncestor)
            XCTAssertEqual(field.accessibilityLabel(), "Exact volume")
            XCTAssertEqual(osc.volumeSlider.accessibilityValue() as? String, reply.volume.readout)
            let frames = controls.map { $0.convert($0.bounds, to: osc.panel) }
            for frame in frames.prefix(4) {
                XCTAssertTrue(osc.panel.bounds.contains(frame))
                XCTAssertEqual(frame.midY, osc.muteButton.frame.midY, accuracy: 0.5)
            }
            XCTAssertEqual(field.frame.height, field.intrinsicContentSize.height, accuracy: 1)
            try capture("volume-\(width)-idle")
            try hover(osc.muteButton)
            XCTAssertFalse(field.unit.isHidden)
            let gap = NSPoint(x: (osc.muteButton.frame.maxX + osc.volumeCapsule.frame.minX) / 2,
                              y: osc.muteButton.frame.midY)
            try hover(osc.panel, at: gap)
            XCTAssertFalse(field.unit.isHidden)
            for control in [osc.volumeSlider, field, field.unit] as [NSView] {
                try hover(control)
                root.layoutSubtreeIfNeeded()
                XCTAssertFalse(field.unit.isHidden)
                XCTAssertEqual(controls.map { $0.convert($0.bounds, to: osc.panel) }, frames)
            }
            try capture("volume-\(width)-hover")
            try hover(osc.queueButton)
            XCTAssertTrue(field.unit.isHidden)
        }
        XCTAssertTrue(commands.isEmpty)
    }

    func testClickType37ReturnAndMuteAfterLeavingTheGroup() throws {
        let field = osc.volumeReadout
        try hover(osc.volumeSlider)
        try hover(field)
        let down = try mouse(.leftMouseDown, in: field)
        let point = osc.panel.superview?.convert(down.locationInWindow, from: nil) ?? down.locationInWindow
        XCTAssertTrue(osc.panel.hitTest(point) === field)
        XCTAssertTrue(window.makeFirstResponder(video))
        XCTAssertNil(field.currentEditor())
        field.mouseDown(with: down)
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        XCTAssertEqual(editor.selectedRange(), NSRange(location: 0, length: (editor.string as NSString).length))
        try hover(video)
        timer.elapse()
        XCTAssertTrue(osc.isRevealed)
        XCTAssertFalse(field.unit.isHidden)
        editor.insertText("37%", replacementRange: editor.selectedRange())
        osc.sessionChanged(state)
        XCTAssertEqual(editor.string, "37")
        XCTAssertTrue(field.control(field, textView: editor, doCommandBy: #selector(NSResponder.insertNewline(_:))))
        XCTAssertNil(field.currentEditor())
        XCTAssertEqual(commands, [.setVolume(volume: 37)])
        reply.volume.level = 37
        reply.volume.fraction = 37 / reply.volume.max
        reply.volume.boosted = false
        reply.volume.readout = "37%"
        osc.sessionChanged(state)
        try hover(osc.muteButton)
        XCTAssertEqual(field.stringValue, "37")
        XCTAssertEqual(field.unit.stringValue, "%")
        try capture("volume-entered")
        try hover(video)
        XCTAssertTrue(field.unit.isHidden)
        osc.muteButton.performClick(nil)
        reply.volume.muted = true
        reply.volume.readout = "Muted"
        osc.sessionChanged(state)
        try hover(osc.muteButton)
        XCTAssertEqual(osc.muteButton.accessibilityLabel(), "Unmute")
        XCTAssertEqual(field.stringValue, "Muted")
        XCTAssertEqual(field.unit.stringValue, "")
        try capture("volume-muted")
        osc.muteButton.performClick(nil)
        XCTAssertEqual(commands, [.setVolume(volume: 37), .toggleMute, .toggleMute])
    }

    func testDragAndKeyboardFocusKeepReadoutUntilReleaseOrExit() throws {
        let slider = osc.volumeSlider
        let unit = osc.volumeReadout.unit
        try hover(slider)
        slider.mouseDown(with: try mouse(.leftMouseDown, in: slider))
        try hover(video)
        slider.mouseDragged(with: try mouse(.leftMouseDragged, in: video))
        timer.elapse()
        XCTAssertTrue(osc.isRevealed)
        XCTAssertFalse(unit.isHidden)
        slider.mouseUp(with: try mouse(.leftMouseUp, in: video))
        XCTAssertTrue(unit.isHidden)
        XCTAssertEqual(osc.autoHide.pins, 0)
        XCTAssertTrue(window.makeFirstResponder(slider))
        timer.elapse()
        XCTAssertTrue(osc.isRevealed)
        XCTAssertFalse(unit.isHidden)
        XCTAssertTrue(slider.accessibilityPerformIncrement())
        XCTAssertEqual(commands.last, .nudgeVolume(delta: 1))
        XCTAssertTrue(window.makeFirstResponder(video))
        XCTAssertTrue(unit.isHidden)
        timer.elapse()
        XCTAssertFalse(osc.isRevealed)
    }

    private func capture(_ name: String) throws {
        guard let path = ProcessInfo.processInfo.environment["OKP_VOLUME_EVIDENCE"], !path.isEmpty else { return }
        XCTAssertFalse(window.isVisible)
        let panel = osc.panel
        let bitmap = try XCTUnwrap(panel.bitmapImageRepForCachingDisplay(in: panel.bounds))
        panel.effectiveAppearance.performAsCurrentDrawingAppearance { panel.cacheDisplay(in: panel.bounds, to: bitmap) }
        let directory = URL(fileURLWithPath: path, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let data = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        try data.write(to: directory.appendingPathComponent(name + ".png"), options: .atomic)
    }
}
