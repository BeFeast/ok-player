import AppKit

struct SubtitleSettingsPatch: Equatable {
    var scale: Double? = nil
    var position: Int64? = nil
    var style: String? = nil
    var defaultLanguage: String? = nil
    var clearDefaultLanguage = false
    var autoLoadExternal: Bool? = nil
}

/// Native Settings → Subtitles pane.
/// Presents global subtitle defaults, per-file subtitle controls, and truthful reserved services.
final class SubtitlesSettingsPane: NSView {
    let sizeControl = NSSegmentedControl(labels: ["Small", "Normal", "Large"], trackingMode: .selectOne, target: nil, action: nil)
    let positionControl = NSSegmentedControl(labels: ["Standard", "Raised"], trackingMode: .selectOne, target: nil, action: nil)
    let styleControl = NSSegmentedControl(labels: ["Default", "Bold", "Classic", "High contrast"], trackingMode: .selectOne, target: nil, action: nil)
    let presetHintLabel = NSTextField(wrappingLabelWithString: "")

    let defaultLanguagePopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let autoLoadSwitch = NSSwitch()

    let primaryPopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let secondaryPopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let secondaryDetailLabel = NSTextField(wrappingLabelWithString: "")
    let delayValueLabel = NSTextField(labelWithString: "0 ms")
    let delayEarlierButton = NSButton(title: "-50 ms", target: nil, action: nil)
    let delayResetButton = NSButton(title: "Reset", target: nil, action: nil)
    let delayLaterButton = NSButton(title: "+50 ms", target: nil, action: nil)
    let addSubtitleButton = NSButton(title: "Add Subtitle…", target: nil, action: nil)

    let scribeBadgeLabel = NSTextField(labelWithString: "SOON")
    let scribeDetailLabel = NSTextField(wrappingLabelWithString: "")
    let scribeButton = NSButton(title: "Coming soon", target: nil, action: nil)
    let onlineBadgeLabel = NSTextField(labelWithString: "SOON")
    let onlineDetailLabel = NSTextField(wrappingLabelWithString: "")
    let onlineButton = NSButton(title: "Coming soon", target: nil, action: nil)

    let problemLabel = NSTextField(wrappingLabelWithString: "")
    let feedbackLabel = NSTextField(wrappingLabelWithString: "")

    private(set) var view: SubtitleSettingsView
    private var styleKeys: [String] = ["Default", "Bold", "Classic", "Contrast"]
    private var isUpdating = false

    var onUpdate: ((SubtitleSettingsPatch) -> Void)?
    var onSelectPrimary: ((Int64?) -> Void)?
    var onSelectSecondary: ((Int64?) -> Void)?
    var onStepDelay: ((Bool) -> Void)?
    var onResetDelay: (() -> Void)?
    var onAddSubtitle: (() -> Void)?
    var onAttemptScribe: (() -> Void)?
    var onAttemptOnlineSearch: (() -> Void)?

    private static let sizeScales: [Double] = [0.8, 1.0, 1.4]
    private static let positions: [Int64] = [100, 90]

    init(view: SubtitleSettingsView) {
        self.view = view
        super.init(frame: .zero)
        build()
        show(view, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(view:)") }

    func show(_ view: SubtitleSettingsView, problem: String?) {
        self.view = view
        isUpdating = true
        defer { isUpdating = false }

        sizeControl.selectedSegment = Self.nearestIndex(value: view.scale, in: Self.sizeScales)
        positionControl.selectedSegment = view.position <= 95 ? 1 : 0

        if !view.styleOptions.isEmpty {
            styleKeys = view.styleOptions.map(\.key)
            styleControl.segmentCount = view.styleOptions.count
            for (index, option) in view.styleOptions.enumerated() {
                styleControl.setLabel(option.label, forSegment: index)
                styleControl.setWidth(option.label.count > 8 ? 104 : 74, forSegment: index)
            }
        }
        if let styleIndex = styleKeys.firstIndex(where: { $0.caseInsensitiveCompare(view.style) == .orderedSame }) {
            styleControl.selectedSegment = styleIndex
        } else {
            styleControl.selectedSegment = 0
        }

        if let status = view.presetStatus, !status.isEmpty {
            presetHintLabel.stringValue = "\(view.presetHint) \(status)."
        } else {
            presetHintLabel.stringValue = view.presetHint
        }

        defaultLanguagePopUp.removeAllItems()
        for option in view.languageOptions {
            defaultLanguagePopUp.addItem(withTitle: option.label)
            defaultLanguagePopUp.lastItem?.representedObject = option.value ?? ""
        }
        let targetLang = view.defaultLanguage ?? ""
        if let index = view.languageOptions.firstIndex(where: { ($0.value ?? "") == targetLang }) {
            defaultLanguagePopUp.selectItem(at: index)
        } else if defaultLanguagePopUp.numberOfItems > 0 {
            defaultLanguagePopUp.selectItem(at: 0)
        }
        autoLoadSwitch.state = view.autoLoadExternal ? .on : .off

        primaryPopUp.removeAllItems()
        primaryPopUp.autoenablesItems = false
        for choice in view.primaryTracks {
            primaryPopUp.addItem(withTitle: choice.label)
            primaryPopUp.lastItem?.representedObject = choice.id as Any
            primaryPopUp.lastItem?.isEnabled = view.hasMedia
        }
        if let selectedIdx = view.primaryTracks.firstIndex(where: \.selected) {
            primaryPopUp.selectItem(at: selectedIdx)
        }
        primaryPopUp.isEnabled = view.hasMedia

        secondaryPopUp.removeAllItems()
        secondaryPopUp.autoenablesItems = false
        for choice in view.secondaryTracks {
            let suffix = choice.isPrimary ? " (Primary)" : ""
            secondaryPopUp.addItem(withTitle: choice.label + suffix)
            secondaryPopUp.lastItem?.representedObject = choice.id as Any
            secondaryPopUp.lastItem?.isEnabled = view.hasMedia && view.canOfferSecondary && !choice.isPrimary
        }
        if let selectedIdx = view.secondaryTracks.firstIndex(where: \.selected) {
            secondaryPopUp.selectItem(at: selectedIdx)
        }
        secondaryPopUp.isEnabled = view.hasMedia && view.canOfferSecondary
        if !view.hasMedia {
            secondaryDetailLabel.stringValue = "Open a video with at least two subtitle tracks to show a secondary subtitle."
        } else if !view.canOfferSecondary {
            secondaryDetailLabel.stringValue = "Requires at least two subtitle tracks."
        } else {
            secondaryDetailLabel.stringValue = "Displayed alongside the primary track (\(view.secondaryLabel)). Primary track cannot be duplicated here."
        }

        delayValueLabel.stringValue = view.delay.label
        delayEarlierButton.isEnabled = view.hasMedia
        delayResetButton.isEnabled = view.hasMedia
        delayLaterButton.isEnabled = view.hasMedia
        addSubtitleButton.isEnabled = view.hasMedia

        scribeBadgeLabel.stringValue = view.scribe.badge
        scribeDetailLabel.stringValue = view.scribe.message
        scribeButton.title = view.scribe.available ? view.scribe.label : "Unavailable"
        scribeButton.isEnabled = view.scribe.available

        onlineBadgeLabel.stringValue = view.onlineSearch.badge
        onlineDetailLabel.stringValue = view.onlineSearch.message
        onlineButton.title = view.onlineSearch.available ? view.onlineSearch.label : "Unavailable"
        onlineButton.isEnabled = view.onlineSearch.available

        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
        if problem != nil {
            feedbackLabel.stringValue = ""
            feedbackLabel.isHidden = true
        }
    }

    func showFeedback(_ message: String?) {
        feedbackLabel.stringValue = message ?? ""
        feedbackLabel.isHidden = (message ?? "").isEmpty
    }

    @objc private func sizeChanged() {
        guard !isUpdating else { return }
        let idx = max(0, min(Self.sizeScales.count - 1, sizeControl.selectedSegment))
        onUpdate?(SubtitleSettingsPatch(scale: Self.sizeScales[idx]))
    }

    @objc private func positionChanged() {
        guard !isUpdating else { return }
        let idx = max(0, min(Self.positions.count - 1, positionControl.selectedSegment))
        onUpdate?(SubtitleSettingsPatch(position: Self.positions[idx]))
    }

    @objc private func styleChanged() {
        guard !isUpdating else { return }
        let idx = styleControl.selectedSegment
        guard idx >= 0 && idx < styleKeys.count else { return }
        onUpdate?(SubtitleSettingsPatch(style: styleKeys[idx]))
    }

    @objc private func defaultLanguageChanged() {
        guard !isUpdating else { return }
        let value = defaultLanguagePopUp.selectedItem?.representedObject as? String ?? ""
        if value.isEmpty {
            onUpdate?(SubtitleSettingsPatch(defaultLanguage: nil, clearDefaultLanguage: true))
        } else {
            onUpdate?(SubtitleSettingsPatch(defaultLanguage: value, clearDefaultLanguage: false))
        }
    }

    @objc private func autoLoadChanged() {
        guard !isUpdating else { return }
        onUpdate?(SubtitleSettingsPatch(autoLoadExternal: autoLoadSwitch.state == .on))
    }

    @objc private func primaryChanged() {
        guard !isUpdating else { return }
        let trackID = primaryPopUp.selectedItem?.representedObject as? Int64
        onSelectPrimary?(trackID)
    }

    @objc private func secondaryChanged() {
        guard !isUpdating else { return }
        let trackID = secondaryPopUp.selectedItem?.representedObject as? Int64
        onSelectSecondary?(trackID)
    }

    @objc private func stepDelayEarlier() { onStepDelay?(false) }
    @objc private func resetDelay() { onResetDelay?() }
    @objc private func stepDelayLater() { onStepDelay?(true) }
    @objc private func addSubtitleClicked() { onAddSubtitle?() }
    @objc private func scribeClicked() { onAttemptScribe?() }
    @objc private func onlineClicked() { onAttemptOnlineSearch?() }

    private static func nearestIndex(value: Double, in values: [Double]) -> Int {
        var bestIndex = 0
        var bestDelta = Double.greatestFiniteMagnitude
        for (index, candidate) in values.enumerated() {
            let delta = abs(candidate - value)
            if delta < bestDelta {
                bestDelta = delta
                bestIndex = index
            }
        }
        return bestIndex
    }

    private func build() {
        sizeControl.target = self
        sizeControl.action = #selector(sizeChanged)
        sizeControl.setAccessibilityLabel("Subtitle size")
        for idx in 0..<3 { sizeControl.setWidth(72, forSegment: idx) }

        positionControl.target = self
        positionControl.action = #selector(positionChanged)
        positionControl.setAccessibilityLabel("Subtitle position")
        for idx in 0..<2 { positionControl.setWidth(86, forSegment: idx) }

        styleControl.target = self
        styleControl.action = #selector(styleChanged)
        styleControl.setAccessibilityLabel("Subtitle style")

        presetHintLabel.font = .systemFont(ofSize: 12)
        presetHintLabel.textColor = PaletteRole.textMuted.color

        defaultLanguagePopUp.target = self
        defaultLanguagePopUp.action = #selector(defaultLanguageChanged)
        defaultLanguagePopUp.setAccessibilityLabel("Preferred subtitle language")
        defaultLanguagePopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 180).isActive = true

        autoLoadSwitch.target = self
        autoLoadSwitch.action = #selector(autoLoadChanged)
        autoLoadSwitch.setAccessibilityLabel("Auto-load external subtitles")

        primaryPopUp.target = self
        primaryPopUp.action = #selector(primaryChanged)
        primaryPopUp.setAccessibilityLabel("Primary subtitle track")
        primaryPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 180).isActive = true

        secondaryPopUp.target = self
        secondaryPopUp.action = #selector(secondaryChanged)
        secondaryPopUp.setAccessibilityLabel("Secondary subtitle track")
        secondaryPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 180).isActive = true

        secondaryDetailLabel.font = .systemFont(ofSize: 12)
        secondaryDetailLabel.textColor = PaletteRole.textMuted.color

        delayValueLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
        delayValueLabel.textColor = PaletteRole.text.color
        delayValueLabel.alignment = .right
        delayValueLabel.widthAnchor.constraint(greaterThanOrEqualToConstant: 64).isActive = true

        for (button, action, label) in [
            (delayEarlierButton, #selector(stepDelayEarlier), "Subtitle delay earlier"),
            (delayResetButton, #selector(resetDelay), "Reset subtitle delay"),
            (delayLaterButton, #selector(stepDelayLater), "Subtitle delay later"),
            (addSubtitleButton, #selector(addSubtitleClicked), "Add subtitle file"),
            (scribeButton, #selector(scribeClicked), "Generate subtitles"),
            (onlineButton, #selector(onlineClicked), "Search subtitles online"),
        ] {
            button.bezelStyle = .rounded
            button.target = self
            button.action = action
            button.setAccessibilityLabel(label)
        }

        for badge in [scribeBadgeLabel, onlineBadgeLabel] {
            badge.font = .monospacedSystemFont(ofSize: 10.5, weight: .semibold)
            badge.textColor = PaletteRole.textMuted.color
        }
        for detail in [scribeDetailLabel, onlineDetailLabel] {
            detail.font = .systemFont(ofSize: 12)
            detail.textColor = PaletteRole.textMuted.color
        }

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = PaletteRole.link.color
        feedbackLabel.isHidden = true

        let presentationCard = makeCard([
            makeLabel("Presentation", size: 11, weight: .semibold, muted: true),
            controlRow(
                title: "Subtitle size",
                detail: "Default scale applied to new files and updated live for the current video.",
                control: sizeControl
            ),
            controlRow(
                title: "Subtitle position",
                detail: "Standard sits near the bottom edge; Raised lifts subtitles higher and still clears the controls.",
                control: positionControl
            ),
            controlRow(
                title: "Subtitle style",
                detail: "Choose a visual preset for text captions.",
                control: styleControl
            ),
            presetHintLabel,
        ])

        let defaultsCard = makeCard([
            makeLabel("Defaults & Auto-load", size: 11, weight: .semibold, muted: true),
            controlRow(
                title: "Preferred language",
                detail: "Preferred subtitle language for newly opened videos.",
                control: defaultLanguagePopUp
            ),
            controlRow(
                title: "Auto-load external subtitles",
                detail: "Automatically load matching sidecar subtitle files beside local videos.",
                control: autoLoadSwitch
            ),
        ])

        let delayButtons = NSStackView(views: [delayValueLabel, delayEarlierButton, delayResetButton, delayLaterButton])
        delayButtons.alignment = .centerY
        delayButtons.spacing = 6
        delayButtons.setContentHuggingPriority(.required, for: .horizontal)

        let secondaryNotes = NSStackView(views: [makeLabel("Secondary subtitle", muted: false), secondaryDetailLabel])
        secondaryNotes.orientation = .vertical
        secondaryNotes.alignment = .leading
        secondaryNotes.spacing = 2
        secondaryNotes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let secondaryRow = NSStackView(views: [secondaryNotes, NSView(), secondaryPopUp])
        secondaryRow.alignment = .centerY

        let currentMediaCard = makeCard([
            makeLabel("Current Media (Per-file)", size: 11, weight: .semibold, muted: true),
            controlRow(
                title: "Primary subtitle",
                detail: "Active primary track for the current video.",
                control: primaryPopUp
            ),
            secondaryRow,
            controlRow(
                title: "Subtitle delay",
                detail: "Per-file timing offset saved in watch history for this video only.",
                control: delayButtons
            ),
            controlRow(
                title: "External subtitle file",
                detail: "Load a local .srt, .ass, .vtt, or other supported subtitle file for this video.",
                control: addSubtitleButton
            ),
        ])

        let servicesCard = makeCard([
            makeLabel("Subtitle Services", size: 11, weight: .semibold, muted: true),
            serviceRow(title: "Generate subtitles (Scribe)", detailLabel: scribeDetailLabel, badge: scribeBadgeLabel, button: scribeButton),
            serviceRow(title: "Search subtitles online", detailLabel: onlineDetailLabel, badge: onlineBadgeLabel, button: onlineButton),
        ])

        let outer = NSStackView(views: [presentationCard, defaultsCard, currentMediaCard, servicesCard, problemLabel, feedbackLabel])
        outer.translatesAutoresizingMaskIntoConstraints = false
        outer.orientation = .vertical
        outer.alignment = .leading
        outer.spacing = 16
        addSubview(outer)

        NSLayoutConstraint.activate([
            outer.leadingAnchor.constraint(equalTo: leadingAnchor),
            outer.trailingAnchor.constraint(equalTo: trailingAnchor),
            outer.topAnchor.constraint(equalTo: topAnchor),
            outer.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        for child in [presentationCard, defaultsCard, currentMediaCard, servicesCard, problemLabel, feedbackLabel] as [NSView] {
            child.widthAnchor.constraint(equalTo: outer.widthAnchor).isActive = true
        }
    }

    private func serviceRow(title: String, detailLabel: NSTextField, badge: NSTextField, button: NSButton) -> NSView {
        let notes = NSStackView(views: [makeLabel(title, muted: false), detailLabel])
        notes.orientation = .vertical
        notes.alignment = .leading
        notes.spacing = 2
        notes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let trailing = NSStackView(views: [badge, button])
        trailing.alignment = .centerY
        trailing.spacing = 8
        trailing.setContentHuggingPriority(.required, for: .horizontal)
        let row = NSStackView(views: [notes, NSView(), trailing])
        row.alignment = .centerY
        return row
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

    private func makeCard(_ rows: [NSView]) -> NSView {
        let panel = PalettePanel(radius: 8)
        let stack = NSStackView(views: rows)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 16
        stack.edgeInsets = NSEdgeInsets(top: 14, left: 17, bottom: 18, right: 17)
        panel.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            stack.topAnchor.constraint(equalTo: panel.topAnchor),
            stack.bottomAnchor.constraint(equalTo: panel.bottomAnchor),
        ])
        for row in rows {
            row.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
        }
        return panel
    }
}
