import AppKit

@MainActor
extension VerifyRun {
    func performOpenUrlStep(_ step: VerificationScenario.Step) async throws {
        guard let base = options.httpFixture else {
            throw VerifyError("Open URL scenario requires --verify-http-fixture")
        }
        func endpoint(_ path: String) -> String {
            base.appendingPathComponent(path).absoluteString
        }
        func triggerControl(_ path: String) async throws {
            let url = base.appendingPathComponent(path)
            let (_, response) = try await URLSession.shared.data(from: url)
            guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
                throw VerifyError("Control endpoint \(path) failed")
            }
        }
        func invokeOpenUrlMenu() async throws -> OpenURLPanel {
            guard let fileMenu = app.menuBar?.menus[.file],
                  let item = fileMenu.items.first(where: { $0.playerCommandID == "open-url" }),
                  let index = fileMenu.items.firstIndex(of: item) else {
                throw VerifyError("File > Open URL… is missing from the menu bar")
            }
            app.commands.invalidate()
            fileMenu.update()
            guard item.isEnabled else {
                throw VerifyError("File > Open URL… is disabled")
            }
            fileMenu.performActionForItem(at: index)
            try await wait("Open URL sheet attached") {
                guard let panel = self.app.openURLPanel else { return false }
                return panel.window.isVisible && self.app.window.attachedSheet === panel.window
            }
            guard let panel = app.openURLPanel else {
                throw VerifyError("Open URL panel disappeared")
            }
            return panel
        }
        func dismissOpenUrlSheetIfAttached() async throws {
            if let panel = app.openURLPanel {
                panel.cancel()
                try await wait("Open URL sheet dismissed") {
                    self.app.window.attachedSheet == nil && self.app.openURLPanel == nil
                }
            }
        }
        func waitPlaying(url expectedUrl: String, title expectedTitle: String? = nil, requireLive: Bool = false) async throws {
            let beforeSwaps = swaps
            try await wait("playing \(expectedUrl)", timeout: 15) {
                guard self.snapshot.status == .playing,
                      self.snapshot.source == MediaSource(kind: .url, location: expectedUrl),
                      self.snapshot.video != nil,
                      self.swaps > beforeSwaps else {
                    return false
                }
                if let expectedTitle, self.snapshot.title != expectedTitle { return false }
                if requireLive, self.snapshot.duration != nil { return false }
                return true
            }
        }

        switch step.action {
        case .openUrlOpenSheet:
            let panel = try await invokeOpenUrlMenu()
            let expected: NSAppearance.Name = options.appearance == "dark" ? .darkAqua : .aqua
            guard panel.window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == expected else {
                throw VerifyError("Open URL sheet did not inherit requested appearance")
            }
            guard !panel.hintLabel.stringValue.isEmpty else {
                throw VerifyError("Open URL sheet lacked yt-dlp support hint")
            }

        case .openUrlSubmitDirect:
            guard let panel = app.openURLPanel else {
                throw VerifyError("Open URL sheet is not open")
            }
            let directUrl = endpoint("direct.mp4")
            let before = swaps
            panel.urlField.stringValue = directUrl
            guard panel.submit() else {
                throw VerifyError("Open URL sheet rejected a valid direct HTTP URL")
            }
            try await wait("direct URL playing with frame swap", timeout: 15) {
                self.app.window.attachedSheet == nil
                    && self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: directUrl)
                    && self.snapshot.video != nil
                    && self.swaps > before
            }
            try await wait("direct URL recorded in watch history") {
                guard case .history(.welcomeShelf(_, let entries))? = self.app.client?.query(
                    .history(query: .welcomeShelf(limit: 10, utcOffsetSeconds: 0))
                ) else { return false }
                return entries.contains { $0.source == MediaSource(kind: .url, location: directUrl) }
            }

        case .openUrlInvalidPreserves:
            let activeSource = snapshot.source
            guard activeSource != nil, snapshot.status == .playing else {
                throw VerifyError("Expected active direct stream before invalid URL check")
            }
            let panel = try await invokeOpenUrlMenu()
            panel.urlField.stringValue = "not a stream url"
            let accepted = panel.submit()
            if accepted || app.window.attachedSheet !== panel.window
                || panel.inlineErrorText != "Enter a valid stream URL"
                || snapshot.source != activeSource {
                failures.append("open_direct_url:invalid_preserves_playback")
            }

        case .openUrlPasteAndDrop:
            try await dismissOpenUrlSheetIfAttached()
            let pastedUrl = endpoint("pasted.mp4")
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(pastedUrl, forType: .string)
            _ = app.window.makeFirstResponder(app.video)
            let beforePaste = swaps
            guard NSApp.sendAction(#selector(NSText.paste(_:)), to: nil, from: nil) else {
                throw VerifyError("Responder chain did not handle Edit > Paste for URL")
            }
            try await wait("pasted URL playing", timeout: 15) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: pastedUrl)
                    && self.snapshot.video != nil
                    && self.swaps > beforePaste
            }
            let droppedUrl = endpoint("dropped.mp4")
            guard let drop = app.dropTarget else {
                throw VerifyError("Missing FileDropView")
            }
            guard drop.enterURLText(droppedUrl) == .copy else {
                throw VerifyError("FileDropView rejected a valid web URL drag")
            }
            let beforeDrop = swaps
            guard drop.dropURLText(droppedUrl) else {
                throw VerifyError("FileDropView failed to open dropped URL")
            }
            try await wait("dropped URL playing", timeout: 15) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: droppedUrl)
                    && self.snapshot.video != nil
                    && self.swaps > beforeDrop
            }

        case .openUrlError:
            let flakyUrl = endpoint("flaky.mp4")
            app.openURL(flakyUrl)
            try await wait("direct URL failure card shown", timeout: 15) {
                guard self.snapshot.status == .ended,
                      case .statusSurface(.failed(let card))? = self.app.client?.query(.statusSurface) else {
                    return false
                }
                return card.source == MediaSource(kind: .url, location: flakyUrl)
                    && !self.app.statusLayer.overlay.cardPanel.isHidden
            }

        case .openUrlRetryRecover:
            let flakyUrl = endpoint("flaky.mp4")
            try await triggerControl("control/allow-retry")
            guard let retry = app.statusLayer.overlay.button(for: .retry) else {
                throw VerifyError("Failure card lacks a Retry button")
            }
            let before = swaps
            retry.performClick(nil)
            try await wait("retried direct URL recovered playback", timeout: 15) {
                self.snapshot.status == .playing
                    && self.snapshot.source == MediaSource(kind: .url, location: flakyUrl)
                    && self.snapshot.video != nil
                    && self.swaps > before
            }

        case .youtubeMissingTooling:
            guard app.client?.dispatch(.configureUrlResolver(mode: .missing)) == .applied else {
                throw VerifyError("Could not switch session url resolver to missing mode")
            }
            let panel = try await invokeOpenUrlMenu()
            guard panel.hintLabel.stringValue.contains("yt-dlp") else {
                throw VerifyError("Open URL sheet hint did not mention yt-dlp")
            }
            panel.urlField.stringValue = "https://www.youtube.com/watch?v=okmuxed"
            let accepted = panel.submit()
            if accepted || app.window.attachedSheet !== panel.window
                || !(panel.inlineErrorText?.contains("yt-dlp") ?? false)
                || snapshot.source != nil {
                failures.append("open_youtube:missing_tooling_inline")
            }

        case .youtubeResolveAndPlay:
            try await dismissOpenUrlSheetIfAttached()
            guard let ytDlp = options.ytDlpExecutable else {
                throw VerifyError("open-youtube requires --verify-yt-dlp")
            }
            guard app.client?.dispatch(.configureUrlResolver(
                mode: .executable,
                executable: ytDlp.path,
                timeoutMs: 10_000
            )) == .applied else {
                throw VerifyError("Could not configure fake yt-dlp executable")
            }
            let panel = try await invokeOpenUrlMenu()
            guard panel.hintLabel.stringValue == "Web page links (YouTube, X and others) open via yt-dlp." else {
                throw VerifyError("Unexpected yt-dlp available hint: \(panel.hintLabel.stringValue)")
            }
            let canonicalUrl = "https://www.youtube.com/watch?v=okmuxed"
            panel.urlField.stringValue = canonicalUrl
            guard panel.submit() else {
                throw VerifyError("Open URL sheet rejected YouTube URL with yt-dlp available")
            }
            try await waitPlaying(url: canonicalUrl, title: "Loopback YouTube Fixture")
            try await wait("canonical YouTube URL recorded in watch history") {
                guard case .history(.welcomeShelf(_, let entries))? = self.app.client?.query(
                    .history(query: .welcomeShelf(limit: 10, utcOffsetSeconds: 0))
                ) else { return false }
                let hasCanonical = entries.contains {
                    $0.source == MediaSource(kind: .url, location: canonicalUrl)
                        && $0.title == "Loopback YouTube Fixture"
                }
                let leakedResolved = entries.contains { $0.source.location.contains("127.0.0.1") }
                return hasCanonical && !leakedResolved
            }

        case .youtubeDashAndLive:
            let dashUrl = "https://www.youtube.com/watch?v=okdash"
            app.openURL(dashUrl)
            try await waitPlaying(url: dashUrl, title: "Loopback DASH Fixture")
            guard snapshot.tracks.contains(where: { $0.kind == .audio }) else {
                throw VerifyError("DASH resolved YouTube URL did not attach separate audio track")
            }
            let liveUrl = "https://www.youtube.com/watch?v=oklive"
            app.openURL(liveUrl)
            try await waitPlaying(url: liveUrl, title: "Loopback Live Stream", requireLive: true)
            guard case .transport(let transport)? = app.client?.query(.transport(at: nil)),
                  !transport.seekable, transport.total == "--:--" else {
                throw VerifyError("Live resolved YouTube stream did not suppress duration / seekability")
            }

        case .youtubePrivateAndStale:
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: true)))
            let privateUrl = "https://www.youtube.com/watch?v=okprivate"
            app.openURL(privateUrl)
            try await waitPlaying(url: privateUrl, title: "Loopback Private Fixture")
            if case .history(.welcomeShelf(_, let entries))? = app.client?.query(
                .history(query: .welcomeShelf(limit: 10, utcOffsetSeconds: 0))
            ), entries.contains(where: { $0.source.location == privateUrl }) {
                throw VerifyError("Private Session recorded a YouTube URL in history")
            }
            _ = app.client?.dispatch(.history(action: .setPrivate(enabled: false)))

            // Stale completion guard: start slow yt-dlp, supersede with direct URL, release slow gate.
            let slowUrl = "https://www.youtube.com/watch?v=slowstale"
            app.openURL(slowUrl)
            try await wait("Resolving status visible for slow YouTube URL") {
                guard case .statusSurface(.urlOpening(let view))? = self.app.client?.query(.statusSurface) else {
                    return false
                }
                return view.progress.step == .resolve(access: .default) || view.progress.step == .gettingDirect
            }
            let directUrl = endpoint("direct.mp4")
            app.openURL(directUrl)
            try await waitPlaying(url: directUrl)
            try await triggerControl("control/release-stale")
            _ = try await waitUntil(timeout: 0.4) {
                self.snapshot.source?.location != directUrl
            }
            guard snapshot.source == MediaSource(kind: .url, location: directUrl), snapshot.status == .playing else {
                throw VerifyError("Stale yt-dlp completion replaced the newer direct source")
            }

        case .youtubeOutdatedError:
            let outdatedUrl = "https://www.youtube.com/watch?v=outdated"
            app.openURL(outdatedUrl)
            try await wait("outdated yt-dlp failure card shown", timeout: 15) {
                guard self.snapshot.status == .ended,
                      case .statusSurface(.failed(let card))? = self.app.client?.query(.statusSurface) else {
                    return false
                }
                return card.source == MediaSource(kind: .url, location: outdatedUrl)
                    && card.message.contains("Update yt-dlp")
                    && !self.app.statusLayer.overlay.cardPanel.isHidden
            }

        case .capture:
            guard let name = step.name, step.expect == .openUrlEvidence else {
                throw VerifyError("Invalid open-url checkpoint")
            }
            try await captureOpenUrl(name)

        default:
            throw VerifyError("Unsupported Open URL action \(step.action.rawValue)")
        }
    }

    private func captureOpenUrl(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("Open URL evidence lost the window or video plane")
        }
        root.layoutSubtreeIfNeeded()
        var frame: VideoEvidence?
        if snapshot.video != nil && snapshot.status != .ended {
            let width = Int((video.bounds.width * 2).rounded())
            let height = Int((video.bounds.height * 2).rounded())
            frame = try await captureVideoFrame(video, width: width, height: height)
        }
        guard let baseImage = windowComposite(root: root, video: video, frame: frame?.image) else {
            throw VerifyError("Could not capture base window for \(name)", blocked: true)
        }
        let finalImage: CGImage
        if let panel = app.openURLPanel, app.window.attachedSheet === panel.window,
           let sheetRoot = panel.window.contentView {
            finalImage = compositeSheet(sheetRoot, appearance: panel.window.effectiveAppearance, over: baseImage) ?? baseImage
        } else {
            finalImage = baseImage
        }
        guard let png = NSBitmapImageRep(cgImage: finalImage).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode PNG for \(name)", blocked: true)
        }
        let file = name + ".png"
        try png.write(to: options.output.appendingPathComponent(file))
        observations.append([
            "name": name,
            "png": file,
            "appearance": options.appearance,
            "playback": snapshot.status.rawValue,
            "source": snapshot.source?.location ?? "",
            "render_scale": 2,
        ])
        print("OKP_VERIFY captured \(name)")
    }

    func compositeSheet(_ sheetRoot: NSView, appearance: NSAppearance, over base: CGImage) -> CGImage? {
        sheetRoot.layoutSubtreeIfNeeded()
        let scale: CGFloat = 2
        let sheetPoints = sheetRoot.bounds.size
        guard sheetPoints.width > 0, sheetPoints.height > 0 else { return nil }
        let sheetPixelsW = Int((sheetPoints.width * scale).rounded())
        let sheetPixelsH = Int((sheetPoints.height * scale).rounded())
        guard let sheetRep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: sheetPixelsW,
            pixelsHigh: sheetPixelsH,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .calibratedRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { return nil }
        sheetRep.size = sheetPoints
        guard let sheetCtx = NSGraphicsContext(bitmapImageRep: sheetRep) else { return nil }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = sheetCtx
        appearance.performAsCurrentDrawingAppearance {
            sheetRoot.displayIgnoringOpacity(sheetRoot.bounds, in: sheetCtx)
        }
        NSGraphicsContext.restoreGraphicsState()
        guard let sheetCG = sheetRep.cgImage else { return nil }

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
        ctx.setFillColor(NSColor.black.withAlphaComponent(0.24).cgColor)
        ctx.fill(fullRect)

        let drawW = CGFloat(sheetCG.width)
        let drawH = CGFloat(sheetCG.height)
        let originX = floor((CGFloat(base.width) - drawW) / 2)
        let topInset: CGFloat = 56 * scale
        let originY = max(24 * scale, CGFloat(base.height) - topInset - drawH)
        let sheetRect = CGRect(x: originX, y: originY, width: drawW, height: drawH)

        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 28, color: NSColor.black.withAlphaComponent(0.38).cgColor)
        let clipPath = CGPath(roundedRect: sheetRect, cornerWidth: 12 * scale, cornerHeight: 12 * scale, transform: nil)
        ctx.addPath(clipPath)
        ctx.setFillColor(NSColor.black.cgColor)
        ctx.fillPath()
        ctx.restoreGState()

        ctx.saveGState()
        ctx.addPath(clipPath)
        ctx.clip()
        ctx.draw(sheetCG, in: sheetRect)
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
