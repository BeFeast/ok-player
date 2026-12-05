import AppKit

@MainActor
extension VerifyRun {
    /// `karaoke-vocal-blend`: the vocal level over the instrumental against the loopback fake of
    /// the karaoke service (scripts/verify-macos-local.py, `karaoke_fixture`). Assertions read the
    /// audio graph the session sets on mpv (`KaraokeView.audio_graph`) and the track selection mpv
    /// itself reports back, never audio samples.
    func performKaraokeBlendStep(_ step: VerificationScenario.Step) async throws {
        do {
            try await runKaraokeBlendStep(step)
        } catch {
            let view = app.karaoke.displayed
            let stems = snapshot.tracks.filter { $0.kind == .audio }
                .map { "\($0.id):\($0.title ?? "file"):\($0.selected ? "on" : "off")" }.joined(separator: " ")
            print("OKP_VERIFY blend state at failure: mode=\(view.mode.rawValue) level=\(view.vocalLevel) " +
                  "graph=\(view.audioGraph ?? "none") tracks=\(stems) status=\(snapshot.status) " +
                  "time=\(snapshot.timePos ?? -1)")
            throw error
        }
    }

    private func runKaraokeBlendStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let video = app.video, let baseURL = options.httpFixture else {
            throw VerifyError("Vocal blend verification needs the player window, session, and loopback service",
                              blocked: true)
        }
        let music = app.music
        let controls = music.view
        let karaoke = app.karaoke
        let strip = karaoke.strip
        let noVocals = options.fixture.deletingLastPathComponent()
            .appendingPathComponent("extras").appendingPathComponent("karaoke-novocals.mp3")

        switch step.action {
        case .open:
            initialFrame = window.frame
            app.application(NSApp, open: [options.fixture])
            try await wait("audio track is playing in Compact Music with an idle Karaoke button") {
                self.snapshot.status == .playing && music.isActive && karaoke.displayed.state == .idle &&
                    controls.karaoke.isEnabled
            }

        case .karaokeBlendReady:
            guard case .applied = karaoke.configure(serviceUrl: baseURL.absoluteString, token: "verify-token") else {
                throw VerifyError("Failed to configure the loopback karaoke service")
            }
            try await triggerBlendControl(baseURL.appendingPathComponent("control/release"))
            controls.karaoke.performClick(nil)
            try await wait("karaoke ready with vocals: plain instrumental track, level row at 0 %", timeout: 25) {
                karaoke.displayed.state == .ready && karaoke.displayed.mode == .instrumental &&
                    karaoke.displayed.hasVocals && karaoke.displayed.canBlend &&
                    self.stemTrack("Karaoke instrumental")?.selected == true
            }
            if karaoke.displayed.vocalLevel != 0 || karaoke.displayed.audioGraph != nil ||
                self.stemTrack("Karaoke vocals") != nil || strip.vocalSlider.isHidden ||
                !strip.vocalSlider.isEnabled || strip.vocalValueLabel.stringValue != "0%" {
                recordBlendFailure("karaoke_blend:ready_projection")
            }

        case .karaokeBlendLevels:
            let source = snapshot.source
            let started = snapshot.timePos ?? 0
            setSlider(strip, 50)
            if !karaoke.allowsBlend {
                try await Task.sleep(nanoseconds: 600_000_000)
                if karaoke.displayed.audioGraph == nil && karaoke.displayed.blendNote == nil {
                    recordBlendFailure("karaoke_blend:level_applied")
                }
                return
            }
            // Either mpv mixes (both stems selected under the published graph), or the engine's
            // FFmpeg cannot build the graph and karaoke says so while the instrumental plays on.
            try await wait("50 %: mixed, or honestly unavailable on this engine") {
                karaoke.displayed.vocalLevel == 50 && (self.blendIs(level: "0.50") || self.blendUnavailable)
            }
            if blendUnavailable {
                blendEngineMixes = false
                print("OKP_VERIFY vocal blend unavailable on this engine: graph refused, instrumental kept")
                if !strip.vocalSlider.isHidden || strip.blendNoteLabel.isHidden ||
                    karaoke.displayed.canBlend {
                    recordBlendFailure("karaoke_blend:unavailable_projection")
                }
                try await Task.sleep(nanoseconds: 700_000_000)
                if snapshot.source != source || snapshot.status != .playing || (snapshot.timePos ?? 0) <= started {
                    recordBlendFailure("karaoke_blend:timeline_kept")
                }
                return
            }
            blendEngineMixes = true
            if strip.vocalValueLabel.stringValue != "50%" { recordBlendFailure("karaoke_blend:level_label") }
            setSlider(strip, 100)
            try await wait("100 %: the vocals stem at its own loudness") { self.blendIs(level: "1.00") }
            setSlider(strip, 0)
            try await wait("0 %: the bare instrumental through the graph; vocals deselected") {
                guard let instrumental = self.stemTrack("Karaoke instrumental") else { return false }
                return karaoke.displayed.audioGraph == "[aid\(instrumental.id)]anull[ao]" &&
                    instrumental.selected && self.stemTrack("Karaoke vocals")?.selected == false
            }
            setSlider(strip, 50)
            try await wait("back to 50 %") { self.blendIs(level: "0.50") }
            try await Task.sleep(nanoseconds: 700_000_000)
            // Same file, no reload: the timeline kept running through every graph change.
            if snapshot.source != source || snapshot.status != .playing || (snapshot.timePos ?? 0) <= started ||
                snapshot.tracks.filter({ $0.kind == .audio && $0.external }).count != 2 {
                recordBlendFailure("karaoke_blend:timeline_kept")
            }
            print("OKP_VERIFY vocal blend timeline \(started) -> \(snapshot.timePos ?? -1) s")

        case .karaokeBlendOriginal:
            strip.modeControl.selectedSegment = 0
            _ = strip.modeControl.sendAction(strip.modeControl.action, to: strip.modeControl.target)
            try await wait("Original: the file's own track; the level row is kept but inactive") {
                guard karaoke.displayed.mode == .original, !strip.vocalSlider.isEnabled,
                      let own = self.snapshot.tracks.first(where: { $0.kind == .audio && !$0.external }) else {
                    return false
                }
                let graphOK = !karaoke.allowsBlend || !self.blendEngineMixes ||
                    karaoke.displayed.audioGraph == "[aid\(own.id)]anull[ao]"
                return graphOK && own.selected && self.stemTrack("Karaoke instrumental")?.selected == false &&
                    controls.karaoke.state == .off
            }
            controls.karaoke.performClick(nil)
            try await wait("Karaoke again: the saved level blends at once") {
                karaoke.displayed.mode == .instrumental && controls.karaoke.state == .on &&
                    (!karaoke.allowsBlend || !self.blendEngineMixes || self.blendIs(level: "0.50")) &&
                    self.stemTrack("Karaoke instrumental")?.selected == true
            }

        case .karaokeBlendNoVocals:
            app.application(NSApp, open: [noVocals])
            try await wait("second file loaded: karaoke idle and the graph gone with the old file") {
                self.snapshot.source?.location == noVocals.path && self.snapshot.status == .playing &&
                    karaoke.displayed.state == .idle && karaoke.displayed.audioGraph == nil
            }
            controls.karaoke.performClick(nil)
            try await wait("no vocals stem: the level row says so; the instrumental plays as a track",
                           timeout: 25) {
                karaoke.displayed.state == .ready && !karaoke.displayed.hasVocals && !karaoke.displayed.canBlend &&
                    self.stemTrack("Karaoke instrumental")?.selected == true &&
                    strip.vocalSlider.isHidden && !strip.blendNoteLabel.isHidden &&
                    strip.blendNoteLabel.stringValue == "No vocals stem for this track · vocal blend is off"
            }
            if karaoke.displayed.audioGraph != nil || stemTrack("Karaoke vocals") != nil ||
                (karaoke.allowsBlend && karaoke.displayed.vocalLevel != 50) {
                recordBlendFailure("karaoke_blend:no_vocals_projection")
            }
            strip.modeControl.selectedSegment = 0
            _ = strip.modeControl.sendAction(strip.modeControl.action, to: strip.modeControl.target)
            try await wait("Original / Karaoke still switches plain tracks without vocals") {
                karaoke.displayed.mode == .original && self.stemTrack("Karaoke instrumental")?.selected == false &&
                    self.snapshot.tracks.contains { $0.kind == .audio && !$0.external && $0.selected }
            }

        case .capture:
            guard let name = step.name else { throw VerifyError("Missing vocal blend checkpoint") }
            try await captureBlend(name, window: window, video: video)

        case .closeMedia:
            try await performWindowStep(step)
            try await wait("karaoke cleared after close") {
                karaoke.displayed.state == .unavailable && strip.isHidden
            }

        default:
            throw VerifyError("Unsupported vocal blend step \(step.action.rawValue)")
        }
    }

    /// The engine refused the graph: karaoke shows why, publishes no graph, and the
    /// instrumental still plays as a plain track.
    private var blendUnavailable: Bool {
        let view = app.karaoke.displayed
        return view.hasVocals && !view.canBlend && view.audioGraph == nil &&
            view.blendNote == "Vocal blend is not available in this build of the player" &&
            stemTrack("Karaoke instrumental")?.selected == true
    }

    private func stemTrack(_ title: String) -> Track? {
        snapshot.tracks.first { $0.kind == .audio && $0.external && $0.title == title }
    }

    /// The session set the mix graph at `level` and mpv reports both stems selected.
    private func blendIs(level: String) -> Bool {
        guard let instrumental = stemTrack("Karaoke instrumental"), let vocals = stemTrack("Karaoke vocals") else {
            return false
        }
        let expected = "[aid\(vocals.id)]volume=\(level)[vocals];[aid\(instrumental.id)][vocals]" +
            "amix=inputs=2:normalize=0:duration=first[ao]"
        return app.karaoke.displayed.audioGraph == expected && instrumental.selected && vocals.selected
    }

    private func setSlider(_ strip: KaraokeStripView, _ level: Int) {
        strip.vocalSlider.integerValue = level
        _ = strip.vocalSlider.sendAction(strip.vocalSlider.action, to: strip.vocalSlider.target)
    }

    private func recordBlendFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }

    private func triggerBlendControl(_ url: URL) async throws {
        var request = URLRequest(url: url)
        request.timeoutInterval = 5
        _ = try await URLSession.shared.data(for: request)
    }

    private func captureBlend(_ name: String, window: NSWindow, video: VideoView) async throws {
        try await Task.sleep(nanoseconds: 330_000_000)
        guard let root = window.contentView else { throw VerifyError("Blend capture lost its window", blocked: true) }
        root.layoutSubtreeIfNeeded()
        let karaoke = app.karaoke
        if !app.music.isActive || karaoke.strip.isHidden || karaoke.displayed.state != .ready {
            recordBlendFailure("karaoke_blend:checkpoint_\(name)")
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: nil),
              let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode vocal blend evidence", blocked: true)
        }
        let file = options.output.appendingPathComponent(name + ".png")
        try png.write(to: file)
        observations.append([
            "name": name, "png": file.lastPathComponent, "frame_points": dimensions(window.frame),
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "karaoke_state": karaoke.displayed.state.rawValue,
            "karaoke_mode": karaoke.displayed.mode.rawValue,
            "vocal_level": karaoke.displayed.vocalLevel,
            "audio_graph": karaoke.displayed.audioGraph ?? "",
            "has_vocals": karaoke.displayed.hasVocals,
            "blend_note": karaoke.displayed.blendNote ?? "",
            "engine_mixes": blendEngineMixes,
        ])
        print("OKP_VERIFY captured \(name)")
    }
}
