import AppKit

/// Native modal sheet for File > Open URL… (`⇧⌘O`) and Welcome > Open URL….
///
/// Validation, URL classification, and `yt-dlp` availability come from the shared
/// Rust session (`Query.openUrlState` and `Query.planOpenUrl`). Invalid input or
/// missing `yt-dlp` shows an inline error inside the sheet and leaves active
/// playback untouched.
@MainActor
final class OpenURLPanel: NSObject, NSWindowDelegate, NSTextFieldDelegate {
    let window = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 432, height: 196),
                         styleMask: [.titled], backing: .buffered, defer: false)
    let urlField = NSTextField()
    let hintIcon = NSImageView()
    let hintLabel = NSTextField(wrappingLabelWithString: "")
    let errorContainer = PalettePanel(
        fill: PaletteRole.danger.color.withAlphaComponent(0.10),
        border: NSColor.clear,
        radius: 6
    )
    let errorLabel = NSTextField(wrappingLabelWithString: "")
    let pasteButton = NSButton(title: "Paste", target: nil, action: nil)
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)
    let openButton: AccentButton

    /// Negative control hooks used only by hosted verification.
    var invalidReplacesPlaybackForVerification = false
    var ignoresToolingMissingForVerification = false

    private let state: OpenUrlStateView
    private let planURL: (String) -> OpenUrlPlan
    private let onCandidateChanged: (String?) -> Void
    private let onOpen: (String) -> Void
    private let onOpenLink: ((String) -> Void)?
    private let onCancel: () -> Void
    private weak var hostWindow: NSWindow?
    private let pasteboardText: () -> String?

    init(state: OpenUrlStateView,
         hostWindow: NSWindow? = nil,
         pasteboardText: @escaping () -> String? = { NSPasteboard.general.string(forType: .string) },
         planURL: @escaping (String) -> OpenUrlPlan,
         onCandidateChanged: @escaping (String?) -> Void = { _ in },
         onOpen: @escaping (String) -> Void,
         onOpenLink: ((String) -> Void)? = nil,
         onCancel: @escaping () -> Void = {}) {
        self.state = state
        self.hostWindow = hostWindow
        self.pasteboardText = pasteboardText
        self.planURL = planURL
        self.onCandidateChanged = onCandidateChanged
        self.onOpen = onOpen
        self.onOpenLink = onOpenLink
        self.onCancel = onCancel
        self.openButton = AccentButton(label: "Open", target: nil, action: nil)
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
        window.makeFirstResponder(urlField)
    }

    /// Submit the current URL field text. Returns true if the URL was accepted and
    /// the sheet dismissed; false when an inline validation/tooling error is shown.
    @discardableResult
    func submit() -> Bool {
        let raw = urlField.stringValue
        if let onOpenLink, HandoffRouter.isOkPlayerURI(raw) {
            onCandidateChanged(nil)
            hideError()
            dismiss()
            onOpenLink(raw.trimmingCharacters(in: .whitespacesAndNewlines))
            return true
        }
        switch planURL(raw) {
        case .playDirect(let url), .playResolved(let url):
            hideError()
            dismiss()
            onOpen(url)
            return true
        case .toolingMissing(let url, let message):
            if ignoresToolingMissingForVerification {
                hideError()
                dismiss()
                onOpen(url)
                return true
            }
            showError(message)
            window.makeFirstResponder(urlField)
            return false
        case .invalid(let message):
            if invalidReplacesPlaybackForVerification {
                hideError()
                dismiss()
                onOpen(raw.trimmingCharacters(in: .whitespacesAndNewlines))
                return true
            }
            showError(message)
            window.makeFirstResponder(urlField)
            return false
        }
    }

    func pasteFromClipboard() {
        guard let text = pasteboardText()?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else {
            return
        }
        urlField.stringValue = text
        onCandidateChanged(text)
        hideError()
        window.makeFirstResponder(urlField)
    }

    func cancel() {
        onCandidateChanged(nil)
        dismiss()
        onCancel()
    }

    private func dismiss() {
        if let hostWindow, hostWindow.attachedSheet === window {
            hostWindow.endSheet(window)
        } else {
            window.orderOut(nil)
        }
    }

    func controlTextDidChange(_ obj: Notification) {
        // Match Paste: let the session start (or cancel) candidate work
        // before AppKit synchronously measures a previously invalid sheet.
        onCandidateChanged(urlField.stringValue)
        hideError()
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            _ = submit()
            return true
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
            cancel()
            return true
        }
        return false
    }

    @objc private func submitClicked() { _ = submit() }
    @objc private func pasteClicked() { pasteFromClipboard() }
    @objc private func cancelClicked() { cancel() }

    private func showError(_ message: String) {
        errorLabel.stringValue = message
        errorContainer.isHidden = false
        relayoutSheetHeight()
    }

    private func hideError() {
        // A valid paste followed by Return needs no window fitting pass.
        guard !errorContainer.isHidden else { return }
        errorLabel.stringValue = ""
        errorContainer.isHidden = true
        relayoutSheetHeight()
    }

    private func relayoutSheetHeight() {
        guard let content = window.contentView else { return }
        content.layoutSubtreeIfNeeded()
        let fitting = content.fittingSize
        let targetHeight = window.frameRect(forContentRect: NSRect(origin: .zero, size: fitting)).height.rounded(.up)
        var frame = window.frame
        if abs(frame.height - targetHeight) > 1 {
            frame.size.height = targetHeight
            window.setFrame(frame, display: true)
        }
    }

    private func buildUI() {
        window.title = "Open URL"
        window.delegate = self
        if let hostWindow {
            window.appearance = hostWindow.effectiveAppearance
        }
        window.isReleasedWhenClosed = false

        let root = PlayerCanvas()
        window.contentView = root

        let titleLabel = NSTextField(labelWithString: "Open URL")
        let header = PlayerSheet.heading(titleLabel, symbol: "link", in: window)

        urlField.placeholderString = state.placeholder
        urlField.font = .systemFont(ofSize: 14)
        urlField.usesSingleLineMode = true
        urlField.controlSize = .large
        urlField.lineBreakMode = .byTruncatingHead
        urlField.bezelStyle = .roundedBezel
        urlField.delegate = self
        urlField.setContentHuggingPriority(.defaultLow, for: .horizontal)
        urlField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        urlField.setAccessibilityLabel("Stream URL")
        window.initialFirstResponder = urlField

        buildErrorBanner()

        let symbolName = state.ytDlpAvailable ? "checkmark.circle.fill" : "info.circle"
        hintIcon.image = NSImage(systemSymbolName: symbolName, accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .medium))
        hintIcon.contentTintColor = .secondaryLabelColor
        hintIcon.setContentHuggingPriority(.required, for: .horizontal)

        hintLabel.stringValue = state.ytDlpHint
        hintLabel.font = .systemFont(ofSize: 12)
        hintLabel.textColor = .secondaryLabelColor
        hintLabel.preferredMaxLayoutWidth = 366

        let hintRow = NSStackView(views: [hintIcon, hintLabel])
        hintRow.orientation = .horizontal
        hintRow.alignment = .firstBaseline
        hintRow.spacing = 6

        pasteButton.bezelStyle = .rounded
        pasteButton.controlSize = .large
        pasteButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        pasteButton.target = self
        pasteButton.action = #selector(pasteClicked)

        cancelButton.bezelStyle = .rounded
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.target = self
        cancelButton.action = #selector(cancelClicked)

        openButton.keyEquivalent = "\r"
        openButton.target = self
        openButton.action = #selector(submitClicked)

        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        pasteButton.image = NSImage(systemSymbolName: "doc.on.clipboard", accessibilityDescription: nil)
        pasteButton.imagePosition = .imageLeading
        let input = NSStackView(views: [urlField, pasteButton])
        input.orientation = .horizontal
        input.alignment = .centerY
        input.spacing = 8
        let actions = NSStackView(views: [spacer, cancelButton, openButton])
        actions.orientation = .horizontal
        actions.alignment = .centerY
        actions.spacing = 8

        let stack = NSStackView(views: [header, input, errorContainer, hintRow, actions])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.setCustomSpacing(16, after: header)
        stack.setCustomSpacing(8, after: input)
        stack.setCustomSpacing(14, after: hintRow)
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 18),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -18),
            input.widthAnchor.constraint(equalTo: stack.widthAnchor),
            input.heightAnchor.constraint(greaterThanOrEqualToConstant: 32),
            openButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 84),
            errorContainer.widthAnchor.constraint(equalTo: stack.widthAnchor),
            hintRow.widthAnchor.constraint(equalTo: stack.widthAnchor),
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
        errorLabel.maximumNumberOfLines = 3
        errorLabel.preferredMaxLayoutWidth = 350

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
