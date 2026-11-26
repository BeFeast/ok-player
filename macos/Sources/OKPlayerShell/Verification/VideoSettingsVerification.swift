import AppKit

/// Geometry of the synthetic test image and its cyan marker in the production
/// libmpv framebuffer. Coordinates are measured in device pixels.
private struct PictureEvidence {
    let image: CGImage
    let picture: CGRect
    let marker: CGRect
    let colors: [Int]

    init?(_ frame: VideoEvidence) {
        let image = frame.image
        guard let bytes = image.dataProvider?.data, let pixels = CFDataGetBytePtr(bytes) else { return nil }
        defer { withExtendedLifetime(bytes) {} }
        let width = image.width
        let height = image.height
        let stride = image.bytesPerRow
        var x0 = width, y0 = height, x1 = -1, y1 = -1
        var mx0 = width, my0 = height, mx1 = -1, my1 = -1
        for y in 0..<height {
            for x in 0..<width {
                let index = y * stride + x * 4
                let r = pixels[index], g = pixels[index + 1], b = pixels[index + 2]
                if max(r, max(g, b)) > 25 {
                    x0 = min(x0, x); x1 = max(x1, x)
                    y0 = min(y0, y); y1 = max(y1, y)
                }
                if r < 90 && g > 145 && b > 125 {
                    mx0 = min(mx0, x); mx1 = max(mx1, x)
                    my0 = min(my0, y); my1 = max(my1, y)
                }
            }
        }
        guard x1 >= x0, y1 >= y0 else { return nil }
        self.image = image
        picture = CGRect(x: x0, y: y0, width: x1 - x0 + 1, height: y1 - y0 + 1)
        marker = mx1 >= mx0 && my1 >= my0
            ? CGRect(x: mx0, y: my0, width: mx1 - mx0 + 1, height: my1 - my0 + 1) : .zero
        colors = [width / 4, width * 3 / 4].flatMap { x in
            let offset = height / 2 * stride + x * 4
            return (0..<3).map { Int(pixels[offset + $0]) }
        }
    }

    var aspect: CGFloat { picture.width / picture.height }

    func colorDistance(from other: PictureEvidence) -> Int {
        zip(colors, other.colors).map { abs($0.0 - $0.1) }.max() ?? 0
    }
}

@MainActor
extension VerifyRun {
    func performVideoSettingsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .settingsShortcut:
            try await performSettingsStep(step)
        case .videoSettingsPicture:
            try await verifyPictureControls()
        case .videoSettingsGeometry:
            try await verifyRenderedGeometry()
        case .videoSettingsFileScope:
            try await verifyFileScopeAndShowHDR()
        case .capture:
            guard let name = step.name else { throw VerifyError("Missing Video Settings checkpoint name") }
            switch step.expect {
            case .videoSettings: try await captureVideoSettings(name)
            case .videoRotatedFrame: try await captureRotatedFrame(name)
            case .videoFittedFrame: try await captureFittedFrame(name)
            default: throw VerifyError("Unsupported Video Settings checkpoint")
            }
        default:
            throw VerifyError("Unsupported Video Settings step")
        }
    }

    private func verifyPictureControls() async throws {
        guard let window = app.settings.window, let button = window.railButtons.first(where: { $0.page == .video }) else {
            throw VerifyError("Video Settings rail button missing")
        }
        button.performClick(nil)
        guard let pane = window.picturePane, window.videoPane != nil,
              let before = app.settings.videoSettings else {
            throw VerifyError("Video and Screenshots cards must both be present")
        }
        checkVideo(!before.hasVideo && !pane.geometryButton.isEnabled && pane.hardwareSwitch.isEnabled, "idle")
        checkVideo(before.hardwareDecodeEnabled && before.requestedDecoder.contains("videotoolbox"), "automatic_request")
        pane.hardwareSwitch.state = .off
        guard let decoderAction = pane.hardwareSwitch.action else { throw VerifyError("Decoder switch is unbound") }
        NSApp.sendAction(decoderAction, to: pane.hardwareSwitch.target, from: pane.hardwareSwitch)
        try await loadGeometryFixture(options.fixture)
        try await wait("software decoder and SDR source observed") {
            guard let readback = self.app.settings.videoSettings else { return false }
            return !readback.hardwareDecodeEnabled && readback.requestedDecoder == "no"
                && readback.effectiveDecoder == "no" && readback.sourceDynamicRange?.hasPrefix("SDR") == true
        }
        checkVideo(pane.decoderLabel.stringValue.contains("Effective: Software")
                   && pane.hdrLabel.stringValue.contains("Source: SDR")
                   && pane.hdrLabel.stringValue.contains("passthrough controls are unavailable"), "diagnostics")

        guard let baseline = try await renderedPicture(matching: { !$0.marker.isEmpty }) else {
            throw VerifyError("The unmodified fixture was not drawn", blocked: true)
        }
        for adjustment in PictureAdjustment.allCases {
            guard let row = pane.adjustmentRows[adjustment], row.slider.isEnabled, let action = row.slider.action else {
                throw VerifyError("Missing native \(adjustment.label) slider")
            }
            row.slider.doubleValue = 50
            NSApp.sendAction(action, to: row.slider.target, from: row.slider)
            let changed = try await renderedPicture { $0.colorDistance(from: baseline) >= 8 }
            checkVideo(changed != nil && row.reset.isEnabled
                       && app.settings.videoSettings?.adjustments[adjustment] == 50,
                       "rendered_\(adjustment.rawValue)")
            row.reset.performClick(nil)
            let reset = try await renderedPicture { $0.colorDistance(from: baseline) <= 3 }
            checkVideo(reset != nil && !row.reset.isEnabled
                       && app.settings.videoSettings?.adjustments[adjustment] == 0,
                       "reset_\(adjustment.rawValue)")
        }
        window.makeKeyAndOrderFront(nil)
    }

    private func verifyRenderedGeometry() async throws {
        guard let settings = app.settings.window, let pane = settings.picturePane,
              let window = app.window else {
            throw VerifyError("Player or Video Settings missing")
        }
        settings.close()
        window.makeKeyAndOrderFront(nil)
        guard let landscape = try await renderedPicture(matching: { !$0.marker.isEmpty && abs($0.aspect - 16 / 9) < 0.05 }) else {
            throw VerifyError("The landscape test image is unavailable", blocked: true)
        }

        try runGeometry("aspect-standard", in: pane)
        let standard = try await renderedPicture { abs($0.aspect - 4 / 3) < 0.04 }
        checkVideo(standard != nil && geometryItem("aspect-standard", pane)?.state == .on, "rendered_aspect")

        try runGeometry("fill-screen", in: pane)
        let filled = try await renderedPicture { $0.picture.width >= CGFloat($0.image.width - 2) }
        checkVideo(filled != nil && geometryItem("fill-screen", pane)?.state == .on, "rendered_fill")
        try runGeometry("reset-video", in: pane)
        _ = try await renderedPicture { abs($0.aspect - landscape.aspect) < 0.04 }

        try runGeometry("zoom-in", in: pane)
        let zoomed = try await renderedPicture { $0.marker.width > landscape.marker.width * 1.14 }
        checkVideo(zoomed != nil, "rendered_zoom")
        if let zoomed {
            try runGeometry("pan-right", in: pane)
            let panned = try await renderedPicture {
                !$0.marker.isEmpty && $0.marker.midX > zoomed.marker.midX + 20
            }
            checkVideo(panned != nil, "rendered_pan")
            try runGeometry("center-image", in: pane)
            let centered = try await renderedPicture {
                !$0.marker.isEmpty && abs($0.marker.midX - zoomed.marker.midX) < 3
            }
            checkVideo(centered != nil, "rendered_center")
        }
        try runGeometry("deinterlace", in: pane)
        checkVideo(geometryItem("deinterlace", pane)?.state == .on, "deinterlace")
        try runGeometry("reset-video", in: pane)

        try runGeometry("rotate-clockwise", in: pane)
    }

    private func captureRotatedFrame(_ name: String) async throws {
        let rotated = try await renderedPicture { !$0.marker.isEmpty && abs($0.aspect - 9 / 16) < 0.04 }
        videoRotationVerified = rotated != nil
        checkVideo(videoRotationVerified, "rendered_rotation")
        try await saveGeometryCheckpoint(name, evidence: rotated)
    }

    private func captureFittedFrame(_ name: String) async throws {
        guard let window = app.window, let video = app.video else {
            throw VerifyError("Player or video renderer missing", blocked: true)
        }
        var fittedFrame: PictureEvidence?
        if videoRotationVerified {
            let dimensionsReported = try await waitUntil(timeout: 10) {
                self.snapshot.video.map { abs($0.displayAspect - 9 / 16) < 0.04 } == true
            }
            checkVideo(dimensionsReported, "rotated_display_dimensions")
            if dimensionsReported {
                fittedFrame = try await verifyWindowFit(window, video: video)
            }
        }
        let width = Int((video.bounds.width * 2).rounded()), height = Int((video.bounds.height * 2).rounded())
        try await saveGeometryCheckpoint(name, evidence: fittedFrame, width: width, height: height)
    }

    private func verifyWindowFit(_ window: NSWindow, video: VideoView) async throws -> PictureEvidence? {
        window.contentView?.layoutSubtreeIfNeeded()
        let before = window.frame
        guard let area = window.screen?.visibleFrame, let controller = app.windowBehaviour else {
            throw VerifyError("The player has no visible screen work area", blocked: true)
        }
        let portraitRatio: CGFloat = 9 / 16
        let maxContent = window.contentRect(forFrameRect: area).size
        let minContent = window.contentRect(forFrameRect: CGRect(origin: .zero, size: window.minSize)).size
        let chrome = controller.videoChrome
        let needsPillarbox = minContent.width - chrome.width > (maxContent.height - chrome.height) * portraitRatio
        let fit = NSMenuItem.playerCommand("fit-window-to-media", title: "Fit Window to Media", keyEquivalent: nil)
        app.performPlayerCommand(fit)
        let fitted = try await waitUntil {
            window.contentView?.layoutSubtreeIfNeeded()
            let bounds = video.bounds
            let sizeFits = needsPillarbox
                ? abs(window.frame.width - window.minSize.width) < 2 && bounds.width > bounds.height * portraitRatio
                : abs(bounds.width - bounds.height * portraitRatio) < 3
            return sizeFits && window.frame.height > before.height + 20 && area.contains(window.frame)
        }
        checkVideo(fitted, "actual_window_fit")
        guard fitted else { return nil }
        let width = Int((video.bounds.width * 2).rounded()), height = Int((video.bounds.height * 2).rounded())
        let fittedFrame = try await renderedPicture(width: width, height: height) {
            abs($0.aspect - portraitRatio) < 0.01 && $0.picture.height >= CGFloat(height - 4)
                && abs($0.picture.midX - CGFloat(width) / 2) < 3
                && (needsPillarbox ? $0.picture.width < CGFloat(width - 4) : $0.picture.width >= CGFloat(width - 6))
        }
        checkVideo(fittedFrame != nil, "fitted_frame_matches_video_area")
        return fittedFrame
    }

    private func verifyFileScopeAndShowHDR() async throws {
        let directory = options.fixture.deletingLastPathComponent()
        if videoRotationVerified {
            guard let pane = app.settings.window?.picturePane else { throw VerifyError("Video Settings missing") }
            try await loadGeometryFixture(directory.appendingPathComponent("video-settings-second.mp4"))
            let fresh = try await renderedPicture { abs($0.aspect - 16 / 9) < 0.05 }
            checkVideo(fresh != nil && geometryItem("reset-video", pane)?.isEnabled == false, "fresh_file_geometry")
            try await loadGeometryFixture(options.fixture)
            let restored = try await renderedPicture { abs($0.aspect - 9 / 16) < 0.05 }
            checkVideo(restored != nil && geometryItem("reset-video", pane)?.isEnabled == true, "restored_file_geometry")
            try runGeometry("reset-video", in: pane)
            let reset = try await renderedPicture { abs($0.aspect - 16 / 9) < 0.05 }
            checkVideo(reset != nil, "rendered_reset")
        }

        try await loadGeometryFixture(directory.appendingPathComponent("video-settings-hdr.mp4"))
        try await wait("HDR source readback from libmpv") {
            guard case .videoSettings(let view)? = self.app.client?.query(.videoSettings) else { return false }
            return view.sourceDynamicRange?.hasPrefix("HDR (PQ") == true
        }
        app.settings.show(page: .video, rememberFrame: false)
    }

    private func loadGeometryFixture(_ url: URL) async throws {
        let before = swaps
        app.application(NSApp, open: [url])
        try await wait("live fixture and video swap for \(url.lastPathComponent)") {
            self.snapshot.source?.location == url.path && self.snapshot.video != nil && self.swaps > before
                && [.playing, .paused].contains(self.snapshot.status)
        }
        if snapshot.status == .playing {
            try pressKey(" ", code: 49)
            try await wait("paused through the player responder") { self.snapshot.status == .paused }
        }
    }

    private func geometryItem(_ id: String, _ pane: PictureSettingsPane) -> NSMenuItem? {
        pane.makeGeometryMenu().items.first { $0.representedObject as? String == id }
    }

    private func runGeometry(_ id: String, in pane: PictureSettingsPane) throws {
        guard let item = geometryItem(id, pane), item.isEnabled, let action = item.action,
              NSApp.sendAction(action, to: item.target, from: item),
              app.commands.lastInvocation == .init(id: id, outcome: .ran(.applied)) else {
            throw VerifyError("The native geometry menu could not run \(id)")
        }
    }

    private func renderedPicture(width: Int = 768, height: Int = 432,
                                 matching: (PictureEvidence) -> Bool) async throws -> PictureEvidence? {
        guard let video = app.video else { throw VerifyError("Video renderer missing", blocked: true) }
        var evidence: PictureEvidence?
        _ = try await captureVideoFrame(video, width: width, height: height, timeout: 2.5) { frame in
            guard let measured = PictureEvidence(frame), matching(measured) else { return false }
            evidence = measured
            return true
        }
        return evidence
    }

    private func captureVideoSettings(_ name: String) async throws {
        guard let window = app.settings.window, window.selectedPage == .video, let root = window.contentView else {
            throw VerifyError("Video Settings unavailable")
        }
        _ = window.makeFirstResponder(nil)
        root.layoutSubtreeIfNeeded()
        if name == "settings-video-screenshots", let screenshots = window.videoPane {
            screenshots.scrollToVisible(screenshots.bounds)
        }
        let mode = try await captureSettingsImage(window, name: name)
        let shown = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        checkVideo(shown == (options.appearance == "light" ? .aqua : .darkAqua), "appearance")
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode,
            "effective_appearance": shown?.rawValue ?? "unknown",
            "requested_decoder": app.settings.videoSettings?.requestedDecoder ?? "unknown",
            "effective_decoder": app.settings.videoSettings?.effectiveDecoder ?? "unknown",
            "source_dynamic_range": app.settings.videoSettings?.sourceDynamicRange ?? "unknown",
        ])
    }

    private func saveGeometryCheckpoint(_ name: String, evidence: PictureEvidence?,
                                        width: Int = 768, height: Int = 432) async throws {
        // A failed geometry assertion still needs a checkpoint of the frame that was drawn.
        let frame: PictureEvidence
        if let evidence {
            frame = evidence
        } else {
            guard let drawn = try await renderedPicture(width: width, height: height, matching: { _ in true }) else {
                throw VerifyError("The geometry checkpoint has no rendered picture", blocked: true)
            }
            frame = drawn
        }
        let png = NSBitmapImageRep(cgImage: frame.image).representation(using: .png, properties: [:])
        guard SmokeSnapshots.write(png, in: options.output.path, as: name) else {
            throw VerifyError("Could not write the rendered geometry evidence")
        }
        observations.append([
            "name": name, "png": "\(name).png", "capture": "libmpv_fbo_2x",
            "image_bounds": dimensions(frame.picture), "marker_bounds": dimensions(frame.marker),
            "window_frame": dimensions(app.window.frame),
        ])
    }

    private func checkVideo(_ condition: Bool, _ requirement: String) {
        if !condition { failures.append("settings_video:\(requirement)") }
    }
}
