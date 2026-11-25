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
        let panel = PalettePanel(radius: 8)
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        let title = makeLabel("System Integration", size: 11, weight: .semibold, muted: true)
        let intro = makeLabel(
            "Native macOS handoffs, media controls, browser extension, and companion-library status. Registration never claims default app ownership unless macOS reports it.",
            muted: true
        )

        uriSchemeSwitch.target = self
        uriSchemeSwitch.action = #selector(toggleUriScheme)
        uriSchemeSwitch.setAccessibilityLabel("Open ok-player:// links")

        let switchText = NSStackView(views: [
            makeLabel("Open ok-player:// links", muted: false),
            makeLabel("Accept validated ok-player://open, add, and next links from browsers and local pages.", muted: true),
        ])
        switchText.orientation = .vertical
        switchText.alignment = .leading
        switchText.spacing = 2
        switchText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let switchRow = NSStackView(views: [switchText, NSView(), uriSchemeSwitch])
        switchRow.alignment = .centerY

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
        feedbackLabel.textColor = PaletteRole.textMuted.color
        feedbackLabel.isHidden = true

        let actions = NSStackView(views: [refreshButton, copyDiagnosticsButton, feedbackLabel, NSView()])
        actions.alignment = .centerY
        actions.spacing = 10

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let sections: [NSView] = [title, intro, switchRow, rowsStack, actions, problemLabel]
        let stack = NSStackView(views: sections)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 16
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
        let textStack = NSStackView(views: [titleLabel, detailLabel])
        textStack.orientation = .vertical
        textStack.alignment = .leading
        textStack.spacing = 2
        textStack.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let badge = makeBadge(value: row.value, level: row.level)
        rowBadges[row.id] = badge.label

        let container = NSStackView(views: [textStack, NSView(), badge.view])
        container.alignment = .centerY
        container.spacing = 12
        return container
    }

    private func makeBadge(value: String, level: IntegrationStatusLevel) -> (view: NSView, label: NSTextField) {
        let fill: NSColor
        let border: NSColor
        let textColor: NSColor
        switch level {
        case .good:
            fill = PaletteRole.selected.color
            border = PaletteRole.accent.color.withAlphaComponent(0.35)
            textColor = PaletteRole.link.color
        case .warning:
            fill = PaletteRole.surfaceRaised.color
            border = PaletteRole.borderSubtle.color
            textColor = PaletteRole.text.color
        case .unavailable:
            fill = PaletteRole.surfaceRaised.color
            border = PaletteRole.danger.color.withAlphaComponent(0.45)
            textColor = PaletteRole.danger.color
        }
        let pill = PalettePanel(fill: fill, border: border, radius: 10)
        pill.translatesAutoresizingMaskIntoConstraints = false
        let field = NSTextField(labelWithString: value)
        field.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        field.textColor = textColor
        field.translatesAutoresizingMaskIntoConstraints = false
        pill.addSubview(field)
        NSLayoutConstraint.activate([
            field.leadingAnchor.constraint(equalTo: pill.leadingAnchor, constant: 9),
            field.trailingAnchor.constraint(equalTo: pill.trailingAnchor, constant: -9),
            field.topAnchor.constraint(equalTo: pill.topAnchor, constant: 3),
            field.bottomAnchor.constraint(equalTo: pill.bottomAnchor, constant: -3),
        ])
        pill.setContentHuggingPriority(.required, for: .horizontal)
        pill.setContentCompressionResistancePriority(.required, for: .horizontal)
        return (pill, field)
    }

    private func makeLabel(_ text: String, size: CGFloat = 12, weight: NSFont.Weight = .regular,
                           muted: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = (muted ? PaletteRole.textMuted : .text).color
        return label
    }
}
