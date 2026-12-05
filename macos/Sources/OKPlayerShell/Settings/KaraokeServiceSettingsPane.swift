import AppKit

/// Native Settings → Integration card for the karaoke (stem separation) service.
/// Renders `KaraokeServiceView` projected by `okp-session` and forwards save, remove-token and
/// test intents. URL validation, persistence, the `/me` connection test and every status text
/// live in the shared core; the token is typed into a secure field and never read back.
final class KaraokeServiceSettingsPane: NSView {
    let urlField = NSTextField(string: "")
    let tokenField = NSSecureTextField(string: "")
    let saveButton = NSButton(title: "Save", target: nil, action: nil)
    let removeTokenButton = NSButton(title: "Remove Token", target: nil, action: nil)
    let testButton = NSButton(title: "Test Connection", target: nil, action: nil)
    let statusBadgeLabel = NSTextField(labelWithString: "")
    let detailLabel = NSTextField(wrappingLabelWithString: "")
    let tokenStatusLabel = NSTextField(wrappingLabelWithString: "")
    let problemLabel = NSTextField(wrappingLabelWithString: "")
    let progress = NSProgressIndicator()

    private let statusBadgePanel = PalettePanel(radius: 10)
    private(set) var shownView: KaraokeServiceSnapshot
    /// The URL last shown from the session; a diverging field text is the user's unsaved edit.
    private var shownURL = ""

    var onSave: ((String, KaraokeTokenEdit) -> Void)?
    var onTest: ((String, KaraokeTokenEdit) -> Void)?

    init(view: KaraokeServiceSnapshot) {
        shownView = view
        super.init(frame: .zero)
        build()
        show(view, problem: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(view:)") }

    func show(_ view: KaraokeServiceSnapshot, problem: String?) {
        shownView = view
        let url = view.serviceUrl ?? ""
        // Keep an unsaved (or refused) edit until the saved URL itself changes.
        if urlField.stringValue == shownURL || url != shownURL {
            urlField.stringValue = url
        }
        shownURL = url
        tokenField.placeholderString = view.hasToken
            ? "Saved token \(view.tokenHint ?? "••••") (type to replace)"
            : "Optional on a trusted network"
        tokenStatusLabel.stringValue = view.hasToken ? "Token saved: \(view.tokenHint ?? "••••")" : "No token saved"
        removeTokenButton.isEnabled = view.hasToken
        testButton.isEnabled = view.canTest
        saveButton.isEnabled = view.connection != .testing
        statusBadgeLabel.stringValue = view.message
        detailLabel.stringValue = view.detail ?? ""
        detailLabel.isHidden = view.detail == nil
        if view.connection == .testing {
            progress.isHidden = false
            progress.startAnimation(nil)
        } else {
            progress.stopAnimation(nil)
            progress.isHidden = true
        }
        applyStatusBadgeAppearance(view.connection)
        problemLabel.stringValue = problem ?? ""
        problemLabel.isHidden = problem == nil
    }

    /// The token edit for the secure field: a typed token replaces the saved one, empty keeps it.
    private var tokenEdit: KaraokeTokenEdit {
        let typed = tokenField.stringValue
        return typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? .keep : .set(token: typed)
    }

    /// The typed token has been handed to the session; drop it from the field.
    func clearTypedToken() {
        tokenField.stringValue = ""
    }

    @objc private func saveClicked() {
        onSave?(urlField.stringValue, tokenEdit)
    }

    @objc private func removeTokenClicked() {
        onSave?(urlField.stringValue, .clear)
    }

    @objc private func testClicked() {
        onTest?(urlField.stringValue, tokenEdit)
    }

    private func applyStatusBadgeAppearance(_ connection: KaraokeConnectionState) {
        switch connection {
        case .connected:
            statusBadgePanel.fill = PaletteRole.selected.color
            statusBadgePanel.border = PaletteRole.accent.color.withAlphaComponent(0.35)
            statusBadgeLabel.textColor = PaletteRole.link.color
        case .notSetUp, .untested, .testing:
            statusBadgePanel.fill = PaletteRole.surfaceRaised.color
            statusBadgePanel.border = PaletteRole.borderSubtle.color
            statusBadgeLabel.textColor = PaletteRole.text.color
        case .unreachable, .unauthorized, .unexpected:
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

        let title = makeLabel("Karaoke Service", size: 11, weight: .semibold, muted: true)
        let intro = makeLabel(
            "Karaoke sends an audio file to your own stem separation service and plays the instrumental back. Enter the service address; a token is needed outside a network the service trusts.",
            muted: true
        )

        urlField.placeholderString = "https://karaoke.example.com"
        urlField.setAccessibilityLabel("Karaoke service URL")
        urlField.target = self
        urlField.action = #selector(saveClicked)
        urlField.widthAnchor.constraint(greaterThanOrEqualToConstant: 260).isActive = true
        let urlRow = fieldRow("Service URL", detail: "Blank turns karaoke off.", field: urlField)

        tokenField.setAccessibilityLabel("Karaoke service token")
        tokenField.target = self
        tokenField.action = #selector(saveClicked)
        tokenField.widthAnchor.constraint(greaterThanOrEqualToConstant: 260).isActive = true
        tokenStatusLabel.font = .systemFont(ofSize: 11.5)
        tokenStatusLabel.textColor = PaletteRole.textMuted.color
        let tokenRow = fieldRow("Service token", detailLabel: tokenStatusLabel, field: tokenField)

        statusBadgePanel.translatesAutoresizingMaskIntoConstraints = false
        statusBadgeLabel.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        statusBadgeLabel.translatesAutoresizingMaskIntoConstraints = false
        statusBadgeLabel.setAccessibilityLabel("Karaoke service status")
        statusBadgePanel.addSubview(statusBadgeLabel)
        NSLayoutConstraint.activate([
            statusBadgeLabel.leadingAnchor.constraint(equalTo: statusBadgePanel.leadingAnchor, constant: 9),
            statusBadgeLabel.trailingAnchor.constraint(equalTo: statusBadgePanel.trailingAnchor, constant: -9),
            statusBadgeLabel.topAnchor.constraint(equalTo: statusBadgePanel.topAnchor, constant: 3),
            statusBadgeLabel.bottomAnchor.constraint(equalTo: statusBadgePanel.bottomAnchor, constant: -3),
        ])
        statusBadgePanel.setContentHuggingPriority(.required, for: .horizontal)
        statusBadgePanel.setContentCompressionResistancePriority(.required, for: .horizontal)

        progress.style = .spinning
        progress.controlSize = .small
        progress.isDisplayedWhenStopped = false
        progress.isHidden = true

        detailLabel.font = .systemFont(ofSize: 11.5)
        detailLabel.textColor = PaletteRole.textMuted.color
        let statusText = NSStackView(views: [
            makeLabel("Connection", size: 12, weight: .medium, muted: false),
            detailLabel,
        ])
        statusText.orientation = .vertical
        statusText.alignment = .leading
        statusText.spacing = 2
        statusText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let statusRow = NSStackView(views: [statusText, NSView(), progress, statusBadgePanel])
        statusRow.alignment = .centerY
        statusRow.spacing = 12

        for (button, action, label) in [
            (saveButton, #selector(saveClicked), "Save karaoke service"),
            (removeTokenButton, #selector(removeTokenClicked), "Remove karaoke service token"),
            (testButton, #selector(testClicked), "Test karaoke service connection"),
        ] {
            button.bezelStyle = .rounded
            button.target = self
            button.action = action
            button.setAccessibilityLabel(label)
        }
        let actions = NSStackView(views: [saveButton, testButton, removeTokenButton, NSView()])
        actions.alignment = .centerY
        actions.spacing = 10

        problemLabel.font = .systemFont(ofSize: 12)
        problemLabel.textColor = PaletteRole.danger.color
        problemLabel.isHidden = true

        let sections: [NSView] = [title, intro, urlRow, tokenRow, statusRow, actions, problemLabel]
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

    private func fieldRow(_ title: String, detail: String, field: NSTextField) -> NSStackView {
        fieldRow(title, detailLabel: makeLabel(detail, size: 11.5, muted: true), field: field)
    }

    private func fieldRow(_ title: String, detailLabel: NSTextField, field: NSTextField) -> NSStackView {
        let text = NSStackView(views: [makeLabel(title, muted: false), detailLabel])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 2
        text.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let row = NSStackView(views: [text, NSView(), field])
        row.alignment = .centerY
        row.spacing = 12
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
