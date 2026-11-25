import AppKit

@MainActor
extension VerifyRun {
    func performPlaybackSettingsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .settingsShortcut:
            try await performSettingsStep(step)
        case .playbackOpenPage:
            try await playbackOpenPage()
        case .playbackCheckInitialResume:
            try await playbackCheckInitialResume()
        case .playbackEditControls:
            try await playbackEditControls()
        case .playbackVerifyRelaunch:
            try await playbackVerifyRelaunch()
        case .capture:
            guard let name = step.name, step.expect == .settingsPlayback else {
                throw VerifyError("Missing Playback Settings capture checkpoint")
            }
            try await capturePlaybackSettings(name)
        default:
            throw VerifyError("Unsupported Playback Settings step \(step.action.rawValue)")
        }
    }

    private func playbackSettingsWindow() throws -> SettingsWindow {
        guard let window = app.settings.window, window.isVisible else {
            throw VerifyError("Settings window is not visible")
        }
        return window
    }

    private func playbackOpenPage() async throws {
        let window = try playbackSettingsWindow()
        guard window.makeFirstResponder(window.searchField),
              let editor = window.searchField.currentEditor() as? NSTextView else {
            throw VerifyError("The native Settings search field did not take focus")
        }
        editor.insertText("auto-advance", replacementRange: editor.selectedRange())
        try await wait("Settings search finds Auto-advance on Playback") {
            window.resultButtons.contains { $0.page == .playback }
        }
        window.resultButtons.first { $0.page == .playback }?.performClick(nil)
        guard window.selectedPage == .playback, let pane = window.playbackPane else {
            throw VerifyError("Playback settings pane did not open")
        }
        if pane.resumeSwitch.state != .on || pane.autoAdvanceSwitch.state != .on ||
            pane.repeatControl.selectedSegment != 0 || pane.shuffleSwitch.state != .off ||
            pane.gaplessButton.isEnabled || pane.gaplessStateLabel.stringValue != "Deferred" ||
            !pane.gaplessDetailLabel.stringValue.contains("end-of-file") ||
            pane.volumeValueLabel.stringValue != "100%" {
            failures.append("settings_playback:defaults")
        }
    }

    private func playbackCheckInitialResume() async throws {
        let eligible = options.fixture
        let ineligible = eligible.deletingLastPathComponent().appendingPathComponent("playback-ineligible.mp4")

        // Eligible entry (seeded at 20s / 60s) resumes near 20s when Auto Resume is on.
        let beforeEligible = swaps
        app.application(NSApp, open: [eligible])
        try await wait("eligible entry resumed near saved position") {
            self.snapshot.source?.location == eligible.path &&
                self.snapshot.status == .playing && self.swaps > beforeEligible &&
                (self.snapshot.timePos ?? 0) >= 18.0
        }
        if (snapshot.timePos ?? 0) < 18.0 {
            failures.append("settings_playback:initial_eligible_resume")
        }

        // Ineligible entry (seeded at 1.5s / 60s, within first 5%) starts at the beginning.
        let beforeIneligible = swaps
        app.application(NSApp, open: [ineligible])
        try await wait("ineligible entry opened from start") {
            self.snapshot.source?.location == ineligible.path &&
                self.snapshot.status == .playing && self.swaps > beforeIneligible
        }
        if (snapshot.timePos ?? 99) >= 5.0 {
            failures.append("settings_playback:initial_ineligible_start")
        }

        app.closeMedia()
        try await wait("media closed before editing playback settings") {
            self.snapshot.source == nil
        }
    }

    private func playbackEditControls() async throws {
        let window = try playbackSettingsWindow()
        guard let pane = window.playbackPane else { throw VerifyError("Playback pane unavailable") }

        // Attempting to enable deferred gapless through the session must be rejected truthfully.
        if case .rejected(let reason, _) = app.client?.dispatch(.setPlaybackSettings(gapless: true)),
           reason == .unavailable {
            // Expected truthful capability gating.
        } else {
            failures.append("settings_playback:gapless_rejection")
        }

        if options.control == "playback_persistence_disabled" {
            // Keep the live UI update and disconnect only persistence to the shared settings profile.
            app.settings.writePlayback = { [unowned app] patch in
                let cur = app.settings.playback
                let next = PlaybackSettingsState(
                    resume: patch.resume ?? cur.resume,
                    autoAdvance: patch.autoAdvance ?? cur.autoAdvance,
                    repeat: patch.repeat ?? cur.repeat,
                    shuffle: patch.shuffle ?? cur.shuffle,
                    defaultVolume: patch.defaultVolume ?? cur.defaultVolume,
                    gapless: cur.gapless
                )
                return .success(next)
            }
        }

        pane.resumeSwitch.state = .off
        _ = NSApp.sendAction(pane.resumeSwitch.action!, to: pane.resumeSwitch.target, from: pane.resumeSwitch)

        pane.autoAdvanceSwitch.state = .off
        _ = NSApp.sendAction(pane.autoAdvanceSwitch.action!, to: pane.autoAdvanceSwitch.target, from: pane.autoAdvanceSwitch)

        pane.repeatControl.selectedSegment = 1
        _ = NSApp.sendAction(pane.repeatControl.action!, to: pane.repeatControl.target, from: pane.repeatControl)

        pane.shuffleSwitch.state = .on
        _ = NSApp.sendAction(pane.shuffleSwitch.action!, to: pane.shuffleSwitch.target, from: pane.shuffleSwitch)

        pane.volumeSlider.doubleValue = 75
        _ = NSApp.sendAction(pane.volumeSlider.action!, to: pane.volumeSlider.target, from: pane.volumeSlider)

        try await wait("edited playback settings reflected in pane") {
            pane.resumeSwitch.state == .off && pane.autoAdvanceSwitch.state == .off &&
                pane.repeatControl.selectedSegment == 1 && pane.shuffleSwitch.state == .on &&
                pane.volumeValueLabel.stringValue == "75%"
        }
        window.makeKeyAndOrderFront(nil)
    }

    private func playbackVerifyRelaunch() async throws {
        let window = try playbackSettingsWindow()
        guard let playbackButton = window.railButtons.first(where: { $0.page == .playback }) else {
            throw VerifyError("Playback rail item is missing")
        }
        playbackButton.performClick(nil)
        guard window.selectedPage == .playback, let pane = window.playbackPane else {
            throw VerifyError("Playback pane did not open after relaunch")
        }

        let persisted = pane.resumeSwitch.state == .off &&
            pane.autoAdvanceSwitch.state == .off &&
            pane.repeatControl.selectedSegment == 1 &&
            pane.shuffleSwitch.state == .on &&
            pane.volumeValueLabel.stringValue == "75%" &&
            !pane.gaplessButton.isEnabled &&
            pane.gaplessStateLabel.stringValue == "Deferred"
        if !persisted {
            failures.append("settings_playback:relaunch_persistence")
        }
        if options.control == "playback_persistence_disabled" {
            return
        }

        // Open the eligible entry: with Auto Resume off it starts near 0s, at default volume 75%,
        // and the session playlist carries Repeat=One, Shuffle=On, Auto-advance=Off.
        let eligible = options.fixture
        let ineligible = eligible.deletingLastPathComponent().appendingPathComponent("playback-ineligible.mp4")
        let beforeOpen = swaps
        app.application(NSApp, open: [eligible])
        try await wait("eligible entry opened from start with persisted defaults") {
            self.snapshot.source?.location == eligible.path &&
                self.snapshot.status == .playing && self.swaps > beforeOpen &&
                !self.app.upNext.panel.list.scanning &&
                self.app.upNext.panel.list.rows.count == 2
        }
        if (snapshot.timePos ?? 99) >= 5.0 {
            failures.append("settings_playback:resume_disabled_scope")
        }
        if abs((snapshot.volume ?? -1) - 75.0) > 1.0 {
            failures.append("settings_playback:default_volume_applied")
        }
        let list = app.upNext.panel.list
        if list.repeat != .one || !list.shuffle || list.autoAdvance {
            failures.append("settings_playback:session_defaults_applied")
        }

        // Seek near EOF with Repeat=One (and Auto-advance=Off): real EOF replays eligible from start.
        let duration = snapshot.duration ?? 60.0
        try seek(max(0, duration - 0.7))
        try await wait("positioned near EOF for Repeat=One test") {
            (self.snapshot.timePos ?? 0) >= duration - 1.2
        }
        try await wait("Repeat=One replayed eligible file from the start at real EOF") {
            self.snapshot.source?.location == eligible.path &&
                self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 99) < 3.0
        }

        // Change Repeat default to Off in Settings (keeping Auto-advance Off) and let real EOF occur:
        // playback must stop at EOF rather than advancing to playback-ineligible.mp4.
        pane.repeatControl.selectedSegment = 0
        _ = NSApp.sendAction(pane.repeatControl.action!, to: pane.repeatControl.target, from: pane.repeatControl)
        try await wait("Repeat=Off applied to live queue") {
            self.app.upNext.panel.list.repeat == .off && !self.app.upNext.panel.list.autoAdvance
        }

        var advancedToIneligible = false
        try seek(max(0, duration - 0.7))
        try await wait("positioned near EOF for Auto-advance=Off stop test") {
            (self.snapshot.timePos ?? 0) >= duration - 1.2
        }
        try await wait("Auto-advance=Off stopped at real EOF without advancing") {
            if self.snapshot.source?.location == ineligible.path {
                advancedToIneligible = true
                return true
            }
            return self.snapshot.source == nil || self.snapshot.status == .ended
        }
        if advancedToIneligible || snapshot.source?.location == ineligible.path {
            failures.append("settings_playback:eof_auto_advance_off")
        }
        window.makeKeyAndOrderFront(nil)
    }

    private func capturePlaybackSettings(_ name: String) async throws {
        let window = try playbackSettingsWindow()
        guard let root = window.contentView else { throw VerifyError("Settings has no content view") }
        _ = window.makeFirstResponder(nil)
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let shown = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        let mode = try await captureSettingsImage(window, name: name)
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "window_id": window.windowNumber,
            "effective_appearance": shown?.rawValue ?? "unknown",
            "page": window.selectedPage.rawValue,
            "resume": window.playbackState.resume,
            "auto_advance": window.playbackState.autoAdvance,
            "repeat": window.playbackState.repeat.rawValue,
            "shuffle": window.playbackState.shuffle,
            "default_volume": window.playbackState.defaultVolume,
            "gapless_available": window.playbackState.gapless.available,
            "gapless_state": window.playbackState.gapless.stateLabel,
            "content_width": root.bounds.width, "content_height": root.bounds.height,
        ])
    }
}
