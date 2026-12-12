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

    private let storage = NSProgressIndicator()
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
        storage.maxValue = max(1, Double(view.capacityBytes))
        storage.doubleValue = min(storage.maxValue, Double(view.usedBytes))
        storage.isHidden = view.capacityBytes == 0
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
        case .ready, .playingCached: statusBadgeLabel.textColor = .systemGreen
        case .toolUnavailable, .error: statusBadgeLabel.textColor = PaletteRole.danger.color
        case .downloading, .idle, .disabled, .private: statusBadgeLabel.textColor = .labelColor
        }
    }

    private func build() {
        enabledSwitch.target = self
        enabledSwitch.action = #selector(toggleEnabled)
        enabledSwitch.setAccessibilityLabel("Replay cache")
        let toggleRow = SettingsStyle.row([
            SettingsStyle.heading("Replay Cache"),
            makeLabel("Keep a local copy for replay from History. Private sessions, live streams and playlists are excluded.",
                      muted: true),
        ], control: enabledSwitch)

        limitPopUp.target = self
        limitPopUp.action = #selector(selectLimit)
        limitPopUp.setAccessibilityLabel("Replay cache limit")
        limitPopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 124).isActive = true
        let limitRow = SettingsStyle.row([
            makeLabel("Storage limit"),
            makeLabel("Remove the oldest inactive copies when space runs out.", muted: true),
        ], control: limitPopUp)
        storage.style = .bar
        storage.isIndeterminate = false
        storage.controlSize = .small
        storage.setAccessibilityLabel("Replay cache storage used")
        usageLabel.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        usageLabel.textColor = .secondaryLabelColor
        statusBadgeLabel.font = .systemFont(ofSize: 13, weight: .medium)
        coverageLabel.font = .systemFont(ofSize: 12)
        coverageLabel.textColor = .secondaryLabelColor
        let statusRow = SettingsStyle.row([statusBadgeLabel, coverageLabel], control: cancelButton)
        let storageRow = SettingsStyle.row([storage, usageLabel], control: clearButton)

        cancelButton.bezelStyle = .rounded
        cancelButton.target = self
        cancelButton.action = #selector(cancelClicked)
        cancelButton.setAccessibilityLabel("Cancel replay download")

        clearButton.bezelStyle = .rounded
        clearButton.target = self
        clearButton.action = #selector(clearClicked)
        clearButton.setAccessibilityLabel("Clear replay cache")

        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = .secondaryLabelColor
        feedbackLabel.isHidden = true

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let pane = SettingsStyle.form([toggleRow, limitRow, storageRow, SettingsStyle.divider(),
                                       statusRow, feedbackLabel, problemLabel])
        SettingsStyle.column([pane], in: self)
    }

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? size : max(13, size), weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }
}
