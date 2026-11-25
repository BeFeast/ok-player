import AppKit

/// Native Settings → Video pane (Screenshots card). Presents format and save folder controls
/// backed by the shared Rust session's `ScreenshotSettingsView`.
final class VideoSettingsPane: NSView {
    let formatControl = NSSegmentedControl(labels: ["PNG", "JPEG", "WebP"], trackingMode: .selectOne, target: nil, action: nil)
    let directoryValueLabel = NSTextField(wrappingLabelWithString: "")
    let chooseDirectoryButton = NSButton(title: "Choose…", target: nil, action: nil)
    let resetDirectoryButton = NSButton(title: "Default", target: nil, action: nil)
    let feedbackLabel = NSTextField(wrappingLabelWithString: "")
    let problemLabel = NSTextField(wrappingLabelWithString: "")

    private(set) var view: ScreenshotSettingsView
    var onSelectFormat: ((ScreenshotFormat) -> Void)?
    var onChooseDirectory: (() -> Void)?
    var onResetDirectory: (() -> Void)?

    init(view: ScreenshotSettingsView) {
        self.view = view
        super.init(frame: .zero)
        build()
        show(view, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(view:)") }

    func show(_ view: ScreenshotSettingsView, problem: String?) {
        self.view = view
        let options = view.availableFormats.isEmpty ? ScreenshotFormatOption.defaultOptions : view.availableFormats
        if formatControl.segmentCount != options.count {
            formatControl.segmentCount = options.count
        }
        for (index, option) in options.enumerated() {
            formatControl.setLabel(option.label, forSegment: index)
            formatControl.setWidth(64, forSegment: index)
        }
        if let selected = options.firstIndex(where: { $0.format == view.format }) {
            formatControl.selectedSegment = selected
        } else {
            formatControl.selectedSegment = 0
        }

        let displayFolder = view.effectiveDirectory.isEmpty ? view.defaultDirectory : view.effectiveDirectory
        directoryValueLabel.stringValue = displayFolder.isEmpty ? "Default Pictures folder" : displayFolder
        directoryValueLabel.toolTip = displayFolder
        resetDirectoryButton.isEnabled = view.canResetDirectory

        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
        if problem != nil {
            feedbackLabel.stringValue = ""
            feedbackLabel.isHidden = true
        }
    }

    func showFeedback(_ message: String?) {
        let trimmed = message?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        feedbackLabel.stringValue = trimmed
        feedbackLabel.isHidden = trimmed.isEmpty
    }

    @objc private func formatChanged() {
        let options = view.availableFormats.isEmpty ? ScreenshotFormatOption.defaultOptions : view.availableFormats
        let index = formatControl.selectedSegment
        guard index >= 0, index < options.count else { return }
        onSelectFormat?(options[index].format)
    }

    @objc private func chooseClicked() {
        onChooseDirectory?()
    }

    @objc private func resetClicked() {
        onResetDirectory?()
    }

    private func build() {
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        let title = makeLabel("Screenshots", size: 11, weight: .semibold, muted: true)

        formatControl.target = self
        formatControl.action = #selector(formatChanged)
        formatControl.setAccessibilityLabel("Screenshot format")
        for segment in 0..<3 { formatControl.setWidth(64, forSegment: segment) }

        directoryValueLabel.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        directoryValueLabel.textColor = PaletteRole.text.color
        directoryValueLabel.lineBreakMode = .byTruncatingMiddle
        directoryValueLabel.maximumNumberOfLines = 2
        directoryValueLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        directoryValueLabel.setAccessibilityLabel("Screenshot save folder path")

        chooseDirectoryButton.bezelStyle = .rounded
        chooseDirectoryButton.target = self
        chooseDirectoryButton.action = #selector(chooseClicked)
        chooseDirectoryButton.setAccessibilityLabel("Choose screenshot save folder")

        resetDirectoryButton.bezelStyle = .rounded
        resetDirectoryButton.target = self
        resetDirectoryButton.action = #selector(resetClicked)
        resetDirectoryButton.setAccessibilityLabel("Reset screenshot save folder to default")

        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = PaletteRole.textMuted.color
        feedbackLabel.isHidden = true

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let formatNotes = NSStackView(views: [
            makeLabel("Format", muted: false),
            makeLabel("Image format used when saving clean or subtitled screenshots. Copying a frame always writes PNG to the clipboard.", muted: true),
        ])
        formatNotes.orientation = .vertical
        formatNotes.alignment = .leading
        formatNotes.spacing = 2
        formatNotes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let formatRow = NSStackView(views: [formatNotes, NSView(), formatControl])
        formatRow.alignment = .centerY

        let folderTitle = makeLabel("Save folder", muted: false)
        let folderDetail = makeLabel("Saved screenshots are never overwritten; duplicate timestamps add a numeric suffix.", muted: true)
        let folderButtons = NSStackView(views: [chooseDirectoryButton, resetDirectoryButton])
        folderButtons.alignment = .centerY
        folderButtons.spacing = 8
        folderButtons.setContentHuggingPriority(.required, for: .horizontal)
        folderButtons.setContentCompressionResistancePriority(.required, for: .horizontal)

        let folderNotes = NSStackView(views: [folderTitle, folderDetail, directoryValueLabel])
        folderNotes.orientation = .vertical
        folderNotes.alignment = .leading
        folderNotes.spacing = 4
        folderNotes.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let folderRow = NSStackView(views: [folderNotes, NSView(), folderButtons])
        folderRow.alignment = .centerY

        let rows: [NSView] = [title, formatRow, folderRow, feedbackLabel, problemLabel]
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

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }
}
