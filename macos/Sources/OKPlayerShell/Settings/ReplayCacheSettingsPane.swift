import AppKit

/// Native Settings → Integration card for the shared Replay Cache.
/// Renders the portable `ReplayCacheView` projected by `okp-session` and forwards
/// toggle, limit, cancel, and clear intents without owning cache policy.
final class ReplayCacheSettingsPane: NSView {
    let enabledSwitch = NSSwitch()
    let limitPopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    let cancelButton = NSButton(title: "Cancel Download", target: nil, action: nil)
    let clearButton = NSButton(title: "Clear Cache", target: nil, action: nil)
    let statusBadgeLabel = NSTextField(labelWithString: "")
    let coverageLabel = NSTextField(wrappingLabelWithString: "")
    let usageLabel = NSTextField(wrappingLabelWithString: "")
    let feedbackLabel = NSTextField(wrappingLabelWithString: "")
    let problemLabel = NSTextField(wrappingLabelWithString: "")

    private let statusBadgePanel = PalettePanel(radius: 10)
    private(set) var shownView: ReplayCacheView

    var onToggleEnabled: ((Bool) -> Void)?
    var onSelectLimit: ((UInt64) -> Void)?
    var onCancelDownload: (() -> Void)?
    var onClearCache: (() -> Void)?

    init(view: ReplayCacheView) {
        shownView = view
        super.init(frame: .zero)
        build()
        show(view, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(view:)") }

    func show(_ view: ReplayCacheView, problem: String?) {
        shownView = view
        enabledSwitch.state = view.enabled ? .on : .off
        rebuildLimitPopUp(view)
        statusBadgeLabel.stringValue = view.statusLabel
        applyStatusBadgeAppearance(view.status)
        coverageLabel.stringValue = view.activeSourceLabel
        usageLabel.stringValue = view.usageLabel
        cancelButton.isEnabled = view.canCancel
        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
    }

    func showFeedback(_ message: String?) {
        feedbackLabel.stringValue = message ?? ""
        feedbackLabel.isHidden = message == nil
    }

    @objc private func toggleEnabled() {
        onToggleEnabled?(enabledSwitch.state == .on)
    }

    @objc private func selectLimit() {
        guard let bytes = limitPopUp.selectedItem?.representedObject as? NSNumber else { return }
        onSelectLimit?(bytes.uint64Value)
    }

    @objc private func cancelClicked() {
        onCancelDownload?()
    }

    @objc private func clearClicked() {
        onClearCache?()
    }

    private func rebuildLimitPopUp(_ view: ReplayCacheView) {
        let options = view.limitOptions.isEmpty ? ReplayCacheLimitOption.defaultOptions : view.limitOptions
        limitPopUp.removeAllItems()
        var matchedIndex: Int?
        for (idx, option) in options.enumerated() {
            limitPopUp.addItem(withTitle: option.label)
            limitPopUp.lastItem?.representedObject = NSNumber(value: option.bytes)
            if option.bytes == view.capacityBytes {
                matchedIndex = idx
            }
        }
        if let matchedIndex {
            limitPopUp.selectItem(at: matchedIndex)
        } else {
            let customTitle = Self.formatCustomBytes(view.capacityBytes)
            limitPopUp.addItem(withTitle: customTitle)
            limitPopUp.lastItem?.representedObject = NSNumber(value: view.capacityBytes)
            limitPopUp.selectItem(at: limitPopUp.numberOfItems - 1)
        }
    }

    private static func formatCustomBytes(_ bytes: UInt64) -> String {
        let mib: UInt64 = 1024 * 1024
        let kib: UInt64 = 1024
        if bytes >= mib {
            return String(format: "%.1f MiB", Double(bytes) / Double(mib))
        }
        if bytes >= kib {
            return "\(bytes / kib) KiB"
        }
        return "\(bytes) B"
    }

    private func applyStatusBadgeAppearance(_ status: ReplayCacheStatusKind) {
        switch status {
        case .ready, .playingCached, .idle:
            statusBadgePanel.fill = PaletteRole.selected.color
            statusBadgePanel.border = PaletteRole.accent.color.withAlphaComponent(0.35)
            statusBadgeLabel.textColor = PaletteRole.link.color
        case .downloading, .disabled, .private:
            statusBadgePanel.fill = PaletteRole.surfaceRaised.color
            statusBadgePanel.border = PaletteRole.borderSubtle.color
            statusBadgeLabel.textColor = PaletteRole.text.color
        case .toolUnavailable, .error:
            statusBadgePanel.fill = PaletteRole.surfaceRaised.color
            statusBadgePanel.border = PaletteRole.danger.color.withAlphaComponent(0.45)
            statusBadgeLabel.textColor = PaletteRole.danger.color
        }
        statusBadgePanel.needsDisplay = true
    }

    private func build() {
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        let title = makeLabel("Replay Cache", size: 11, weight: .semibold, muted: true)
        let intro = makeLabel(
            "First playback starts streaming immediately. When Replay cache is on, a complete local copy makes later History playback instant. Private sessions, live streams, and playlists are excluded.",
            muted: true
        )

        enabledSwitch.target = self
        enabledSwitch.action = #selector(toggleEnabled)
        enabledSwitch.setAccessibilityLabel("Replay cache")
        let toggleText = NSStackView(views: [
            makeLabel("Replay cache", muted: false),
            makeLabel("Store completed eligible online videos locally within the configured size budget.", muted: true),
        ])
        toggleText.orientation = .vertical
        toggleText.alignment = .leading
        toggleText.spacing = 2
        toggleText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let toggleRow = NSStackView(views: [toggleText, NSView(), enabledSwitch])
        toggleRow.alignment = .centerY

        limitPopUp.target = self
        limitPopUp.action = #selector(selectLimit)
        limitPopUp.setAccessibilityLabel("Replay cache limit")
        limitPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 124).isActive = true
        let limitText = NSStackView(views: [
            makeLabel("Cache limit", muted: false),
            makeLabel("Oldest inactive replays are evicted automatically when space is needed.", muted: true),
        ])
        limitText.orientation = .vertical
        limitText.alignment = .leading
        limitText.spacing = 2
        limitText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let limitRow = NSStackView(views: [limitText, NSView(), limitPopUp])
        limitRow.alignment = .centerY

        statusBadgePanel.translatesAutoresizingMaskIntoConstraints = false
        statusBadgeLabel.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        statusBadgeLabel.translatesAutoresizingMaskIntoConstraints = false
        statusBadgePanel.addSubview(statusBadgeLabel)
        NSLayoutConstraint.activate([
            statusBadgeLabel.leadingAnchor.constraint(equalTo: statusBadgePanel.leadingAnchor, constant: 9),
            statusBadgeLabel.trailingAnchor.constraint(equalTo: statusBadgePanel.trailingAnchor, constant: -9),
            statusBadgeLabel.topAnchor.constraint(equalTo: statusBadgePanel.topAnchor, constant: 3),
            statusBadgeLabel.bottomAnchor.constraint(equalTo: statusBadgePanel.bottomAnchor, constant: -3),
        ])
        statusBadgePanel.setContentHuggingPriority(.required, for: .horizontal)
        statusBadgePanel.setContentCompressionResistancePriority(.required, for: .horizontal)

        coverageLabel.font = .systemFont(ofSize: 11.5)
        coverageLabel.textColor = PaletteRole.textMuted.color
        let statusText = NSStackView(views: [
            makeLabel("Status & coverage", size: 12, weight: .medium, muted: false),
            coverageLabel,
        ])
        statusText.orientation = .vertical
        statusText.alignment = .leading
        statusText.spacing = 2
        statusText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let statusRow = NSStackView(views: [statusText, NSView(), statusBadgePanel])
        statusRow.alignment = .centerY
        statusRow.spacing = 12

        usageLabel.font = .monospacedSystemFont(ofSize: 11.5, weight: .regular)
        usageLabel.textColor = PaletteRole.textMuted.color
        let storageText = NSStackView(views: [
            makeLabel("Storage", size: 12, weight: .medium, muted: false),
            usageLabel,
        ])
        storageText.orientation = .vertical
        storageText.alignment = .leading
        storageText.spacing = 2
        storageText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let storageRow = NSStackView(views: [storageText, NSView()])
        storageRow.alignment = .centerY

        cancelButton.bezelStyle = .rounded
        cancelButton.target = self
        cancelButton.action = #selector(cancelClicked)
        cancelButton.setAccessibilityLabel("Cancel replay download")

        clearButton.bezelStyle = .rounded
        clearButton.target = self
        clearButton.action = #selector(clearClicked)
        clearButton.setAccessibilityLabel("Clear replay cache")

        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = PaletteRole.textMuted.color
        feedbackLabel.isHidden = true

        let actions = NSStackView(views: [cancelButton, clearButton, feedbackLabel, NSView()])
        actions.alignment = .centerY
        actions.spacing = 10

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let sections: [NSView] = [title, intro, toggleRow, limitRow, statusRow, storageRow, actions, problemLabel]
        let stack = NSStackView(views: sections)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 14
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
        for section in sections {
            section.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -34).isActive = true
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
