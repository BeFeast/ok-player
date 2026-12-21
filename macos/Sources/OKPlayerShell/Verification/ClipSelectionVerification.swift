import AppKit

@MainActor
extension VerifyRun {
    func verifyClipDrag(_ window: NSWindow) async throws {
        let slider = app.osc.scrubber
        app.osc.noteActivity()
        try await wait("seek bar ready for clip selection") {
            slider.isEnabled && !slider.isHiddenOrHasHiddenAncestor && self.app.osc.isRevealed
        }
        window.contentView?.layoutSubtreeIfNeeded()
        guard let duration = snapshot.duration, let time = snapshot.timePos else { throw VerifyError("Missing clip timeline") }
        for (type, t) in [(NSEvent.EventType.leftMouseDown, 7.0), (.leftMouseDragged, 5.0), (.leftMouseUp, 4.0)] {
            let inset = ScrubberView.inset
            let x = inset + (slider.bounds.width - 2 * inset) * t / duration
            let location = slider.convert(CGPoint(x: x, y: slider.bounds.midY), to: nil)
            guard let event = NSEvent.mouseEvent(with: type, location: location, modifierFlags: .option,
                                                timestamp: ProcessInfo.processInfo.systemUptime,
                                                windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1)
            else { throw VerifyError("Cannot construct a selection drag") }
            window.sendEvent(event)
        }
        try await wait("Option-drag opened Export Clip") { self.app.clipExportPanel?.window.isVisible == true }
        guard let panel = app.clipExportPanel, panel.currentView.rangeReady,
              abs((snapshot.timePos ?? -1) - time) < 0.15, snapshot.status == .paused,
              abs((panel.currentView.evaluatedStartSeconds ?? -1) - 4) < 0.1,
              abs((panel.currentView.evaluatedEndSeconds ?? -1) - 7) < 0.1 else {
            throw VerifyError("Dragging selected the wrong interval or moved the playhead")
        }
        panel.closeSheet()
        try await wait("drag sheet closed") { window.attachedSheet == nil && self.app.clipExportPanel == nil }
        window.makeKeyAndOrderFront(nil)
    }

    func verifyJellyfinClip(_ window: NSWindow, capture: @MainActor (NSWindow, String) async throws -> Void) async throws {
        guard let source = snapshot.source, source.isJellyfinStream, let start = snapshot.timePos else {
            throw VerifyError("Missing Jellyfin playhead")
        }
        window.makeKeyAndOrderFront(nil)
        try pressKey("i", code: 34, throughApplication: true)
        try await wait("I marked the playing edition") { self.app.hasClipStart }
        _ = app.client?.dispatch(.seek(seconds: start + 3, mode: .absolute, precision: .exact))
        try await wait("move playhead to clip end") { abs((self.snapshot.timePos ?? -1) - start - 3) < 0.1 }
        let end = snapshot.timePos ?? -1
        try pressKey("o", code: 31, throughApplication: true)
        try await wait("O opened the marked selection") { self.app.clipExportPanel?.window.isVisible == true }
        guard let panel = app.clipExportPanel, panel.currentView.rangeReady, panel.exportButton.isEnabled,
              abs((panel.currentView.evaluatedStartSeconds ?? -1) - start) < 0.01,
              abs((panel.currentView.evaluatedEndSeconds ?? -1) - end) < 0.01 else {
            throw VerifyError("The marked selection did not reach the export sheet")
        }
        let url = options.output.appendingPathComponent("direct-play.mp4")
        panel.chooseDestination = { _, _, completion in completion(url) }
        panel.audioControl.selectedSegment = 1
        panel.exportButton.performClick(nil)
        try await wait("Direct Play export finished", timeout: 45) {
            panel.currentView.job.state == .failed || panel.currentView.job.state == .completed
        }
        guard panel.currentView.job.state == .completed, FileManager.default.fileExists(atPath: url.path),
              abs((panel.currentView.job.actualDurationSeconds ?? -1) - 3) < 0.2, snapshot.source == source,
              snapshot.status == .paused else {
            throw VerifyError(panel.currentView.job.detailMessage ?? "Direct Play clip verification failed")
        }
        try await capture(panel.window, "jellyfin-clip")
        panel.closeSheet()
        try await wait("Direct Play clip sheet closed") { window.attachedSheet == nil }
        window.makeKeyAndOrderFront(nil)
    }
}
