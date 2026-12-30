import AppKit

/// The toast OSD: one short line that goes away by itself. Anything in the shell
/// shows one with `show(_:)`; the session's notices arrive the same way
/// (`StatusLayer`). A newer toast replaces the one showing and starts its time again.
final class Toast {
    struct Content: Equatable {
        let text: String
        let prefix: String?
        let actionLabel: String?
        let revealPath: String?
        let thumbnail: NSImage?

        static func == (lhs: Content, rhs: Content) -> Bool {
            lhs.text == rhs.text
                && lhs.prefix == rhs.prefix
                && lhs.actionLabel == rhs.actionLabel
                && lhs.revealPath == rhs.revealPath
                && (lhs.thumbnail == nil) == (rhs.thumbnail == nil)
        }
    }

    /// How long a standard toast stays up: long enough to notice a confirmation, as on Linux.
    static let dwell: TimeInterval = 1.7
    /// How long an interactive saved-screenshot toast stays up so the user can click to reveal.
    static let interactiveDwell: TimeInterval = 5.0

    /// How long a sentence stays that is told once and asks the viewer to do something.
    static let sentenceDwell: TimeInterval = 5.0

    /// The line showing, or `nil`.
    private(set) var text: String?
    /// The full presentation currently showing, or `nil`.
    private(set) var content: Content?
    /// Called with the line when a toast shows and with `nil` when it goes away.
    var onChange: ((String?) -> Void)?
    /// Called with the rich content (including optional thumbnail/reveal link) on change.
    var onContentChange: ((Content?) -> Void)?
    private let timer: HideTimer

    init(timer: HideTimer = MainQueueHideTimer()) {
        self.timer = timer
    }

    func show(_ text: String, thumbnail: NSImage? = nil, dwell: TimeInterval = Toast.dwell) {
        let line = Toast.oneLine(text)
        guard !line.isEmpty else { return }
        let next = Content(text: line, prefix: nil, actionLabel: nil, revealPath: nil, thumbnail: thumbnail)
        self.text = line
        self.content = next
        onContentChange?(next)
        onChange?(line)
        timer.schedule(after: dwell) { [weak self] in self?.dismiss() }
    }

    func showSavedScreenshot(path: String, displayPath: String, thumbnail: NSImage?) {
        showSavedFile(prefix: "Saved to", path: path, displayPath: displayPath, thumbnail: thumbnail)
    }

    func showSavedVideo(path: String, displayPath: String) {
        showSavedFile(prefix: "Video saved to", path: path, displayPath: displayPath, thumbnail: nil)
    }

    func showSavedFile(prefix: String, path: String, displayPath: String, thumbnail: NSImage?) {
        let cleanPrefix = Toast.oneLine(prefix)
        let cleanDisplay = Toast.oneLine(displayPath)
        guard !path.isEmpty, !cleanDisplay.isEmpty, !cleanPrefix.isEmpty else { return }
        let line = Toast.oneLine("\(cleanPrefix) \(cleanDisplay)")
        let next = Content(
            text: line,
            prefix: cleanPrefix,
            actionLabel: cleanDisplay,
            revealPath: path,
            thumbnail: thumbnail
        )
        self.text = line
        self.content = next
        onContentChange?(next)
        onChange?(line)
        timer.schedule(after: Toast.interactiveDwell) { [weak self] in self?.dismiss() }
    }

    func dismiss() {
        timer.cancel()
        guard text != nil || content != nil else { return }
        text = nil
        content = nil
        onContentChange?(nil)
        onChange?(nil)
    }

    /// Line breaks, tabs and other control characters become spaces, so a toast
    /// never grows a second line over the video (a file name may contain them).
    static func oneLine(_ text: String) -> String {
        var flattened = String.UnicodeScalarView()
        for scalar in text.unicodeScalars {
            let breaksLine = scalar.properties.generalCategory == .control
                || scalar == "\u{2028}" || scalar == "\u{2029}"
            flattened.append(breaksLine ? " " : scalar)
        }
        return String(flattened).trimmingCharacters(in: .whitespaces)
    }
}

/// Draws the toast: a rounded pill near the top of the video, under the title bar,
/// so it stays clear of captions at the bottom. Plain toasts never take clicks;
/// interactive saved-screenshot toasts only accept clicks on their Finder reveal button.
final class ToastView: NSView {
    let pill = PalettePanel(fill: NSColor.panelTint(opacity: 0.76),
                            border: .separatorColor, radius: 16)
    let thumbnailView = NSImageView()
    let label = NSTextField(labelWithString: "")
    let actionButton = NSButton(title: "", target: nil, action: nil)
    private(set) var revealPath: String?
    var onReveal: ((String) -> Void)?

    override init(frame: NSRect) {
        super.init(frame: frame)
        pill.installBackdrop()
        pill.translatesAutoresizingMaskIntoConstraints = false
        addSubview(pill)

        thumbnailView.imageScaling = .scaleProportionallyUpOrDown
        thumbnailView.wantsLayer = true
        thumbnailView.layer?.cornerRadius = 6
        thumbnailView.layer?.masksToBounds = true
        thumbnailView.translatesAutoresizingMaskIntoConstraints = false
        thumbnailView.isHidden = true
        thumbnailView.setContentHuggingPriority(.required, for: .horizontal)
        thumbnailView.setContentCompressionResistancePriority(.required, for: .horizontal)

        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .labelColor
        label.lineBreakMode = .byTruncatingMiddle
        label.maximumNumberOfLines = 1
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        label.translatesAutoresizingMaskIntoConstraints = false

        actionButton.isBordered = false
        actionButton.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        actionButton.contentTintColor = PaletteRole.link.color
        actionButton.lineBreakMode = .byTruncatingMiddle
        actionButton.target = self
        actionButton.action = #selector(actionClicked)
        actionButton.translatesAutoresizingMaskIntoConstraints = false
        actionButton.isHidden = true
        actionButton.setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)

        let row = NSStackView(views: [thumbnailView, label, actionButton])
        row.orientation = .horizontal
        row.alignment = .centerY
        row.spacing = 8
        row.translatesAutoresizingMaskIntoConstraints = false
        pill.addSubview(row)

        NSLayoutConstraint.activate([
            pill.topAnchor.constraint(equalTo: topAnchor),
            pill.bottomAnchor.constraint(equalTo: bottomAnchor),
            pill.centerXAnchor.constraint(equalTo: centerXAnchor),
            pill.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor),
            pill.widthAnchor.constraint(lessThanOrEqualToConstant: 560),
            thumbnailView.widthAnchor.constraint(equalToConstant: 44),
            thumbnailView.heightAnchor.constraint(equalToConstant: 28),
            row.topAnchor.constraint(equalTo: pill.topAnchor, constant: 7),
            row.bottomAnchor.constraint(equalTo: pill.bottomAnchor, constant: -7),
            row.leadingAnchor.constraint(equalTo: pill.leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: pill.trailingAnchor, constant: -14),
        ])
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.staticText)
    }

    required init?(coder: NSCoder) { fatalError("Use init(frame:)") }

    /// Show plain `text`, or hide for `nil`.
    func show(_ text: String?) {
        if let text {
            showContent(Toast.Content(text: text, prefix: nil, actionLabel: nil, revealPath: nil, thumbnail: nil))
        } else {
            showContent(nil)
        }
    }

    func showContent(_ content: Toast.Content?) {
        guard let content else {
            revealPath = nil
            thumbnailView.image = nil
            thumbnailView.isHidden = true
            actionButton.title = ""
            actionButton.toolTip = nil
            actionButton.isHidden = true
            isHidden = true
            return
        }
        thumbnailView.image = content.thumbnail
        thumbnailView.isHidden = content.thumbnail == nil
        if let reveal = content.revealPath, let actionLabel = content.actionLabel {
            revealPath = reveal
            label.stringValue = content.prefix ?? "Saved to"
            label.setContentCompressionResistancePriority(.required, for: .horizontal)
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineBreakMode = .byTruncatingMiddle
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 13, weight: .medium),
                .foregroundColor: PaletteRole.link.color,
                .underlineStyle: NSUnderlineStyle.single.rawValue,
                .paragraphStyle: paragraph,
            ]
            actionButton.attributedTitle = NSAttributedString(string: actionLabel, attributes: attrs)
            actionButton.toolTip = "Reveal in Finder: \(actionLabel)"
            let revealKind = content.prefix == "Video saved to" ? "saved video" : "screenshot"
            actionButton.setAccessibilityLabel("Reveal \(revealKind) in Finder: \(actionLabel)")
            actionButton.isHidden = false
            setAccessibilityElement(false)
        } else {
            revealPath = nil
            label.stringValue = content.text
            label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            actionButton.title = ""
            actionButton.toolTip = nil
            actionButton.isHidden = true
            setAccessibilityElement(true)
            setAccessibilityLabel(content.text)
        }
        isHidden = false
    }

    @objc private func actionClicked() {
        guard let path = revealPath else { return }
        onReveal?(path)
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard !isHidden, revealPath != nil, !actionButton.isHidden else { return nil }
        let local = convert(point, from: superview)
        let inButton = actionButton.convert(local, from: self)
        return actionButton.bounds.contains(inButton) ? actionButton : nil
    }
}
