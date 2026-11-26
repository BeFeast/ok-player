import AppKit

@MainActor
extension VerifyRun {
    private var appliedMpvSnippet: String { "# Custom playback tuning\ndeband=yes\nhwdec=no\n" }

    func performAdvancedSettingsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .settingsShortcut:
            try await performSettingsStep(step)
            try await openAdvancedPage()
        case .advancedEdit:
            let (_, pane) = try advancedPage()
            checkAdvanced(pane.editor.string == "# Earlier setting\ndeband=no\n"
                          && pane.settings?.activeDeband == "no", "seed_readback")
            pane.editor.string = "deband=yes"
            pane.applyButton.performClick(nil)
            checkAdvanced(pane.settings?.activeDeband == "yes"
                          && pane.settings?.restartRequired == false, "live_deband")
            pane.editor.string = appliedMpvSnippet
            pane.applyButton.performClick(nil)
            checkAdvanced(pane.settings?.text == appliedMpvSnippet
                          && pane.settings?.activeDeband == "yes"
                          && pane.settings?.restartRequired == true
                          && pane.lifecycle.stringValue.contains("Quit and reopen"), "startup_pending")
        case .advancedReject:
            let (_, pane) = try advancedPage()
            for (draft, diagnostic) in [
                ("deband=no\nvo=gpu", "managed by OK Player"),
                ("deband=no\nscript=untrusted.lua", "not supported"),
                ("deband=no\ncache=invalid", "libmpv rejected cache"),
            ] {
                pane.editor.string = draft
                pane.applyButton.performClick(nil)
                checkAdvanced(!pane.inlineProblem.isHidden && pane.inlineProblem.stringValue.hasPrefix("Line 2:")
                              && pane.inlineProblem.stringValue.contains(diagnostic)
                              && pane.editor.string == draft && pane.settings?.text == appliedMpvSnippet
                              && pane.settings?.activeDeband == "yes", "reject_preserves_\(diagnostic)")
            }
            checkAdvanced(pane.inlineProblem.stringValue.hasSuffix("Kept the previous configuration.")
                          && pane.lifecycle.isHidden && pane.lifecycle.stringValue.isEmpty, "rejected_status")
            pane.logToggle.performClick(nil)
            checkAdvanced(!pane.logLabel.isHidden && pane.logLabel.stringValue.contains("libmpv rejected cache"),
                          "configuration_log")
        case .advancedReset:
            try await verifyAdvancedReset()
        case .advancedDefaults:
            let (_, pane) = try advancedPage()
            checkAdvanced(pane.editor.string.isEmpty && pane.settings?.activeDeband == "no"
                          && pane.settings?.restartRequired == false && advancedDecoder()?.hardwareDecodeEditable == true,
                          "relaunch_defaults")
        case .capture:
            guard let name = step.name, step.expect == .settingsAdvanced else {
                throw VerifyError("Missing Advanced Settings checkpoint")
            }
            let (window, pane) = try advancedPage()
            _ = window.makeFirstResponder(nil)
            window.contentView?.layoutSubtreeIfNeeded()
            let mode = try await captureSettingsImage(window, name: name)
            let appearance = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
            checkAdvanced(appearance == (options.appearance == "light" ? .aqua : .darkAqua), "appearance")
            let editorBackground = surfaceRGB(pane.editor.backgroundColor, in: pane.editor.effectiveAppearance)
            if name == "advanced-invalid-config" {
                // The native light background also happens to be white. Check
                // both resolved values to verify the live editor uses the dynamic token.
                let usesPalette = [NSAppearance.Name.aqua, .darkAqua].allSatisfy { name in
                    guard let theme = NSAppearance(named: name), let scroll = pane.editor.enclosingScrollView else {
                        return false
                    }
                    let expected = surfaceRGB(PaletteRole.surface.color, in: theme)
                    return expected != nil && scroll.drawsBackground
                        && surfaceRGB(scroll.backgroundColor, in: theme) == expected
                        && surfaceRGB(pane.editor.backgroundColor, in: theme) == expected
                }
                checkAdvanced(usesPalette, "editor_surface")
            }
            observations.append([
                "name": name, "png": "\(name).png", "capture": mode,
                "render_scale": 2,
                "effective_appearance": appearance?.rawValue ?? "unknown",
                "effective_deband": pane.settings?.activeDeband ?? "unknown",
                "restart_required": pane.settings?.restartRequired ?? false,
                "inline_problem": pane.inlineProblem.stringValue,
                "lifecycle": pane.lifecycle.isHidden ? "" : pane.lifecycle.stringValue,
                "editor_background_srgb": editorBackground ?? [],
            ])
        default:
            throw VerifyError("Unsupported Advanced Settings action \(step.action.rawValue)")
        }
    }

    private func surfaceRGB(_ color: NSColor, in appearance: NSAppearance) -> [Int]? {
        var components: [Int]?
        appearance.performAsCurrentDrawingAppearance {
            if let color = color.usingColorSpace(.sRGB) {
                components = [color.redComponent, color.greenComponent, color.blueComponent, color.alphaComponent]
                    .map { Int(($0 * 255).rounded()) }
            }
        }
        return components
    }

    private func openAdvancedPage() async throws {
        guard let window = app.settings.window,
              window.makeFirstResponder(window.searchField),
              let editor = window.searchField.currentEditor() as? NSTextView else {
            throw VerifyError("Settings search is unavailable")
        }
        editor.insertText("mpv.conf", replacementRange: editor.selectedRange())
        try await wait("search finds Advanced Settings") {
            window.resultButtons.contains { $0.page == .advanced }
        }
        window.resultButtons.first { $0.page == .advanced }?.performClick(nil)
        _ = try advancedPage()
    }

    private func advancedPage() throws -> (SettingsWindow, AdvancedSettingsPane) {
        guard let window = app.settings.window, window.selectedPage == .advanced, let pane = window.advancedPane else {
            throw VerifyError("Advanced Settings did not open")
        }
        return (window, pane)
    }

    private func advancedDecoder() -> VideoSettingsView? {
        if case .videoSettings(let view)? = app.client?.query(.videoSettings) { return view }
        return nil
    }

    private func verifyAdvancedReset() async throws {
        let (window, pane) = try advancedPage()
        let decoder = advancedDecoder()
        checkAdvanced(pane.editor.string == appliedMpvSnippet && pane.settings?.activeDeband == "yes"
                      && pane.settings?.restartRequired == false && decoder?.requestedDecoder == "no"
                      && decoder?.hardwareDecodeEditable == false, "relaunch_saved_options")
        app.application(NSApp, open: [options.fixture])
        try await wait("playback starts with the saved configuration", timeout: 8) {
            self.snapshot.source?.location == self.options.fixture.path
                && self.snapshot.video != nil && self.swaps > 0
        }
        let software = try await waitUntil(timeout: 3) { self.advancedDecoder()?.effectiveDecoder == "no" }
        checkAdvanced(software, "software_decode")

        window.makeKeyAndOrderFront(nil)
        pane.resetButton.performClick(nil)
        try await wait("Reset confirmation sheet attached") { window.attachedSheet != nil && pane.resetAlert != nil }
        let cancel = pane.resetAlert?.buttons.first
        checkAdvanced(cancel?.title == "Cancel" && cancel?.keyEquivalent == "\r", "reset_confirmation")
        cancel?.performClick(nil)
        try await wait("Reset confirmation dismissed") { window.attachedSheet == nil && pane.resetAlert == nil }
        checkAdvanced(pane.settings?.text == appliedMpvSnippet && pane.settings?.activeDeband == "yes", "cancel_reset")

        pane.resetButton.performClick(nil)
        try await wait("Reset confirmation reopened") { window.attachedSheet != nil && pane.resetAlert != nil }
        pane.resetAlert?.buttons.last?.performClick(nil)
        try await wait("Reset confirmed") { window.attachedSheet == nil && pane.resetAlert == nil }
        checkAdvanced(pane.editor.string.isEmpty && pane.settings?.activeDeband == "no"
                      && pane.settings?.restartRequired == true, "confirmed_reset")
    }

    private func checkAdvanced(_ condition: Bool, _ requirement: String) {
        if !condition { failures.append("settings_advanced:\(requirement)") }
    }
}
