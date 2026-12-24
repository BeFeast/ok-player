import AppKit

struct AdvancedSettingsView: Codable, Equatable {
    let text: String
    let editable: Bool
    let restartRequired: Bool
    let activeDeband: String?
    let startupProblem: String?
    let supportedOptions: [String]
    let log: [String]
}

final class AdvancedSettingsPane: NSView {
    let editor = NSTextView()
    let applyButton = NSButton(title: "Apply", target: nil, action: nil)
    let resetButton = NSButton(title: "Reset…", target: nil, action: nil)
    let logToggle = NSButton(checkboxWithTitle: "Show configuration log and supported options", target: nil, action: nil)
    let lifecycle = NSTextField(wrappingLabelWithString: "")
    let inlineProblem = NSTextField(wrappingLabelWithString: "")
    let logLabel = NSTextField(wrappingLabelWithString: "")
    private let supportedLabel = NSTextField(wrappingLabelWithString: "")
    private let useLegacyPresentationForVerification: Bool
    private(set) var resetAlert: NSAlert?
    private(set) var settings: AdvancedSettingsView?
    var onApply: ((String) -> Void)?
    /// The editor holds text that is not in the saved configuration.
    var hasUnsavedEdit: Bool { settings?.editable == true && editor.string != settings?.text }

    init(settings: AdvancedSettingsView?, problem: String?, useLegacyPresentationForVerification: Bool = false) {
        self.useLegacyPresentationForVerification = useLegacyPresentationForVerification
        super.init(frame: .zero)
        let panel = SettingsStyle.group()
        panel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(panel)

        editor.font = .monospacedSystemFont(ofSize: 13, weight: .regular)
        editor.textContainerInset = NSSize(width: 9, height: 8)
        editor.isRichText = false
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.allowsUndo = true
        editor.isVerticallyResizable = true
        editor.autoresizingMask = [.width]
        editor.setAccessibilityLabel("Custom mpv.conf")
        let scroll = NSScrollView()
        scroll.borderType = .bezelBorder
        scroll.wantsLayer = true
        scroll.layer?.cornerRadius = 11
        scroll.layer?.cornerCurve = .continuous
        scroll.layer?.masksToBounds = true
        scroll.hasVerticalScroller = true
        scroll.documentView = editor
        if !useLegacyPresentationForVerification {
            editor.backgroundColor = PaletteRole.surface.color
            scroll.backgroundColor = PaletteRole.surface.color
        }
        scroll.heightAnchor.constraint(equalToConstant: 200).isActive = true

        applyButton.target = self
        applyButton.action = #selector(applyClicked)
        resetButton.target = self
        resetButton.action = #selector(confirmReset)
        logToggle.target = self
        logToggle.action = #selector(updateLogVisibility)
        inlineProblem.textColor = PaletteRole.danger.color

        let controls = NSStackView(views: [NSView(), resetButton, applyButton])
        controls.spacing = 8
        let title = NSTextField(labelWithString: "mpv.conf")
        title.font = .monospacedSystemFont(ofSize: 14, weight: .semibold)
        applyButton.bezelColor = .controlAccentColor
        let help = NSTextField(wrappingLabelWithString:
            "Enter one key=value option per line. Debanding updates immediately. Other options take effect when you quit and reopen OK Player.")
        for label in [help, supportedLabel, lifecycle] {
            label.font = .systemFont(ofSize: 12)
            label.textColor = .secondaryLabelColor
        }
        logLabel.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        let rows = NSStackView(views: [
            title, help, scroll, inlineProblem, lifecycle, controls, logToggle, supportedLabel, logLabel,
        ])
        rows.orientation = .vertical
        rows.alignment = .leading
        rows.spacing = 10
        rows.translatesAutoresizingMaskIntoConstraints = false
        panel.addSubview(rows)
        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: leadingAnchor),
            panel.trailingAnchor.constraint(equalTo: trailingAnchor),
            panel.topAnchor.constraint(equalTo: topAnchor),
            panel.bottomAnchor.constraint(equalTo: bottomAnchor),
            rows.leadingAnchor.constraint(equalTo: panel.leadingAnchor, constant: 16),
            rows.trailingAnchor.constraint(equalTo: panel.trailingAnchor, constant: -16),
            rows.topAnchor.constraint(equalTo: panel.topAnchor, constant: 16),
            rows.bottomAnchor.constraint(equalTo: panel.bottomAnchor, constant: -16),
            scroll.widthAnchor.constraint(equalTo: rows.widthAnchor),
            help.widthAnchor.constraint(equalTo: rows.widthAnchor),
            inlineProblem.widthAnchor.constraint(equalTo: rows.widthAnchor),
            lifecycle.widthAnchor.constraint(equalTo: rows.widthAnchor),
            controls.widthAnchor.constraint(equalTo: rows.widthAnchor),
            supportedLabel.widthAnchor.constraint(equalTo: rows.widthAnchor),
            logLabel.widthAnchor.constraint(equalTo: rows.widthAnchor),
        ])
        show(settings, problem: problem)
        updateLogVisibility()
    }

    required init?(coder: NSCoder) { fatalError("Use init(settings:problem:)") }

    func show(_ settings: AdvancedSettingsView?, problem: String?) {
        self.settings = settings
        let editable = settings?.editable == true
        editor.isEditable = editable
        applyButton.isEnabled = editable
        resetButton.isEnabled = editable
        if problem == nil, editor.string != (settings?.text ?? "") {
            editor.string = settings?.text ?? ""
        }
        let displayedProblem = problem ?? settings?.startupProblem
        let rejectedEdit = problem != nil && !useLegacyPresentationForVerification
        inlineProblem.stringValue = rejectedEdit
            ? "\(displayedProblem ?? "")\nKept the previous configuration."
            : displayedProblem ?? ""
        inlineProblem.isHidden = displayedProblem == nil
        lifecycle.isHidden = rejectedEdit
        if rejectedEdit {
            lifecycle.stringValue = ""
        } else if !editable {
            lifecycle.stringValue = "The settings profile is unavailable."
        } else if settings?.startupProblem != nil {
            lifecycle.stringValue = "Correct the saved configuration and apply it again."
        } else if settings?.restartRequired == true {
            lifecycle.stringValue = "Saved. Quit and reopen OK Player to apply the startup options."
        } else if settings?.text.isEmpty == true {
            lifecycle.stringValue = "Using default mpv options."
        } else {
            lifecycle.stringValue = "Saved configuration is active."
        }
        supportedLabel.stringValue = settings?.supportedOptions.joined(separator: ", ") ?? ""
        let log = settings?.log ?? []
        logLabel.stringValue = log.isEmpty ? "No configuration events in this session." : log.joined(separator: "\n")
    }

    @objc private func updateLogVisibility() {
        let visible = logToggle.state == .on
        supportedLabel.isHidden = !visible
        logLabel.isHidden = !visible
    }

    @objc private func applyClicked() {
        onApply?(editor.string)
    }

    /// Apply the edit. False when the configuration was refused; the editor then keeps it.
    func save() -> Bool {
        applyClicked()
        return !hasUnsavedEdit
    }

    /// Back to the saved configuration.
    func discardEdit() { show(settings, problem: nil) }

    @objc private func confirmReset() {
        guard let window, resetAlert == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Reset custom mpv.conf?"
        alert.informativeText = "This clears only the custom mpv.conf snippet. If startup options are active, quit and reopen OK Player to clear them."
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        let reset = alert.addButton(withTitle: "Reset")
        reset.hasDestructiveAction = true
        reset.keyEquivalent = ""
        resetAlert = alert
        alert.beginSheetModal(for: window) { [weak self] response in
            self?.resetAlert = nil
            if response == .alertSecondButtonReturn { self?.onApply?("") }
        }
    }
}
