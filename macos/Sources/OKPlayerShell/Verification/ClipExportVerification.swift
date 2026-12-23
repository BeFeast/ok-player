import AppKit
import Foundation
import UniformTypeIdentifiers

@MainActor
extension VerifyRun {
    private var clipExportDir: URL {
        options.profile.appendingPathComponent("clip-exports", isDirectory: true)
    }

    private var unrelatedPartialURL: URL {
        clipExportDir.appendingPathComponent("unrelated.partial.mp4")
    }

    func performClipExportStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .clipExportOpenEligible:
            try await clipExportOpenEligible()
        case .clipExportRunAndVerify:
            try await clipExportRunAndVerify()
        case .clipExportCancelAndFail:
            try await clipExportCancelAndFail()
        case .clipExportOnlineStream:
            try await clipExportOnlineStream()
        case .capture:
            guard let name = step.name, step.expect == .clipExport else {
                throw VerifyError("Clip export capture lacks name or clip_export expectation")
            }
            try await captureClipExport(name)
        default:
            throw VerifyError("Unsupported clip export step \(step.action.rawValue)")
        }
    }

    private func configureClipFfmpeg(_ executable: URL?) throws {
        guard let executable else {
            throw VerifyError("Missing ffmpeg executable for clip export verification", blocked: true)
        }
        guard case .clipExport(result: .configured)? = app.client?.dispatch(
            .clipExport(action: .configure(mode: .executable, executable: executable.path))
        ) else {
            throw VerifyError("Session rejected clip export ffmpeg configuration")
        }
    }

    private func positionClipExportWindow() {
        if let area = app.window.screen?.visibleFrame {
            let width = min(1120, area.width)
            let height = min(680, area.height)
            app.window.setFrame(
                NSRect(x: area.midX - width / 2, y: area.midY - height / 2, width: width, height: height),
                display: true
            )
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func ownedPartials(in dir: URL) -> [URL] {
        let items = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
        return items.filter { $0.lastPathComponent.contains(".ok-player-clip-") }
    }

    private func clipExportOpenEligible() async throws {
        try FileManager.default.createDirectory(at: clipExportDir, withIntermediateDirectories: true)
        try Data("keep-unrelated-partial".utf8).write(to: unrelatedPartialURL)

        try configureClipFfmpeg(options.ffmpegExecutable)

        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("local clip fixture loaded and playing") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing &&
                (self.snapshot.duration ?? 0) >= 17.0 &&
                self.swaps > before
        }

        positionClipExportWindow()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before setting A-B loop") { self.snapshot.status == .paused }

        // Set A at 2.0 s and B at 5.0 s (3.0 s range) via real L shortcut.
        try seek(2.0)
        try await wait("playhead at 2.0 s for A") { abs((self.snapshot.timePos ?? -1) - 2.0) <= 0.25 }
        try pressKey("l", code: 37)
        try await wait("A marker set") {
            self.app.osc.seekDetails?.abLoop.a != nil && self.app.osc.seekDetails?.abLoop.b == nil
        }

        try seek(5.0)
        try await wait("playhead at 5.0 s for B") { abs((self.snapshot.timePos ?? -1) - 5.0) <= 0.25 }
        try pressKey("l", code: 37)
        try await wait("A-B loop active") {
            self.app.osc.seekDetails?.abLoop.looping == true &&
                self.app.osc.seekDetails?.abLoop.clipExportReady == true
        }

        // Open Export Clip sheet via the shared registry command.
        guard app.commands.run("export-clip") == .performed else {
            failures.append("capture_export_clip:open_command")
            return
        }
        try await wait("Export Clip modal sheet attached") {
            self.app.clipExportPanel != nil && self.app.window.attachedSheet === self.app.clipExportPanel?.window
        }
        guard let panel = app.clipExportPanel else {
            failures.append("capture_export_clip:open_command")
            return
        }

        let view = panel.currentView
        let abPrefilled = view.sourceEligible &&
            view.rangeReady &&
            view.ffmpegAvailable &&
            panel.exportButton.isEnabled &&
            abs((view.abLoopStart ?? -1) - 2.0) <= 0.35 &&
            abs((view.abLoopEnd ?? -1) - 5.0) <= 0.35 &&
            !panel.startField.stringValue.isEmpty &&
            !panel.endField.stringValue.isEmpty &&
            view.suggestedFilename.hasSuffix(".mp4")

        // Refine to exact 00:02–00:05 via editable range inputs and re-validate through Rust.
        panel.startField.stringValue = "00:02"
        panel.endField.stringValue = "00:05"
        panel.refreshFromSession()
        let edited = panel.currentView
        let readyOk = abPrefilled &&
            edited.rangeReady &&
            edited.evaluatedStartSeconds == 2.0 &&
            edited.evaluatedEndSeconds == 5.0 &&
            edited.suggestedFilename.hasSuffix("00-02 to 00-05.mp4")
        if !readyOk {
            failures.append("capture_export_clip:ready_state")
        }

        // Verify native NSSavePanel configuration matches suggested filename and format.
        let savePanel = ClipExportPanel.makeSavePanel(suggestedFilename: edited.suggestedFilename, format: .videoClip)
        if savePanel.nameFieldStringValue != edited.suggestedFilename || savePanel.allowedContentTypes != [.mpeg4Movie] {
            failures.append("capture_export_clip:save_panel_config")
        }
    }

    private func clipExportRunAndVerify() async throws {
        guard let panel = app.clipExportPanel else {
            failures.append("capture_export_clip:real_export")
            return
        }
        let originalSize = (try? FileManager.default.attributesOfItem(atPath: options.fixture.path)[.size] as? NSNumber)?.intValue ?? 0
        let outputURL = clipExportDir.appendingPathComponent("verified-clip-3s.mp4")
        panel.chooseDestination = { _, _, reply in
            reply(outputURL)
        }
        guard panel.beginExportFlow() else {
            failures.append("capture_export_clip:real_export")
            return
        }

        let completed = try await waitUntil(timeout: 20.0) {
            panel.currentView.job.state == .completed || panel.currentView.job.state == .failed
        }
        let job = panel.currentView.job
        let outputExists = FileManager.default.fileExists(atPath: outputURL.path)
        let outputSize = (try? FileManager.default.attributesOfItem(atPath: outputURL.path)[.size] as? NSNumber)?.intValue ?? 0
        let actualDuration = job.actualDurationSeconds ?? -1
        let requestedDuration = job.requestedDurationSeconds ?? -1
        let boundsAgree = abs(actualDuration - requestedDuration) <= 0.5 && actualDuration >= 2.5 && actualDuration <= 3.5
        let afterOriginalSize = (try? FileManager.default.attributesOfItem(atPath: options.fixture.path)[.size] as? NSNumber)?.intValue ?? -1

        if !completed || job.state != .completed || !outputExists || outputSize == 0 || !boundsAgree
            || afterOriginalSize != originalSize
            || !ownedPartials(in: clipExportDir).isEmpty
            || !FileManager.default.fileExists(atPath: unrelatedPartialURL.path) {
            failures.append("capture_export_clip:real_export")
        }
    }

    private func clipExportCancelAndFail() async throws {
        guard let panel = app.clipExportPanel else {
            failures.append("capture_export_clip:cancel_and_failure")
            return
        }
        let originalSize = (try? FileManager.default.attributesOfItem(atPath: options.fixture.path)[.size] as? NSNumber)?.intValue ?? 0

        // 1. Controlled slow export + cancellation -> owned partial removed, original + unrelated intact.
        try configureClipFfmpeg(options.slowFfmpegExecutable)
        let cancelDest = clipExportDir.appendingPathComponent("cancelled-clip.mp4")
        panel.chooseDestination = { _, _, reply in reply(cancelDest) }
        guard panel.beginExportFlow() else {
            failures.append("capture_export_clip:cancel")
            return
        }
        let sawProgress = try await waitUntil(timeout: 6.0) {
            panel.currentView.job.state == .running && (panel.currentView.job.progressPercent ?? 0) > 0
        }
        if !sawProgress {
            failures.append("capture_export_clip:cancel")
        }
        _ = panel.cancelExport()
        let sawCancelled = try await waitUntil(timeout: 6.0) {
            panel.currentView.job.state == .cancelled
        }
        let cancelClean = sawCancelled &&
            !FileManager.default.fileExists(atPath: cancelDest.path) &&
            ownedPartials(in: clipExportDir).isEmpty &&
            FileManager.default.fileExists(atPath: unrelatedPartialURL.path) &&
            ((try? FileManager.default.attributesOfItem(atPath: options.fixture.path)[.size] as? NSNumber)?.intValue == originalSize)
        if !cancelClean {
            failures.append("capture_export_clip:cancel")
        }

        // 2. Controlled encoder failure -> explicit error banner, owned partial removed, original intact.
        try configureClipFfmpeg(options.failFfmpegExecutable)
        let failDest = clipExportDir.appendingPathComponent("failed-clip.mp4")
        panel.chooseDestination = { _, _, reply in reply(failDest) }
        guard panel.beginExportFlow() else {
            failures.append("capture_export_clip:failure")
            return
        }
        let sawFailed = try await waitUntil(timeout: 6.0) {
            panel.currentView.job.state == .failed
        }
        let failClean = sawFailed &&
            panel.bannerText == "Clip export failed" &&
            (panel.bannerDetailText?.contains("Simulated encoder failure") == true) &&
            !FileManager.default.fileExists(atPath: failDest.path) &&
            ownedPartials(in: clipExportDir).isEmpty &&
            FileManager.default.fileExists(atPath: unrelatedPartialURL.path) &&
            ((try? FileManager.default.attributesOfItem(atPath: options.fixture.path)[.size] as? NSNumber)?.intValue == originalSize)
        if !failClean {
            failures.append("capture_export_clip:failure")
        }
    }

    private func clipExportOnlineStream() async throws {
        // Close existing sheet and restore real ffmpeg before opening the HTTP stream.
        app.clipExportPanel?.closeSheet()
        try await wait("Export Clip sheet dismissed before switching to stream") {
            self.app.window.attachedSheet == nil
        }
        try configureClipFfmpeg(options.ffmpegExecutable)

        guard let base = options.httpFixture else {
            throw VerifyError("Missing loopback HTTP fixture for clip export online stream check")
        }
        let stream = MediaSource(kind: .url, location: base.appendingPathComponent("stream.mp4").absoluteString)
        let before = swaps
        _ = app.client?.dispatch(.setPaused(paused: false))
        app.play(stream)
        try await wait("HTTP stream loaded for online clip export check") {
            self.snapshot.source == stream &&
                (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                self.swaps > before
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("HTTP stream paused") { self.snapshot.status == .paused }
        positionClipExportWindow()

        guard app.commands.run("export-clip") == .performed else {
            failures.append("capture_export_clip:online_stream")
            return
        }
        try await wait("Export Clip sheet attached for stream") {
            self.app.clipExportPanel != nil && self.app.window.attachedSheet === self.app.clipExportPanel?.window
        }
        guard let panel = app.clipExportPanel else {
            failures.append("capture_export_clip:online_stream")
            return
        }

        guard panel.currentView.sourceEligible, panel.exportButton.isEnabled, panel.bannerText == nil else {
            failures.append("capture_export_clip:online_stream")
            return
        }
        panel.startField.stringValue = "00:02"
        panel.endField.stringValue = "00:05"
        panel.refreshFromSession()
        let outputURL = clipExportDir.appendingPathComponent("online-clip-3s.mp4")
        panel.chooseDestination = { _, _, reply in reply(outputURL) }
        guard panel.beginExportFlow() else {
            failures.append("capture_export_clip:online_stream")
            return
        }
        let finished = try await waitUntil(timeout: 20.0) {
            panel.currentView.job.state == .completed || panel.currentView.job.state == .failed
        }
        let job = panel.currentView.job
        if !finished || job.state != .completed || abs((job.actualDurationSeconds ?? -1) - 3) > 0.5
            || !FileManager.default.fileExists(atPath: outputURL.path)
            || !ownedPartials(in: clipExportDir).isEmpty {
            failures.append("capture_export_clip:online_stream")
        }
    }

    private func captureClipExport(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Player window unavailable for clip export capture", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        let frame = try await captureVideoFrame(video, width: frameWidth, height: frameHeight)
        guard let baseImage = windowComposite(root: root, video: video, frame: frame?.image) else {
            throw VerifyError("Could not capture base player window for \(name)", blocked: true)
        }
        let finalImage: CGImage
        if let panel = app.clipExportPanel,
           app.window.attachedSheet === panel.window,
           let sheetRoot = panel.window.contentView {
            finalImage = compositeSheet(sheetRoot, appearance: panel.window.effectiveAppearance, over: baseImage) ?? baseImage
        } else {
            finalImage = baseImage
        }
        guard let png = NSBitmapImageRep(cgImage: finalImage).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode PNG for \(name)", blocked: true)
        }
        let filename = name + ".png"
        try png.write(to: options.output.appendingPathComponent(filename))

        let panel = app.clipExportPanel
        observations.append([
            "name": name,
            "png": filename,
            "render_scale": 2,
            "capture": "app_composite_2x",
            "source_eligible": panel?.currentView.sourceEligible ?? false,
            "range_ready": panel?.currentView.rangeReady ?? false,
            "export_enabled": panel?.exportButton.isEnabled ?? false,
            "job_state": panel?.currentView.job.state.rawValue ?? "none",
            "actual_duration_seconds": panel?.currentView.job.actualDurationSeconds ?? -1,
            "banner_title": panel?.bannerText ?? "",
            "banner_detail": panel?.bannerDetailText ?? "",
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
