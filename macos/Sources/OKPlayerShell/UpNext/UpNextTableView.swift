import AppKit

final class UpNextTableView: NSTableView {
    var onKey: ((UpNextKey, Int) -> Void)?
    var forward: ((NSEvent) -> Void)?
    var menuForRow: ((Int) -> NSMenu?)?
    var onDragExit: (() -> Void)?

    override func keyDown(with event: NSEvent) {
        if let key = UpNextKey(keyCode: event.keyCode, modifiers: event.modifierFlags) {
            if !event.isARepeat { onKey?(key, selectedRow) }
        } else if UpNextKey.navigationKeyCodes.contains(event.keyCode) || forward == nil {
            super.keyDown(with: event)
        } else {
            forward?(event)
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let row = row(at: convert(event.locationInWindow, from: nil))
        return row < 0 ? nil : menuForRow?(row)
    }

    override func draggingExited(_ sender: (any NSDraggingInfo)?) {
        super.draggingExited(sender)
        onDragExit?()
    }
}

final class UpNextCellView: NSTableCellView {
    static let reuseIdentifier = NSUserInterfaceItemIdentifier("UpNextCell")

    private let handle = NSImageView()
    private let position = UpNextMaterial.label(size: 12, weight: .medium, color: UpNextMaterial.muted)
    private let stateIcon = NSImageView()
    private let title = UpNextMaterial.title()
    /// Under the title, when that does not say it.
    let reason = UpNextMaterial.label(size: 11, weight: .regular, color: UpNextMaterial.muted)
    private lazy var titleCenter = title.centerYAnchor.constraint(equalTo: centerYAnchor)
    let actions = TransportOverlay.iconButton("ellipsis", "Queue actions")
    private lazy var titleTrailing = title.trailingAnchor.constraint(equalTo: actions.leadingAnchor, constant: -4)
    private var retry: NSButton?
    var onActions: (() -> Void)?
    var onRetry: (() -> Void)?

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseIdentifier
        textField = title
        handle.image = UpNextMaterial.dragHandle()
        handle.contentTintColor = .tertiaryLabelColor
        handle.toolTip = "Drag to reorder"
        position.alignment = .center
        position.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        stateIcon.setAccessibilityElement(false)
        stateIcon.imageScaling = .scaleProportionallyDown
        actions.contentTintColor = UpNextMaterial.muted
        actions.target = self
        actions.action = #selector(actionsChosen)
        for view in [handle, position, stateIcon, title, reason, actions] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
            if view !== title, view !== reason { view.centerYAnchor.constraint(equalTo: centerYAnchor).isActive = true }
        }
        reason.lineBreakMode = .byTruncatingTail
        reason.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        NSLayoutConstraint.activate([
            titleCenter,
            reason.topAnchor.constraint(equalTo: title.bottomAnchor, constant: 1),
            reason.leadingAnchor.constraint(equalTo: title.leadingAnchor),
            reason.trailingAnchor.constraint(equalTo: title.trailingAnchor),
            handle.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            handle.widthAnchor.constraint(equalToConstant: 12),
            position.leadingAnchor.constraint(equalTo: handle.trailingAnchor, constant: 4),
            position.widthAnchor.constraint(equalToConstant: 30),
            stateIcon.centerXAnchor.constraint(equalTo: position.centerXAnchor),
            stateIcon.widthAnchor.constraint(equalToConstant: 24),
            stateIcon.heightAnchor.constraint(equalToConstant: 24),
            title.leadingAnchor.constraint(equalTo: position.trailingAnchor, constant: 6),
            titleTrailing,
            actions.widthAnchor.constraint(equalToConstant: 28),
            actions.heightAnchor.constraint(equalToConstant: 28),
            actions.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ row: UpNextRow) {
        onActions = nil
        onRetry = nil
        retry?.removeFromSuperview()
        retry = nil
        titleTrailing.isActive = row.unavailableReason == nil
        handle.isHidden = row.isCurrent
        position.stringValue = row.number
        position.isHidden = row.state != .upcoming || row.unavailableReason != nil
        stateIcon.isHidden = !position.isHidden
        title.stringValue = row.displayTitle
        title.font = .systemFont(ofSize: 13, weight: row.isCurrent ? .semibold : .medium)
        toolTip = row.toolTip
        reason.stringValue = row.reasonBesideTitle ?? ""
        reason.isHidden = row.reasonBesideTitle == nil
        titleCenter.constant = reason.isHidden ? 0 : -8
        title.maximumNumberOfLines = reason.isHidden ? 2 : 1 // a compact row has room for two lines in all
        if let reason = row.unavailableReason {
            stateIcon.contentTintColor = UpNextMaterial.muted
            stateIcon.image = UpNextMaterial.symbol("exclamationmark.triangle")
            stateIcon.toolTip = reason
            title.textColor = UpNextMaterial.ink
            setAccessibilityLabel([row.number, row.displayTitle, row.reasonBesideTitle].compactMap { $0 }.joined(separator: ", "))
            installRetry()
            return
        }
        stateIcon.contentTintColor = row.state == .behind ? UpNextMaterial.muted : UpNextMaterial.link
        stateIcon.image = switch row.state {
        case .current: UpNextMaterial.symbol("waveform", size: 17)
        case .next: UpNextMaterial.symbol("play.fill", size: 11)
        case .behind: UpNextMaterial.symbol("checkmark", size: 11)
        case .upcoming: nil
        }
        stateIcon.toolTip = row.isCurrent ? "Now playing" : row.state == .next ? "Next" : "Played"
        title.textColor = row.state == .behind ? UpNextMaterial.muted : UpNextMaterial.ink
        let state = row.state == .upcoming ? row.number : stateIcon.toolTip ?? ""
        setAccessibilityLabel([state, title.stringValue].filter { !$0.isEmpty }.joined(separator: ", "))
    }

    func showCurrentArtwork(_ poster: NSImage?) {
        stateIcon.contentTintColor = poster == nil ? UpNextMaterial.link : nil
        stateIcon.image = poster ?? UpNextMaterial.symbol("waveform", size: 17)
    }

    private func installRetry() {
        // A new control per binding lets us reject a delayed action from a
        // previous row, even when AppKit reuses this cell for another retry.
        let button = NSButton(title: "Retry", target: self, action: #selector(retryChosen(_:)))
        button.bezelStyle = .rounded
        button.controlSize = .small
        // The text takes the room that is left, however short it is.
        button.setContentHuggingPriority(.required, for: .horizontal)
        button.setContentCompressionResistancePriority(.required, for: .horizontal)
        button.translatesAutoresizingMaskIntoConstraints = false
        addSubview(button)
        NSLayoutConstraint.activate([
            title.trailingAnchor.constraint(equalTo: button.leadingAnchor, constant: -8),
            button.centerYAnchor.constraint(equalTo: centerYAnchor),
            button.trailingAnchor.constraint(equalTo: actions.leadingAnchor, constant: -8),
        ])
        retry = button
    }

    @objc private func retryChosen(_ sender: NSButton) {
        guard sender === retry else { return }
        onRetry?()
    }

    @objc private func actionsChosen() { onActions?() }
}

final class UpNextRowView: NSTableRowView {
    var isCurrent = false

    override func drawSelection(in dirtyRect: NSRect) {
        NSColor.labelColor.withAlphaComponent(0.09).setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 8, yRadius: 8).fill()
    }

    override func drawBackground(in dirtyRect: NSRect) {
        guard isCurrent else { return }
        UpNextMaterial.tint(0.12).setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 8, yRadius: 8).fill()
    }
}
