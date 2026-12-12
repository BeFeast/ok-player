import AppKit

/// Native modal sheet for Playback > Go to Time (`J`).
///
/// Timecode parsing, clamping, exact seeking, and FPS frame readouts all run in
/// the shared Rust session (`SeekDetailsAction.goToTime`). Invalid input shows an
/// inline error banner and leaves active playback untouched.
@MainActor
final class GoToTimePanel: NSObject, NSWindowDelegate, NSTextFieldDelegate {
    let window = NSPanel(
        contentRect: NSRect(x: 0, y: 0, width: 340, height: 176),
        styleMask: [.titled],
        backing: .buffered,
        defer: false
    )
    let timeField = NSTextField()
    let hintLabel = NSTextField(labelWithString: "")
    let errorContainer = PalettePanel(
        fill: PaletteRole.danger.color.withAlphaComponent(0.10),
        border: NSColor.clear,
        radius: 6
    )
    let errorLabel = NSTextField(wrappingLabelWithString: "")
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)
    let goButton: AccentButton

    private let initialText: String
    private let hintText: String
    private let onSubmit: (String) -> SeekDetailsActionResult
    private let onCancel: () -> Void
    private weak var hostWindow: NSWindow?

    init(
        initialText: String,
        hintText: String,
        hostWindow: NSWindow? = nil,
        onSubmit: @escaping (String) -> SeekDetailsActionResult,
        onCancel: @escaping () -> Void = {}
    ) {
        self.initialText = initialText
        self.hintText = hintText
        self.hostWindow = hostWindow
        self.onSubmit = onSubmit
        self.onCancel = onCancel
        self.goButton = AccentButton(label: "Go", target: nil, action: nil)
        super.init()
        buildUI()
    }

    var inlineErrorText: String? {
        errorContainer.isHidden ? nil : errorLabel.stringValue
    }

    func present(on parent: NSWindow, completion: @escaping () -> Void = {}) {
        hostWindow = parent
        window.appearance = parent.effectiveAppearance
        parent.beginSheet(window) { _ in completion() }
        window.makeFirstResponder(timeField)
        timeField.selectText(nil)
    }

    @discardableResult
    func submit() -> Bool {
        switch onSubmit(timeField.stringValue) {
        case .jumped:
            hideError()
            dismiss()
            return true
        case .invalidTimecode(let message), .unavailable(let message):
            showError(message)
            window.makeFirstResponder(timeField)
            return false
        case .stepped, .copiedTime, .abLoopUpdated, .cleared:
            hideError()
            dismiss()
            return true
        }
    }

    func cancel() {
        dismiss()
        onCancel()
    }

    private func dismiss() {
        if let parent = hostWindow, parent.attachedSheet === window {
            parent.endSheet(window)
        } else {
            window.orderOut(nil)
        }
    }

    private func showError(_ message: String) {
        errorLabel.stringValue = message
        errorContainer.isHidden = false
        relayoutSheetHeight()
    }

    private func hideError() {
        errorContainer.isHidden = true
        errorLabel.stringValue = ""
        relayoutSheetHeight()
    }

    private func relayoutSheetHeight() {
        guard let content = window.contentView else { return }
        content.layoutSubtreeIfNeeded()
        let fitting = content.fittingSize
        let size = NSSize(width: 340, height: max(164, fitting.height))
        var frame = window.frame
        let delta = size.height - window.contentLayoutRect.height
        frame.origin.y -= delta
        frame.size.height += delta
        frame.size.width = size.width
        window.setFrame(frame, display: true)
    }

    func controlTextDidChange(_ notification: Notification) {
        if !errorContainer.isHidden { hideError() }
    }

    @objc private func submitClicked() {
        _ = submit()
    }

    @objc private func cancelClicked() {
        cancel()
    }

    private func buildUI() {
        window.title = "Go to Time"
        window.isReleasedWhenClosed = false
        window.delegate = self

        let root = PlayerCanvas()
        root.translatesAutoresizingMaskIntoConstraints = false
        window.contentView = root

        let titleLabel = NSTextField(labelWithString: "Go to Time")
        let header = PlayerSheet.heading(titleLabel, symbol: "clock", in: window)

        timeField.stringValue = initialText
        timeField.placeholderString = "1:23 or 90"
        timeField.alignment = .center
        timeField.font = NSFont.monospacedDigitSystemFont(ofSize: 24, weight: .semibold)
        timeField.toolTip = "Enter a timecode or a number of seconds."
        timeField.usesSingleLineMode = true
        timeField.controlSize = .large
        timeField.bezelStyle = .roundedBezel
        timeField.delegate = self
        timeField.setAccessibilityLabel("Timecode")
        window.initialFirstResponder = timeField

        hintLabel.stringValue = hintText
        hintLabel.alignment = .center
        hintLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        hintLabel.textColor = .secondaryLabelColor

        buildErrorBanner()

        cancelButton.bezelStyle = .rounded
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.target = self
        cancelButton.action = #selector(cancelClicked)

        goButton.keyEquivalent = "\r"
        goButton.target = self
        goButton.action = #selector(submitClicked)

        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let actions = NSStackView(views: [spacer, cancelButton, goButton])
        actions.orientation = .horizontal
        actions.alignment = .centerY
        actions.spacing = 8

        let stack = NSStackView(views: [header, timeField, errorContainer, hintLabel, actions])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.setCustomSpacing(16, after: header)
        stack.setCustomSpacing(6, after: timeField)
        stack.setCustomSpacing(14, after: hintLabel)
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 18),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -18),
            timeField.widthAnchor.constraint(equalTo: stack.widthAnchor),
            timeField.heightAnchor.constraint(greaterThanOrEqualToConstant: 42),
            hintLabel.widthAnchor.constraint(equalTo: stack.widthAnchor),
            goButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 78),
            errorContainer.widthAnchor.constraint(equalTo: stack.widthAnchor),
            actions.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
        relayoutSheetHeight()
    }

    private func buildErrorBanner() {
        errorContainer.isHidden = true
        let icon = NSImageView()
        icon.image = NSImage(systemSymbolName: "exclamationmark.circle.fill", accessibilityDescription: "Error")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .semibold))
        icon.contentTintColor = PaletteRole.danger.color
        icon.setContentHuggingPriority(.required, for: .horizontal)

        errorLabel.font = .systemFont(ofSize: 12, weight: .medium)
        errorLabel.textColor = PaletteRole.danger.color
        errorLabel.maximumNumberOfLines = 2
        errorLabel.preferredMaxLayoutWidth = 264

        let row = NSStackView(views: [icon, errorLabel])
        row.orientation = .horizontal
        row.alignment = .firstBaseline
        row.spacing = 6
        row.translatesAutoresizingMaskIntoConstraints = false
        errorContainer.addSubview(row)

        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: errorContainer.topAnchor, constant: 8),
            row.bottomAnchor.constraint(equalTo: errorContainer.bottomAnchor, constant: -8),
            row.leadingAnchor.constraint(equalTo: errorContainer.leadingAnchor, constant: 10),
            row.trailingAnchor.constraint(equalTo: errorContainer.trailingAnchor, constant: -10),
        ])
    }
}
