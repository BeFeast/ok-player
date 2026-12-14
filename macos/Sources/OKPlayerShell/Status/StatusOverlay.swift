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

    let progressPanel = PalettePanel(radius: 12)
    let spinner = NSProgressIndicator()
    let progressLabel = NSTextField(labelWithString: "")
    let elapsedLabel = NSTextField(labelWithString: "")
    let progressTitle = NSTextField(labelWithString: "")
    let progressThumbnail = NSImageView()
    let cancelButton = NSButton()
    private var thumbnailURL: URL?
    private var thumbnailTask: Task<Void, Never>?
    private let thumbnailSession = URLSession(configuration: .ephemeral)
    let cardPanel = PalettePanel(radius: 14)
    let iconView = NSImageView()
    let titleLabel = NSTextField(labelWithString: "")
    let sourceLabel = NSTextField(wrappingLabelWithString: "")
    private let pathScroll = NSScrollView()
    private var pathHeight: NSLayoutConstraint!
    private var preferredWidth: NSLayoutConstraint!
    private lazy var heading = NSStackView(views: [iconView, titleLabel, NSView()])
    private(set) var revealButton = NSButton()
    private(set) var forgetButton = NSButton()
    private(set) var closeButton = NSButton()
    var isCurrentFailure: (FailureCard) -> Bool = { _ in false }
    var onReveal: ((MediaSource) -> String?)?
    var onForget: ((MediaSource) -> String?)?
    var onClose: ((MediaSource) -> String?)?
    let messageLabel = NSTextField(wrappingLabelWithString: "")
    let buttonRow = NSStackView()
    private(set) var display = StatusDisplay.clear
    /// The card's buttons, in the order the session gave them.
    private(set) var buttons: [(action: FailureAction, button: NSButton)] = []

    override init(frame: NSRect) {
        super.init(frame: frame)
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
        let local = localFailure
        sourceLabel.stringValue = local?.location ?? detail?.components(separatedBy: .newlines).dropFirst().first ?? ""
        sourceLabel.toolTip = sourceLabel.stringValue
        pathScroll.isHidden = sourceLabel.stringValue.isEmpty
        preferredWidth.constant = local == nil ? 420 : 680
        // A mouse-up from the previous card must never target its replacement.
        for button in [closeButton, revealButton, forgetButton] { button.removeFromSuperview() }
        if case .failure = display {
            closeButton = fileButton("Close Media", symbol: "xmark")
            closeButton.isBordered = false
            heading.addArrangedSubview(closeButton)
        } else {
            closeButton.isHidden = true
        }
        for (_, button) in buttons { button.removeFromSuperview() }
        buttons = actions.enumerated().map { index, view -> (action: FailureAction, button: NSButton) in
            // The first action is the card's primary one (Retry).
            let button: NSButton = index == 0
                ? AccentButton(label: view.label, target: self, action: #selector(pressed(_:)))
                : NSButton(title: view.label, target: self, action: #selector(pressed(_:)))
            button.tag = index
            if view.action == .copyDetails {
                button.image = NSImage(systemSymbolName: "doc.on.doc", accessibilityDescription: nil)
                button.imagePosition = .imageOnly
                button.setAccessibilityLabel(view.label)
                button.toolTip = view.label
            }
            buttonRow.addArrangedSubview(button)
            return (action: view.action, button: button)
        }
        if local != nil {
            revealButton = fileButton("Show in Finder", symbol: "folder")
            forgetButton = fileButton("Remove from History", symbol: "clock.badge.xmark")
            forgetButton.toolTip = "Remove from History and close. The file stays on disk."
            buttonRow.addArrangedSubview(revealButton)
            buttonRow.addArrangedSubview(forgetButton)
        }
        updatePathLayout()
        pathScroll.contentView.scroll(to: .zero)
        buttonRow.isHidden = buttons.isEmpty && local == nil
        progressPanel.isHidden = true
        cardPanel.isHidden = false
    }

    private var localFailure: MediaSource? {
        guard case .failure(let card) = display, card.source.kind == .local else { return nil }
        return card.source
    }

    private func fileButton(_ title: String, symbol: String) -> NSButton {
        let button = NSButton(title: title, target: self, action: #selector(handleFileAction(_:)))
        button.toolTip = title
        button.setAccessibilityLabel(title)
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
            ?? NSImage(systemSymbolName: "clock", accessibilityDescription: nil)
        button.imagePosition = .imageOnly
        button.bezelStyle = .rounded
        return button
    }

    @objc private func handleFileAction(_ sender: NSButton) {
        guard case .failure(let card) = display else { return }
        let handler: ((MediaSource) -> String?)?
        if sender === closeButton {
            handler = onClose
        } else if sender === revealButton, localFailure != nil {
            handler = onReveal
        } else if sender === forgetButton, localFailure != nil {
            handler = onForget
        } else {
            return
        }
        guard isCurrentFailure(card) else {
            messageLabel.stringValue = "Playback changed. No action was taken."
            return
        }
        guard let handler else {
            messageLabel.stringValue = "This action is unavailable."
            return
        }
        // Ordinary toasts are suppressed while a failure is on screen.
        if let error = handler(card.source), display == .failure(card) { messageLabel.stringValue = error }
    }

    override func layout() {
        if !cardPanel.isHidden { updatePathLayout() }
        super.layout()
    }

    private func updatePathLayout() {
        let width = max(1, min(preferredWidth.constant, bounds.width - 32) - 40)
        let compact = width < 540
        for button in [revealButton, forgetButton] {
            let position: NSControl.ImagePosition = compact ? .imageOnly : .imageLeading
            if button.imagePosition != position { button.imagePosition = position }
        }
        guard !pathScroll.isHidden else { return }
        let textWidth = max(1, width - 16)
        let size = NSSize(width: textWidth, height: .greatestFiniteMagnitude)
        let required = ceil(sourceLabel.cell?.cellSize(forBounds: NSRect(origin: .zero, size: size)).height ?? 16)
        let height = min(required, max(30, min(144, bounds.height - 232)))
        if pathHeight.constant != height { pathHeight.constant = height }
        let frameSize = NSSize(width: textWidth, height: required)
        if sourceLabel.frame.size != frameSize { sourceLabel.setFrameSize(frameSize) }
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
        guard case .failure(let card) = display, buttons.indices.contains(sender.tag),
              buttons[sender.tag].button === sender else { return }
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
        elapsedLabel.textColor = PaletteRole.textMuted.color
        elapsedLabel.isHidden = true
        progressTitle.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        progressTitle.textColor = PaletteRole.text.color
        progressTitle.lineBreakMode = .byTruncatingTail
        progressTitle.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        progressTitle.isHidden = true
        progressThumbnail.imageScaling = .scaleProportionallyUpOrDown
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
            column.topAnchor.constraint(equalTo: progressPanel.topAnchor, constant: 10),
            column.bottomAnchor.constraint(equalTo: progressPanel.bottomAnchor, constant: -10),
            column.leadingAnchor.constraint(equalTo: progressPanel.leadingAnchor, constant: 14),
            column.trailingAnchor.constraint(equalTo: progressPanel.trailingAnchor, constant: -16),
            progressThumbnail.widthAnchor.constraint(equalToConstant: 144),
            progressThumbnail.heightAnchor.constraint(equalToConstant: 81),
        ])
    }

    private func positionAboveTransport(_ panel: NSView) {
        // Center on the film when there is space. Give the controls room at
        // the window floor, keeping the top of a longer error on-screen.
        let center = panel.centerYAnchor.constraint(equalTo: centerYAnchor)
        center.priority = .defaultLow
        let clearance = panel.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -98)
        clearance.priority = .defaultHigh
        let top = panel.topAnchor.constraint(greaterThanOrEqualTo: safeAreaLayoutGuide.topAnchor, constant: 6)
        top.priority = .init(900)
        NSLayoutConstraint.activate([
            panel.centerXAnchor.constraint(equalTo: centerXAnchor),
            panel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 16),
            center, clearance, top,
        ])
    }

    private func buildCard() {
        cardPanel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(cardPanel)
        iconView.image = NSImage(systemSymbolName: "exclamationmark.circle", accessibilityDescription: "Error")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 19, weight: .semibold))
        iconView.contentTintColor = PaletteRole.danger.color
        titleLabel.font = NSFont.systemFont(ofSize: 19, weight: .bold)
        titleLabel.textColor = PaletteRole.text.color
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        messageLabel.font = NSFont.systemFont(ofSize: 13)
        messageLabel.textColor = PaletteRole.textMuted.color
        messageLabel.alignment = .left
        messageLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        sourceLabel.font = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
        sourceLabel.textColor = PaletteRole.textMuted.color
        sourceLabel.isSelectable = true
        sourceLabel.maximumNumberOfLines = 0
        sourceLabel.lineBreakMode = .byCharWrapping
        sourceLabel.drawsBackground = false
        pathScroll.drawsBackground = false
        pathScroll.hasVerticalScroller = true
        pathScroll.autohidesScrollers = true
        pathScroll.documentView = sourceLabel
        pathHeight = pathScroll.heightAnchor.constraint(equalToConstant: 16)
        preferredWidth = cardPanel.widthAnchor.constraint(equalToConstant: 420)
        // Hidden cards still participate in layout. Let the next video's window fit win.
        preferredWidth.priority = .init(NSLayoutConstraint.Priority.windowSizeStayPut.rawValue - 10)
        buttonRow.orientation = .horizontal
        buttonRow.spacing = 8
        heading.orientation = .horizontal
        heading.alignment = .centerY
        heading.spacing = 8
        let column = NSStackView(views: [heading, messageLabel, pathScroll, buttonRow])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 6
        column.setCustomSpacing(10, after: heading)
        column.setCustomSpacing(12, after: pathScroll)
        column.translatesAutoresizingMaskIntoConstraints = false
        cardPanel.addSubview(column)
        positionAboveTransport(cardPanel)
        NSLayoutConstraint.activate([
            preferredWidth, pathHeight,
            heading.widthAnchor.constraint(equalTo: column.widthAnchor),
            column.topAnchor.constraint(equalTo: cardPanel.topAnchor, constant: 14),
            column.bottomAnchor.constraint(equalTo: cardPanel.bottomAnchor, constant: -14),
            column.leadingAnchor.constraint(equalTo: cardPanel.leadingAnchor, constant: 20),
            column.trailingAnchor.constraint(equalTo: cardPanel.trailingAnchor, constant: -20),
            messageLabel.widthAnchor.constraint(equalTo: column.widthAnchor),
            pathScroll.widthAnchor.constraint(equalTo: column.widthAnchor),
        ])
    }
}
