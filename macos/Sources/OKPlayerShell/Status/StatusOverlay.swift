import AppKit

enum FailureCardPlacement: Equatable {
    case centered, beside(offset: CGFloat), below

    static func layout(width: CGFloat, panelVisible: Bool) -> Self {
        guard panelVisible else { return .centered }
        // Reserve the standard panel and its trailing inset. Keep at least
        // the normal 420-point card and both 16-point margins for actions.
        let reserved: CGFloat = 352 + 14
        return width - reserved >= 420 + 32 ? .beside(offset: -reserved / 2) : .below
    }
}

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

    // Keep the same contrast over black, white and moving video, even when
    // there is no frame for a visual effect view to sample.
    let progressPanel = PalettePanel(fill: PaletteRole.surface.overVideo,
                                     border: PaletteRole.border.overVideo, radius: 16)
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
    let sourceLabel = NSTextField(wrappingLabelWithString: "")
    private let pathScroll = NSScrollView()
    private var pathHeight: NSLayoutConstraint!
    private var preferredWidth: NSLayoutConstraint!
    private var cardCenter: NSLayoutConstraint!
    private var clearance: NSLayoutConstraint!
    private var stacked: [NSLayoutConstraint] = []
    private var padding: [NSLayoutConstraint] = []
    private let column = NSStackView()
    weak var queuePanel: UpNextPanel? {
        didSet { updateCardLayout() }
    }
    private lazy var heading = NSStackView(views: [iconView, titleLabel, NSView()])
    private(set) var revealButton = NSButton()
    private(set) var forgetButton = NSButton()
    private(set) var closeButton = NSButton()
    var isCurrentFailure: (FailureCard) -> Bool = { _ in false }
    var onReveal: ((MediaSource) -> String?)?
    var onForget: ((MediaSource) -> String?)?
    var onClose: ((MediaSource) -> String?)?
    let messageLabel = NSTextField(wrappingLabelWithString: "")
    /// A premiere or a live stream that has not begun, on the card in place of an error.
    private(set) var upcoming: UpcomingStream?
    /// They stay for the same video: each try brings the card anew.
    var upcomingDetails = UpcomingStream.Details()
    private var knownVideo: String?
    var now: () -> Date = { Date() }
    /// Seconds that also pass while the Mac sleeps.
    var uptime: () -> TimeInterval = { TimeInterval(clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW)) / 1e9 }
    /// Reads what YouTube says of the video. A test answers in its place.
    var lookUp: ((UpcomingStream, @escaping (UpcomingStream.Details) -> Void) -> Void)?
    private var upcomingTask: Task<Void, Never>?
    private var upcomingTimer: Timer?
    /// Times of `uptime`: a clock that is set does not move them.
    private var nextTry: TimeInterval = 0
    private var nextLook: TimeInterval = 0
    private var looks = 0
    let poster = NSImageView()
    private var openPageButton: NSButton?
    let buttonRow = NSStackView()
    private(set) var display = StatusDisplay.clear
    /// The card's buttons, in the order the session gave them.
    private(set) var buttons: [(action: FailureAction, button: NSButton)] = []

    override init(frame: NSRect) {
        super.init(frame: frame)
        progressPanel.wantsLayer = true
        progressPanel.appearance = NSAppearance(named: .darkAqua)
        cardPanel.installBackdrop()
        buildProgress()
        buildCard()
        progressPanel.isHidden = true
        cardPanel.isHidden = true
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(macWoke),
                                                          name: NSWorkspace.didWakeNotification, object: nil)
    }

    required init?(coder: NSCoder) { fatalError("Use init(frame:)") }

    func button(for action: FailureAction) -> NSButton? {
        buttons.first { $0.action == action }?.button
    }

    /// Posted with this overlay as the object when the failure card appears or
    /// goes. The transport beside it reads the card, and a shell failure can
    /// change it without any session event (#1155).
    static let cardVisibilityChanged = Notification.Name("OKPlayerStatusCardVisibilityChanged")

    func show(_ display: StatusDisplay) {
        guard display != self.display else { return }
        let wasCardHidden = cardPanel.isHidden
        defer {
            if cardPanel.isHidden != wasCardHidden {
                if cardPanel.isHidden { updateCardLayout() }
                NotificationCenter.default.post(name: Self.cardVisibilityChanged, object: self)
            }
        }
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
        endUpcoming()
        switch display {
        case .clear:
            progressPanel.isHidden = true
            cardPanel.isHidden = true
        case .progress(let line):
            progressLabel.stringValue = line
            progressPanel.isHidden = false
            cardPanel.isHidden = true
        case .urlOpening(let view):
            progressLabel.stringValue = view.progress.step == .openingStream ? "Loading…" : view.label
            showUrlDetails(view)
            progressPanel.isHidden = false
            cardPanel.isHidden = true
        case .failure(let card):
            upcoming = UpcomingStream(card)
            showCard(title: card.title, message: card.message, detail: card.detail, actions: card.actions)
        case .shellFailure(let message):
            showCard(title: StatusRules.shellFailureTitle, message: message, detail: nil, actions: [])
        }
        if progressPanel.isHidden {
            progressLabel.stringValue = ""
            if !wasProgressHidden { spinner.stopAnimation(nil) }
        } else if wasProgressHidden {
            spinner.startAnimation(nil)
            // Announce the wait once. The static text remains available to
            // VoiceOver as the session updates its percentage or elapsed time.
            if window?.isVisible == true {
                NSAccessibility.post(element: progressLabel, notification: .announcementRequested,
                                     userInfo: [.announcement: progressLabel.stringValue,
                                                .priority: NSAccessibilityPriorityLevel.medium.rawValue])
            }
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
        showUpcoming()
        let local = localFailure
        sourceLabel.stringValue = local?.location ?? detail?.components(separatedBy: .newlines).dropFirst().first ?? ""
        if upcoming != nil { sourceLabel.stringValue = "" }
        sourceLabel.toolTip = sourceLabel.stringValue
        pathScroll.isHidden = sourceLabel.stringValue.isEmpty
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
        openPageButton?.removeFromSuperview()
        openPageButton = nil
        if upcoming != nil {
            let open = AccentButton(label: "Open on YouTube", target: self, action: #selector(openPage))
            buttonRow.addArrangedSubview(open)
            openPageButton = open
        }
        let actions = upcoming == nil ? actions : actions.filter { $0.action == .retry || $0.action == .openAnother }
        buttons = actions.enumerated().map { index, view -> (action: FailureAction, button: NSButton) in
            // The first action is the card's primary one (Retry).
            let label = upcoming != nil && view.action == .retry ? "Check again" : view.label
            let button: NSButton = index == 0 && upcoming == nil
                ? AccentButton(label: label, target: self, action: #selector(pressed(_:)))
                : NSButton(title: label, target: self, action: #selector(pressed(_:)))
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
        buttonRow.isHidden = buttons.isEmpty && local == nil
        progressPanel.isHidden = true
        cardPanel.isHidden = false
        updateCardLayout()
        pathScroll.contentView.scroll(to: .zero)
    }

    // MARK: A stream that has not begun

    private func endUpcoming() {
        upcomingTask?.cancel()
        upcomingTimer?.invalidate()
        (upcoming, upcomingTask, upcomingTimer) = (nil, nil, nil)
    }

    private func showUpcoming() {
        let symbol = upcoming == nil ? "exclamationmark.circle" : "calendar.badge.clock"
        iconView.image = NSImage(systemSymbolName: symbol, accessibilityDescription: upcoming == nil ? "Error" : "Scheduled")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 19, weight: .semibold))
        iconView.contentTintColor = upcoming == nil ? .systemOrange : .controlAccentColor
        guard let upcoming else { return }
        if knownVideo != upcoming.video {
            knownVideo = upcoming.video
            upcomingDetails = .init()
            poster.image = nil
            (nextTry, nextLook, looks) = (uptime() + Self.blindPause, 0, 0)
        }
        titleLabel.stringValue = upcoming.heading
        messageLabel.stringValue = upcoming.text(upcomingDetails, now: now())
        let timer = Timer(timeInterval: 1, repeats: true) { [weak self] timer in
            guard let self else { return timer.invalidate() }
            self.upcomingTick()
        }
        upcomingTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        look()
    }

    /// Between tries of a video whose start is not known.
    private static let blindPause: TimeInterval = 600

    /// Ask YouTube for the title, the channel and the start. Without a start it is asked again, after
    /// 15 s first and then after longer and longer pauses.
    private func look() {
        guard let upcoming else { return }
        looks += 1
        nextLook = uptime() + min(600, 15 * pow(2, Double(min(looks, 8) - 1)))
        upcomingTask?.cancel()
        if let lookUp {
            lookUp(upcoming) { [weak self] in self?.found($0, of: upcoming) }
            return
        }
        let session = thumbnailSession
        upcomingTask = Task { @MainActor [weak self] in
            let details = await upcoming.details(session)
            guard !Task.isCancelled, let self, self.upcoming == upcoming else { return }
            self.found(details, of: upcoming)
            if self.poster.image != nil { return }
            for size in ["maxresdefault", "mqdefault"] {
                let url = URL(string: "https://i.ytimg.com/vi/\(upcoming.video)/\(size).jpg")!
                guard let (data, response) = try? await session.data(for: URLRequest(url: url, timeoutInterval: 8)),
                      (response as? HTTPURLResponse)?.statusCode == 200, let image = NSImage(data: data) else { continue }
                guard !Task.isCancelled, self.upcoming == upcoming else { return }
                self.poster.image = image
                self.updateCardLayout()
                return
            }
        }
    }

    /// An answer that lacks something does not take away what is known.
    private func found(_ details: UpcomingStream.Details, of video: UpcomingStream) {
        guard upcoming == video else { return }
        if upcomingDetails.start == nil, details.start != nil { nextTry = 0 }
        upcomingDetails = .init(title: details.title ?? upcomingDetails.title,
                                channel: details.channel ?? upcomingDetails.channel,
                                start: details.start ?? upcomingDetails.start)
        messageLabel.stringValue = video.text(upcomingDetails, now: now())
    }

    func upcomingTick() {
        guard let upcoming, case .failure(let card) = display else { return }
        let (now, uptime) = (self.now(), self.uptime())
        let text = upcoming.text(upcomingDetails, now: now)
        if messageLabel.stringValue != text { messageLabel.stringValue = text }
        if upcomingDetails.start == nil, uptime >= nextLook { look() }
        // YouTube can be late. It is asked once a minute from the scheduled time on, and now and then
        // when that is not known.
        let start = upcomingDetails.start
        guard start.map({ now >= $0 }) ?? true, uptime >= nextTry, isCurrentFailure(card) else { return }
        nextTry = uptime + (start == nil ? Self.blindPause : 60)
        onAction?(.retry, card)
    }

    @objc private func macWoke() {
        guard upcoming != nil else { return }
        if upcomingDetails.start != nil { nextTry = 0 }
        nextLook = 0
        upcomingTick()
    }

    @objc private func openPage() {
        guard let upcoming else { return }
        NSWorkspace.shared.open(upcoming.page)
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
        guard canAct(on: card) else { return }
        guard let handler else {
            messageLabel.stringValue = "This action is unavailable."
            return
        }
        // Ordinary toasts are suppressed while a failure is on screen.
        if let error = handler(card.source), display == .failure(card) { messageLabel.stringValue = error }
    }

    override func layout() {
        if !cardPanel.isHidden { updateCardLayout() }
        super.layout()
    }

    private func updateCardLayout() {
        let hidesPoster = upcoming == nil || poster.image == nil || bounds.height < 520
        if poster.isHidden != hidesPoster { poster.isHidden = hidesPoster }
        let placement = FailureCardPlacement.layout(width: bounds.width,
                                                    panelVisible: queuePanel != nil && !cardPanel.isHidden)
        let offset: CGFloat
        if case .beside(let shift) = placement { offset = shift } else { offset = 0 }
        if cardCenter.constant != offset { cardCenter.constant = offset }
        let preferred: CGFloat = localFailure == nil ? 420 : 680
        let target = offset == 0 ? preferred : min(preferred, bounds.width + 2 * offset - 32)
        if preferredWidth.constant != target { preferredWidth.constant = target }
        if placement == .below, let queuePanel, stacked.isEmpty {
            let gap = cardPanel.topAnchor.constraint(greaterThanOrEqualTo: queuePanel.bottomAnchor, constant: 4)
            let bottom = cardPanel.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -4)
            gap.priority = .init(910)
            bottom.priority = .init(910)
            // Keep the queue footer before reserving room for the transport.
            // Both yield to the window size and the card's intrinsic height.
            let footer = queuePanel.heightAnchor.constraint(greaterThanOrEqualToConstant: 140)
            footer.priority = .init(497)
            stacked = [gap, bottom, footer]
            clearance.priority = .init(496)
            NSLayoutConstraint.activate(stacked)
        } else if placement != .below && !stacked.isEmpty {
            NSLayoutConstraint.deactivate(stacked)
            stacked.removeAll()
            clearance.priority = .defaultHigh
        }
        let tight = placement == .below && bounds.height < 340
        if padding[0].constant != (tight ? 4 : 14) {
            for edge in padding { edge.constant = tight ? 4 : 14 }
            column.spacing = tight ? 2 : 6
            column.setCustomSpacing(tight ? 2 : 10, after: heading)
            column.setCustomSpacing(tight ? 2 : 12, after: pathScroll)
        }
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
        let available = placement == .below ? max(16, bounds.height - 300) : max(30, bounds.height - 232)
        let height = min(required, min(144, available))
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
              buttons[sender.tag].button === sender, canAct(on: card) else { return }
        onAction?(buttons[sender.tag].action, card)
    }

    // A click can arrive after playback advances but before AppKit gets the
    // next batch. Even Copy details must still belong to the current failure.
    private func canAct(on card: FailureCard) -> Bool {
        guard isCurrentFailure(card) else {
            messageLabel.stringValue = "Playback changed. No action was taken."
            return false
        }
        return true
    }

    // MARK: Layout

    private func buildProgress() {
        progressPanel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(progressPanel)
        spinner.style = .spinning
        spinner.controlSize = .regular
        spinner.isIndeterminate = true
        spinner.isDisplayedWhenStopped = true
        spinner.setAccessibilityElement(false)
        progressLabel.setAccessibilityElement(true)
        progressLabel.setAccessibilityRole(.staticText)
        progressLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 15, weight: .semibold)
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
        let column = NSStackView(views: [progressTitle, row])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 5
        let content = NSStackView(views: [progressThumbnail, column, cancelButton])
        content.orientation = .horizontal
        content.alignment = .centerY
        content.spacing = 12
        content.translatesAutoresizingMaskIntoConstraints = false
        progressPanel.addSubview(content)
        // The OSC is 104 points high and 14 points from the bottom. Leave
        // another 8 points even when the player is at its minimum height.
        positionAboveTransport(progressPanel, clearance: 126)
        NSLayoutConstraint.activate([
            spinner.widthAnchor.constraint(equalToConstant: 20),
            spinner.heightAnchor.constraint(equalToConstant: 20),
            row.widthAnchor.constraint(equalTo: column.widthAnchor),
            progressPanel.widthAnchor.constraint(lessThanOrEqualToConstant: 420),
            content.topAnchor.constraint(equalTo: progressPanel.topAnchor, constant: 14),
            content.bottomAnchor.constraint(equalTo: progressPanel.bottomAnchor, constant: -14),
            content.leadingAnchor.constraint(equalTo: progressPanel.leadingAnchor, constant: 16),
            content.trailingAnchor.constraint(equalTo: progressPanel.trailingAnchor, constant: -16),
            progressThumbnail.widthAnchor.constraint(equalToConstant: 96),
            progressThumbnail.heightAnchor.constraint(equalToConstant: 54),
        ])
    }

    private func positionAboveTransport(_ panel: NSView, clearance gap: CGFloat = 98) {
        // Center on the film when there is space. Give the controls room at
        // the window floor, keeping the top of a longer error on-screen.
        let center = panel.centerYAnchor.constraint(equalTo: centerYAnchor)
        center.priority = .defaultLow
        let clearance = panel.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -gap)
        clearance.priority = .defaultHigh
        let top = panel.topAnchor.constraint(greaterThanOrEqualTo: safeAreaLayoutGuide.topAnchor, constant: 6)
        top.priority = .init(900)
        let horizontal = panel.centerXAnchor.constraint(equalTo: centerXAnchor)
        if panel === cardPanel {
            cardCenter = horizontal
            self.clearance = clearance
        }
        NSLayoutConstraint.activate([
            horizontal,
            panel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 16),
            center, clearance, top,
        ])
    }

    private func buildCard() {
        cardPanel.translatesAutoresizingMaskIntoConstraints = false
        addSubview(cardPanel)
        iconView.image = NSImage(systemSymbolName: "exclamationmark.circle", accessibilityDescription: "Error")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 19, weight: .semibold))
        iconView.contentTintColor = .systemOrange
        titleLabel.font = NSFont.systemFont(ofSize: 19, weight: .bold)
        titleLabel.textColor = .labelColor
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        messageLabel.font = NSFont.systemFont(ofSize: 13)
        messageLabel.textColor = .labelColor
        messageLabel.alignment = .left
        messageLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        sourceLabel.font = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
        sourceLabel.textColor = .secondaryLabelColor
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
        poster.imageScaling = .scaleProportionallyUpOrDown
        poster.wantsLayer = true
        poster.layer?.cornerRadius = 10
        poster.layer?.cornerCurve = .continuous
        poster.layer?.masksToBounds = true
        poster.setAccessibilityElement(false)
        poster.isHidden = true
        for axis in [NSLayoutConstraint.Orientation.horizontal, .vertical] {
            poster.setContentCompressionResistancePriority(.init(1), for: axis)
            poster.setContentHuggingPriority(.init(1), for: axis)
        }
        for view in [poster, heading, messageLabel, pathScroll, buttonRow] { column.addArrangedSubview(view) }
        column.setCustomSpacing(12, after: poster)
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 6
        column.setCustomSpacing(10, after: heading)
        column.setCustomSpacing(12, after: pathScroll)
        column.translatesAutoresizingMaskIntoConstraints = false
        cardPanel.addSubview(column)
        positionAboveTransport(cardPanel)
        padding = [
            column.topAnchor.constraint(equalTo: cardPanel.topAnchor, constant: 14),
            cardPanel.bottomAnchor.constraint(equalTo: column.bottomAnchor, constant: 14),
        ]
        NSLayoutConstraint.activate(padding + [
            preferredWidth, pathHeight,
            heading.widthAnchor.constraint(equalTo: column.widthAnchor),
            poster.widthAnchor.constraint(equalTo: column.widthAnchor),
            poster.heightAnchor.constraint(equalTo: poster.widthAnchor, multiplier: 9.0 / 16.0),
            column.leadingAnchor.constraint(equalTo: cardPanel.leadingAnchor, constant: 20),
            column.trailingAnchor.constraint(equalTo: cardPanel.trailingAnchor, constant: -20),
            messageLabel.widthAnchor.constraint(equalTo: column.widthAnchor),
            pathScroll.widthAnchor.constraint(equalTo: column.widthAnchor),
        ])
    }
}
