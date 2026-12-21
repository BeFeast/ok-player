import AppKit

/// Native Settings → Integration status and controls card (placed above the
/// Privacy card in `SettingsWindow`). Renders portable capability rows evaluated
/// by `okp_core::integration::evaluate_integration_status`.
final class IntegrationSettingsPane: NSView {
    let uriSchemeSwitch = NSSwitch()
    let refreshButton = NSButton(title: "Refresh Status", target: nil, action: nil)
    let copyDiagnosticsButton = NSButton(title: "Copy Diagnostics", target: nil, action: nil)
    let feedbackLabel = NSTextField(wrappingLabelWithString: "")
    let problemLabel = NSTextField(wrappingLabelWithString: "")

    private let rowsStack = NSStackView()
    private(set) var shownStatus: IntegrationStatusView
    private(set) var rowBadges: [IntegrationCapabilityId: NSTextField] = [:]

    var onToggleUriScheme: ((Bool) -> Void)?
    var onRefresh: (() -> Void)?
    var onCopyDiagnostics: (() -> Void)?

    init(status: IntegrationStatusView) {
        shownStatus = status
        super.init(frame: .zero)
        build()
        show(status, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(status:)") }

    func show(_ status: IntegrationStatusView, problem: String?) {
        shownStatus = status
        uriSchemeSwitch.state = status.uriSchemeHandlingEnabled ? .on : .off
        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
        rebuildRows(status.rows)
    }

    func showFeedback(_ message: String?) {
        feedbackLabel.stringValue = message ?? ""
        feedbackLabel.isHidden = message == nil
    }

    @objc private func toggleUriScheme() {
        onToggleUriScheme?(uriSchemeSwitch.state == .on)
    }

    @objc private func refreshClicked() {
        onRefresh?()
    }

    @objc private func copyDiagnosticsClicked() {
        onCopyDiagnostics?()
    }

    private func build() {
        let title = SettingsStyle.heading("System Integration")
        let intro = makeLabel(
            "Registering OK Player leaves your default apps unchanged.",
            muted: true
        )

        uriSchemeSwitch.target = self
        uriSchemeSwitch.action = #selector(toggleUriScheme)
        uriSchemeSwitch.setAccessibilityLabel("Open ok-player:// links")

        let switchRow = SettingsStyle.row([
            makeLabel("Open ok-player:// links"),
            makeLabel("Allow links to open media, add to the queue or play next.", muted: true)
        ], control: uriSchemeSwitch)

        rowsStack.orientation = .vertical
        rowsStack.alignment = .leading
        rowsStack.spacing = 12

        refreshButton.bezelStyle = .rounded
        refreshButton.target = self
        refreshButton.action = #selector(refreshClicked)
        refreshButton.setAccessibilityLabel("Refresh integration status")

        copyDiagnosticsButton.bezelStyle = .rounded
        copyDiagnosticsButton.target = self
        copyDiagnosticsButton.action = #selector(copyDiagnosticsClicked)
        copyDiagnosticsButton.setAccessibilityLabel("Copy integration diagnostics")

        feedbackLabel.font = .systemFont(ofSize: 12)
        feedbackLabel.textColor = .secondaryLabelColor
        feedbackLabel.isHidden = true

        let actions = NSStackView(views: [refreshButton, copyDiagnosticsButton, feedbackLabel, NSView()])
        actions.alignment = .centerY
        actions.spacing = 10

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let sections: [NSView] = [title, intro, switchRow, rowsStack, actions, problemLabel]
        SettingsStyle.column([SettingsStyle.form(sections)], in: self)
    }

    private func rebuildRows(_ rows: [IntegrationStatusRow]) {
        for view in rowsStack.arrangedSubviews {
            rowsStack.removeArrangedSubview(view)
            view.removeFromSuperview()
        }
        rowBadges = [:]
        for row in rows {
            let rowView = makeStatusRow(row)
            rowsStack.addArrangedSubview(rowView)
            rowView.widthAnchor.constraint(equalTo: rowsStack.widthAnchor).isActive = true
        }
    }

    private func makeStatusRow(_ row: IntegrationStatusRow) -> NSView {
        let titleLabel = makeLabel(row.title, size: 12, weight: .medium, muted: false)
        let detailLabel = makeLabel(row.detail, size: 11.5, weight: .regular, muted: true)
        let field = NSTextField(labelWithString: row.value)
        field.font = .systemFont(ofSize: 12, weight: .medium)
        let icon = NSImageView()
        icon.setAccessibilityElement(false)
        let symbol: String
        switch row.level {
        case .good: symbol = "checkmark.circle.fill"; icon.contentTintColor = .systemGreen
        case .warning: symbol = "exclamationmark.triangle.fill"; icon.contentTintColor = .systemOrange
        case .unavailable: symbol = "minus.circle"; icon.contentTintColor = .secondaryLabelColor
        }
        icon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        let status = NSStackView(views: [icon, field])
        status.alignment = .centerY
        status.spacing = 5
        rowBadges[row.id] = field
        return SettingsStyle.row([titleLabel, detailLabel], control: status)
    }

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: muted ? size : max(13, size), weight: weight)
        label.textColor = muted ? .secondaryLabelColor : .labelColor
        return label
    }
}
