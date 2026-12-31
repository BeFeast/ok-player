import AppKit

@MainActor
extension VerifyRun {
    func performSubtitlesStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .settingsShortcut:
            try await performSettingsStep(step)
        case .subtitleExtendedNoSubs:
            try await subtitleExtendedNoSubs()
        case .subtitleExtendedDualAndNav:
            try await subtitleExtendedDualAndNav()
        case .subtitleExtendedSearchAndUnsupported:
            try await subtitleExtendedSearchAndUnsupported()
        case .subtitleSettingsOpenAndLiveStyle:
            try await subtitleSettingsOpenAndLiveStyle()
        case .subtitleSettingsAutoloadAndScope:
            try await subtitleSettingsAutoloadAndScope()
        case .subtitleSettingsVerifyRelaunch:
            try await subtitleSettingsVerifyRelaunch()
        case .capture:
            guard let name = step.name, let expect = step.expect else {
                throw VerifyError("Subtitles capture lacks name or expectation")
            }
            switch expect {
            case .subtitleExtended:
                try await captureExtendedTrackPanel(name)
            case .subtitleTitleClear, .subtitleTitleHidden:
                try await captureSecondaryTitleClearance(name, titleVisible: expect == .subtitleTitleClear)
            case .subtitleSearch:
                try await captureSubtitleSearchPanel(name)
            case .settingsSubtitles:
                try await captureSubtitleSettingsWindow(name)
            case .subtitleStyledFrame:
                try await captureStyledPlayerFrame(name)
            default:
                throw VerifyError("Unsupported subtitle capture expectation \(expect.rawValue)")
            }
        default:
            throw VerifyError("Unsupported subtitles step \(step.action.rawValue)")
        }
    }

    // MARK: - subtitle-extended

    private func subtitleExtendedNoSubs() async throws {
        let noSubs = options.fixture.deletingLastPathComponent().appendingPathComponent("no-subtitles.mp4")
        let before = swaps
        app.application(NSApp, open: [noSubs])
        try await wait("no-subtitles fixture playing and rendered") {
            self.snapshot.source?.location == noSubs.path &&
                [.playing, .paused].contains(self.snapshot.status) &&
                self.swaps > before
        }
        guard let view = app.tracks.querySubtitles?() else {
            throw VerifyError("Subtitle settings query unavailable")
        }
        if view.canOfferSecondary || view.canStepCue || view.search.available ||
            view.scribe.available || view.onlineSearch.available ||
            view.scribe.badge != "SOON" || view.onlineSearch.badge != "SOON" {
            failures.append("subtitle_extended:no_subs_gating")
        }
        app.osc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
        app.tracks.subtitleButton.performClick(nil)
        try await wait("subtitle popover opened without tracks") {
            self.app.tracks.panelKind == .subtitle
        }
        let rows = app.tracks.panel.choiceButtons
        if rows.first(where: { $0.trackAction == .addSubtitle })?.isEnabled != true ||
            rows.first(where: { $0.trackAction == .openSearch })?.isEnabled != false ||
            rows.first(where: { $0.trackAction == .openSubtitleServices })?.isEnabled != true ||
            rows.first(where: { $0.trackAction == .replayDialogue })?.isEnabled != true ||
            rows.first(where: { $0.trackAction == .openScenes })?.isEnabled != true {
            failures.append("subtitle_extended:no_subs_controls")
        }
        app.tracks.dismissPopover()
        if case .subtitles(result: .unavailable(let scribeMsg))? = app.client?.dispatch(.subtitles(action: .attemptScribe)),
           !scribeMsg.isEmpty {
            // Expected truthful unavailable state.
        } else {
            failures.append("subtitle_extended:scribe_unavailable")
        }
        if case .subtitles(result: .unavailable(let onlineMsg))? = app.client?.dispatch(.subtitles(action: .attemptOnlineSearch)),
           !onlineMsg.isEmpty {
            // Expected truthful unavailable state.
        } else {
            failures.append("subtitle_extended:online_unavailable")
        }
    }

    /// Nothing inside a film comes on until the viewer has chosen a language.
    private func chooseEmbeddedSubtitle(_ language: String) async throws {
        guard let track = snapshot.tracks.first(where: { $0.kind == .subtitle && $0.lang == language }) else {
            throw VerifyError("No embedded \(language) subtitle")
        }
        _ = app.client?.dispatch(.selectTrack(kind: .subtitle, id: track.id))
        try await wait("embedded \(language) subtitle selected") {
            self.snapshot.tracks.contains { $0.kind == .subtitle && $0.selected && $0.lang == language }
        }
    }

    private func subtitleExtendedDualAndNav() async throws {
        let dual = options.fixture
        let before = swaps
        app.application(NSApp, open: [dual])
        try await wait("dual-track fixture playing") {
            self.snapshot.source?.location == dual.path &&
                self.snapshot.status == .playing &&
                self.swaps > before &&
                self.snapshot.tracks.filter { $0.kind == .subtitle && !$0.external }.count == 2
        }
        try await chooseEmbeddedSubtitle("eng")
        try await wait("played through the opening embedded subtitle packet") {
            (self.snapshot.timePos ?? -1) >= 2.5
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("dual-track fixture paused") { self.snapshot.status == .paused }

        // Wait for opening English cue to render in Default white style.
        let defaultFrame = try await waitForSubtitleFrame(label: "Default white caption") {
            $0.glyphPixels > 80 && $0.yellowGlyphPixels < 25
        }
        if defaultFrame.glyphPixels <= 80 || defaultFrame.yellowGlyphPixels >= 25 {
            failures.append("subtitle_extended:default_white_pixels")
        }
        let defaultDarkBox = defaultFrame.darkBoxPixels

        // Cycle/switch style live through Classic (yellow) and Contrast (dark background box).
        _ = app.client?.dispatch(.subtitles(action: .updateSettings(style: "Classic")))
        let classicFrame = try await waitForSubtitleFrame(label: "Classic yellow caption") {
            $0.yellowGlyphPixels > 80
        }
        if classicFrame.yellowGlyphPixels <= 80 {
            failures.append("subtitle_extended:classic_yellow_pixels")
        }

        _ = app.client?.dispatch(.subtitles(action: .updateSettings(style: "Contrast")))
        let contrastFrame = try await waitForSubtitleFrame(label: "Contrast dark box caption") {
            $0.glyphPixels > 80 && $0.darkBoxPixels > defaultDarkBox + 120
        }
        if contrastFrame.glyphPixels <= 80 || contrastFrame.darkBoxPixels <= defaultDarkBox + 120 {
            failures.append("subtitle_extended:contrast_box_pixels")
        }

        // Restore Default style for clean dual-track switcher capture.
        _ = app.client?.dispatch(.subtitles(action: .updateSettings(style: "Default")))
        _ = try await waitForSubtitleFrame(label: "Restored Default white caption") {
            $0.glyphPixels > 80 && $0.yellowGlyphPixels < 25
        }

        // Open extended subtitle popover and verify primary/secondary isolation.
        app.osc.noteActivity()
        app.window.contentView?.layoutSubtreeIfNeeded()
        app.tracks.subtitleButton.performClick(nil)
        try await wait("extended subtitle popover opened") {
            self.app.tracks.panelKind == .subtitle
        }

        guard let view = app.tracks.querySubtitles?() else {
            throw VerifyError("Subtitle settings view unavailable")
        }
        let primaryID = view.primaryTracks.first(where: \.selected)?.id
        let otherTrack = view.primaryTracks.first { $0.id != nil && $0.id != primaryID }
        guard let primaryID, let secondaryTargetID = otherTrack?.id else {
            throw VerifyError("Expected two embedded subtitle tracks for secondary selection")
        }

        // Verify the secondary row matching the active primary track is disabled and NOT checked.
        let secondaryPrimaryButton = app.tracks.panel.choiceButtons.first {
            $0.trackAction == .selectSecondary(id: primaryID)
        }
        let primaryRowDisabled = secondaryPrimaryButton?.isEnabled == false
        let primaryRowUnchecked = (secondaryPrimaryButton?.accessibilityValue() as? NSNumber)?.boolValue == false
        if !view.canOfferSecondary || !primaryRowDisabled || !primaryRowUnchecked {
            failures.append("subtitle_extended:secondary_isolation")
        }

        // Attempt to select primary as secondary via session -> must be rejected cleanly.
        if case .subtitles(result: .unavailable)? = app.client?.dispatch(.subtitles(action: .selectSecondary(id: primaryID))) {
            // Expected truthful rejection.
        } else {
            failures.append("subtitle_extended:secondary_rejection")
        }

        // Select the second track as secondary and verify both remain distinct.
        app.tracks.choose(.selectSecondary(id: secondaryTargetID))
        try await wait("secondary subtitle selected without changing primary") {
            guard let updated = self.app.tracks.querySubtitles?() else { return false }
            let selectedPrimary = updated.primaryTracks.first(where: \.selected)?.id
            let selectedSecondary = updated.secondaryTracks.first(where: \.selected)?.id
            return selectedPrimary == primaryID && selectedSecondary == secondaryTargetID
        }
        // Replay both subtitle packets. The secondary track was selected while
        // paused inside the cue and its packet may not have been decoded yet.
        let beforeReplay = swaps
        _ = app.client?.dispatch(.seek(seconds: 0.25, mode: .absolute, precision: .exact))
        try await wait("rewound before the primary and secondary subtitle packets") {
            abs((self.snapshot.timePos ?? -1) - 0.25) < 0.1 && self.swaps > beforeReplay
        }
        _ = app.client?.dispatch(.setPaused(paused: false))
        try await wait("played through both embedded subtitle packets") {
            self.snapshot.status == .playing && (self.snapshot.timePos ?? -1) >= 2.5
        }
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused inside the overlapping subtitle cues") { self.snapshot.status == .paused }
        app.tracks.refreshPanel()
        let dualFrame = try await waitForSubtitleFrame(label: "primary and secondary cues both rendered") {
            $0.upperGlyphPixels > 80 && $0.glyphPixels - $0.upperGlyphPixels > 80
        }
        if dualFrame.upperGlyphPixels <= 80 || dualFrame.glyphPixels - dualFrame.upperGlyphPixels <= 80 {
            failures.append("subtitle_extended:both_cues_rendered")
        }
        trackChecks["subtitle_extended_style_pixels"] = [
            "default_white": defaultFrame.glyphPixels,
            "default_dark_box": defaultDarkBox,
            "classic_yellow": classicFrame.yellowGlyphPixels,
            "contrast_dark_box": contrastFrame.darkBoxPixels,
            "secondary_white": dualFrame.upperGlyphPixels,
            "primary_white": dualFrame.glyphPixels - dualFrame.upperGlyphPixels,
        ]
    }

    private func subtitleExtendedSearchAndUnsupported() async throws {
        app.tracks.dismissPopover()
        let folder = options.fixture.deletingLastPathComponent()
        let assFile = folder.appendingPathComponent("authored-native.ass")
        let vttFile = folder.appendingPathComponent("unsearched-external.vtt")
        let srtFile = folder.appendingPathComponent("searchable-external.srt")

        // 1. An external ASS file is searched by what is said, and the presets leave its look alone.
        _ = app.tracks.addSubtitle(assFile)
        try await wait("external ASS track selected") {
            self.app.tracks.querySubtitles?()?.primaryLabel.contains("ASS") == true
        }
        let assView = app.tracks.querySubtitles?()
        if assView?.search.available != true || assView?.presetApplies != false {
            failures.append("subtitle_extended:ass_search_and_presets")
        }
        app.tracks.openSubtitleSearch()
        try await wait("subtitle search panel presented for the ASS track") {
            self.app.tracks.searchPanel?.isVisible == true
        }
        if let assPanel = app.tracks.searchPanel {
            assPanel.queryField.stringValue = "native"
            assPanel.runSearch()
            if assPanel.matches.map(\.text) != ["NATIVE ASS LINE"] {
                failures.append("subtitle_extended:ass_search_match")
            }
            assPanel.closePanel()
        }

        // 2. The text of an external WebVTT file is not read: no search, with the reason.
        _ = app.tracks.addSubtitle(vttFile)
        try await wait("external VTT track selected") {
            self.app.tracks.querySubtitles?()?.primaryLabel.contains("VTT") == true
        }
        let vttSearch = app.tracks.querySubtitles?()?.search
        if vttSearch?.available != false || vttSearch?.reason != "unsupported_format" {
            failures.append("subtitle_extended:unsupported_format_gating")
        }

        // An external SRT track is searched again. The search was on for the ASS track too, so the
        // label tells that this one is selected.
        _ = app.tracks.addSubtitle(srtFile)
        try await wait("external SRT track selected and searchable") {
            guard let view = self.app.tracks.querySubtitles?() else { return false }
            return view.primaryLabel.contains("SRT") && view.search.available
        }

        // The indexed SRT has deterministic next and previous cues while paused.
        // Embedded cue stepping depends on the cues libmpv has decoded.
        _ = app.tracks.carryOut(TrackMenus.nextCue)
        try await wait("stepped forward to the external cue at 7 seconds") {
            abs((self.snapshot.timePos ?? -1) - 7.0) < 0.3
        }
        _ = app.tracks.carryOut(TrackMenus.previousCue)
        try await wait("stepped backward to the external cue at 1 second") {
            abs((self.snapshot.timePos ?? -1) - 1.0) < 0.3
        }

        // 3. Apply +500 ms subtitle delay, search for "beacon", and jump to delay-compensated cue.
        _ = app.client?.dispatch(.setSubtitleDelay(seconds: 0.5))
        try await wait("subtitle delay +500 ms applied") {
            abs(self.snapshot.subtitleDelay - 0.5) < 0.01
        }

        app.tracks.openSubtitleSearch()
        try await wait("subtitle search panel presented") {
            self.app.tracks.searchPanel?.isVisible == true
        }
        guard let searchPanel = app.tracks.searchPanel else {
            throw VerifyError("Subtitle search panel did not open")
        }
        let appearance: NSAppearance.Name = options.appearance == "dark" ? .darkAqua : .aqua
        searchPanel.appearance = NSAppearance(named: appearance)
        searchPanel.queryField.stringValue = "beacon"
        searchPanel.runSearch()
        guard searchPanel.matches.count == 1,
              searchPanel.matches[0].text.contains("Lighthouse beacon flashes"),
              let matchButton = searchPanel.resultButtons.first else {
            failures.append("subtitle_extended:search_match")
            return
        }
        matchButton.performClick(nil)
        // Cue starts at 7.0s + 0.5s delay = 7.5s.
        try await wait("delay-compensated jump landed near 7.5s") {
            abs((self.snapshot.timePos ?? -1) - 7.5) < 0.65
        }
        let jumpedTime = snapshot.timePos ?? -1
        if abs(jumpedTime - 7.5) >= 0.65 {
            failures.append("subtitle_extended:delay_compensated_jump")
        }
        trackChecks["search_jump_seconds"] = jumpedTime

        // Reset delay and re-open search with a multi-match query ("harbor") for visual capture.
        _ = app.client?.dispatch(.setSubtitleDelay(seconds: 0.0))
        app.tracks.openSubtitleSearch()
        try await wait("subtitle search panel reopened for capture") {
            self.app.tracks.searchPanel?.isVisible == true
        }
        if let panel = app.tracks.searchPanel {
            panel.appearance = NSAppearance(named: appearance)
            panel.queryField.stringValue = "harbor"
            panel.runSearch()
            if panel.matches.count != 2 {
                failures.append("subtitle_extended:multi_match_search")
            }
        }
    }

    private func captureSecondaryTitleClearance(_ name: String, titleVisible: Bool) async throws {
        guard let controller = app.windowBehaviour, let video = app.video,
              let root = controller.window.contentView else {
            throw VerifyError("Player title or video unavailable at \(name)")
        }
        app.tracks.dismissPopover()
        if titleVisible {
            app.osc.noteActivity()
        } else {
            app.osc.setPinned(false, by: .pointer)
            _ = app.client?.dispatch(.setPaused(paused: false))
        }
        let title = controller.titleChrome
        try await wait("title chrome \(titleVisible ? "visible" : "auto-hidden")", timeout: 6) {
            if titleVisible {
                return !title.isHidden && title.alphaValue > 0.99
                    && controller.trafficLights.count == 3
                    && controller.trafficLights.allSatisfy { !$0.isHidden }
            }
            return self.snapshot.status == .playing && !self.app.osc.isRevealed
                && title.isHidden && controller.trafficLights.allSatisfy(\.isHidden)
        }
        root.layoutSubtreeIfNeeded()
        let band = controller.titleBand(in: video)
        let bandPixels = band.applying(CGAffineTransform(scaleX: 2, y: 2))
        guard band.height > 0, band.height < video.bounds.height / 2 else {
            throw VerifyError("Invalid title band geometry at \(name)")
        }
        let frame = try await waitForSubtitleFrame(label: name, timeout: 1.5) { frame in
            guard let secondary = frame.upperGlyphBounds,
                  frame.upperGlyphPixels > 80, frame.glyphPixels - frame.upperGlyphPixels > 80 else {
                return false
            }
            return titleVisible ? secondary.maxY <= bandPixels.minY : secondary.intersects(bandPixels)
        }
        guard let secondary = frame.upperGlyphBounds,
              frame.upperGlyphPixels > 80, frame.glyphPixels - frame.upperGlyphPixels > 80 else {
            throw VerifyError("Both subtitle glyphs must be painted in the 2× frame at \(name)")
        }
        if titleVisible && secondary.maxY > bandPixels.minY {
            failures.append("subtitle_extended:title_clearance")
        } else if !titleVisible && !secondary.intersects(bandPixels) {
            failures.append("subtitle_extended:title_margin_restored")
        }
        let appearance = controller.window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        if appearance != (options.appearance == "light" ? .aqua : .darkAqua) {
            failures.append("subtitle_extended:player_appearance")
        }
        let mode = try await captureSubtitlePlayerImage(name, frame: frame, root: root, video: video)
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "render_scale": 2,
            "effective_appearance": appearance?.rawValue ?? "unknown", "title_visible": titleVisible,
            "title_band_pixels_bottom_origin": dimensions(bandPixels),
            "secondary_glyph_bounds_pixels_bottom_origin": dimensions(secondary),
            "primary_glyph_pixels": frame.glyphPixels - frame.upperGlyphPixels,
            "secondary_glyph_pixels": frame.upperGlyphPixels,
        ])
        if !titleVisible {
            _ = app.client?.dispatch(.setPaused(paused: true))
            try await wait("paused after the title auto-hide capture") { self.snapshot.status == .paused }
        }
    }

    // MARK: - settings-subtitles

    private func subtitleSettingsWindow() throws -> SettingsWindow {
        guard let window = app.settings.window, window.isVisible else {
            throw VerifyError("Settings window is not visible")
        }
        return window
    }

    private func subtitleSettingsOpenAndLiveStyle() async throws {
        let window = try subtitleSettingsWindow()
        guard window.makeFirstResponder(window.searchField),
              let editor = window.searchField.currentEditor() as? NSTextView else {
            throw VerifyError("Settings search field did not take focus")
        }
        editor.insertText("subtitle style", replacementRange: editor.selectedRange())
        try await wait("Settings search finds Subtitle style on Subtitles") {
            window.resultButtons.contains { $0.page == .subtitles }
        }
        window.resultButtons.first { $0.page == .subtitles }?.performClick(nil)
        guard window.selectedPage == .subtitles, let pane = window.subtitlesPane else {
            throw VerifyError("Subtitles settings pane did not open")
        }

        // Verify clean defaults.
        if pane.sizeControl.selectedSegment != 1 ||
            pane.positionControl.selectedSegment != 0 ||
            pane.styleControl.selectedSegment != 0 ||
            pane.autoLoadSwitch.state != .on ||
            pane.servicesButton.isEnabled {
            failures.append("settings_subtitles:defaults")
        }

        // Open settings-subtitles.mkv and wait for OSC to auto-hide so Standard (100) vs Raised (90) is unobstructed.
        let clip = options.fixture
        let before = swaps
        app.application(NSApp, open: [clip])
        try await wait("settings-subtitles fixture playing") {
            self.snapshot.source?.location == clip.path &&
                self.snapshot.status == .playing &&
                self.swaps > before &&
                self.snapshot.tracks.contains { $0.kind == .subtitle }
        }
        try await chooseEmbeddedSubtitle("eng")
        try await wait("OSC auto-hidden before measuring baseline caption pixels") {
            !self.app.osc.isRevealed && self.app.osc.panel.alphaValue < 0.01
        }
        // A static clip behind Settings can stop presenting window swaps. Sample fresh
        // libmpv frames until the caption settles back inside the hidden panel's band.
        guard let video = app.video else { throw VerifyError("Missing video for subtitle baseline") }
        video.renderForScreenshot()
        let panel = app.osc.panel
        var previousY: CGFloat?
        var settled = false
        let baseline = try await waitForSubtitleFrame(label: "baseline Default/Normal/Standard caption") { frame in
            guard !self.app.osc.isRevealed, panel.alphaValue < 0.01, frame.glyphPixels > 80,
                  let bounds = frame.captionBounds, bounds.minY > 0,
                  bounds.minY / 2 < panel.convert(panel.bounds, to: video).maxY else {
                previousY = nil
                return false
            }
            settled = previousY == bounds.minY
            previousY = bounds.minY
            return settled
        }
        guard settled, let baseBounds = baseline.captionBounds else {
            throw VerifyError("Subtitle baseline did not settle after auto-hide " +
                "(glyphs \(baseline.glyphPixels), bounds \(String(describing: baseline.captionBounds)), " +
                "OSC revealed \(app.osc.isRevealed), alpha \(panel.alphaValue))")
        }

        // 1. Style -> Classic (yellow glyphs)
        pane.styleControl.selectedSegment = 2
        _ = NSApp.sendAction(pane.styleControl.action!, to: pane.styleControl.target, from: pane.styleControl)
        let classic = try await waitForSubtitleFrame(label: "Classic yellow caption", timeout: 3.5) {
            $0.yellowGlyphPixels > 80
        }
        let classicOk = classic.yellowGlyphPixels > 80

        // 2. Style -> High contrast (dark background box around white glyphs)
        pane.styleControl.selectedSegment = 3
        _ = NSApp.sendAction(pane.styleControl.action!, to: pane.styleControl.target, from: pane.styleControl)
        let contrast = try await waitForSubtitleFrame(label: "Contrast dark box caption", timeout: 3.5) {
            $0.glyphPixels > 80 && $0.darkBoxPixels > baseline.darkBoxPixels + 120
        }
        let contrastOk = contrast.glyphPixels > 80 && contrast.darkBoxPixels > baseline.darkBoxPixels + 120

        // 3. Position -> Raised (90 vs 100 shifts minY upward in bottom-origin framebuffer)
        pane.positionControl.selectedSegment = 1
        _ = NSApp.sendAction(pane.positionControl.action!, to: pane.positionControl.target, from: pane.positionControl)
        let raised = try await waitForSubtitleFrame(label: "Raised position caption", timeout: 3.5) {
            guard let bounds = $0.captionBounds else { return false }
            return bounds.minY > baseBounds.minY + 18
        }
        let raisedMinY = raised.captionBounds?.minY ?? 0
        let raisedOk = raisedMinY > baseBounds.minY + 18

        // 4. Size -> Large (1.4x increases glyph height and pixel area)
        pane.sizeControl.selectedSegment = 2
        _ = NSApp.sendAction(pane.sizeControl.action!, to: pane.sizeControl.target, from: pane.sizeControl)
        let large = try await waitForSubtitleFrame(label: "Large size caption", timeout: 3.5) {
            guard let bounds = $0.captionBounds else { return false }
            return bounds.height > baseBounds.height + 4 && $0.captionPixels > Int(Double(baseline.captionPixels) * 1.2)
        }
        let largeHeight = large.captionBounds?.height ?? 0
        let largeOk = largeHeight > baseBounds.height + 4 && large.captionPixels > Int(Double(baseline.captionPixels) * 1.2)

        if !classicOk || !contrastOk || !raisedOk || !largeOk {
            failures.append("settings_subtitles:rendered_style_pixels")
        }
        trackChecks["rendered_style_metrics"] = [
            "baseline_white": baseline.glyphPixels,
            "baseline_dark_box": baseline.darkBoxPixels,
            "baseline_min_y": baseBounds.minY,
            "baseline_height": baseBounds.height,
            "classic_yellow": classic.yellowGlyphPixels,
            "contrast_dark_box": contrast.darkBoxPixels,
            "raised_min_y": raisedMinY,
            "large_height": largeHeight,
            "large_pixels": large.captionPixels,
        ]

        // 5. Default language -> Russian ("ru,rus"), Auto-load external -> Off
        if let ruIndex = pane.view.languageOptions.firstIndex(where: { $0.value == "ru,rus" }) {
            pane.defaultLanguagePopUp.selectItem(at: ruIndex)
            _ = NSApp.sendAction(pane.defaultLanguagePopUp.action!, to: pane.defaultLanguagePopUp.target, from: pane.defaultLanguagePopUp)
        } else {
            failures.append("settings_subtitles:language_option_missing")
        }
        pane.autoLoadSwitch.state = .off
        _ = NSApp.sendAction(pane.autoLoadSwitch.action!, to: pane.autoLoadSwitch.target, from: pane.autoLoadSwitch)

        // 6. Per-file delay -> +250 ms (5 x +50 ms)
        for _ in 0..<5 {
            pane.delayLaterButton.performClick(nil)
        }
        try await wait("Settings pane reflects +250 ms per-file delay") {
            pane.delayValueLabel.stringValue == "+250 ms" &&
                abs(self.snapshot.subtitleDelay - 0.25) < 0.01
        }
        window.makeKeyAndOrderFront(nil)
    }

    private func subtitleSettingsAutoloadAndScope() async throws {
        let folder = options.fixture.deletingLastPathComponent()
        let sidecarClip = folder.appendingPathComponent("sidecar-clip.mp4")

        // Open sidecar-clip.mp4 (which has sidecar-clip.srt next to it) with auto_load_external = false:
        // Sidecar must NOT auto-load, and per-file delay must be 0 ms (not leaked from previous file).
        let beforeSidecar = swaps
        app.application(NSApp, open: [sidecarClip])
        try await wait("sidecar clip loaded without auto-loaded external subtitle") {
            self.snapshot.source?.location == sidecarClip.path &&
                self.snapshot.status == .playing &&
                self.swaps > beforeSidecar
        }
        if !snapshot.tracks.filter({ $0.kind == .subtitle }).isEmpty {
            failures.append("settings_subtitles:autoload_disabled_respected")
        }
        if abs(snapshot.subtitleDelay) > 0.01 {
            failures.append("settings_subtitles:delay_not_leaked")
        }

        // Return to settings-subtitles.mkv -> per-file delay (+250 ms) restored from history.
        let beforeReturn = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("reopened original clip with remembered +250 ms delay") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.swaps > beforeReturn &&
                abs(self.snapshot.subtitleDelay - 0.25) < 0.01
        }
        if abs(snapshot.subtitleDelay - 0.25) >= 0.01 {
            failures.append("settings_subtitles:delay_restored_per_file")
        }
    }

    private func subtitleSettingsVerifyRelaunch() async throws {
        let window = try subtitleSettingsWindow()
        guard let button = window.railButtons.first(where: { $0.page == .subtitles }) else {
            throw VerifyError("Subtitles rail item missing")
        }
        button.performClick(nil)
        guard window.selectedPage == .subtitles, let pane = window.subtitlesPane else {
            throw VerifyError("Subtitles pane did not open after relaunch")
        }
        if options.control == "subtitle_style_apply_disabled" {
            window.makeKeyAndOrderFront(nil)
            return
        }

        let selectedLang = pane.defaultLanguagePopUp.selectedItem?.representedObject as? String
        let persisted = pane.sizeControl.selectedSegment == 2 &&
            pane.positionControl.selectedSegment == 1 &&
            pane.styleControl.selectedSegment == 3 &&
            selectedLang == "ru,rus" &&
            pane.autoLoadSwitch.state == .off
        if !persisted {
            failures.append("settings_subtitles:relaunch_persistence")
        }

        // Open a brand new dual-track clip with no history: slang="ru,rus" must pick Russian,
        // and persisted High contrast + Large + Raised must render on screen.
        let fresh = options.fixture.deletingLastPathComponent().appendingPathComponent("relaunch-fresh.mkv")
        let before = swaps
        app.application(NSApp, open: [fresh])
        try await wait("relaunch fresh clip selected Russian subtitle via slang") {
            self.snapshot.source?.location == fresh.path &&
                self.snapshot.status == .playing &&
                self.swaps > before &&
                self.snapshot.tracks.contains { $0.kind == .subtitle && $0.selected && $0.lang == "rus" }
        }
        if !snapshot.tracks.contains(where: { $0.kind == .subtitle && $0.selected && $0.lang == "rus" }) {
            failures.append("settings_subtitles:default_language_applied")
        }
        let relaunchFrame = try await waitForSubtitleFrame(label: "relaunch persisted Contrast caption", timeout: 4.0) {
            $0.glyphPixels > 80 && $0.darkBoxPixels > 200
        }
        if relaunchFrame.darkBoxPixels <= 200 {
            failures.append("settings_subtitles:relaunch_style_rendered")
        }
        window.makeKeyAndOrderFront(nil)
    }

    // MARK: - Helpers & Captures

    private func waitForSubtitleFrame(label: String, timeout: TimeInterval = 5.0,
                                      matching: (VideoEvidence) -> Bool) async throws -> VideoEvidence {
        guard let video = app.video else { throw VerifyError("No video view for \(label)", blocked: true) }
        let width = Int((video.bounds.width * 2).rounded())
        let height = Int((video.bounds.height * 2).rounded())
        var lastFrame: VideoEvidence?
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        while true {
            if let frame = video.videoLayer.verificationFrame(width: width, height: height), frame.videoPresent {
                lastFrame = frame
                if matching(frame) { return frame }
            }
            if ProcessInfo.processInfo.systemUptime >= deadline { break }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        guard let lastFrame else {
            throw VerifyError("Could not capture 2× libmpv frame for \(label)", blocked: true)
        }
        return lastFrame
    }

    private func captureExtendedTrackPanel(_ name: String) async throws {
        guard let window = app.window, let root = window.contentView, let video = app.video else {
            throw VerifyError("Missing window or video for extended subtitle panel capture")
        }
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let frame = try await waitForSubtitleFrame(label: name) { $0.hasPicture }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let capture: (image: CGImage, mode: String)
        if let compositor = await captureCompositor(width: width, height: height) {
            capture = (compositor, "window_compositor_2x")
        } else if let composite = windowComposite(root: root, video: video, frame: frame.image) {
            capture = (composite, "app_composite_2x")
        } else {
            throw VerifyError("Could not compose extended subtitle popover", blocked: true)
        }
        guard let bytes = NSBitmapImageRep(cgImage: capture.image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode PNG for \(name)", blocked: true)
        }
        let file = options.output.appendingPathComponent(name + ".png")
        try bytes.write(to: file)
        observations.append([
            "name": name, "png": file.lastPathComponent, "capture": capture.mode, "render_scale": 2,
            "rows": app.tracks.panel.choiceButtons.map(\.title),
            "adjustments": app.tracks.panel.adjustmentValues,
            "secondary_offered": app.tracks.querySubtitles?()?.canOfferSecondary ?? false,
        ])
    }

    private func captureSubtitleSearchPanel(_ name: String) async throws {
        guard let panel = app.tracks.searchPanel, let root = panel.contentView else {
            throw VerifyError("Subtitle search panel is not open for capture")
        }
        root.layoutSubtreeIfNeeded()
        panel.displayIfNeeded()
        let mode: String
        let png: Data?
        if let screen = await captureCompositor(width: Int((panel.frame.width * 2).rounded()),
                                                height: Int((panel.frame.height * 2).rounded()), window: panel) {
            png = NSBitmapImageRep(cgImage: screen).representation(using: .png, properties: [:])
            mode = "window_compositor_2x"
        } else {
            let bounds = root.bounds
            guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int((bounds.width * 2).rounded()),
                                                pixelsHigh: Int((bounds.height * 2).rounded()), bitsPerSample: 8,
                                                samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                                colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0) else {
                throw VerifyError("Could not allocate search panel bitmap")
            }
            bitmap.size = bounds.size
            root.effectiveAppearance.performAsCurrentDrawingAppearance { root.cacheDisplay(in: bounds, to: bitmap) }
            png = bitmap.representation(using: .png, properties: [:])
            mode = "app_content_2x"
        }
        guard SmokeSnapshots.write(png, in: options.output.path, as: name) else {
            throw VerifyError("Could not write search panel PNG")
        }
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "render_scale": 2,
            "status": panel.statusLabel.stringValue,
            "match_count": panel.matches.count,
        ])
        panel.closePanel()
    }

    private func captureSubtitleSettingsWindow(_ name: String) async throws {
        let window = try subtitleSettingsWindow()
        guard let root = window.contentView else { throw VerifyError("Settings window has no content view") }
        _ = window.makeFirstResponder(nil)
        root.layoutSubtreeIfNeeded()
        if name == "settings-subtitles-services", let pane = window.subtitlesPane {
            pane.servicesButton.scrollToVisible(pane.servicesButton.bounds)
        }
        window.displayIfNeeded()
        let shown = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        let mode = try await captureSettingsImage(window, name: name)
        let view = window.subtitleSettings
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "window_id": window.windowNumber,
            "effective_appearance": shown?.rawValue ?? "unknown",
            "page": window.selectedPage.rawValue,
            "scale": view.scale, "position": view.position, "style": view.style,
            "default_language": view.defaultLanguage ?? "",
            "auto_load_external": view.autoLoadExternal,
            "delay": view.delay.label,
            "scribe_available": view.scribe.available,
            "online_search_available": view.onlineSearch.available,
        ])
    }

    private func captureStyledPlayerFrame(_ name: String) async throws {
        guard let window = app.window, let root = window.contentView, let video = app.video else {
            throw VerifyError("Missing player window for styled caption capture")
        }
        window.makeKeyAndOrderFront(nil)
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let frame = try await waitForSubtitleFrame(label: name) { $0.captionPixels > 80 }
        let mode = try await captureSubtitlePlayerImage(name, frame: frame, root: root, video: video)
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "render_scale": 2,
            "glyph_pixels": frame.glyphPixels, "yellow_glyph_pixels": frame.yellowGlyphPixels,
            "dark_box_pixels": frame.darkBoxPixels,
            "caption_min_y": frame.captionBounds?.minY ?? 0,
            "caption_height": frame.captionBounds?.height ?? 0,
        ])
    }

    private func captureSubtitlePlayerImage(_ name: String, frame: VideoEvidence, root: NSView,
                                            video: VideoView) async throws -> String {
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let capture: (image: CGImage, mode: String)
        if let compositor = await captureCompositor(width: width, height: height) {
            capture = (compositor, "window_compositor_2x")
        } else if let composite = windowComposite(root: root, video: video, frame: frame.image) {
            capture = (composite, "app_composite_2x")
        } else {
            throw VerifyError("Could not compose styled player frame", blocked: true)
        }
        guard let bytes = NSBitmapImageRep(cgImage: capture.image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode styled player PNG", blocked: true)
        }
        let file = options.output.appendingPathComponent(name + ".png")
        try bytes.write(to: file)
        return capture.mode
    }
}
