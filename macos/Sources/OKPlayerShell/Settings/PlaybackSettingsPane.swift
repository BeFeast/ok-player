import AppKit

/// Native Settings → Playback pane. Presents persisted defaults and truthful gapless capability.
final class PlaybackSettingsPane: NSView {
    let resumeSwitch = NSSwitch()
    let autoAdvanceSwitch = NSSwitch()
    let repeatControl = NSSegmentedControl(labels: ["Off", "One", "All"], trackingMode: .selectOne, target: nil, action: nil)
    let shuffleSwitch = NSSwitch()
    let gaplessStateLabel = NSTextField(labelWithString: "")
    let gaplessButton = NSButton(title: "Unavailable", target: nil, action: nil)
    let gaplessDetailLabel = NSTextField(wrappingLabelWithString: "")
    let volumeSlider = NSSlider(value: 100, minValue: 0, maxValue: 130, target: nil, action: nil)
    let volumeValueLabel = NSTextField(labelWithString: "100%")
    let problemLabel = NSTextField(wrappingLabelWithString: "")

    private(set) var state: PlaybackSettingsState
    var onUpdate: ((PlaybackSettingsPatch) -> Void)?

    init(state: PlaybackSettingsState) {
        self.state = state
        super.init(frame: .zero)
        build()
        show(state, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(state:)") }

    func show(_ state: PlaybackSettingsState, problem: String?) {
        self.state = state
        resumeSwitch.state = state.resume ? .on : .off
        autoAdvanceSwitch.state = state.autoAdvance ? .on : .off
        switch state.repeat {
        case .off: repeatControl.selectedSegment = 0
        case .one: repeatControl.selectedSegment = 1
        case .all: repeatControl.selectedSegment = 2
        }
        shuffleSwitch.state = state.shuffle ? .on : .off

        gaplessStateLabel.stringValue = state.gapless.stateLabel
        gaplessButton.title = state.gapless.actionLabel
        gaplessButton.isEnabled = state.gapless.available
        gaplessDetailLabel.stringValue = state.gapless.detail

        let clamped = min(max(0, state.defaultVolume), 130)
        volumeSlider.doubleValue = clamped
        volumeValueLabel.stringValue = "\(Int(clamped.rounded()))%"

        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
    }

    @objc private func resumeChanged() {
        onUpdate?(PlaybackSettingsPatch(resume: resumeSwitch.state == .on))
    }

    @objc private func autoAdvanceChanged() {
        onUpdate?(PlaybackSettingsPatch(autoAdvance: autoAdvanceSwitch.state == .on))
    }

    @objc private func repeatChanged() {
        let mode: RepeatMode
        switch repeatControl.selectedSegment {
        case 1: mode = .one
        case 2: mode = .all
        default: mode = .off
        }
        onUpdate?(PlaybackSettingsPatch(repeat: mode))
    }

    @objc private func shuffleChanged() {
        onUpdate?(PlaybackSettingsPatch(shuffle: shuffleSwitch.state == .on))
    }

    @objc private func gaplessClicked() {
        guard state.gapless.available else { return }
        onUpdate?(PlaybackSettingsPatch(gapless: !state.gapless.enabled))
    }

    @objc private func volumeChanged() {
        let rounded = volumeSlider.doubleValue.rounded()
        volumeValueLabel.stringValue = "\(Int(rounded))%"
        onUpdate?(PlaybackSettingsPatch(defaultVolume: rounded))
    }

    private func build() {
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        let title = makeLabel("Playback", size: 11, weight: .semibold, muted: true)
        resumeSwitch.target = self
        resumeSwitch.action = #selector(resumeChanged)
        resumeSwitch.setAccessibilityLabel("Resume playback")

        autoAdvanceSwitch.target = self
        autoAdvanceSwitch.action = #selector(autoAdvanceChanged)
        autoAdvanceSwitch.setAccessibilityLabel("Auto-advance")

        repeatControl.target = self
        repeatControl.action = #selector(repeatChanged)
        repeatControl.setAccessibilityLabel("Repeat default")
        for segment in 0..<3 { repeatControl.setWidth(56, forSegment: segment) }

        shuffleSwitch.target = self
        shuffleSwitch.action = #selector(shuffleChanged)
        shuffleSwitch.setAccessibilityLabel("Shuffle default")

        gaplessStateLabel.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        gaplessStateLabel.textColor = PaletteRole.textMuted.color
        gaplessButton.bezelStyle = .rounded
        gaplessButton.target = self
        gaplessButton.action = #selector(gaplessClicked)
        gaplessButton.setAccessibilityLabel("Gapless playback")
        gaplessDetailLabel.font = .systemFont(ofSize: 12)
        gaplessDetailLabel.textColor = PaletteRole.textMuted.color

        volumeSlider.target = self
        volumeSlider.action = #selector(volumeChanged)
        volumeSlider.isContinuous = false
        volumeSlider.setAccessibilityLabel("Default volume")
        volumeValueLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        volumeValueLabel.textColor = PaletteRole.text.color
        volumeValueLabel.alignment = .right

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let resumeRow = controlRow(
            title: "Resume playback",
            detail: "Reopen files at the saved position, skipping the first 5% and final stretch.",
            control: resumeSwitch
        )
        let autoAdvanceRow = controlRow(
            title: "Auto-advance",
            detail: "Continue to the next item in the folder or playlist when a file ends.",
            control: autoAdvanceSwitch
        )
        let repeatRow = controlRow(
            title: "Repeat default",
            detail: "Choose how folders and playlists repeat when they reach the end.",
            control: repeatControl
        )
        let shuffleRow = controlRow(
            title: "Shuffle default",
            detail: "Start folders and playlists in shuffled order, without immediate repeats.",
            control: shuffleSwitch
        )

        let gaplessText = NSStackView(views: [makeLabel("Gapless playback", muted: false), gaplessDetailLabel])
        gaplessText.orientation = .vertical
        gaplessText.alignment = .leading
        gaplessText.spacing = 2
        gaplessText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let gaplessTrail = NSStackView(views: [gaplessStateLabel, gaplessButton])
        gaplessTrail.alignment = .centerY
        gaplessTrail.spacing = 8
        gaplessTrail.setContentHuggingPriority(.required, for: .horizontal)
        gaplessTrail.setContentCompressionResistancePriority(.required, for: .horizontal)
        let gaplessRow = NSStackView(views: [gaplessText, NSView(), gaplessTrail])
        gaplessRow.alignment = .centerY

        let volumeTitle = NSTextField(labelWithString: "Default volume")
        volumeTitle.font = .systemFont(ofSize: 12)
        volumeTitle.textColor = PaletteRole.text.color
        volumeValueLabel.setContentHuggingPriority(.required, for: .horizontal)
        volumeValueLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        let volumeHead = NSStackView(views: [volumeTitle, NSView(), volumeValueLabel])
        volumeHead.alignment = .centerY
        let volumeDetail = makeLabel("Starting volume for new sessions when a file has no remembered level.", muted: true)
        let volumeRow = NSStackView(views: [volumeHead, volumeDetail, volumeSlider])
        volumeRow.orientation = .vertical
        volumeRow.alignment = .leading
        volumeRow.spacing = 6
        volumeHead.widthAnchor.constraint(equalTo: volumeRow.widthAnchor).isActive = true
        volumeSlider.widthAnchor.constraint(equalTo: volumeRow.widthAnchor).isActive = true

        let rows: [NSView] = [title, resumeRow, autoAdvanceRow, repeatRow, shuffleRow, gaplessRow, volumeRow, problemLabel]
        let stack = NSStackView(views: rows)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 18
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 17, bottom: 18, right: 17)
        panel.addSubview(stack)
        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: trailingAnchor),
            panel.topAnchor.constraint(equalTo: topAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            stack.topAnchor.constraint(equalTo: panel.topAnchor),
            stack.bottomAnchor.constraint(equalTo: panel.bottomAnchor),
        ])
        for row in rows {
            row.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
    }

    private func controlRow(title: String, detail: String, control: NSView) -> NSView {
        let notes = NSStackView(views: [makeLabel(title, muted: false), makeLabel(detail, muted: true)])
        notes.orientation = .vertical
        notes.alignment = .leading
        notes.spacing = 2
        notes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let row = NSStackView(views: [notes, NSView(), control])
        row.alignment = .centerY
        return row
    }

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }
}
