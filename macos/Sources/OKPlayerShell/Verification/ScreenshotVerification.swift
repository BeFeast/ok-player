import AppKit
import CryptoKit
import ImageIO

@MainActor
extension VerifyRun {
    func performScreenshotStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .screenshotCleanAndSubtitled:
            try await verifyCleanAndSubtitledScreenshots()
        case .screenshotClipboardCopy:
            try await verifyClipboardCopy()
        case .screenshotSettingsAndErrors:
            try await verifyScreenshotSettingsAndErrors()
        case .capture:
            guard let name = step.name, let expectation = step.expect else {
                throw VerifyError("Screenshot capture lacks name or expectation")
            }
            if expectation == .screenshotSettings {
                try await captureScreenshotSettingsWindow(name)
            } else if expectation == .screenshotEvidence {
                try await captureScreenshotPlayerWindow(name)
            } else {
                throw VerifyError("Unsupported screenshot capture expectation \(expectation.rawValue)")
            }
        default:
            throw VerifyError("Unsupported screenshot verification step \(step.action.rawValue)")
        }
    }

    private func decodeImagePixels(_ data: Data) -> (width: Int, height: Int, rgba: [UInt8])? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let cg = CGImageSourceCreateImageAtIndex(source, 0, nil) else {
            return nil
        }
        let width = cg.width
        let height = cg.height
        guard width > 0, height > 0 else { return nil }
        var rgba = [UInt8](repeating: 0, count: width * height * 4)
        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(
                data: &rgba,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: width * 4,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              ) else {
            return nil
        }
        ctx.draw(cg, in: CGRect(x: 0, y: 0, width: width, height: height))
        return (width, height, rgba)
    }

    private func brightPixelCount(_ rgba: [UInt8]) -> Int {
        var count = 0
        for index in stride(from: 0, to: rgba.count, by: 4) {
            if rgba[index] >= 170 && rgba[index + 1] >= 170 && rgba[index + 2] >= 170 {
                count += 1
            }
        }
        return count
    }

    private func differingPixelCount(_ lhs: [UInt8], _ rhs: [UInt8]) -> Int {
        guard lhs.count == rhs.count else { return -1 }
        var diff = 0
        for index in stride(from: 0, to: lhs.count, by: 4) {
            if abs(Int(lhs[index]) - Int(rhs[index])) > 40
                || abs(Int(lhs[index + 1]) - Int(rhs[index + 1])) > 40
                || abs(Int(lhs[index + 2]) - Int(rhs[index + 2])) > 40 {
                diff += 1
            }
        }
        return diff
    }

    private func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private func waitForSavedEvent(after index: Int, timeout: TimeInterval = 8.0) async throws
        -> (requestId: UInt64, path: String, displayPath: String, mode: ScreenshotMode, format: ScreenshotFormat)?
    {
        var matched: (UInt64, String, String, ScreenshotMode, ScreenshotFormat)?
        let arrived = try await waitUntil(timeout: timeout) {
            let events = self.app.screenshots.eventHistory
            guard events.count > index else { return false }
            for event in events[index...] {
                if case .saved(let reqId, let path, let display, let mode, let format) = event {
                    matched = (reqId, path, display, mode, format)
                    return true
                }
            }
            return false
        }
        return arrived ? matched : nil
    }

    private func verifyCleanAndSubtitledScreenshots() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("subtitled fixture loaded and playing with external SRT") {
            self.snapshot.source?.location == self.options.fixture.path
                && self.snapshot.status == .playing
                && self.snapshot.tracks.contains { $0.kind == .subtitle && $0.external && $0.selected }
                && self.swaps > before
        }

        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before screenshot capture") { self.snapshot.status == .paused }
        let seekSwaps = swaps
        try seek(4.0)
        try await wait("positioned at 4.0 s with active subtitle cue") {
            abs((self.snapshot.timePos ?? -1) - 4.0) <= 0.25 && self.swaps > seekSwaps
        }

        // Wait for libmpv to actually paint the bright SRT cue into the framebuffer before capturing.
        guard let video = app.video else { throw VerifyError("Video view unavailable") }
        let fw = Int((video.bounds.width * 2).rounded())
        let fh = Int((video.bounds.height * 2).rounded())
        guard try await captureVideoFrame(video, width: fw, height: fh, timeout: 8.0, matching: {
            $0.videoPresent && $0.glyphPixels > 100
        }) != nil else {
            throw VerifyError("Active subtitle cue did not render into framebuffer", blocked: true)
        }

        // Confirm OSC screenshot button is wired and enabled.
        if !app.screenshots.button.isEnabled || !app.osc.slots.contains(where: { $0.id == "screenshot" }) {
            failures.append("capture_clean_and_subtitled:osc_button")
        }

        // Intercept Finder reveals so verification never switches focus out of the app.
        var revealedPaths: [String] = []
        app.fileReveal = FileReveal(
            fileExists: { FileManager.default.fileExists(atPath: $0) },
            revealURLs: { urls in revealedPaths.append(contentsOf: urls.map(\.path)) }
        )

        // 1. Clean PNG via OSC button.
        let cleanStartIdx = app.screenshots.eventHistory.count
        app.screenshots.button.performClick(nil)
        guard let cleanEvent = try await waitForSavedEvent(after: cleanStartIdx) else {
            failures.append("capture_clean_and_subtitled:clean_save")
            return
        }
        let cleanURL = URL(fileURLWithPath: cleanEvent.path)
        guard let cleanData = try? Data(contentsOf: cleanURL),
              let cleanImg = decodeImagePixels(cleanData) else {
            failures.append("capture_clean_and_subtitled:clean_decode")
            return
        }
        let cleanBright = brightPixelCount(cleanImg.rgba)
        let cleanDigest = sha256Hex(cleanData)
        if cleanURL.pathExtension.lowercased() != "png" || cleanImg.width != 640 || cleanImg.height != 360
            || cleanBright > 10 {
            failures.append("capture_clean_and_subtitled:clean_frame_purity")
        }

        // Interactive toast verification + Finder reveal + missing-file handling.
        app.window.contentView?.layoutSubtreeIfNeeded()
        let toastView = app.statusLayer.toastView
        let toastValid = !toastView.isHidden
            && toastView.revealPath == cleanEvent.path
            && toastView.thumbnailView.image != nil
            && !toastView.actionButton.isHidden
        if !toastValid {
            failures.append("capture_clean_and_subtitled:interactive_toast")
        }
        toastView.actionButton.performClick(nil)
        if revealedPaths.last != cleanEvent.path || app.statusLayer.toast.text != "Opened file location" {
            failures.append("capture_clean_and_subtitled:finder_reveal")
        }
        app.revealSavedScreenshotInFinder(cleanEvent.path + ".missing")
        if app.statusLayer.toast.text != "Screenshot no longer exists" {
            failures.append("capture_clean_and_subtitled:missing_reveal")
        }

        // 2. Subtitled PNG at the exact same timestamp -> collision allocates -1.png, preserves clean PNG byte-for-byte.
        let subStartIdx = app.screenshots.eventHistory.count
        let cmdOutcome = app.commands.run("save-frame-with-subtitles")
        guard cmdOutcome == .performed,
              let subEvent = try await waitForSavedEvent(after: subStartIdx) else {
            failures.append("capture_clean_and_subtitled:subtitled_save")
            return
        }
        let subURL = URL(fileURLWithPath: subEvent.path)
        guard let subData = try? Data(contentsOf: subURL),
              let subImg = decodeImagePixels(subData),
              let cleanAfterData = try? Data(contentsOf: cleanURL) else {
            failures.append("capture_clean_and_subtitled:subtitled_decode")
            return
        }
        if subEvent.path == cleanEvent.path
            || !subURL.lastPathComponent.hasSuffix("-1.png")
            || sha256Hex(cleanAfterData) != cleanDigest {
            failures.append("capture_clean_and_subtitled:collision_preservation")
        }
        let subBright = brightPixelCount(subImg.rgba)
        let diffPixels = differingPixelCount(cleanImg.rgba, subImg.rgba)
        if subImg.width != 640 || subImg.height != 360 || subBright <= cleanBright + 150 || diffPixels <= 150 {
            failures.append("capture_clean_and_subtitled:subtitled_differs_from_clean")
        }
        // Keep the interactive saved-screenshot toast visible for the 2x checkpoint capture.
        app.osc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func verifyClipboardCopy() async throws {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString("stale", forType: .string)

        let startIdx = app.screenshots.eventHistory.count
        // Shift+C triggers copy-frame through the real shortcut router.
        try pressKey("C", code: 8, modifiers: [.shift])

        var clipboardTempPath: String?
        let ready = try await waitUntil(timeout: 8.0) {
            let events = self.app.screenshots.eventHistory
            guard events.count > startIdx else { return false }
            for event in events[startIdx...] {
                if case .clipboardReady(_, let path) = event {
                    clipboardTempPath = path
                    return true
                }
            }
            return false
        }
        guard ready, let tempPath = clipboardTempPath else {
            failures.append("capture_clean_and_subtitled:clipboard_event")
            return
        }

        guard let pngData = pasteboard.data(forType: .png),
              let img = decodeImagePixels(pngData) else {
            failures.append("capture_clean_and_subtitled:clipboard_image")
            return
        }
        if img.width != 640 || img.height != 360 || brightPixelCount(img.rgba) > 10 {
            failures.append("capture_clean_and_subtitled:clipboard_clean_pixels")
        }

        // Staged temp PNG must be deleted immediately after pasteboard handoff.
        let cleaned = try await waitUntil(timeout: 2.0) {
            !FileManager.default.fileExists(atPath: tempPath)
        }
        if !cleaned {
            failures.append("capture_clean_and_subtitled:clipboard_temp_cleanup")
        }

        let toastView = app.statusLayer.toastView
        if toastView.isHidden
            || toastView.label.stringValue != "Frame copied"
            || toastView.thumbnailView.image == nil
            || toastView.revealPath != nil {
            failures.append("capture_clean_and_subtitled:clipboard_toast")
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func verifyScreenshotSettingsAndErrors() async throws {
        app.settings.show(page: .video, rememberFrame: false)
        try await wait("Settings → Video pane visible") {
            self.app.settings.window?.isVisible == true
                && self.app.settings.window?.selectedPage == .video
                && self.app.settings.window?.videoPane != nil
        }
        guard let settingsWindow = app.settings.window,
              let pane = settingsWindow.videoPane else {
            failures.append("capture_clean_and_subtitled:settings_pane")
            return
        }

        // Switch format to JPEG via segmented control.
        pane.formatControl.selectedSegment = 1
        _ = NSApp.sendAction(pane.formatControl.action!, to: pane.formatControl.target, from: pane.formatControl)
        let settingsFile = options.profile.appendingPathComponent("config/settings.json")
        let persistedJpeg = try await waitUntil(timeout: 3.0) {
            guard let data = try? Data(contentsOf: settingsFile),
                  let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let shots = doc["screenshots"] as? [String: Any] else { return false }
            return (shots["format"] as? String) == "jpeg"
        }
        if !persistedJpeg || app.settings.screenshotSettings.format != .jpeg {
            failures.append("capture_clean_and_subtitled:jpeg_settings_persist")
        }

        // Press C on player window twice: produces .jpg and -1.jpg without overwriting the first.
        app.window.makeKeyAndOrderFront(nil)
        let jpg1Idx = app.screenshots.eventHistory.count
        try pressKey("c", code: 8)
        guard let jpg1 = try await waitForSavedEvent(after: jpg1Idx) else {
            failures.append("capture_clean_and_subtitled:jpeg_save")
            return
        }
        let jpg1URL = URL(fileURLWithPath: jpg1.path)
        guard let jpg1Data = try? Data(contentsOf: jpg1URL),
              jpg1Data.count >= 2, jpg1Data[0] == 0xFF, jpg1Data[1] == 0xD8,
              let jpg1Img = decodeImagePixels(jpg1Data),
              jpg1Img.width == 640, jpg1Img.height == 360 else {
            failures.append("capture_clean_and_subtitled:jpeg_decode")
            return
        }
        let jpg1Digest = sha256Hex(jpg1Data)

        let jpg2Idx = app.screenshots.eventHistory.count
        try pressKey("c", code: 8)
        guard let jpg2 = try await waitForSavedEvent(after: jpg2Idx) else {
            failures.append("capture_clean_and_subtitled:jpeg_collision")
            return
        }
        if jpg2.path == jpg1.path
            || !URL(fileURLWithPath: jpg2.path).lastPathComponent.hasSuffix("-1.jpg")
            || (try? Data(contentsOf: jpg1URL)).map(sha256Hex) != jpg1Digest {
            failures.append("capture_clean_and_subtitled:jpeg_collision_preserve")
        }

        // Unwritable destination (regular file instead of directory) must fail explicitly with zero false success.
        let blockedFile = options.profile.appendingPathComponent("unwritable-target")
        try Data("blocker".utf8).write(to: blockedFile)
        app.settings.setScreenshotDirectory(blockedFile.path)
        if !app.settings.screenshotSettings.canResetDirectory {
            failures.append("capture_clean_and_subtitled:custom_dir_set")
        }

        let failIdx = app.screenshots.eventHistory.count
        app.screenshots.saveClean()
        var failedMessage: String?
        var unexpectedSaved = false
        let failedArrived = try await waitUntil(timeout: 5.0) {
            let events = self.app.screenshots.eventHistory
            guard events.count > failIdx else { return false }
            for event in events[failIdx...] {
                switch event {
                case .failed(_, let message):
                    failedMessage = message
                    return true
                case .saved:
                    unexpectedSaved = true
                default:
                    break
                }
            }
            return false
        }
        if !failedArrived || unexpectedSaved || (failedMessage?.isEmpty ?? true) {
            failures.append("capture_clean_and_subtitled:unwritable_failure")
        }

        // Reset save folder to default via Settings → Video button and bring Settings forward for 2x capture.
        pane.resetDirectoryButton.performClick(nil)
        if app.settings.screenshotSettings.canResetDirectory || pane.resetDirectoryButton.isEnabled {
            failures.append("capture_clean_and_subtitled:reset_directory")
        }
        settingsWindow.makeKeyAndOrderFront(nil)
        settingsWindow.contentView?.layoutSubtreeIfNeeded()
        settingsWindow.displayIfNeeded()
    }

    private func captureScreenshotPlayerWindow(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Player window unavailable for screenshot capture", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        guard let frame = try await captureVideoFrame(video, width: frameWidth, height: frameHeight, matching: {
            $0.videoPresent
        }) else {
            throw VerifyError("No decoded 2× video frame for \(name)", blocked: true)
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: frame.image),
              let bytes = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Cannot capture player window at \(name)", blocked: true)
        }
        let filename = name + ".png"
        try bytes.write(to: options.output.appendingPathComponent(filename))
        observations.append([
            "name": name,
            "png": filename,
            "render_scale": 2,
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "toast_visible": !app.statusLayer.toastView.isHidden,
            "toast_text": app.statusLayer.toast.text ?? "",
            "toast_has_thumbnail": app.statusLayer.toastView.thumbnailView.image != nil,
            "toast_interactive": app.statusLayer.toastView.revealPath != nil,
        ])
        print("OKP_VERIFY captured \(name)")
    }

    private func captureScreenshotSettingsWindow(_ name: String) async throws {
        guard let window = app.settings.window, window.isVisible, let root = window.contentView else {
            throw VerifyError("Settings window unavailable for screenshot capture", blocked: true)
        }
        _ = window.makeFirstResponder(nil)
        root.layoutSubtreeIfNeeded()
        if let pane = window.videoPane { pane.scrollToVisible(pane.bounds) }
        window.displayIfNeeded()
        let mode = try await captureSettingsImage(window, name: name)
        observations.append([
            "name": name,
            "png": "\(name).png",
            "capture": mode,
            "window_id": window.windowNumber,
            "selected_page": window.selectedPage.rawValue,
            "format": app.settings.screenshotSettings.format.rawValue,
            "can_reset_directory": app.settings.screenshotSettings.canResetDirectory,
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
