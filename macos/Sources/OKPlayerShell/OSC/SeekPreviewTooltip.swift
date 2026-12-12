import AppKit

/// Floating over-video hover preview above the seek bar: optional decoded 160×90
/// thumbnail (rendered at 144×81 pt matching Linux `.okp-seek-preview`), monospaced
/// timecode, and chapter title when available. Streams without a local index degrade
/// cleanly to timecode (+ chapter) only; unknown-duration sources hide it entirely.
final class SeekPreviewTooltip: NSView {
    static let thumbSize = NSSize(width: 144, height: 81)

    let card = PalettePanel(
        fill: NSColor.fromSRGB(0x0E0F12).withAlphaComponent(0.94),
        border: NSColor.white.withAlphaComponent(0.12),
        radius: 13
    )
    let thumbnailView = NSImageView()
    let timeLabel = NSTextField(labelWithString: "00:00")
    let chapterLabel = NSTextField(labelWithString: "")

    private let stack = NSStackView()
    private(set) var currentPreview: SeekPreviewView?
    private(set) var displayedThumbnailKey: String?
    private(set) var displayedSourceGeneration: UInt64 = 0
    /// Negative control hook used only by hosted verification.
    var ignoreStaleGuardForVerification = false

    var hasDecodedThumbnail: Bool { !thumbnailView.isHidden && thumbnailView.image != nil }

    init() {
        // The overlay places this view manually. AppKit still lays out its
        // constrained contents once while hidden, before the first hover.
        super.init(frame: NSRect(x: 0, y: 0, width: 76, height: 32))
        isHidden = true
        appearance = NSAppearance(named: .darkAqua)
        wantsLayer = true
        layer?.shadowColor = NSColor.black.cgColor
        layer?.shadowOpacity = 0.25
        layer?.shadowRadius = 12
        layer?.shadowOffset = CGSize(width: 0, height: -4)

        card.translatesAutoresizingMaskIntoConstraints = false
        addSubview(card)

        thumbnailView.imageScaling = .scaleAxesIndependently
        thumbnailView.wantsLayer = true
        thumbnailView.layer?.cornerRadius = 8
        thumbnailView.layer?.masksToBounds = true
        thumbnailView.layer?.backgroundColor = NSColor.white.withAlphaComponent(0.08).cgColor
        thumbnailView.isHidden = true
        thumbnailView.translatesAutoresizingMaskIntoConstraints = false

        timeLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
        timeLabel.textColor = NSColor.white.withAlphaComponent(0.92)
        timeLabel.alignment = .center

        chapterLabel.font = .systemFont(ofSize: 12, weight: .medium)
        chapterLabel.textColor = NSColor.white.withAlphaComponent(0.78)
        chapterLabel.alignment = .center
        chapterLabel.lineBreakMode = .byTruncatingTail
        chapterLabel.maximumNumberOfLines = 1
        chapterLabel.isHidden = true

        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 4
        stack.translatesAutoresizingMaskIntoConstraints = false
        for view in [thumbnailView, timeLabel, chapterLabel] as [NSView] {
            stack.addArrangedSubview(view)
        }
        stack.setCustomSpacing(6, after: thumbnailView)
        card.addSubview(stack)

        NSLayoutConstraint.activate([
            card.topAnchor.constraint(equalTo: topAnchor),
            card.bottomAnchor.constraint(equalTo: bottomAnchor),
            card.leadingAnchor.constraint(equalTo: leadingAnchor),
            card.trailingAnchor.constraint(equalTo: trailingAnchor),

            thumbnailView.widthAnchor.constraint(equalToConstant: Self.thumbSize.width),
            thumbnailView.heightAnchor.constraint(equalToConstant: Self.thumbSize.height),
            chapterLabel.widthAnchor.constraint(lessThanOrEqualToConstant: 184),

            stack.topAnchor.constraint(equalTo: card.topAnchor, constant: 8),
            stack.bottomAnchor.constraint(equalTo: card.bottomAnchor, constant: -8),
            stack.leadingAnchor.constraint(equalTo: card.leadingAnchor, constant: 10),
            stack.trailingAnchor.constraint(equalTo: card.trailingAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(_ preview: SeekPreviewView, image: NSImage?) {
        guard preview.visible else {
            hide()
            return
        }
        let sourceChanged = preview.sourceGeneration != displayedSourceGeneration
        if sourceChanged && !ignoreStaleGuardForVerification {
            thumbnailView.image = nil
            thumbnailView.isHidden = true
            displayedThumbnailKey = nil
        }
        currentPreview = preview
        displayedSourceGeneration = preview.sourceGeneration
        timeLabel.stringValue = preview.timeLabel

        if let title = preview.chapterTitle, !title.isEmpty {
            chapterLabel.stringValue = title
            chapterLabel.isHidden = false
        } else {
            chapterLabel.stringValue = ""
            chapterLabel.isHidden = true
        }

        if preview.capability == .localThumbnail, let image, let key = preview.thumbnailKey {
            thumbnailView.image = image
            thumbnailView.isHidden = false
            displayedThumbnailKey = key
        } else if preview.capability != .localThumbnail {
            if !ignoreStaleGuardForVerification {
                thumbnailView.image = nil
                thumbnailView.isHidden = true
                displayedThumbnailKey = nil
            }
        } else if displayedThumbnailKey != preview.thumbnailKey && !ignoreStaleGuardForVerification {
            // Keep clean time-only card until the newly hovered bucket's frame arrives.
            thumbnailView.image = nil
            thumbnailView.isHidden = true
            displayedThumbnailKey = nil
        }

        isHidden = false
    }

    func applyDecodedFrame(_ image: NSImage, key: String, sourceGeneration: UInt64) {
        guard !isHidden, let preview = currentPreview else { return }
        if !ignoreStaleGuardForVerification {
            guard preview.capability == .localThumbnail,
                  preview.sourceGeneration == sourceGeneration,
                  preview.thumbnailKey == key else { return }
        }
        thumbnailView.image = image
        thumbnailView.isHidden = false
        displayedThumbnailKey = key
    }

    func resetForSourceChange(generation: UInt64) {
        displayedSourceGeneration = generation
        if !ignoreStaleGuardForVerification {
            currentPreview = nil
            thumbnailView.image = nil
            thumbnailView.isHidden = true
            displayedThumbnailKey = nil
            isHidden = true
        }
    }

    func hide() {
        currentPreview = nil
        if !ignoreStaleGuardForVerification {
            thumbnailView.image = nil
            thumbnailView.isHidden = true
            displayedThumbnailKey = nil
        }
        isHidden = true
    }

    func preferredSize() -> NSSize {
        // Measure the new content before applying the previous outer frame
        // to it, particularly when a decoded preview replaces a timecode.
        let content = stack.fittingSize
        return NSSize(width: ceil(content.width) + 20, height: ceil(content.height) + 16)
    }
}

/// Compact amber pill displayed above the OSC while an A–B loop endpoint or span
/// is active. Clicking it clears the loop.
final class AbLoopBadgeView: NSView {
    static let amber = NSColor.fromSRGB(0xE8B04A)

    let button = NSButton(title: "", target: nil, action: nil)
    var onClear: (() -> Void)?
    private(set) var text = ""

    init() {
        super.init(frame: NSRect(x: 0, y: 0, width: 64, height: 24))
        isHidden = true
        appearance = NSAppearance(named: .darkAqua)
        button.isBordered = false
        button.refusesFirstResponder = true
        button.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .semibold)
        button.contentTintColor = Self.amber
        button.target = self
        button.action = #selector(clicked)
        button.toolTip = "Click to clear A–B loop"
        button.translatesAutoresizingMaskIntoConstraints = false
        addSubview(button)
        NSLayoutConstraint.activate([
            button.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            button.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -4),
            button.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            button.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func update(_ view: AbLoopView?) {
        guard let view, view.active, let indicator = view.indicator else {
            text = ""
            isHidden = true
            return
        }
        text = indicator
        button.title = "\(indicator)  ×"
        button.attributedTitle = NSAttributedString(
            string: "\(indicator)  ×",
            attributes: [
                .font: NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .semibold),
                .foregroundColor: Self.amber,
            ]
        )
        setAccessibilityLabel("A–B loop \(indicator). Click to clear.")
        button.sizeToFit()
        button.invalidateIntrinsicContentSize()
        invalidateIntrinsicContentSize()
        isHidden = false
        needsDisplay = true
    }

    func preferredSize() -> NSSize {
        button.sizeToFit()
        let content = button.fittingSize
        let attributed = button.attributedTitle.size()
        return NSSize(
            width: ceil(Swift.max(Swift.max(content.width, button.frame.width), attributed.width + 4)) + 20,
            height: ceil(Swift.max(Swift.max(content.height, attributed.height), 16)) + 8
        )
    }

    override func draw(_ dirtyRect: NSRect) {
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: rect, xRadius: 8, yRadius: 8)
        NSColor.fromSRGB(0x161619).withAlphaComponent(0.84).setFill()
        path.fill()
        Self.amber.withAlphaComponent(0.52).setStroke()
        path.lineWidth = 1
        path.stroke()
    }

    @objc private func clicked() {
        onClear?()
    }
}
