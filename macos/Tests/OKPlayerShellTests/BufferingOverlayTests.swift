import AppKit
import XCTest
@testable import OKPlayerShell

/// Exercise the player's fullscreen observers without taking over a Space.
private final class BufferingWindow: PlayerWindow {
    var fullscreen = false
    override var isInFullscreen: Bool { fullscreen }
}

final class BufferingOverlayTests: XCTestCase {
    private let stalled = StatusSurface.buffering(percent: nil, label: "Buffering…")
    private let batch = EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [.buffering(value: true)])])
    private let opening = StatusSurface.urlOpening(view: UrlOpenView(
        progress: UrlOpenProgress(requestId: 41, step: .openingStream, attempt: nil,
                                  maxAttempts: nil, startedAtUnixMs: 1000),
        label: "Opening the stream…", elapsedSeconds: 1, highlight: false,
        title: "Winter tide", thumbnailUrl: nil, cancelLabel: "Cancel"))

    @MainActor
    func testBriefSeekNeverFlashesAndTheDelayedRevealRechecksTheSession() {
        _ = NSApplication.shared
        let layer = StatusLayer()
        var reply = stalled
        var queries = 0
        layer.query = { queries += 1; return reply }
        layer.sessionChanged(batch)
        XCTAssertEqual(layer.surface, stalled)
        XCTAssertTrue(layer.overlay.progressPanel.isHidden, "A short seek must not flash")
        // Playback recovered before delivery of the next event batch.
        reply = .clear
        RunLoop.main.run(until: Date().addingTimeInterval(0.35))
        XCTAssertEqual(layer.surface, .clear)
        XCTAssertTrue(layer.overlay.progressPanel.isHidden)

        // A pending reveal must never replace a different source or an error.
        reply = stalled
        layer.sessionChanged(batch)
        reply = .loading(label: "Opening next.mkv")
        layer.opened(.accepted(requestId: 2))
        XCTAssertEqual(layer.display, .progress("Opening next.mkv"))
        reply = .failed(card: StatusTests.card)
        layer.refresh()
        let afterFailure = queries
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        XCTAssertEqual(queries, afterFailure, "No timer from the previous source should still be polling")
        XCTAssertFalse(layer.overlay.cardPanel.isHidden)
        XCTAssertTrue(layer.overlay.progressPanel.isHidden)
    }

    @MainActor
    func testOpeningRemainsCancellableAndFirstRefillKeepsControlsAndErrorsAvailable() {
        _ = NSApplication.shared
        let layer = StatusLayer()
        let overlay = layer.overlay
        var reply: StatusSurface? = opening
        layer.query = { reply }
        var cancelled: UInt64?
        layer.onCancelUrlOpen = { cancelled = $0 }
        layer.opened(.accepted(requestId: 41))
        XCTAssertEqual(overlay.progressLabel.stringValue, "Loading…")
        XCTAssertEqual(overlay.progressTitle.stringValue, "Winter tide")
        XCTAssertFalse(overlay.cancelButton.isHidden)
        overlay.cancelButton.performClick(nil)
        XCTAssertEqual(cancelled, 41)
        reply = .clear
        layer.refresh()
        XCTAssertTrue(overlay.progressPanel.isHidden)

        reply = .loading(label: "Opening the stream")
        layer.opened(.accepted(requestId: 42))
        reply = stalled
        layer.sessionChanged(batch)
        XCTAssertFalse(overlay.progressPanel.isHidden, "No gap between loading and initial buffering")
        XCTAssertTrue(overlay.cancelButton.isHidden)
        XCTAssertEqual(overlay.progressLabel.stringValue, "Buffering…")
        layer.sessionChanged(EventBatch(schemaVersion: 1, events: [
            .error(kind: .commandFailed, message: "Seek failed", requestId: 42),
        ]))
        layer.refresh()
        XCTAssertFalse(layer.toastView.isHidden)
        XCTAssertEqual(layer.toastView.label.stringValue, "Seek failed")
        reply = nil
        layer.refresh()
        XCTAssertTrue(overlay.progressPanel.isHidden, "A closed session must not leave the last wait up")
    }

    @MainActor
    func testSlowSeekOverLightAndDarkVideoSurvivesHiddenControlsAndFullscreen() throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 440, height: 280)
        let window = BufferingWindow(contentRect: frame, styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.appearance = NSAppearance(named: .aqua)
        let controller = PlayerWindowController(window: window)
        let root = PlayerCanvas(frame: frame)
        window.contentView = root
        let video = NSView(frame: root.bounds)
        let hide = ManualHideTimer()
        let osc = TransportOverlay(hideTimer: hide)
        for view in [video, osc] {
            view.frame = root.bounds
            view.autoresizingMask = [.width, .height]
            root.addSubview(view)
        }
        controller.install(in: root, videoArea: video)
        osc.onRevealChange = { [weak controller] in controller?.oscVisibilityChanged($0, animated: false) }
        let layer = StatusLayer()
        layer.install(in: root, above: osc)
        let overlay = layer.overlay
        let panel = overlay.progressPanel
        var reply = opening
        layer.query = { reply }
        layer.opened(.accepted(requestId: 41))
        root.layoutSubtreeIfNeeded()
        XCTAssertFalse(panel.isHiddenOrHasHiddenAncestor)
        try capture(root, name: "loading-light")
        reply = .clear
        layer.refresh()

        let transport = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = transport.result else { return XCTFail("Expected transport") }
        osc.query = { _ in view }
        var commands: [Command] = []
        osc.dispatch = { commands.append($0) }
        let source = MediaSource(kind: .url, location: "https://example.invalid/video")
        let snapshot = SessionSnapshot(status: .playing, source: source, timePos: 2000, duration: 4000, buffering: true)
        osc.sessionChanged(snapshot)
        hide.elapse()
        reply = stalled
        layer.sessionChanged(batch)
        RunLoop.main.run(until: Date().addingTimeInterval(0.35))

        func hit(_ view: NSView) -> NSView? {
            let center = NSPoint(x: view.bounds.midX, y: view.bounds.midY)
            return root.hitTest(view.convert(center, to: root.superview))
        }
        func checkWait(_ line: String) {
            root.layoutSubtreeIfNeeded()
            XCTAssertFalse(window.isVisible)
            XCTAssertFalse(osc.isRevealed)
            XCTAssertFalse(panel.isHiddenOrHasHiddenAncestor)
            XCTAssertTrue(panel.window === window)
            XCTAssertEqual(panel.alphaValue, 1)
            XCTAssertEqual(panel.fill.alphaComponent, 1)
            XCTAssertEqual(panel.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]), .darkAqua)
            XCTAssertTrue(overlay.spinner.isIndeterminate)
            XCTAssertFalse(overlay.spinner.isHiddenOrHasHiddenAncestor)
            XCTAssertEqual(overlay.progressLabel.stringValue, line)
            XCTAssertEqual(overlay.progressLabel.accessibilityRole(), .staticText)
            let rect = panel.convert(panel.bounds, to: root)
            XCTAssertTrue(root.bounds.contains(rect))
            XCTAssertFalse(rect.intersects(osc.panel.convert(osc.panel.bounds, to: root)))
            for item in [overlay.progressLabel, overlay.spinner] as [NSView] {
                XCTAssertFalse(item.bounds.isEmpty)
                XCTAssertTrue(rect.contains(item.convert(item.bounds, to: root)))
                XCTAssertTrue(hit(item) === video)
            }
        }
        checkWait("Buffering…")
        try capture(root, name: "buffering-light-hidden")
        osc.noteActivity()
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertTrue(hit(osc.playButton) === osc.playButton)
        XCTAssertTrue(hit(osc.scrubber) === osc.scrubber)
        try capture(root, name: "buffering-light-controls")
        osc.playButton.performClick(nil)
        XCTAssertEqual(commands, [.togglePause])
        reply = .clear
        layer.sessionChanged(EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [.status(value: .paused)])]))
        XCTAssertTrue(panel.isHidden)

        hide.elapse()
        reply = stalled
        layer.sessionChanged(batch)
        RunLoop.main.run(until: Date().addingTimeInterval(0.35))
        window.appearance = NSAppearance(named: .darkAqua)
        NotificationCenter.default.post(name: NSWindow.willEnterFullScreenNotification, object: window)
        window.fullscreen = true
        window.setContentSize(NSSize(width: 1280, height: 720))
        NotificationCenter.default.post(name: NSWindow.didEnterFullScreenNotification, object: window)
        checkWait("Buffering…")
        try capture(root, name: "buffering-dark-fullscreen-hidden")
        let measured = try GoldenFixtures.decode(QueryReply.self, "status/query-reply-buffering.json")
        guard case .statusSurface(let surface) = measured.result else { return XCTFail("Expected a status surface") }
        reply = surface
        layer.sessionChanged(batch)
        checkWait("Buffering 45%")
        reply = .clear
        layer.sessionChanged(EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [.buffering(value: false)])]))
        XCTAssertTrue(panel.isHidden)
        XCTAssertTrue(layer.display.isClear)
        try capture(root, name: "recovered-dark-fullscreen-hidden")
    }

    @MainActor
    private func capture(_ root: NSView, name: String) throws {
        guard let directory = ProcessInfo.processInfo.environment["OKP_BUFFER_EVIDENCE"], !directory.isEmpty else { return }
        XCTAssertEqual(root.window?.isVisible, false)
        root.layoutSubtreeIfNeeded()
        let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
        root.effectiveAppearance.performAsCurrentDrawingAppearance { root.cacheDisplay(in: root.bounds, to: bitmap) }
        let destination = URL(fileURLWithPath: directory, isDirectory: true)
        try FileManager.default.createDirectory(at: destination, withIntermediateDirectories: true)
        let data = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        try data.write(to: destination.appendingPathComponent(name + ".png"), options: .atomic)
    }
}
