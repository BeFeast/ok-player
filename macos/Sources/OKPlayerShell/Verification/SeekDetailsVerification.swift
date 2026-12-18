import AppKit

@MainActor
extension VerifyRun {
    private var seekOsc: TransportOverlay { app.osc }
    private var seekChaptersPane: ChaptersPane { app.upNext.panel.chaptersPane }

    func performSeekDetailsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .seekThumbOpenAndHoverRapid:
            try await seekThumbOpenAndHoverRapid()
        case .seekThumbSwitchToStream:
            try await seekThumbSwitchToStream()
        case .seekAbReadoutScrubAndStep:
            try await seekAbReadoutScrubAndStep()
        case .seekAbSetLoopAndCapture:
            try await seekAbSetLoopAndCapture()
        case .seekAbVerifyLoopClearAndLive:
            try await seekAbVerifyLoopClearAndLive()
        case .capture:
            guard let name = step.name, step.expect == .seekDetails else {
                throw VerifyError("Seek details capture lacks name or seek_details expectation")
            }
            try await captureSeekDetails(name)
        default:
            throw VerifyError("Unsupported seek details step \(step.action.rawValue)")
        }
    }

    private func positionSeekWindow() {
        if let area = app.window.screen?.visibleFrame {
            let width = min(1280, area.width)
            let height = min(800, area.height)
            app.window.setFrame(
                NSRect(x: area.midX - width / 2, y: area.midY - height / 2, width: width, height: height),
                display: true
            )
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func dominantChannel(of image: NSImage?) -> String? {
        guard let image,
              let cg = image.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return nil }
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
              ) else { return nil }
        ctx.draw(cg, in: CGRect(x: 0, y: 0, width: width, height: height))
        var rSum = 0.0
        var gSum = 0.0
        var bSum = 0.0
        let count = Double(width * height)
        for index in stride(from: 0, to: rgba.count, by: 4) {
            rSum += Double(rgba[index])
            gSum += Double(rgba[index + 1])
            bSum += Double(rgba[index + 2])
        }
        let r = rSum / count
        let g = gSum / count
        let b = bSum / count
        if r > g + 35 && r > b + 35 { return "red" }
        if g > r + 35 && g > b + 35 { return "green" }
        if b > r + 35 && b > g + 35 { return "blue" }
        return "neutral(\(Int(r)),\(Int(g)),\(Int(b)))"
    }

    private func httpSource(_ route: String) throws -> MediaSource {
        guard let base = options.httpFixture else {
            throw VerifyError("Missing loopback HTTP fixture for seek details scenario")
        }
        return MediaSource(kind: .url, location: base.appendingPathComponent(route).absoluteString)
    }

    // MARK: - chapter-thumbnails

    private func seekThumbOpenAndHoverRapid() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("local chaptered fixture loaded with 3 chapters") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing &&
                self.swaps > before &&
                self.seekChaptersPane.view.chapters.count == 3
        }

        positionSeekWindow()
        seekOsc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before chapter thumbnails check") { self.snapshot.status == .paused }
        let seekSwaps = swaps
        try seek(1.5)
        try await wait("playhead positioned at 1.5 s") {
            abs((self.snapshot.timePos ?? -1) - 1.5) <= 0.25 && self.swaps > seekSwaps
        }

        // Open Chapters panel and verify all 3 distinct chapter thumbnails decode.
        app.upNext.button.performClick(nil)
        try await wait("all 3 chapter thumbnails decoded") {
            self.app.upNext.isShown &&
                self.seekChaptersPane.chapterRows.count == 3 &&
                self.seekChaptersPane.chapterRows.allSatisfy(\.hasDecodedThumbnail)
        }
        let chapterColors = seekChaptersPane.chapterRows.map { dominantChannel(of: $0.decodedImage) }
        if chapterColors != ["red", "green", "blue"] {
            failures.append("chapter_thumbnails:chapter_row_frames")
        }

        // Hover two positions rapidly: Chapter 0 (red, 3s) then Chapter 2 (blue, 15s).
        seekOsc.hoverScrubber(atFraction: 3.0 / 18.0)
        seekOsc.hoverScrubber(atFraction: 15.0 / 18.0)
        let previewDecoded = try await waitUntil(timeout: 8.0) {
            !self.seekOsc.seekPreview.isHidden &&
                self.seekOsc.seekPreview.hasDecodedThumbnail &&
                self.seekOsc.seekPreview.timeLabel.stringValue == "00:15" &&
                self.seekOsc.seekPreview.chapterLabel.stringValue == "The Confrontation"
        }
        let hoverColor = dominantChannel(of: seekOsc.seekPreview.thumbnailView.image)
        if !previewDecoded || hoverColor != "blue" {
            failures.append("chapter_thumbnails:latest_hover_frame")
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func seekThumbSwitchToStream() async throws {
        // Start a fresh hover decode on the local file (Chapter 1 green, 9s),
        // then switch source mid-request to an equivalent finite HTTP stream.
        seekOsc.hoverScrubber(atFraction: 9.0 / 18.0)
        let stream = try httpSource("stream.mp4")
        let before = swaps
        app.play(stream)
        try await wait("finite HTTP stream loaded with positive duration") {
            self.snapshot.source == stream &&
                (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                (self.snapshot.duration ?? 0) >= 12.0 &&
                self.swaps > before
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("stream paused for hover check") { self.snapshot.status == .paused }
        // Close Chapters panel for a clean time-only hover screenshot.
        if app.upNext.isShown { app.upNext.hide() }
        seekOsc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()

        // Hover mid-stream and wait briefly for any late local decode to try arriving.
        seekOsc.hoverScrubber(atFraction: 0.5)
        try await Task.sleep(nanoseconds: 450_000_000)

        let preview = seekOsc.seekPreview
        let timeOnlyValid = !preview.isHidden &&
            preview.currentPreview?.capability == .timeOnly &&
            !preview.hasDecodedThumbnail &&
            preview.timeLabel.stringValue.contains(":")
        if !timeOnlyValid {
            failures.append("chapter_thumbnails:stale_source_guard")
        }
        // Chapters panel must not carry any stale local chapter thumbnails either.
        if seekChaptersPane.chapterRows.contains(where: \.hasDecodedThumbnail) {
            failures.append("chapter_thumbnails:stale_chapter_rows")
        }
    }

    // MARK: - osc-seek-and-ab

    private func seekAbReadoutScrubAndStep() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("finite chaptered clip loaded for seek and A-B run") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing &&
                (self.snapshot.duration ?? 0) >= 17.0 &&
                self.swaps > before
        }

        positionSeekWindow()
        seekOsc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused at start of seek run") { self.snapshot.status == .paused }
        try seek(1.5)
        try await wait("positioned at 1.5 s") {
            abs((self.snapshot.timePos ?? -1) - 1.5) <= 0.25
        }

        // 1. Click the video time readout: total -> remaining -> total.
        let initialTotal = seekOsc.trailingLabel.title
        seekOsc.trailingLabel.performClick(nil)
        let remaining = seekOsc.trailingLabel.title
        seekOsc.trailingLabel.performClick(nil)
        let restoredTotal = seekOsc.trailingLabel.title
        interactionChecks.append(["name": "time-readout", "initial": initialTotal,
                                  "remaining": remaining, "restored": restoredTotal])
        if initialTotal != seekOsc.transport?.total || !remaining.hasPrefix("-")
            || remaining != seekOsc.transport?.remaining || restoredTotal != initialTotal {
            failures.append("osc_seek_and_ab:time_readout_toggle")
        }

        // 2. Scrub and release via real mouse events on ScrubberView.
        let scrubFraction = 5.0 / 18.0
        let scrubber = seekOsc.scrubber
        let usable = max(1, scrubber.bounds.width - 2 * ScrubberView.inset)
        let startPt = scrubber.convert(NSPoint(x: ScrubberView.inset + usable * 0.2, y: scrubber.bounds.midY), to: nil)
        let endPt = scrubber.convert(NSPoint(x: ScrubberView.inset + usable * scrubFraction, y: scrubber.bounds.midY), to: nil)
        let ts = ProcessInfo.processInfo.systemUptime
        guard let down = NSEvent.mouseEvent(with: .leftMouseDown, location: startPt, modifierFlags: [],
                                            timestamp: ts, windowNumber: app.window.windowNumber, context: nil,
                                            eventNumber: 1, clickCount: 1, pressure: 1),
              let drag = NSEvent.mouseEvent(with: .leftMouseDragged, location: endPt, modifierFlags: [],
                                            timestamp: ts + 0.02, windowNumber: app.window.windowNumber, context: nil,
                                            eventNumber: 2, clickCount: 1, pressure: 1),
              let up = NSEvent.mouseEvent(with: .leftMouseUp, location: endPt, modifierFlags: [],
                                          timestamp: ts + 0.04, windowNumber: app.window.windowNumber, context: nil,
                                          eventNumber: 3, clickCount: 1, pressure: 0) else {
            throw VerifyError("Could not build scrubber mouse events")
        }
        let scrubSwaps = swaps
        scrubber.mouseDown(with: down)
        scrubber.mouseDragged(with: drag)
        scrubber.mouseUp(with: up)
        let scrubLanded = try await waitUntil(timeout: 5.0) {
            abs((self.snapshot.timePos ?? -1) - 5.0) <= 0.45 && self.swaps > scrubSwaps
        }
        if !scrubLanded {
            failures.append("osc_seek_and_ab:scrub_release")
        }

        // 3. Step a frame forward (.) and back (,) and assert real 24 fps frame readout.
        try pressKey(".", code: 47)
        let steppedForward = try await waitUntil(timeout: 4.0) {
            let text = self.app.statusLayer.toastView.label.stringValue
            return !self.app.statusLayer.toastView.isHidden && text.contains("· Frame ")
        }
        let forwardToast = app.statusLayer.toastView.label.stringValue
        let details = seekOsc.seekDetails
        if !steppedForward || abs((details?.containerFps ?? 0) - 24.0) > 1.0 {
            failures.append("osc_seek_and_ab:frame_step_fps")
        }
        try pressKey(",", code: 43)
        let steppedBack = try await waitUntil(timeout: 4.0) {
            let text = self.app.statusLayer.toastView.label.stringValue
            return !self.app.statusLayer.toastView.isHidden &&
                text.contains("· Frame ") &&
                text != forwardToast
        }
        if !steppedBack {
            failures.append("osc_seek_and_ab:frame_step_back")
        }

        // 4. Go to Time via J shortcut: invalid text stays open with inline error, valid seeks to 0:08.
        try pressKey("j", code: 38)
        try await wait("Go to Time modal sheet presented") { self.app.goToTimePanel != nil }
        guard let sheet = app.goToTimePanel else {
            failures.append("osc_seek_and_ab:go_to_time_sheet")
            return
        }
        sheet.timeField.stringValue = "not-a-time"
        let invalidRejected = !sheet.submit() && sheet.inlineErrorText == "Enter a valid timecode"
        if !invalidRejected {
            failures.append("osc_seek_and_ab:go_to_time_validation")
        }
        let jumpSwaps = swaps
        sheet.timeField.stringValue = "0:08"
        let accepted = sheet.submit()
        let jumped = try await waitUntil(timeout: 5.0) {
            abs((self.snapshot.timePos ?? -1) - 8.0) <= 0.35 && self.swaps > jumpSwaps
        }
        if !accepted || !jumped {
            failures.append("osc_seek_and_ab:go_to_time_jump")
        }

        // 5. Copy current time via registry command and assert clipboard content + toast.
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString("stale", forType: .string)
        guard app.commands.run("copy-current-time") == .performed else {
            failures.append("osc_seek_and_ab:copy_time")
            return
        }
        let copied = pasteboard.string(forType: .string) ?? ""
        if !copied.contains(":") || copied == "stale" {
            failures.append("osc_seek_and_ab:copy_time")
        }
    }

    private func seekAbSetLoopAndCapture() async throws {
        // Set A at 2.0 s via L shortcut.
        try seek(2.0)
        try await wait("positioned at 2.0 s for A marker") {
            abs((self.snapshot.timePos ?? -1) - 2.0) <= 0.25
        }
        try pressKey("l", code: 37)
        let setA = try await waitUntil(timeout: options.control == "ab_loop_disabled" ? 0.6 : 4.0) {
            self.seekOsc.seekDetails?.abLoop.active == true &&
                self.seekOsc.seekDetails?.abLoop.a != nil &&
                self.seekOsc.seekDetails?.abLoop.b == nil &&
                !self.seekOsc.abLoopBadge.isHidden
        }
        if !setA {
            failures.append("osc_seek_and_ab:ab_loop")
            return
        }

        // Set B at 3.8 s via L shortcut.
        let beforeB = swaps
        try seek(3.8)
        try await wait("positioned at 3.8 s for B marker") {
            abs((self.snapshot.timePos ?? -1) - 3.8) <= 0.25 && self.swaps > beforeB
        }
        try pressKey("l", code: 37)
        let setB = try await waitUntil(timeout: 4.0) {
            self.seekOsc.seekDetails?.abLoop.looping == true &&
                self.seekOsc.seekDetails?.abLoop.markers.count == 2 &&
                self.seekOsc.seekDetails?.abLoop.region != nil &&
                self.seekOsc.scrubber.abLoop?.region != nil &&
                !self.seekOsc.abLoopBadge.isHidden
        }
        if !setB || app.commands.row("ab-loop")?.checked != true {
            failures.append("osc_seek_and_ab:ab_loop")
        }
        // Seek playhead into middle of loop (2.9 s) so screenshot shows played + loop region + markers clearly.
        let midSwaps = swaps
        try seek(2.9)
        try await wait("playhead inside A-B loop at 2.9 s") {
            abs((self.snapshot.timePos ?? -1) - 2.9) <= 0.25 && self.swaps > midSwaps
        }
        seekOsc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func seekAbVerifyLoopClearAndLive() async throws {
        // Verify playback actually loops back from B (~3.8 s) to A (~2.0 s) when not under negative control.
        if seekOsc.seekDetails?.abLoop.looping == true {
            try seek(3.2)
            try await wait("positioned at 3.2 s before A-B loop playback") {
                (self.snapshot.timePos ?? 0) >= 3.0
            }
            _ = app.client?.dispatch(.setPaused(paused: false))
            let looped = try await waitUntil(timeout: 4.0) {
                if let pos = self.snapshot.timePos {
                    return pos >= 1.7 && pos <= 2.6
                }
                return false
            }
            if !looped {
                failures.append("osc_seek_and_ab:ab_loop_playback")
            }

            // Clear A-B loop via third L press.
            try pressKey("l", code: 37)
            let cleared = try await waitUntil(timeout: 4.0) {
                self.seekOsc.seekDetails?.abLoop.active == false &&
                    self.seekOsc.abLoopBadge.isHidden &&
                    (self.seekOsc.scrubber.abLoop?.markers.isEmpty ?? true)
            }
            if !cleared || app.commands.row("ab-loop")?.checked == true {
                failures.append("osc_seek_and_ab:ab_loop_clear")
            }
        }

        // Open controlled unknown-duration HTTP stream (/live.ts) and repeat hover over scrubber.
        let live = try httpSource("live.ts")
        let liveSwaps = swaps
        _ = app.client?.dispatch(.setPaused(paused: false))
        app.play(live)
        try await wait("unknown-duration live HTTP stream playing with video") {
            self.snapshot.source == live &&
                self.snapshot.status == .playing &&
                self.snapshot.duration == nil &&
                self.snapshot.video != nil &&
                self.swaps > liveSwaps &&
                self.seekOsc.transport?.remaining == "--:--" &&
                self.seekOsc.transport?.total == "--:--" &&
                self.seekOsc.transport?.seekable == false
        }
        seekOsc.noteActivity()
        seekOsc.hoverScrubber(atFraction: 0.3)
        seekOsc.hoverScrubber(atFraction: 0.7)
        try await Task.sleep(nanoseconds: 250_000_000)

        if !seekOsc.seekPreview.isHidden || seekOsc.scrubber.isEnabled
            || seekOsc.seekDetails?.liveUnknownDuration != true {
            failures.append("osc_seek_and_ab:live_unknown_duration_hover")
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func captureSeekDetails(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Player window unavailable for seek details capture", blocked: true)
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        guard let frame = try await captureVideoFrame(video, width: frameWidth, height: frameHeight) else {
            throw VerifyError("No decoded 2× video frame for \(name)", blocked: true)
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: frame.image),
              let bytes = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Cannot capture seek details window at \(name)", blocked: true)
        }
        let filename = name + ".png"
        try bytes.write(to: options.output.appendingPathComponent(filename))
        let panelRect = seekOsc.panel.convert(seekOsc.panel.bounds, to: root)
        observations.append([
            "name": name,
            "png": filename,
            "render_scale": 2,
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "osc_rect_points": dimensions(panelRect),
            "elapsed": seekOsc.elapsedLabel.stringValue,
            "trailing": seekOsc.trailingLabel.title,
            "seekable": seekOsc.transport?.seekable ?? false,
            "preview_visible": !seekOsc.seekPreview.isHidden,
            "preview_has_thumbnail": seekOsc.seekPreview.hasDecodedThumbnail,
            "preview_time": seekOsc.seekPreview.timeLabel.stringValue,
            "preview_chapter": seekOsc.seekPreview.chapterLabel.stringValue,
            "ab_loop_active": seekOsc.seekDetails?.abLoop.active ?? false,
            "ab_loop_indicator": seekOsc.seekDetails?.abLoop.indicator ?? "",
            "chapter_thumbnails_loaded": seekChaptersPane.chapterRows.filter(\.hasDecodedThumbnail).count,
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
