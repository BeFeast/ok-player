import AppKit

@MainActor
extension VerifyRun {
    /// `karaoke-stems`: on-demand karaoke against the harness's loopback fake of the karaoke
    /// service (scripts/verify-macos-local.py, `karaoke_fixture`).
    func performKaraokeStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let client = app.client, let video = app.video,
              let baseURL = options.httpFixture else {
            throw VerifyError("Karaoke verification needs the player window, session, and loopback service", blocked: true)
        }
        let music = app.music
        let controls = music.view
        let karaoke = app.karaoke
        let strip = karaoke.strip
        let lyrics = app.lyrics
        let failing = options.fixture.deletingLastPathComponent()
            .appendingPathComponent("extras").appendingPathComponent("karaoke-fail.mp3")

        switch step.action {
        case .open:
            initialFrame = window.frame
            app.application(NSApp, open: [options.fixture])
            try await wait("audio track is playing in Compact Music with an idle Karaoke button") {
                self.snapshot.status == .playing && music.isActive && music.audioMetadata != nil &&
                    karaoke.displayed.state == .idle && controls.karaoke.isEnabled && strip.isHidden
            }

        case .karaokeUnreachable:
            // Nothing listens on the discard port: the service is unreachable.
            guard case .applied = karaoke.configure(serviceUrl: "http://127.0.0.1:9", token: nil) else {
                throw VerifyError("Failed to configure the unreachable karaoke endpoint")
            }
            controls.karaoke.performClick(nil)
            try await wait("unreachable service reported honestly with Try Again") {
                karaoke.displayed.state == .failed && !strip.isHidden &&
                    strip.titleLabel.stringValue == "Karaoke service is unreachable" &&
                    !strip.actionButton.isHidden && strip.actionButton.title == "Try Again" &&
                    controls.karaoke.isEnabled
            }

        case .karaokeStartProgress:
            guard case .applied = karaoke.configure(serviceUrl: baseURL.absoluteString, token: "verify-token") else {
                throw VerifyError("Failed to configure the loopback karaoke service")
            }
            strip.actionButton.performClick(nil)
            try await wait("job uploaded and the service stage shown with progress and Cancel") {
                karaoke.displayed.state == .processing && !strip.isHidden &&
                    strip.titleLabel.stringValue == "Separating vocals and instruments" &&
                    !strip.progressBar.isHidden && !strip.progressBar.isIndeterminate &&
                    abs(strip.progressBar.doubleValue - 0.4) < 0.01 &&
                    strip.actionButton.title == "Cancel" && !strip.actionButton.isHidden &&
                    !controls.karaoke.isEnabled
            }

        case .karaokeCancel:
            strip.actionButton.performClick(nil)
            if karaoke.allowsCancel {
                try await wait("running job cancelled; the original keeps playing") {
                    karaoke.displayed.state == .cancelled && strip.titleLabel.stringValue == "Karaoke cancelled" &&
                        strip.actionButton.title == "Try Again" && self.snapshot.status == .playing
                }
            } else {
                try await Task.sleep(nanoseconds: 400_000_000)
                if karaoke.displayed.state != .cancelled { recordKaraokeFailure("karaoke_stems:cancel_in_flight") }
            }

        case .karaokeReady:
            try await triggerKaraokeControl(baseURL.appendingPathComponent("control/release"))
            if karaoke.displayed.state == .cancelled { strip.actionButton.performClick(nil) }
            try await wait("job completed: instrumental selected and karaoke lyrics shown", timeout: 25) {
                karaoke.displayed.state == .ready && karaoke.displayed.mode == .instrumental &&
                    self.instrumentalTrack?.selected == true &&
                    lyrics.isShown && lyrics.panel.displayedOrigin == .karaoke &&
                    lyrics.panel.displayedState == .synced && lyrics.panel.syncedRowButtons.count == 8
            }
            if controls.karaoke.state != .on || strip.modeControl.isHidden || strip.modeControl.selectedSegment != 1 ||
                strip.titleLabel.stringValue != "Karaoke ready" || lyrics.panel.originBadgeLabel.stringValue != "Karaoke" {
                recordKaraokeFailure("karaoke_stems:ready_projection")
            }

        case .karaokeToggleOriginal:
            strip.modeControl.selectedSegment = 0
            _ = strip.modeControl.sendAction(strip.modeControl.action, to: strip.modeControl.target)
            try await wait("Original selected: the file's own audio track plays again") {
                karaoke.displayed.mode == .original && self.instrumentalTrack?.selected == false &&
                    self.snapshot.tracks.contains { $0.kind == .audio && !$0.external && $0.selected } &&
                    controls.karaoke.state == .off
            }
            controls.karaoke.performClick(nil)
            try await wait("the Karaoke button switches back to the instrumental") {
                karaoke.displayed.mode == .instrumental && self.instrumentalTrack?.selected == true &&
                    controls.karaoke.state == .on && strip.modeControl.selectedSegment == 1
            }
            if client.store.snapshot.tracks.filter({ $0.kind == .audio && $0.external }).count != 1 {
                recordKaraokeFailure("karaoke_stems:single_instrumental_track")
            }

        case .karaokeFailed:
            app.application(NSApp, open: [failing])
            try await wait("second file loaded with karaoke reset") {
                self.snapshot.source?.location == failing.path && self.snapshot.status == .playing &&
                    karaoke.displayed.state == .idle && strip.isHidden && controls.karaoke.state == .off
            }
            controls.karaoke.performClick(nil)
            try await wait("failed job reported with the service's reason", timeout: 15) {
                karaoke.displayed.state == .failed && strip.titleLabel.stringValue == "Karaoke job failed" &&
                    strip.detailLabel.stringValue.contains("fixture") && strip.actionButton.title == "Try Again"
            }

        case .karaokeCachedReopen:
            app.application(NSApp, open: [options.fixture])
            try await wait("first file reopened with karaoke idle") {
                self.snapshot.source?.location == self.options.fixture.path && self.snapshot.status == .playing &&
                    karaoke.displayed.state == .idle
            }
            let started = ProcessInfo.processInfo.systemUptime
            controls.karaoke.performClick(nil)
            try await wait("cached karaoke ready again without a new job", timeout: 5) {
                karaoke.displayed.state == .ready && self.instrumentalTrack?.selected == true
            }
            print("OKP_VERIFY karaoke cached reopen took \(ProcessInfo.processInfo.systemUptime - started) s")

        case .capture:
            guard let name = step.name, let expected = step.expect else {
                throw VerifyError("Missing Karaoke checkpoint")
            }
            try await captureKaraoke(name, expected: expected, window: window, video: video)

        case .closeMedia:
            try await performWindowStep(step)
            try await wait("karaoke cleared after close") {
                karaoke.displayed.state == .unavailable && strip.isHidden
            }

        default:
            throw VerifyError("Unsupported Karaoke step \(step.action.rawValue)")
        }
    }

    private var instrumentalTrack: Track? {
        snapshot.tracks.first { $0.kind == .audio && $0.external && $0.title == "Karaoke instrumental" }
    }

    private func recordKaraokeFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }

    private func triggerKaraokeControl(_ url: URL) async throws {
        var request = URLRequest(url: url)
        request.timeoutInterval = 5
        _ = try await URLSession.shared.data(for: request)
    }

    private func captureKaraoke(_ name: String, expected: VerificationScenario.Expectation,
                                window: NSWindow, video: VideoView) async throws {
        try await Task.sleep(nanoseconds: 330_000_000)
        guard let root = window.contentView else { throw VerifyError("Karaoke capture lost its window", blocked: true) }
        root.layoutSubtreeIfNeeded()
        let karaoke = app.karaoke
        let expectedState: KaraokeState = switch expected {
        case .karaokeProgress: .processing
        case .karaokeReady: .ready
        case .karaokeFailed: .failed
        default: .unavailable
        }
        if !app.music.isActive || karaoke.strip.isHidden || karaoke.displayed.state != expectedState {
            recordKaraokeFailure("karaoke_stems:checkpoint_\(name)")
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: nil),
              let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode Karaoke evidence", blocked: true)
        }
        let file = options.output.appendingPathComponent(name + ".png")
        try png.write(to: file)
        observations.append([
            "name": name, "png": file.lastPathComponent, "frame_points": dimensions(window.frame),
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "karaoke_state": karaoke.displayed.state.rawValue,
            "karaoke_mode": karaoke.displayed.mode.rawValue,
            "karaoke_message": karaoke.displayed.message ?? "",
            "lyrics_origin": app.lyrics.panel.displayedOrigin.rawValue,
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
