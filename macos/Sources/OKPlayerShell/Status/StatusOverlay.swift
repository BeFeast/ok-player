import AppKit

/// The loading, buffering and failure states over the video (`StatusDisplay`): a
/// spinner with a line beside it, or a card with the failure's title, message and
/// buttons. Card and Cancel buttons take clicks. Keyboard focus returns to the video
/// when its focused button disappears.
final class StatusOverlay: NSView {
    /// A card button was pressed, with the card it belongs to.
    var onAction: ((FailureAction, FailureCard) -> Void)?
    var onCancelUrlOpen: ((UInt64) -> Void)?
    /// Takes keyboard focus back from the card: the video view.
    weak var focusReturn: NSView?

    let progressPanel = PalettePanel(fill: NSColor.panelTint(opacity: 0.76),
                                     border: .separatorColor, radius: 18)
    let spinner = NSProgressIndicator()
    let progressLabel = NSTextField(labelWithString: "")
    let elapsedLabel = NSTextField(labelWithString: "")
    let progressTitle = NSTextField(labelWithString: "")
    let progressThumbnail = NSImageView()
    let cancelButton = NSButton()
    private var thumbnailURL: URL?
    private var thumbnailTask: Task<Void, Never>?
    private let thumbnailSession = URLSession(configuration: .ephemeral)
    let cardPanel = PalettePanel(fill: NSColor.panelTint(opacity: 0.82),
                                 border: .separatorColor, radius: 18)
    let iconView = NSImageView()
    let titleLabel = NSTextField(labelWithString: "")
    let sourceLabel = NSTextField(labelWithString: "")
    let messageLabel = NSTextField(wrappingLabelWithString: "")
    let buttonRow = NSStackView()
    private(set) var display = StatusDisplay.clear
    /// The card's buttons, in the order the session gave them.
    private(set) var buttons: [(action: FailureAction, button: NSButton)] = []

    override init(frame: NSRect) {
        super.init(frame: frame)
        progressPanel.installBackdrop()
        cardPanel.installBackdrop()
        buildProgress()
        buildCard()
        progressPanel.isHidden = true
        cardPanel.isHidden = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(frame:)") }

    func button(for action: FailureAction) -> NSButton? {
        buttons.first { $0.action == action }?.button
    }

    func show(_ display: StatusDisplay) {
        guard display != self.display else { return }
        // With the card up, any change hides it or replaces its buttons. AppKit would
        // hand a focused button's focus to the next key view or the window, not the
        // video.
        if case .urlOpening = display {
            returnFocus(leavingUrlOpen: false)
        } else {
            returnFocus(leavingUrlOpen: true)
            showUrlDetails(nil)
        }
        let wasProgressHidden = progressPanel.isHidden
        self.display = display
        switch display {
        case .clear:
            progressPanel.isHidden = true
            cardPanel.isHidden = true
        case .progress(let line):
            progressLabel.stringValue = line
            progressPanel.isHidden = false
            cardPanel.isHidden = true
        case .urlOpening(let view):
            progressLabel.stringValue = view.label
            showUrlDetails(view)
            progressPanel.isHidden = false
            cardPanel.isHidden = true
        case .failure(let card):
            showCard(title: card.title, message: card.message, detail: card.detail, actions: card.actions)
        case .shellFailure(let message):
            showCard(title: StatusRules.shellFailureTitle, message: message, detail: nil, actions: [])
        }
        if wasProgressHidden != progressPanel.isHidden {
            if progressPanel.isHidden { spinner.stopAnimation(nil) } else { spinner.startAnimation(nil) }
        }
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        if cardPanel.isHidden { return hit === cancelButton && !cancelButton.isHidden ? hit : nil }
        return hit === self ? nil : hit
    }

    private func showUrlDetails(_ view: UrlOpenView?) {
        elapsedLabel.stringValue = view.map { "\($0.elapsedSeconds) s" } ?? ""
        elapsedLabel.isHidden = view == nil
        cancelButton.title = view?.cancelLabel ?? ""
        cancelButton.isHidden = view == nil
        progressTitle.stringValue = view?.title ?? ""
        progressTitle.isHidden = view?.title == nil
        progressLabel.textColor = view?.highlight == true ? PaletteRole.warning.color : PaletteRole.text.color
        showThumbnail(view?.thumbnailUrl.flatMap { URL(string: $0) })
    }

    private func showThumbnail(_ url: URL?) {
        guard url != thumbnailURL else { return }
        thumbnailTask?.cancel()
        thumbnailTask = nil
        thumbnailURL = url
        progressThumbnail.image = nil
        progressThumbnail.isHidden = true
        guard let url else { return }
        let request = URLRequest(url: url, timeoutInterval: 4)
        let session = thumbnailSession
        thumbnailTask = Task { @MainActor [weak self] in
            guard let (data, response) = try? await session.data(for: request),
                  (response as? HTTPURLResponse)?.statusCode == 200,
                  !Task.isCancelled, let self, self.thumbnailURL == url,
                  let image = NSImage(data: data) else { return }
            self.progressThumbnail.image = image
            self.progressThumbnail.isHidden = false
        }
    }

    private func showCard(title: String, message: String, detail: String?, actions: [FailureActionView]) {
        titleLabel.stringValue = title
        messageLabel.stringValue = message
        sourceLabel.stringValue = detail?.components(separatedBy: .newlines).dropFirst().first ?? ""
        sourceLabel.toolTip = detail
        sourceLabel.isHidden = detail == nil
        for (_, button) in buttons { button.removeFromSuperview() }
        buttons = actions.enumerated().map { index, view -> (action: FailureAction, button: NSButton) in
            // The first action is the card's primary one (Retry).
            let button: NSButton = index == 0
                ? AccentButton(label: view.label, target: self, action: #selector(pressed(_:)))
                : NSButton(title: view.label, target: self, action: #selector(pressed(_:)))
            button.tag = index
            buttonRow.addArrangedSubview(button)
            return (action: view.action, button: button)
        }
        buttonRow.isHidden = buttons.isEmpty
        progressPanel.isHidden = true
        cardPanel.isHidden = false
    }

    private func returnFocus(leavingUrlOpen: Bool) {
        guard let window, let focused = window.firstResponder as? NSView,
              focused.isDescendant(of: cardPanel) || (leavingUrlOpen && focused === cancelButton) else {
            return
        }
        _ = window.makeFirstResponder(focusReturn)
    }

    @objc private func cancelOpen() {
        guard case .urlOpening(let view) = display else { return }
        onCancelUrlOpen?(view.progress.requestId)
    }

    @objc private func pressed(_ sender: NSButton) {
        guard case .failure(let card) = display, buttons.indices.contains(sender.tag) else { return }
        onAction?(buttons[sender.tag].action, card)
    }

    // MARK: Layout

    private func buildProgress() {
        progressPanel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(progressPanel)
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false
        progressLabel.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        progressLabel.textColor = PaletteRole.text.color
        progressLabel.lineBreakMode = .byWordWrapping
        progressLabel.maximumNumberOfLines = 2
        progressLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        elapsedLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        elapsedLabel.textColor = .secondaryLabelColor
        elapsedLabel.isHidden = true
        progressTitle.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        progressTitle.textColor = .labelColor
        progressTitle.lineBreakMode = .byTruncatingTail
        progressTitle.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        progressTitle.isHidden = true
        progressThumbnail.imageScaling = .scaleProportionallyUpOrDown
        progressThumbnail.wantsLayer = true
        progressThumbnail.layer?.cornerRadius = 8
        progressThumbnail.layer?.cornerCurve = .continuous
        progressThumbnail.layer?.masksToBounds = true
        progressThumbnail.isHidden = true
        cancelButton.bezelStyle = .rounded
        cancelButton.target = self
        cancelButton.action = #selector(cancelOpen)
        cancelButton.isHidden = true
        let row = NSStackView(views: [spinner, progressLabel, elapsedLabel])
        row.orientation = .horizontal
        row.alignment = .centerY
        row.spacing = 10
        let column = NSStackView(views: [progressThumbnail, progressTitle, row, cancelButton])
        column.orientation = .vertical
        column.alignment = .centerX
        column.spacing = 8
        column.translatesAutoresizingMaskIntoConstraints = false
        progressPanel.addSubview(column)
        NSLayoutConstraint.activate([
            progressPanel.centerXAnchor.constraint(equalTo: centerXAnchor),
            progressPanel.centerYAnchor.constraint(equalTo: centerYAnchor),
            progressPanel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 16),
            progressPanel.widthAnchor.constraint(lessThanOrEqualToConstant: 420),
            column.topAnchor.constraint(equalTo: progressPanel.topAnchor, constant: 14),
            column.bottomAnchor.constraint(equalTo: progressPanel.bottomAnchor, constant: -14),
            column.leadingAnchor.constraint(equalTo: progressPanel.leadingAnchor, constant: 14),
            column.trailingAnchor.constraint(equalTo: progressPanel.trailingAnchor, constant: -16),
            progressThumbnail.widthAnchor.constraint(equalToConstant: 144),
            progressThumbnail.heightAnchor.constraint(equalToConstant: 81),
        ])
    }

    private func buildCard() {
        cardPanel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(cardPanel)
        iconView.image = NSImage(systemSymbolName: "exclamationmark.circle", accessibilityDescription: "Error")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 28, weight: .medium))
        iconView.contentTintColor = .systemOrange
        titleLabel.font = NSFont.systemFont(ofSize: 17, weight: .semibold)
        titleLabel.textColor = .labelColor
        titleLabel.alignment = .center
        messageLabel.font = NSFont.systemFont(ofSize: 13)
        messageLabel.textColor = .secondaryLabelColor
        messageLabel.alignment = .center
        messageLabel.preferredMaxLayoutWidth = 360
        sourceLabel.font = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
        sourceLabel.textColor = .secondaryLabelColor
        sourceLabel.lineBreakMode = .byTruncatingMiddle
        sourceLabel.maximumNumberOfLines = 1
        sourceLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        buttonRow.orientation = .horizontal
        buttonRow.spacing = 8
        let column = NSStackView(views: [iconView, titleLabel, messageLabel, sourceLabel, buttonRow])
        column.orientation = .vertical
        column.alignment = .centerX
        column.spacing = 8
        column.setCustomSpacing(4, after: titleLabel)
        column.setCustomSpacing(12, after: sourceLabel)
        column.translatesAutoresizingMaskIntoConstraints = false
        cardPanel.addSubview(column)
        NSLayoutConstraint.activate([
            cardPanel.centerXAnchor.constraint(equalTo: centerXAnchor),
            cardPanel.centerYAnchor.constraint(equalTo: centerYAnchor),
            cardPanel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 16),
            cardPanel.widthAnchor.constraint(lessThanOrEqualToConstant: 420),
            column.topAnchor.constraint(equalTo: cardPanel.topAnchor, constant: 18),
            column.bottomAnchor.constraint(equalTo: cardPanel.bottomAnchor, constant: -16),
            column.leadingAnchor.constraint(equalTo: cardPanel.leadingAnchor, constant: 20),
            column.trailingAnchor.constraint(equalTo: cardPanel.trailingAnchor, constant: -20),
            messageLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 360),
            sourceLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 360),
        ])
    }
}
