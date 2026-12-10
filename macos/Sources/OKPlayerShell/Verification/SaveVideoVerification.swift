import AppKit
import CryptoKit

@MainActor
extension VerifyRun {
    func performSaveVideoStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .saveVideoPrepareAndProgress:
            try await verifySaveVideoPrepareAndProgress()
        case .saveVideoCancelFailAndComplete:
            try await verifySaveVideoCancelFailAndComplete()
        case .saveVideoPrivateAndLocal:
            try await verifySaveVideoPrivateAndLocal()
        case .capture:
            guard let name = step.name, let expectation = step.expect else {
                throw VerifyError("Save video capture lacks name or expectation")
            }
            if expectation == .saveVideoProgress {
                try await captureSaveVideoWindow(name, includeProgressPanel: true)
            } else if expectation == .saveVideoCompleted {
                try await captureSaveVideoWindow(name, includeProgressPanel: false)
            } else {
                throw VerifyError("Unsupported save video capture expectation \(expectation.rawValue)")
            }
        default:
            throw VerifyError("Unsupported save video verification step \(step.action.rawValue)")
        }
    }

    private func saveDestDirectory() -> URL {
        options.profile.appendingPathComponent("saved-videos", isDirectory: true)
    }

    private func fixtureMkvPath() -> URL {
        options.fixture.deletingLastPathComponent().appendingPathComponent("save-video-fixture.mkv")
    }

    private func sha256HexSave(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private func configureFakeYtDlpForSave() async throws {
        guard let ytDlp = options.ytDlpExecutable else {
            throw VerifyError("save-online-video requires --verify-yt-dlp")
        }
        guard let client = app.client else {
            throw VerifyError("No playback session")
        }
        let reply = client.dispatch(.configureUrlResolver(
            mode: .executable,
            executable: ytDlp.path,
            timeoutMs: 8_000
        ))
        if case .rejected = reply {
            throw VerifyError("Failed to configure fake yt-dlp for save-online-video")
        }
        // Keep background replay-cache downloads off so fake yt-dlp runs only for explicit Save Video.
        // Turning it off posts a "Replay cache off" notice that reaches the toast with a later
        // batch. On a slow runner that batch could be drained after the fixture opened and still
        // be on screen when Save Video was prepared, which reads as an early save (#1071). Wait
        // for the setup's own notice and dismiss it before anything is opened.
        let replayCacheOff = client.dispatch(.replayCache(action: .setEnabled(enabled: false)))
        if case .applied = replayCacheOff {
            try await wait("save-online-video setup replay cache off notice", timeout: 10) {
                self.app.statusLayer.toast.text == "Replay cache off"
            }
            app.statusLayer.toast.dismiss()
        }
    }

    private func openOnlineFixtureURL(_ urlString: String, expectedTitle: String) async throws {
        let before = swaps
        app.play(MediaSource(kind: .url, location: urlString))
        try await wait("online fixture \(urlString) playing with decoded frame", timeout: 12) {
            self.snapshot.source == MediaSource(kind: .url, location: urlString)
                && self.snapshot.title == expectedTitle
                && self.snapshot.status == .playing
                && self.swaps > before
        }
    }

    private func verifySaveVideoPrepareAndProgress() async throws {
        try await configureFakeYtDlpForSave()
        let destDir = saveDestDirectory()
        try FileManager.default.createDirectory(at: destDir, withIntermediateDirectories: true)

        // Seed unrelated files (including an unrelated .partial) that cancellation MUST preserve.
        let unrelatedPartial = destDir.appendingPathComponent(".keep-other.mkv.partial")
        let unrelatedFile = destDir.appendingPathComponent("keep-me.txt")
        try Data("other-partial".utf8).write(to: unrelatedPartial)
        try Data("other-file".utf8).write(to: unrelatedFile)

        // While idle, save-video command is available but disabled.
        if case .commandRegistry(let idleRows)? = app.client?.query(.commandRegistry(fullscreen: false, miniPlayer: false)),
           let idleSave = idleRows.first(where: { $0.id == "save-video" }) {
            if !idleSave.available || idleSave.enabled {
                failures.append("save_online_video:idle_command_state")
            }
        } else {
            failures.append("save_online_video:idle_command_state")
        }

        let cancelURL = "https://www.youtube.com/watch?v=oksavecancel"
        try await openOnlineFixtureURL(cancelURL, expectedTitle: "Loopback Cancel Fixture")

        // With online media active, save-video command is available and enabled.
        if case .commandRegistry(let onlineRows)? = app.client?.query(.commandRegistry(fullscreen: false, miniPlayer: false)),
           let onlineSave = onlineRows.first(where: { $0.id == "save-video" }) {
            if !onlineSave.available || !onlineSave.enabled {
                failures.append("save_online_video:online_command_enabled")
            }
        } else {
            failures.append("save_online_video:online_command_enabled")
        }

        let cancelTarget = destDir.appendingPathComponent("Loopback Cancel Fixture.mkv")
        var observedSuggested: String?
        var observedExt: String?
        var preparedExposedEarly = false
        var deferredPickerCompletion: ((SavePanelOutcome) -> Void)?

        app.saveVideo.presentSavePanel = { suggested, ext, _, completion in
            observedSuggested = suggested
            observedExt = ext
            // At prepare time (before user accepts destination), no completion or output may exist!
            if self.app.saveVideo.lastSavedPath != nil
                || !self.app.statusLayer.toastView.isHidden
                || FileManager.default.fileExists(atPath: cancelTarget.path) {
                preparedExposedEarly = true
            }
            deferredPickerCompletion = completion
        }

        let cmdOutcome = app.commands.run("save-video")
        if cmdOutcome != .performed || observedSuggested != "Loopback Cancel Fixture.mkv" || observedExt != "mkv" {
            failures.append("save_online_video:prepare_and_suggested_name")
        }
        if preparedExposedEarly {
            failures.append("save_online_video:prepared_not_completed")
        }

        // Confirm destination -> download starts and pauses at 45% on loopback gate.
        deferredPickerCompletion?(.selected(cancelTarget))

        let reachedProgress = try await waitUntil(timeout: 8.0) {
            guard let panel = self.app.saveVideo.progressPanel, panel.window.isVisible else { return false }
            return panel.stageLabel.stringValue.contains("45%")
                && panel.destinationLabel.stringValue == "Loopback Cancel Fixture.mkv"
                && !panel.progressBar.isIndeterminate
                && abs(panel.progressBar.doubleValue - 45.0) < 0.001
                && panel.cancelButton.isEnabled
        }
        if !reachedProgress {
            failures.append("save_online_video:progress_panel")
        }
        // Final target MUST NOT exist while still downloading.
        if FileManager.default.fileExists(atPath: cancelTarget.path) {
            failures.append("save_online_video:no_early_target_file")
        }
        app.osc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
        app.saveVideo.progressPanel?.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func verifySaveVideoCancelFailAndComplete() async throws {
        let destDir = saveDestDirectory()
        let cancelTarget = destDir.appendingPathComponent("Loopback Cancel Fixture.mkv")
        let unrelatedPartial = destDir.appendingPathComponent(".keep-other.mkv.partial")
        let unrelatedFile = destDir.appendingPathComponent("keep-me.txt")

        // 1. Click Cancel on the live progress panel.
        let cancelEventStart = app.saveVideo.eventHistory.count
        guard let panel = app.saveVideo.progressPanel else {
            failures.append("save_online_video:cancel_panel_missing")
            return
        }
        panel.cancelButton.performClick(nil)

        let canceled = try await waitUntil(timeout: 8.0) {
            let events = self.app.saveVideo.eventHistory
            guard events.count > cancelEventStart else { return false }
            return events[cancelEventStart...].contains {
                if case .canceled = $0 { return true }
                return false
            }
        }
        let destEntriesAfterCancel = (try? FileManager.default.contentsOfDirectory(atPath: destDir.path)) ?? []
        let ownedLeftovers = destEntriesAfterCancel.filter {
            $0.hasPrefix(".ok-player-save-download-") || $0.contains(".ok-player-")
        }
        if !canceled
            || panel.window.isVisible
            || FileManager.default.fileExists(atPath: cancelTarget.path)
            || !ownedLeftovers.isEmpty
            || !FileManager.default.fileExists(atPath: unrelatedPartial.path)
            || !FileManager.default.fileExists(atPath: unrelatedFile.path) {
            failures.append("save_online_video:cancel_cleanup")
        }

        // 2. Deterministic failure resolver variant cleans owned staging and reports failure.
        let failURL = "https://www.youtube.com/watch?v=oksavefail"
        try await openOnlineFixtureURL(failURL, expectedTitle: "Loopback Fail Fixture")
        let failTarget = destDir.appendingPathComponent("Loopback Fail Fixture.mkv")
        app.saveVideo.presentSavePanel = { _, _, _, completion in
            completion(.selected(failTarget))
        }
        let failStart = app.saveVideo.eventHistory.count
        _ = app.commands.run("save-video")
        let failedArrived = try await waitUntil(timeout: 8.0) {
            let events = self.app.saveVideo.eventHistory
            guard events.count > failStart else { return false }
            return events[failStart...].contains {
                if case .failed = $0 { return true }
                return false
            }
        }
        let destEntriesAfterFail = (try? FileManager.default.contentsOfDirectory(atPath: destDir.path)) ?? []
        let failLeftovers = destEntriesAfterFail.filter {
            $0.hasPrefix(".ok-player-save-download-") || $0.contains(".ok-player-")
        }
        if !failedArrived
            || FileManager.default.fileExists(atPath: failTarget.path)
            || !failLeftovers.isEmpty
            || !FileManager.default.fileExists(atPath: unrelatedPartial.path) {
            failures.append("save_online_video:failure_cleanup")
        }

        // 3. Retry & save via native destination chooser (first test mismatched extension -> ChooseAgain, then valid .mkv).
        let okURL = "https://www.youtube.com/watch?v=oksave"
        try await openOnlineFixtureURL(okURL, expectedTitle: "Loopback Save Fixture")

        var revealedPaths: [String] = []
        app.fileReveal = FileReveal(
            fileExists: { FileManager.default.fileExists(atPath: $0) },
            revealURLs: { urls in revealedPaths.append(contentsOf: urls.map(\.path)) }
        )

        let wrongExtTarget = destDir.appendingPathComponent("Saved Loopback.mp4")
        let finalTarget = destDir.appendingPathComponent("Saved Loopback.mkv")
        var pickerAttempt = 0
        app.saveVideo.presentSavePanel = { _, _, _, completion in
            pickerAttempt += 1
            if pickerAttempt == 1 {
                completion(.selected(wrongExtTarget))
            } else {
                completion(.selected(finalTarget))
            }
        }

        let saveStart = app.saveVideo.eventHistory.count
        _ = app.commands.run("save-video")
        var savedEvent: (path: String, displayPath: String, ext: String, recorded: Bool)?
        let savedArrived = try await waitUntil(timeout: 12.0) {
            let events = self.app.saveVideo.eventHistory
            guard events.count > saveStart else { return false }
            for event in events[saveStart...] {
                if case .saved(_, let url, let path, let displayPath, let ext, _, let recorded, _) = event,
                   url == okURL {
                    savedEvent = (path, displayPath, ext, recorded)
                    return true
                }
            }
            return false
        }
        guard savedArrived, let saved = savedEvent else {
            failures.append("save_online_video:complete_save")
            return
        }

        let expectedBytes = try Data(contentsOf: fixtureMkvPath())
        let actualBytes = try? Data(contentsOf: finalTarget)
        if pickerAttempt != 2
            || saved.path != finalTarget.path
            || saved.ext != "mkv"
            || !saved.recorded
            || FileManager.default.fileExists(atPath: wrongExtTarget.path)
            || actualBytes.map(sha256HexSave) != sha256HexSave(expectedBytes) {
            failures.append("save_online_video:output_integrity_and_extension")
        }

        // Verify saved-videos.json maps original URL -> final path, and History keeps original URL identity.
        let indexPath = options.profile.appendingPathComponent("data/saved-videos.json")
        if let indexData = try? Data(contentsOf: indexPath),
           let doc = try? JSONSerialization.jsonObject(with: indexData) as? [String: Any],
           let videos = doc["videos"] as? [String: [String: Any]],
           let record = videos[okURL],
           (record["path"] as? String) == finalTarget.path,
           videos[finalTarget.path] == nil {
            // Original URL identity verified.
        } else {
            failures.append("save_online_video:original_url_mapping")
        }

        // Verify interactive saved toast renders real extension/path and Finder reveal works.
        app.window.contentView?.layoutSubtreeIfNeeded()
        let toastView = app.statusLayer.toastView
        let toastOk = !toastView.isHidden
            && toastView.label.stringValue == "Video saved to"
            && toastView.revealPath == finalTarget.path
            && !toastView.actionButton.isHidden
            && toastView.actionButton.attributedTitle.string.hasSuffix(".mkv")
        if !toastOk {
            failures.append("save_online_video:saved_toast")
        }

        // Keep the interactive saved toast up for the checkpoint screenshot before clicking reveal.
        app.osc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func verifySaveVideoPrivateAndLocal() async throws {
        let destDir = saveDestDirectory()
        let finalTarget = destDir.appendingPathComponent("Saved Loopback.mkv")

        // Verify clicking the interactive saved toast reveals the saved video in Finder.
        var revealedPaths: [String] = []
        app.fileReveal = FileReveal(
            fileExists: { FileManager.default.fileExists(atPath: $0) },
            revealURLs: { urls in revealedPaths.append(contentsOf: urls.map(\.path)) }
        )
        app.statusLayer.toastView.actionButton.performClick(nil)
        if revealedPaths.last != finalTarget.path || app.statusLayer.toast.text != "Opened file location" {
            failures.append("save_online_video:finder_reveal")
        }

        // Private Session: explicit Save Video writes the chosen file but creates NO URL-to-file mapping.
        _ = app.client?.dispatch(.history(action: .setPrivate(enabled: true)))
        try await wait("private session enabled") { self.app.client?.store.privateSession == true }

        let privateURL = "https://www.youtube.com/watch?v=oksaveprivate"
        try await openOnlineFixtureURL(privateURL, expectedTitle: "Loopback Private Save Fixture")
        let privateTarget = destDir.appendingPathComponent("Private Loopback.mkv")
        app.saveVideo.presentSavePanel = { _, _, _, completion in
            completion(.selected(privateTarget))
        }
        let privStart = app.saveVideo.eventHistory.count
        _ = app.commands.run("save-video")
        var privRecorded: Bool?
        let privSaved = try await waitUntil(timeout: 12.0) {
            let events = self.app.saveVideo.eventHistory
            guard events.count > privStart else { return false }
            for event in events[privStart...] {
                if case .saved(_, let url, _, _, _, _, let recorded, _) = event, url == privateURL {
                    privRecorded = recorded
                    return true
                }
            }
            return false
        }
        let indexPath = options.profile.appendingPathComponent("data/saved-videos.json")
        let indexData = try? Data(contentsOf: indexPath)
        let indexDoc = indexData.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
        let videos = indexDoc?["videos"] as? [String: Any] ?? [:]
        let expectedBytes = try Data(contentsOf: fixtureMkvPath())
        let privateBytes = try? Data(contentsOf: privateTarget)
        if !privSaved
            || privRecorded != false
            || privateBytes.map(sha256HexSave) != sha256HexSave(expectedBytes)
            || videos[privateURL] != nil {
            failures.append("save_online_video:private_suppression")
        }

        // Local file disables save-video command.
        let beforeLocal = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("local fixture loaded", timeout: 10) {
            self.snapshot.source?.location == self.options.fixture.path
                && self.snapshot.status == .playing
                && self.swaps > beforeLocal
        }
        if case .commandRegistry(let localRows)? = app.client?.query(.commandRegistry(fullscreen: false, miniPlayer: false)),
           let localSave = localRows.first(where: { $0.id == "save-video" }) {
            if !localSave.available || localSave.enabled {
                failures.append("save_online_video:local_command_disabled")
            }
        } else {
            failures.append("save_online_video:local_command_disabled")
        }
    }

    private func captureSaveVideoWindow(_ name: String, includeProgressPanel: Bool) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Player window unavailable for save video capture", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        guard let frame = try await captureVideoFrame(video, width: frameWidth, height: frameHeight, matching: {
            $0.hasPicture
        }) else {
            throw VerifyError("No decoded 2× video frame for \(name)", blocked: true)
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = includeProgressPanel ? nil : await captureCompositor(width: width, height: height)
        var image = compositor ?? windowComposite(root: root, video: video, frame: frame.image)
        if includeProgressPanel,
           let base = image,
           let panelWindow = app.saveVideo.progressPanel?.window,
           let panelRoot = panelWindow.contentView {
            panelRoot.layoutSubtreeIfNeeded()
            panelWindow.displayIfNeeded()
            if let composed = compositeSavePanel(
                over: base,
                panelRoot: panelRoot,
                appearance: panelWindow.effectiveAppearance
            ) {
                image = composed
            }
        }
        guard let finalImage = image,
              let bytes = NSBitmapImageRep(cgImage: finalImage).representation(using: .png, properties: [:]) else {
            throw VerifyError("Cannot capture save video window at \(name)", blocked: true)
        }
        let filename = name + ".png"
        try bytes.write(to: options.output.appendingPathComponent(filename))
        observations.append([
            "name": name,
            "png": filename,
            "render_scale": 2,
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "progress_visible": app.saveVideo.progressPanel?.window.isVisible == true,
            "progress_stage": app.saveVideo.progressPanel?.stageLabel.stringValue ?? "",
            "toast_visible": !app.statusLayer.toastView.isHidden,
            "toast_text": app.statusLayer.toast.text ?? "",
            "toast_interactive": app.statusLayer.toastView.revealPath != nil,
        ])
        print("OKP_VERIFY captured \(name)")
    }

    private func compositeSavePanel(over base: CGImage, panelRoot: NSView, appearance: NSAppearance) -> CGImage? {
        let scale: CGFloat = 2
        let panelPoints = panelRoot.bounds.size
        guard panelPoints.width > 0, panelPoints.height > 0 else { return nil }
        let pixelsW = Int((panelPoints.width * scale).rounded())
        let pixelsH = Int((panelPoints.height * scale).rounded())
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: pixelsW,
            pixelsHigh: pixelsH,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .calibratedRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { return nil }
        rep.size = panelPoints
        guard let repCtx = NSGraphicsContext(bitmapImageRep: rep) else { return nil }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = repCtx
        appearance.performAsCurrentDrawingAppearance {
            panelRoot.displayIgnoringOpacity(panelRoot.bounds, in: repCtx)
        }
        NSGraphicsContext.restoreGraphicsState()
        guard let panelCG = rep.cgImage else { return nil }

        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(
                data: nil,
                width: base.width,
                height: base.height,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              ) else { return nil }
        let fullRect = CGRect(x: 0, y: 0, width: base.width, height: base.height)
        ctx.draw(base, in: fullRect)

        let drawW = CGFloat(panelCG.width)
        let drawH = CGFloat(panelCG.height)
        let originX = floor((CGFloat(base.width) - drawW) / 2)
        let originY = floor((CGFloat(base.height) - drawH) / 2)
        let panelRect = CGRect(x: originX, y: originY, width: drawW, height: drawH)

        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 28, color: NSColor.black.withAlphaComponent(0.38).cgColor)
        let clipPath = CGPath(roundedRect: panelRect, cornerWidth: 12 * scale, cornerHeight: 12 * scale, transform: nil)
        ctx.addPath(clipPath)
        ctx.setFillColor(NSColor.black.cgColor)
        ctx.fillPath()
        ctx.restoreGState()

        ctx.saveGState()
        ctx.addPath(clipPath)
        ctx.clip()
        ctx.draw(panelCG, in: panelRect)
        ctx.restoreGState()

        ctx.saveGState()
        ctx.addPath(clipPath)
        ctx.setStrokeColor(NSColor.white.withAlphaComponent(0.16).cgColor)
        ctx.setLineWidth(scale)
        ctx.strokePath()
        ctx.restoreGState()

        return ctx.makeImage()
    }
}
