import AppKit

@MainActor
extension VerifyRun {
    func performAudioSettingsStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .audioSettingsEdit:
            try await verifyAudioEdits()
        case .audioSettingsReopen:
            try await verifyAudioReopen()
        case .capture:
            guard let name = step.name, step.expect == .settingsAudio else {
                throw VerifyError("Missing Audio Settings capture checkpoint")
            }
            try await captureAudioSettings(name)
        default:
            throw VerifyError("Unsupported Audio Settings action \(step.action.rawValue)")
        }
    }

    private func audioSettingsPane() throws -> AudioSettingsPane {
        guard let window = app.settings.window, window.isVisible, window.selectedPage == .audio,
              let pane = window.audioPane else { throw VerifyError("Audio Settings pane is not visible") }
        return pane
    }

    private func verifyAudioEdits() async throws {
        try await openAudioFixture(options.fixture)
        guard let item = app.menuBar?.menus[.audio]?.items.first(where: { $0.title == "Audio Settings…" }),
              let selector = item.action, NSApp.sendAction(selector, to: item.target, from: item) else {
            throw VerifyError("Audio Settings menu action is unavailable")
        }
        let pane = try audioSettingsPane()
        try await wait("engine reports Audio Settings controls") {
            pane.view.tracks.count == 2 && pane.normalizationSwitch.isEnabled
                && pane.downmixSwitch.isEnabled && pane.delayField.isEnabled
                && pane.devicePicker.isEnabled && pane.view.selectedDevice != nil
        }
        if pane.view.preferredDevice != "auto" || pane.view.selectedDevice != "auto"
            || pane.view.defaultVolume != 100 || pane.view.delay != 0
            || pane.view.normalization != false || pane.view.downmix != false {
            failures.append("settings_audio:initial_readback")
        }

        if let defaultDevice = pane.view.devices.firstIndex(where: { $0.id == "auto" }) {
            pane.devicePicker.selectItem(at: defaultDevice)
            sendAudioControl(pane.devicePicker)
        }
        let selectedDevice = pane.view.selectedDevice
        app.settings.applyAudioCommand(.audioSettings(action: .setDevice(device: "coreaudio/invalid-verification-route")))
        if pane.problemLabel.isHidden || pane.view.selectedDevice != selectedDevice
            || pane.view.preferredDevice != "auto" {
            failures.append("settings_audio:device_rejection")
        }

        pane.trackPicker.selectItem(at: 1)
        sendAudioControl(pane.trackPicker)
        if try await !waitUntil(condition: { pane.view.tracks.last?.selected == true }) {
            failures.append("settings_audio:track_selection")
        }

        pane.defaultVolumeSlider.doubleValue = 65
        sendAudioControl(pane.defaultVolumeSlider)
        pane.volumeSlider.doubleValue = 116
        sendAudioControl(pane.volumeSlider)
        if try await !waitUntil(condition: { pane.view.volume == 116 }) {
            failures.append("settings_audio:boost")
        }
        if case .accepted? = app.client?.dispatch(.setVolume(volume: 200)) {
        } else {
            failures.append("settings_audio:volume_limit_command")
        }
        if try await !waitUntil(condition: {
            pane.view.defaultVolume == 65 && pane.view.volume == 130 && pane.volumeLabel.stringValue == "130%"
        }) {
            failures.append("settings_audio:volume_limit_and_default")
        }

        pane.delayField.stringValue = "-125"
        sendAudioControl(pane.applyDelay)
        if try await !waitUntil(condition: { pane.view.delay == -0.125 }) {
            failures.append("settings_audio:live_delay")
        }
        pane.languageField.stringValue = "JPN"
        sendAudioControl(pane.languageField)
        if pane.view.preferredLanguage != "jpn" {
            failures.append("settings_audio:language_setting")
        }

        pane.downmixSwitch.state = .on
        sendAudioControl(pane.downmixSwitch)
        if try await !waitUntil(condition: { pane.view.downmix == true && pane.view.outputChannels == 2 }) {
            failures.append("settings_audio:observed_stereo_output")
        }

        let onCommand = pane.onCommand
        if options.control == "audio_normalization_command_ignored" { pane.onCommand = nil }
        pane.normalizationSwitch.state = .on
        sendAudioControl(pane.normalizationSwitch)
        pane.onCommand = onCommand
        if try await !waitUntil(condition: { pane.view.normalization == true }) {
            failures.append("settings_audio:observed_normalization")
            app.settings.refreshAudio()
        }
        // The next step selects a different file and checks stored state.
    }

    private func verifyAudioReopen() async throws {
        let pane = try audioSettingsPane()
        let first = options.fixture
        let second = first.deletingLastPathComponent().appendingPathComponent("audio-settings-second.mkv")
        // Remember an explicit English track choice after showing the surround state.
        app.settings.applyAudioCommand(.selectTrack(kind: .audio, id: pane.view.tracks.first?.id))
        try await openAudioFixture(second)
        if try await !waitUntil(condition: {
            pane.view.tracks.last?.selected == true && pane.view.delay == 0
                && pane.view.defaultVolume == 65 && pane.view.preferredLanguage == "jpn"
        }) {
            failures.append("settings_audio:new_file_defaults")
        }
        try await openAudioFixture(first)
        if try await !waitUntil(condition: {
            pane.view.tracks.first?.selected == true && pane.view.delay == -0.125
        }) {
            failures.append("settings_audio:remembered_file_choices")
        }
    }

    private func openAudioFixture(_ media: URL) async throws {
        app.application(NSApp, open: [media])
        try await wait("audio settings fixture loaded") {
            self.snapshot.source?.location == media.path
                && (self.snapshot.status == .playing || self.snapshot.status == .paused)
                && self.snapshot.tracks.filter { $0.kind == .audio }.count == 2
        }
    }

    private func sendAudioControl(_ control: NSControl) {
        if let action = control.action {
            _ = NSApp.sendAction(action, to: control.target, from: control)
        }
    }

    private func captureAudioSettings(_ name: String) async throws {
        let pane = try audioSettingsPane()
        guard let window = app.settings.window, let root = window.contentView else {
            throw VerifyError("Audio Settings has no content view")
        }
        window.makeKeyAndOrderFront(nil)
        _ = window.makeFirstResponder(nil)
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let wanted: NSAppearance.Name = options.appearance == "dark" ? .darkAqua : .aqua
        let actual = window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
        if actual != wanted { failures.append("settings_audio:appearance") }
        let mode = try await captureSettingsImage(window, name: name)
        observations.append([
            "name": name, "png": "\(name).png", "capture": mode, "window_id": window.windowNumber,
            "effective_appearance": actual?.rawValue ?? "unknown", "page": "audio",
            "selected_system_default": pane.view.selectedDevice == "auto",
            "normalization": pane.view.normalization ?? false, "downmix": pane.view.downmix ?? false,
            "normalization_requires_tags": pane.view.normalizationRequiresTags,
            "output_channels": pane.view.outputChannels ?? 0, "preferred_language": pane.view.preferredLanguage,
            "delay": pane.view.delay ?? 0, "current_volume": pane.view.volume ?? 0,
            "default_volume": pane.view.defaultVolume, "content_width": root.bounds.width,
            "content_height": root.bounds.height,
        ])
    }
}
