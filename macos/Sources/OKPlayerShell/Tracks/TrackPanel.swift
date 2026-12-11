import AppKit

/// A light switcher over video in either player appearance.
final class TrackPanel: PalettePanel {
    private let scroll = TrackPanelScrollView()
    private let contents = TrackPanelContents()
    private let title = NSTextField(labelWithString: "")
    private var hint: NSTextField?
    private var subtitleList = false
    private weak var reveal: NSView?
    private var alignedTop: CGFloat = 0
    private var preferredHeight: NSLayoutConstraint!
    private var projectedItems: [TrackMenuItem] = []
    private var choiceRows: [NSView] = []
    private lazy var titleRow = TrackLabelRow(title)
    private var adjustmentRows: [TrackAdjustmentRow] = []
    private let adjustmentDivider = PaletteSurface(fill: .borderSubtle)

    var onAction: ((TrackMenuAction) -> Void)?
    var choiceButtons: [TrackRowButton] { choiceRows.compactMap { $0 as? TrackRowButton } }
    var adjustmentValues: [String] { adjustmentRows.map(\.value.stringValue) }
    var adjustmentButtons: [TrackStepButton] { adjustmentRows.flatMap(\.buttons) }
    var showsEmptyAudio: Bool { projectedItems.first?.kind == .placeholder }

    init() {
        super.init(radius: 8)
        appearance = NSAppearance(named: .aqua)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        isHidden = true
        title.font = .systemFont(ofSize: 13, weight: .bold)
        title.textColor = PaletteRole.text.color
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.scrollerStyle = .overlay
        scroll.autohidesScrollers = true
        scroll.documentView = contents
        addSubview(scroll)
        preferredHeight = heightAnchor.constraint(equalToConstant: 40)
        preferredHeight.priority = .defaultHigh
        NSLayoutConstraint.activate([
            preferredHeight,
            widthAnchor.constraint(equalToConstant: 288),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func update(kind: TrackKind, tracks: TracksView?, subtitles: SubtitleSettingsView? = nil,
                secondaryGuardDisabled: Bool = false) {
        let heading = kind == .audio ? "Audio" : "Subtitles"
        let kindChanged = title.stringValue != heading
        subtitleList = kind == .subtitle
        scroll.alignsRows = subtitleList
        if subtitleList && hint == nil {
            let label = NSTextField(labelWithString: "Scroll for more")
            label.alignment = .center
            label.font = .systemFont(ofSize: 11, weight: .medium)
            label.textColor = PaletteRole.textMuted.color
            addSubview(label)
            hint = label
            NotificationCenter.default.addObserver(self, selector: #selector(finishScroll(_:)),
                                                   name: NSScrollView.didEndLiveScrollNotification, object: scroll)
        }
        title.stringValue = heading
        setAccessibilityLabel(heading)
        let items: [TrackMenuItem]
        let adjustments: [SubtitleAdjustment]
        if kind == .subtitle, let subtitles {
            items = TrackMenus.extendedSubtitleItems(subtitles, secondaryGuardDisabled: secondaryGuardDisabled)
            adjustments = TrackMenus.extendedAdjustments(subtitles)
        } else {
            items = TrackMenus.items(kind, tracks)
            adjustments = kind == .subtitle ? TrackMenus.adjustments(tracks) : []
        }
        let rebuild = projectedItems != items || adjustmentRows.count != adjustments.count || kindChanged
        let focused = (window?.firstResponder as? TrackPanelButton)?.trackAction
        if rebuild {
            projectedItems = items
            choiceRows = items.map(makeRow)
            adjustmentRows = adjustments.map { adjustment in
                TrackAdjustmentRow(adjustment) { [weak self] action in self?.onAction?(action) }
            }
            let rowHeights: [CGFloat] = items.map { item in
                switch item.kind {
                case .separator: return 1
                case .sectionHeader: return 22
                case .placeholder: return 36
                case .command: return item.detail == nil ? 36 : 46
                case .choice: return kind == .audio ? 54 : (item.detail == nil ? 40 : 48)
                }
            }
            var rows: [(NSView, CGFloat)] = [(titleRow, 24)] + Array(zip(choiceRows, rowHeights))
            if !adjustmentRows.isEmpty { rows.append((adjustmentDivider, 1)) }
            rows += adjustmentRows.map { ($0, 38) }
            contents.replaceRows(rows)
            preferredHeight.constant = min(contents.frame.height + 16, 460)
        }
        for (row, adjustment) in zip(adjustmentRows, adjustments) { row.update(adjustment) }
        if kindChanged || isHidden {
            reveal = subtitleList ? selectedRow : nil
            scroll.contentView.scroll(to: .zero)
            needsLayout = true
        } else if rebuild {
            if let focused { focus(buttons.first { $0.trackAction == focused } ?? selectedRow) }
            needsLayout = true
        }
    }

    private var selectedRow: TrackRowButton? {
        choiceButtons.first { $0.isEnabled && $0.state == .on } ?? choiceButtons.first(where: \.isEnabled)
    }

    private var buttons: [TrackPanelButton] {
        let rows: [TrackPanelButton] = choiceButtons
        return (rows + adjustmentButtons).filter(\.isEnabled)
    }

    private func focus(_ button: TrackPanelButton?) {
        guard let button else { return }
        button.refusesFirstResponder = false
        window?.makeFirstResponder(button)
        button.needsDisplay = true
        reveal = button
        needsLayout = true
    }

    func handleKey(_ press: KeyPress) -> Bool {
        let tab = press.key == "Tab"
        guard press.modifiers == ShortcutModifiers(shift: tab && press.modifiers.shift) else { return false }
        let checked = selectedRow
        let current = (window?.firstResponder as? TrackPanelButton) ?? checked
        if press.key == "Return" || press.key == "KP_Enter" {
            if !press.isRepeat { current?.performClick(nil) }
            return true
        }
        guard tab || ["Up", "Down", "Left", "Right"].contains(press.key) else { return false }
        // The radio list is one Tab stop. Arrows visit each enabled choice.
        let stops = buttons.filter { !tab || $0 is TrackStepButton || $0 === checked }
        guard !stops.isEmpty else { return true }
        let index = stops.firstIndex { $0 === current } ?? 0
        let back = press.modifiers.shift || press.key == "Up" || press.key == "Left"
        focus(stops[(index + (back ? -1 : 1) + stops.count) % stops.count])
        return true
    }

    private func makeRow(_ item: TrackMenuItem) -> NSView {
        switch item.kind {
        case .separator:
            return PaletteSurface(fill: .borderSubtle)
        case .sectionHeader:
            let label = NSTextField(labelWithString: item.title.uppercased())
            label.font = .systemFont(ofSize: 10.5, weight: .semibold)
            label.textColor = PaletteRole.textMuted.color
            return TrackLabelRow(label)
        case .placeholder:
            let label = NSTextField(labelWithString: item.title)
            label.font = .systemFont(ofSize: 12)
            label.textColor = PaletteRole.textMuted.color
            return TrackLabelRow(label)
        case .choice, .command:
            guard let action = item.action else { return NSView() }
            return TrackRowButton(item: item, action: action) { [weak self] action in self?.onAction?(action) }
        }
    }

    @objc private func finishScroll(_ notification: Notification) {
        if subtitleList { needsLayout = true }
    }

    override func layout() {
        super.layout()
        let inset = bounds.insetBy(dx: 8, dy: 8)
        guard inset.width > 0, inset.height > 0 else { return }
        let overflow = subtitleList && contents.frame.height > inset.height
        hint?.isHidden = !overflow
        hint?.frame = NSRect(x: inset.minX, y: inset.minY, width: inset.width, height: 16)
        let visible = scroll.documentVisibleRect
        var viewport = inset
        var origin = visible.minY
        if overflow {
            let room = max(0, inset.height - 16)
            if visible.maxY >= contents.frame.height { origin = contents.frame.height }
            if reveal == nil && visible.height > room {
                reveal = (window?.firstResponder as? TrackPanelButton) ?? selectedRow
            }
            let fit = contents.fit(height: room, top: origin, previousTop: alignedTop, revealing: reveal)
            viewport.size.height = fit.height
            viewport.origin.y = inset.maxY - fit.height
            origin = fit.top
        }
        reveal = nil
        alignedTop = origin
        scroll.frame = viewport
        contents.setFrameSize(NSSize(width: scroll.contentSize.width, height: contents.frame.height))
        scroll.contentView.scroll(to: NSPoint(x: 0, y: origin))
        scroll.reflectScrolledClipView(scroll.contentView)
    }
}

private final class TrackPanelScrollView: NSScrollView {
    var alignsRows = false
    private lazy var wheelIdle = MainQueueHideTimer()

    override func scrollWheel(with event: NSEvent) {
        super.scrollWheel(with: event)
        guard alignsRows else { return }
        // Phase-less wheels can send many precise deltas for one gesture.
        // Align once after the burst. AppKit signals the end of phased gestures.
        if event.phase.isEmpty && event.momentumPhase.isEmpty {
            wheelIdle.schedule(after: 0.15) { [weak self] in
                guard let self, self.alignsRows else { return }
                self.superview?.needsLayout = true
            }
        } else {
            wheelIdle.cancel()
        }
    }
}

private final class TrackPanelContents: NSView {
    private var rows: [(NSView, CGFloat)] = []
    private var groups: [(row: NSView, top: CGFloat, bottom: CGFloat)] = []
    override var isFlipped: Bool { true }

    func replaceRows(_ rows: [(NSView, CGFloat)]) {
        subviews.forEach { $0.removeFromSuperview() }
        self.rows = rows
        groups.removeAll()
        var top: CGFloat = 0
        var y: CGFloat = 0
        for (row, height) in rows {
            addSubview(row)
            y += height
            // A heading and divider belong to the choice that follows them.
            if row is TrackRowButton || row is TrackAdjustmentRow {
                groups.append((row, top, y))
                top = y + 2
            }
            y += 2
        }
        setFrameSize(NSSize(width: frame.width, height: y - 2))
        needsLayout = true
    }

    func fit(height: CGFloat, top: CGFloat, previousTop: CGFloat, revealing target: NSView?) -> (top: CGFloat, height: CGFloat) {
        guard !groups.isEmpty else { return (0, height) }
        var first = groups.lastIndex { $0.top <= top } ?? 0
        if let target, let index = groups.firstIndex(where: { target === $0.row || target.isDescendant(of: $0.row) }) {
            first = min(index, first)
            while first < index && groups[index].bottom - groups[first].top > height { first += 1 }
        } else if top > previousTop && groups[first].top == previousTop && first + 1 < groups.count {
            // Even a short downward scroll should advance past the current row.
            first += 1
        }
        var last = first
        while last + 1 < groups.count && groups[last + 1].bottom - groups[first].top <= height { last += 1 }
        if last == groups.count - 1 {
            while first > 0 && groups[last].bottom - groups[first - 1].top <= height { first -= 1 }
        }
        return (groups[first].top, min(height, groups[last].bottom - groups[first].top))
    }

    override func layout() {
        super.layout()
        var y: CGFloat = 0
        for (row, height) in rows {
            let inset: CGFloat = row is TrackRowButton ? 0 : 6
            row.frame = NSRect(x: inset, y: y, width: max(0, bounds.width - 2 * inset), height: height)
            y += height + 2
        }
    }
}

private final class TrackLabelRow: NSView {
    init(_ label: NSTextField) {
        super.init(frame: .zero)
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init(_:)") }
}

class TrackPanelButton: NSButton {
    let trackAction: TrackMenuAction

    init(trackAction: TrackMenuAction) {
        self.trackAction = trackAction
        super.init(frame: .zero)
        refusesFirstResponder = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(trackAction:)") }

    override var acceptsFirstResponder: Bool { isEnabled && !refusesFirstResponder }
    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        refusesFirstResponder = true
        needsDisplay = true
        return true
    }
}

final class TrackRowButton: TrackPanelButton {
    private let item: TrackMenuItem
    private let onAction: (TrackMenuAction) -> Void
    private var hovering = false

    init(item: TrackMenuItem, action: TrackMenuAction, onAction: @escaping (TrackMenuAction) -> Void) {
        self.item = item
        self.onAction = onAction
        super.init(trackAction: action)
        isBordered = false
        setButtonType(.momentaryPushIn)
        title = item.title
        isEnabled = item.enabled
        toolTip = item.title
        target = self
        self.action = #selector(activate)
        setAccessibilityLabel(item.title)
        if item.kind == .choice {
            state = item.checked ? .on : .off
            setAccessibilityRole(.radioButton)
            setAccessibilityValue(NSNumber(value: item.checked))
        }
    }

    required init?(coder: NSCoder) { fatalError("Use init(item:action:onAction:)") }

    @objc private func activate() { onAction(trackAction) }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                       owner: self))
    }

    override func mouseEntered(with event: NSEvent) { hovering = true; needsDisplay = true }
    override func mouseExited(with event: NSEvent) { hovering = false; needsDisplay = true }

    override func draw(_ dirtyRect: NSRect) {
        let background = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 4, yRadius: 4)
        let selected = item.checked && isEnabled
        if selected {
            PaletteRole.accent.color.withAlphaComponent(0.12).setFill()
            background.fill()
            PaletteRole.accent.color.withAlphaComponent(0.28).setStroke()
            background.stroke()
        }
        if isEnabled && (hovering || isHighlighted) {
            NSColor.black.withAlphaComponent(isHighlighted ? 0.09 : 0.055).setFill()
            background.fill()
        }
        if window?.firstResponder === self {
            PaletteRole.focus.color.setStroke()
            background.lineWidth = 2
            background.stroke()
        }

        let color = selected ? PaletteRole.link.color : PaletteRole.text.color
        let textColor = color.withAlphaComponent(isEnabled ? 1 : 0.38)
        let y = bounds.midY
        let path = NSBezierPath()
        if item.kind == .command {
            if case .addSubtitle = item.action {
                path.move(to: NSPoint(x: 10, y: y))
                path.line(to: NSPoint(x: 20, y: y))
                path.move(to: NSPoint(x: 15, y: y - 5))
                path.line(to: NSPoint(x: 15, y: y + 5))
            } else {
                let up: CGFloat = isFlipped ? -1 : 1
                path.move(to: NSPoint(x: 13, y: y - 3.5 * up))
                path.line(to: NSPoint(x: 17, y: y))
                path.line(to: NSPoint(x: 13, y: y + 3.5 * up))
            }
        } else if selected {
            let up: CGFloat = isFlipped ? -1 : 1
            path.move(to: NSPoint(x: 10, y: y))
            path.line(to: NSPoint(x: 13, y: y - 3 * up))
            path.line(to: NSPoint(x: 20, y: y + 4 * up))
        }
        path.lineWidth = 1.5
        path.lineCapStyle = .round
        path.lineJoinStyle = .round
        textColor.setStroke()
        path.stroke()

        let detail = item.detail
        let suffix = detail.map { " · \($0)" }
        let name = suffix.flatMap { title.hasSuffix($0) ? String(title.dropLast($0.count)) : nil } ?? title
        let offset: CGFloat = isFlipped ? -7 : 7
        drawLine(name, y: y + (detail == nil ? 0 : offset),
                 font: .systemFont(ofSize: 12, weight: selected ? .semibold : .regular), color: textColor)
        if let detail {
            drawLine(detail, y: y - offset, font: .systemFont(ofSize: 10.5), color: PaletteRole.textMuted.color)
        }
    }

    private func drawLine(_ text: String, y: CGFloat, font: NSFont, color: NSColor) {
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineBreakMode = title.hasSuffix(" · External") ? .byTruncatingMiddle : .byTruncatingTail
        (text as NSString).draw(in: NSRect(x: 30, y: y - 8, width: max(0, bounds.width - 38), height: 16),
                                withAttributes: [.font: font, .foregroundColor: color, .paragraphStyle: paragraph])
    }
}

final class TrackAdjustmentRow: NSStackView {
    let value = NSTextField(labelWithString: "")
    private(set) var buttons: [TrackStepButton] = []
    private let onAction: (TrackMenuAction) -> Void

    init(_ adjustment: SubtitleAdjustment, onAction: @escaping (TrackMenuAction) -> Void) {
        self.onAction = onAction
        super.init(frame: .zero)
        orientation = .horizontal
        alignment = .centerY
        distribution = .fill
        spacing = 2
        let title = NSTextField(labelWithString: adjustment.title)
        title.font = .systemFont(ofSize: 12)
        title.textColor = PaletteRole.textMuted.color
        title.setContentHuggingPriority(.defaultLow, for: .horizontal)
        value.font = .monospacedDigitSystemFont(ofSize: 11, weight: .semibold)
        value.textColor = PaletteRole.link.color
        value.alignment = .right
        value.setContentHuggingPriority(.required, for: .horizontal)
        addArrangedSubview(title)
        addArrangedSubview(value)
        buttons = [
            step("minus", adjustment.decreaseHelp, adjustment.decrease),
            step("arrow.counterclockwise", "Reset subtitle \(adjustment.title.lowercased())", adjustment.reset),
            step("plus", adjustment.increaseHelp, adjustment.increase),
        ]
        buttons.forEach(addArrangedSubview)
    }

    required init?(coder: NSCoder) { fatalError("Use init(_:onAction:)") }

    func update(_ adjustment: SubtitleAdjustment) {
        value.stringValue = adjustment.value
        value.setAccessibilityLabel("\(adjustment.title), \(adjustment.value)")
        buttons.forEach { $0.isEnabled = adjustment.enabled }
    }

    private func step(_ symbol: String, _ help: String, _ action: TrackMenuAction) -> TrackStepButton {
        let button = TrackStepButton(trackAction: action)
        button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: help)
        button.target = self
        button.action = #selector(activate(_:))
        button.isBordered = false
        button.contentTintColor = PaletteRole.textMuted.color
        button.toolTip = help
        button.setAccessibilityLabel(help)
        button.widthAnchor.constraint(equalToConstant: 28).isActive = true
        button.heightAnchor.constraint(equalToConstant: 28).isActive = true
        return button
    }

    @objc private func activate(_ sender: TrackStepButton) { onAction(sender.trackAction) }
}

final class TrackStepButton: TrackPanelButton {}
