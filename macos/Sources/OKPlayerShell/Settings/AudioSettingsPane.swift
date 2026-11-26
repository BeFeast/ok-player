import AppKit

final class AudioSettingsPane: NSView {
    let devicePicker = NSPopUpButton(frame: .zero, pullsDown: false)
    let trackPicker = NSPopUpButton(frame: .zero, pullsDown: false)
    let normalizationSwitch = NSSwitch()
    let normalizationDetail = NSTextField(wrappingLabelWithString: "")
    let downmixSwitch = NSSwitch()
    let volumeSlider = NSSlider(value: 0, minValue: 0, maxValue: 130, target: nil, action: nil)
    let defaultVolumeSlider = NSSlider(value: 100, minValue: 0, maxValue: 130, target: nil, action: nil)
    let languageField = NSTextField(string: "")
    let delayField = NSTextField(string: "")
    let applyDelay = NSButton(title: "Apply", target: nil, action: nil)
    let resetDelay = NSButton(title: "Reset", target: nil, action: nil)
    let problemLabel = NSTextField(wrappingLabelWithString: "")
    let outputLabel = NSTextField(wrappingLabelWithString: "")
    let volumeLabel = NSTextField(labelWithString: "")
    let defaultVolumeLabel = NSTextField(labelWithString: "")

    private let deviceNote = NSTextField(wrappingLabelWithString: "")
    private(set) var view = AudioSettingsView.empty
    var onCommand: ((Command) -> Void)?

    init(view: AudioSettingsView) {
        super.init(frame: .zero)
        build()
        show(view, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(view:)") }

    func show(_ view: AudioSettingsView, problem: String?) {
        let old = self.view
        self.view = view
        if old.devices != view.devices || devicePicker.numberOfItems == 0 {
            devicePicker.removeAllItems()
            for device in view.devices {
                let item = NSMenuItem(title: device.id == "auto" ? "System Default" : device.label,
                                      action: nil, keyEquivalent: "")
                item.representedObject = device.id
                devicePicker.menu?.addItem(item)
            }
            if view.devices.isEmpty { devicePicker.addItem(withTitle: "Audio engine not ready") }
        }
        if let deviceIndex = view.devices.firstIndex(where: { $0.id == view.selectedDevice }) {
            devicePicker.selectItem(at: deviceIndex)
        } else if !view.devices.isEmpty {
            devicePicker.select(nil)
        }
        devicePicker.isEnabled = !view.devices.isEmpty
        if old.tracks != view.tracks || trackPicker.numberOfItems == 0 {
            trackPicker.removeAllItems()
            if view.tracks.isEmpty {
                trackPicker.addItem(withTitle: "No audio tracks")
            } else {
                for track in view.tracks {
                    // Menu items can share a label when a file has identical tracks.
                    trackPicker.menu?.addItem(NSMenuItem(title: track.label, action: nil, keyEquivalent: ""))
                }
            }
        }
        if let selected = view.tracks.firstIndex(where: \.selected) {
            trackPicker.selectItem(at: selected)
        } else if !view.tracks.isEmpty {
            trackPicker.select(nil)
        }
        trackPicker.isEnabled = !view.tracks.isEmpty
        normalizationSwitch.state = view.normalization == true ? .on : .off
        normalizationSwitch.isEnabled = view.normalization != nil
        normalizationDetail.stringValue = view.normalizationRequiresTags
            ? "Levels tracks with ReplayGain tags."
            : "Evens out quiet dialogue and loud effects."
        downmixSwitch.state = view.downmix == true ? .on : .off
        downmixSwitch.isEnabled = view.downmix != nil
        outputLabel.stringValue = view.outputChannels.map { $0 == 1 ? "1 output channel" : "\($0) output channels" } ?? ""
        outputLabel.isHidden = view.outputChannels == nil
        volumeSlider.maxValue = view.maxVolume
        defaultVolumeSlider.maxValue = view.maxVolume
        volumeSlider.doubleValue = view.volume ?? 0
        volumeSlider.isEnabled = view.volume != nil
        defaultVolumeSlider.doubleValue = view.defaultVolume
        volumeLabel.stringValue = view.volume.map(percent) ?? "—"
        defaultVolumeLabel.stringValue = percent(view.defaultVolume)
        if languageField.currentEditor() == nil { languageField.stringValue = view.preferredLanguage }
        if delayField.currentEditor() == nil {
            delayField.stringValue = view.delay.map { String(format: "%.0f", $0 * 1000) } ?? ""
        }
        delayField.isEnabled = view.delay != nil
        applyDelay.isEnabled = view.delay != nil
        resetDelay.isEnabled = view.delay.map { $0 != 0 } ?? false
        deviceNote.stringValue = view.deviceProblem ?? ""
        deviceNote.isHidden = view.deviceProblem == nil
        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
    }

    @objc private func changeDevice() {
        guard let id = devicePicker.selectedItem?.representedObject as? String else { return }
        onCommand?(.audioSettings(action: .setDevice(device: id)))
    }

    @objc private func changeTrack() {
        let index = trackPicker.indexOfSelectedItem
        guard view.tracks.indices.contains(index) else { return }
        onCommand?(.selectTrack(kind: .audio, id: view.tracks[index].id))
    }

    @objc private func changeNormalization() {
        onCommand?(.audioSettings(action: .setNormalization(enabled: normalizationSwitch.state == .on)))
    }

    @objc private func changeDownmix() {
        onCommand?(.audioSettings(action: .setDownmix(enabled: downmixSwitch.state == .on)))
    }

    @objc private func changeVolume() { onCommand?(.setVolume(volume: volumeSlider.doubleValue)) }

    @objc private func changeDefaultVolume() {
        onCommand?(.setPlaybackSettings(defaultVolume: defaultVolumeSlider.doubleValue))
    }

    @objc private func changeLanguage() {
        let language = languageField.stringValue
        _ = window?.makeFirstResponder(nil)
        onCommand?(.audioSettings(action: .setLanguage(language: language)))
    }

    @objc private func changeDelay() {
        let text = delayField.currentEditor()?.string ?? delayField.stringValue
        guard let milliseconds = Double(text.trimmingCharacters(in: .whitespacesAndNewlines)),
              milliseconds.isFinite else {
            problemLabel.stringValue = "Enter the audio delay in milliseconds."
            problemLabel.isHidden = false
            return
        }
        _ = window?.makeFirstResponder(nil)
        onCommand?(.audioSettings(action: .setDelay(seconds: milliseconds / 1000)))
    }

    @objc private func resetDelayValue() {
        _ = window?.makeFirstResponder(nil)
        onCommand?(.audioSettings(action: .setDelay(seconds: 0)))
    }

    private func percent(_ value: Double) -> String { String(format: "%.0f%%", value) }

    private func build() {
        bind(devicePicker, #selector(changeDevice), label: "Output device")
        bind(trackPicker, #selector(changeTrack), label: "Current audio track")
        bind(normalizationSwitch, #selector(changeNormalization), label: "Loudness normalization")
        bind(downmixSwitch, #selector(changeDownmix), label: "Downmix surround to stereo")
        bind(volumeSlider, #selector(changeVolume), label: "Current volume")
        bind(defaultVolumeSlider, #selector(changeDefaultVolume), label: "Starting volume")
        bind(languageField, #selector(changeLanguage), label: "Preferred audio language")
        bind(delayField, #selector(changeDelay), label: "Audio delay in milliseconds")
        bind(applyDelay, #selector(changeDelay), label: "Apply audio delay")
        bind(resetDelay, #selector(resetDelayValue), label: "Reset audio delay")

        for field in [languageField, delayField] {
            field.widthAnchor.constraint(equalToConstant: 92).isActive = true
            field.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        }
        languageField.placeholderString = "Automatic"
        delayField.placeholderString = "—"
        for picker in [devicePicker, trackPicker] {
            picker.widthAnchor.constraint(lessThanOrEqualToConstant: 290).isActive = true
            picker.cell?.lineBreakMode = .byTruncatingTail
        }
        for button in [applyDelay, resetDelay] { button.bezelStyle = .rounded }
        outputLabel.textColor = PaletteRole.textMuted.color
        normalizationDetail.textColor = PaletteRole.textMuted.color
        normalizationDetail.font = .systemFont(ofSize: 12)
        deviceNote.textColor = PaletteRole.textMuted.color
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true
        [outputLabel, deviceNote, problemLabel, volumeLabel, defaultVolumeLabel].forEach {
            $0.font = .systemFont(ofSize: 12)
        }

        let delayControls = NSStackView(views: [delayField, label("ms", muted: true), applyDelay, resetDelay])
        delayControls.alignment = .centerY
        let current = card("Audio", [
            volumeRow("Current volume", volumeSlider, volumeLabel),
            controlRow("Audio delay", "Remembered for the current file.", delayControls),
            controlRow("Loudness normalization", detailView: normalizationDetail, normalizationSwitch),
            controlRow("Downmix surround to stereo", "Mixes multichannel audio to stereo.", downmixSwitch),
        ])
        let output = card("Output Device", [controlRow("Output", nil, devicePicker), outputLabel, deviceNote])
        let tracks = card("Audio Tracks & Defaults", [
            controlRow("Current track", nil, trackPicker),
            controlRow("Preferred language", "ISO code, such as en or jpn. Applies to new files.", languageField),
            volumeRow("Starting volume", defaultVolumeSlider, defaultVolumeLabel),
        ])
        let content = NSStackView(views: [current, output, tracks, problemLabel])
        content.orientation = .vertical
        content.alignment = .leading
        content.spacing = 12
        attach(content, to: self)
        for row in content.arrangedSubviews {
            row.widthAnchor.constraint(equalTo: content.widthAnchor).isActive = true
        }
    }

    private func bind(_ control: NSControl, _ action: Selector, label: String) {
        control.target = self
        control.action = action
        control.setAccessibilityLabel(label)
    }

    private func controlRow(_ title: String, _ detail: String?, _ control: NSView) -> NSView {
        controlRow(title, detailView: detail.map { label($0, muted: true) }, control)
    }

    private func controlRow(_ title: String, detailView: NSView?, _ control: NSView) -> NSView {
        var labels: [NSView] = [label(title)]
        if let detailView { labels.append(detailView) }
        let notes = NSStackView(views: labels)
        notes.orientation = .vertical
        notes.alignment = .leading
        notes.spacing = 2
        notes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        control.setContentHuggingPriority(.required, for: .horizontal)
        let row = NSStackView(views: [notes, NSView(), control])
        row.alignment = .centerY
        return row
    }

    private func volumeRow(_ title: String, _ slider: NSSlider, _ value: NSTextField) -> NSView {
        let row = NSStackView(views: [label(title), NSView(), slider, value])
        row.alignment = .centerY
        value.alignment = .right
        value.widthAnchor.constraint(equalToConstant: 40).isActive = true
        slider.widthAnchor.constraint(equalToConstant: 132).isActive = true
        slider.isContinuous = false
        slider.toolTip = "Above 100% boosts the signal"
        return row
    }

    private func card(_ title: String, _ rows: [NSView]) -> NSView {
        let panel = PalettePanel(radius: 8)
        let heading = label(title, muted: true)
        heading.font = .systemFont(ofSize: 11, weight: .semibold)
        let stack = NSStackView(views: [heading] + rows)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10
        stack.edgeInsets = NSEdgeInsets(top: 13, left: 17, bottom: 13, right: 17)
        attach(stack, to: panel)
        for row in stack.arrangedSubviews {
            row.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
        return panel
    }

    private func attach(_ child: NSView, to parent: NSView) {
        child.translatesAutoresizingMaskIntoConstraints = false
        parent.addSubview(child)
        NSLayoutConstraint.activate([
            child.leadingAnchor.constraint(equalTo: parent.leadingAnchor),
            child.trailingAnchor.constraint(equalTo: parent.trailingAnchor),
            child.topAnchor.constraint(equalTo: parent.topAnchor),
            child.bottomAnchor.constraint(equalTo: parent.bottomAnchor),
        ])
    }

    private func label(_ text: String, muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: 12)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }
}
