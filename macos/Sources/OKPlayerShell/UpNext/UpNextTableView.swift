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
    private let lane = UpNextMaterial.label(size: 11, weight: .medium, color: UpNextMaterial.muted)
    private let title = UpNextMaterial.title()
    let actions = TransportOverlay.iconButton("ellipsis", "Queue actions")
    var onActions: (() -> Void)?

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseIdentifier
        textField = title
        handle.image = UpNextMaterial.dragHandle()
        handle.contentTintColor = .tertiaryLabelColor
        handle.toolTip = "Drag to reorder"
        lane.alignment = .center
        actions.contentTintColor = UpNextMaterial.muted
        actions.target = self
        actions.action = #selector(actionsChosen)
        for view in [handle, lane, title, actions] as [NSView] {
            view.translatesAutoresizingMaskIntoConstraints = false
            addSubview(view)
            view.centerYAnchor.constraint(equalTo: centerYAnchor).isActive = true
        }
        NSLayoutConstraint.activate([
            handle.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            handle.widthAnchor.constraint(equalToConstant: 12),
            lane.leadingAnchor.constraint(equalTo: handle.trailingAnchor, constant: 4),
            lane.widthAnchor.constraint(equalToConstant: 32),
            title.leadingAnchor.constraint(equalTo: lane.trailingAnchor, constant: 8),
            title.trailingAnchor.constraint(equalTo: actions.leadingAnchor, constant: -4),
            actions.widthAnchor.constraint(equalToConstant: 28),
            actions.heightAnchor.constraint(equalToConstant: 28),
            actions.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func show(_ row: UpNextRow) {
        handle.isHidden = row.isCurrent
        switch row.state {
        case .current: lane.stringValue = "Now"
        case .next: lane.stringValue = "Next"
        case .behind: lane.stringValue = "✓"
        case .upcoming: lane.stringValue = row.number
        }
        lane.textColor = row.isCurrent || row.state == .next ? UpNextMaterial.link : UpNextMaterial.muted
        title.stringValue = row.title
        title.font = .systemFont(ofSize: 13, weight: row.isCurrent ? .semibold : .regular)
        title.textColor = row.state == .behind ? UpNextMaterial.muted : UpNextMaterial.ink
        toolTip = row.location
        let state = row.state == .current ? "Now playing" : row.state == .next ? "Next" : ""
        setAccessibilityLabel([state, row.title].filter { !$0.isEmpty }.joined(separator: ", "))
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
