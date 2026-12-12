import AppKit

/// Native button semantics with the command surface's two-column treatment.
final class CommandPopoverRow: NSButton {
    private let hint: String
    private let checked: Bool
    private let leadingIcon = NSImageView()
    private let chevron = NSImageView()
    var symbol: NSImage? {
        didSet { if !checked { leadingIcon.image = symbol } }
    }
    private let onClick: () -> Void
    var keySelected = false { didSet { needsDisplay = true } }
    private var hovered = false { didSet { needsDisplay = true } }
    private var tracking: NSTrackingArea?

    init(title: String, hints: [ShortcutChord], checked: Bool, enabled: Bool, hasPage: Bool,
         accessibilityLabel: String?, onClick: @escaping () -> Void) {
        self.checked = checked
        self.onClick = onClick
        hint = hints.map(\.macOSHint).joined(separator: " / ")
        super.init(frame: .zero)
        self.title = title
        toolTip = title
        if checked { leadingIcon.image = NSImage(systemSymbolName: "checkmark", accessibilityDescription: nil) }
        if hasPage { chevron.image = NSImage(systemSymbolName: "chevron.right", accessibilityDescription: nil) }
        for icon in [leadingIcon, chevron] {
            icon.setAccessibilityElement(false)
            icon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: icon === chevron ? 10 : 13, weight: .medium)
            addSubview(icon)
        }
        isBordered = false
        isEnabled = enabled
        focusRingType = .none
        setButtonType(.momentaryPushIn)
        target = self
        action = #selector(clicked)
        setAccessibilityLabel(accessibilityLabel ?? title)
        if checked { setAccessibilityValue("Selected") }
        if !hints.isEmpty { setAccessibilityHelp(hints.map(\.label).joined(separator: " or ")) }
    }

    required init?(coder: NSCoder) { fatalError("Use init(title:hints:checked:enabled:hasPage:accessibilityLabel:onClick:)") }

    @objc private func clicked() { if isEnabled { onClick() } }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func layout() {
        super.layout()
        leadingIcon.frame = NSRect(x: 8, y: bounds.midY - 9, width: 18, height: 18)
        chevron.frame = NSRect(x: bounds.maxX - 20, y: bounds.midY - 7, width: 12, height: 14)
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        super.hitTest(point) == nil ? nil : self
    }

    override func draw(_ dirtyRect: NSRect) {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            let selected = isEnabled && (hovered || keySelected || isHighlighted || window?.firstResponder === self)
            if selected {
                NSColor.selectedContentBackgroundColor.setFill()
                NSBezierPath(roundedRect: bounds.insetBy(dx: 0, dy: 1), xRadius: 7, yRadius: 7).fill()
            }
            let ink: NSColor = !isEnabled ? .disabledControlTextColor : selected ? .selectedMenuItemTextColor : .labelColor
            let detail: NSColor = selected || !isEnabled ? ink : .secondaryLabelColor
            leadingIcon.contentTintColor = checked && !selected && isEnabled ? .controlAccentColor : ink
            chevron.contentTintColor = detail
            let keys = NSAttributedString(string: hint, attributes: [
                .font: NSFont.systemFont(ofSize: 12), .foregroundColor: detail,
            ])
            let right = bounds.maxX - (chevron.image == nil ? 10 : 26)
            let size = keys.size()
            keys.draw(at: NSPoint(x: right - size.width, y: bounds.midY - size.height / 2))
            drawLabel(title, color: ink, from: 32, to: right - size.width - (hint.isEmpty ? 0 : 10))
        }
    }

    private func drawLabel(_ text: String, color: NSColor, from left: CGFloat, to right: CGFloat) {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        let label = NSAttributedString(string: text, attributes: [
            .font: NSFont.systemFont(ofSize: 13), .foregroundColor: color, .paragraphStyle: style,
        ])
        let height = ceil(label.size().height)
        label.draw(with: CGRect(x: left, y: bounds.midY - height / 2, width: max(0, right - left), height: height),
                   options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
    }
}
