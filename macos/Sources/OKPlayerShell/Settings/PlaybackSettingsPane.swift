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

        gaplessStateLabel.font = .systemFont(ofSize: 12, weight: .medium)
        gaplessStateLabel.textColor = .secondaryLabelColor
        gaplessButton.bezelStyle = .rounded
        gaplessButton.target = self
        gaplessButton.action = #selector(gaplessClicked)
        gaplessButton.setAccessibilityLabel("Gapless playback")
        gaplessDetailLabel.font = .systemFont(ofSize: 12)
        gaplessDetailLabel.textColor = .secondaryLabelColor

        volumeSlider.target = self
        volumeSlider.action = #selector(volumeChanged)
        volumeSlider.isContinuous = false
        volumeSlider.setAccessibilityLabel("Default volume")
        volumeValueLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        volumeValueLabel.textColor = .labelColor
        volumeValueLabel.alignment = .right

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let resumeRow = controlRow(
            title: "Resume playback",
            detail: "Skip the first 5% and the final stretch when resuming.",
            control: resumeSwitch
        )
        let autoAdvanceRow = controlRow(
            title: "Auto-advance",
            detail: "Play the next file when this one ends.",
            control: autoAdvanceSwitch
        )
        let repeatRow = controlRow(
            title: "Repeat",
            detail: "Applies to new folders and playlists.",
            control: repeatControl
        )
        let shuffleRow = controlRow(
            title: "Shuffle",
            detail: "Play items in random order without immediate repeats.",
            control: shuffleSwitch
        )

        let gaplessTrail = NSStackView(views: [gaplessStateLabel, gaplessButton])
        gaplessTrail.alignment = .centerY
        gaplessTrail.spacing = 8
        gaplessTrail.setContentHuggingPriority(.required, for: .horizontal)
        gaplessTrail.setContentCompressionResistancePriority(.required, for: .horizontal)
        let gaplessRow = SettingsStyle.row([makeLabel("Gapless playback"), gaplessDetailLabel], control: gaplessTrail)

        let volumeTitle = SettingsStyle.heading("Default volume")
        volumeValueLabel.setContentHuggingPriority(.required, for: .horizontal)
        volumeValueLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        let volumeHead = NSStackView(views: [volumeTitle, NSView(), volumeValueLabel])
        volumeHead.alignment = .centerY
        let volumeDetail = makeLabel("Used when a file has no saved volume.", muted: true)
        let quiet = NSImageView()
        let loud = NSImageView()
        quiet.image = NSImage(systemSymbolName: "speaker.fill", accessibilityDescription: nil)
        loud.image = NSImage(systemSymbolName: "speaker.wave.3.fill", accessibilityDescription: nil)
        for icon in [quiet, loud] {
            icon.contentTintColor = .secondaryLabelColor
            icon.setAccessibilityElement(false)
        }
        let track = NSStackView(views: [quiet, volumeSlider, loud])
        track.alignment = .centerY
        track.distribution = .fill
        track.spacing = 10
        let volumeRow = NSStackView(views: [volumeHead, volumeDetail, track])
        volumeRow.orientation = .vertical
        volumeRow.alignment = .leading
        volumeRow.spacing = 6
        volumeHead.widthAnchor.constraint(equalTo: volumeRow.widthAnchor).isActive = true
        track.widthAnchor.constraint(equalTo: volumeRow.widthAnchor).isActive = true

        let continuation = SettingsStyle.form([
            SettingsStyle.heading("Continue watching"), resumeRow, autoAdvanceRow,
        ], spacing: 12)
        let queue = SettingsStyle.form([
            SettingsStyle.heading("Playlists"), repeatRow, shuffleRow, SettingsStyle.divider(), gaplessRow,
        ], spacing: 12)
        let volume = SettingsStyle.form([volumeRow])
        SettingsStyle.column([continuation, queue, volume, problemLabel], in: self)
    }

    private func controlRow(title: String, detail: String, control: NSView) -> NSView {
        SettingsStyle.row([makeLabel(title), makeLabel(detail, muted: true)], control: control)
    }

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? size : max(13, size), weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }
}
