import AppKit

enum SettingsStyle {
    static func group() -> PalettePanel {
        PalettePanel(fill: .controlBackgroundColor, border: NSColor.labelColor.withAlphaComponent(0.08), radius: 12)
    }

    static func heading(_ title: String, size: CGFloat = 13) -> NSTextField {
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: size, weight: .semibold)
        label.textColor = .labelColor
        return label
    }

    static func divider() -> NSBox {
        let line = NSBox()
        line.boxType = .separator
        return line
    }

    /// Each form row gets the remaining width for wrapping notes, while
    /// controls stay at their natural size and share a trailing edge.
    static func row(_ labels: [NSView], control: NSView) -> NSStackView {
        let text = NSStackView(views: labels)
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 3
        for label in labels {
            label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            label.widthAnchor.constraint(equalTo: text.widthAnchor).isActive = true
        }
        text.setContentHuggingPriority(.defaultLow, for: .horizontal)
        text.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        // A popup can have an explicit minimum wider than its current title.
        control.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        let row = NSStackView(views: [text, control])
        // The default gravity areas keep both views together at the leading edge.
        row.distribution = .fill
        row.spacing = 14
        row.alignment = .centerY
        control.trailingAnchor.constraint(equalTo: row.trailingAnchor).isActive = true
        return row
    }
}

final class SettingsRailButton: NSButton {
    let page: SettingsPage
    private let symbol: NSImage?

    init(destination: SettingsDestination, label: String) {
        page = destination.id
        symbol = NSImage(systemSymbolName: destination.id.symbol, accessibilityDescription: nil)
        super.init(frame: .zero)
        title = label
        setButtonType(.onOff)
        isBordered = false
        focusRingType = .exterior
        setAccessibilityRole(.radioButton)
        heightAnchor.constraint(equalToConstant: 32).isActive = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(destination:label:)") }

    override func draw(_ dirtyRect: NSRect) {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            let selected = state == .on
            if selected || isHighlighted {
                (selected ? NSColor.selectedContentBackgroundColor : .unemphasizedSelectedContentBackgroundColor).setFill()
                NSBezierPath(roundedRect: bounds, xRadius: 8, yRadius: 8).fill()
            }
            let color: NSColor = selected ? .alternateSelectedControlTextColor : .labelColor
            let config = NSImage.SymbolConfiguration(pointSize: 13, weight: .medium)
                .applying(NSImage.SymbolConfiguration(paletteColors: [selected ? color : .secondaryLabelColor]))
            if let glyph = symbol?.withSymbolConfiguration(config) {
                let origin = NSPoint(x: 19 - glyph.size.width / 2, y: bounds.midY - glyph.size.height / 2)
                glyph.draw(in: NSRect(origin: origin, size: glyph.size), from: .zero, operation: .sourceOver,
                           fraction: 1, respectFlipped: true, hints: nil)
            }
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineBreakMode = .byTruncatingTail
            let text = NSAttributedString(string: title, attributes: [
                .font: NSFont.systemFont(ofSize: 13, weight: selected ? .medium : .regular),
                .foregroundColor: color, .paragraphStyle: paragraph
            ])
            text.draw(in: NSRect(x: 36, y: bounds.midY - text.size().height / 2,
                                 width: max(0, bounds.width - 46), height: text.size().height))
        }
    }

    override func drawFocusRingMask() {
        NSBezierPath(roundedRect: bounds.insetBy(dx: 2, dy: 2), xRadius: 6, yRadius: 6).fill()
    }

    override var focusRingMaskBounds: NSRect { bounds }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }
}

final class SettingsScrollView: NSScrollView {
    private final class Document: NSView {
        override var isFlipped: Bool { true }
    }

    let list = NSStackView()

    init() {
        super.init(frame: .zero)
        drawsBackground = false
        hasVerticalScroller = true
        scrollerStyle = .overlay
        verticalScrollElasticity = .none
        let document = Document()
        document.translatesAutoresizingMaskIntoConstraints = false
        documentView = document
        list.translatesAutoresizingMaskIntoConstraints = false
        list.orientation = .vertical
        list.alignment = .leading
        document.addSubview(list)
        NSLayoutConstraint.activate([
            document.widthAnchor.constraint(equalTo: contentView.widthAnchor),
            list.leadingAnchor.constraint(equalTo: document.leadingAnchor),
            list.trailingAnchor.constraint(equalTo: document.trailingAnchor),
            list.topAnchor.constraint(equalTo: document.topAnchor),
            list.bottomAnchor.constraint(equalTo: document.bottomAnchor)
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func setRows(_ rows: [NSView]) {
        for view in list.arrangedSubviews { view.removeFromSuperview() }
        for row in rows {
            list.addArrangedSubview(row)
            let insets = list.edgeInsets
            row.widthAnchor.constraint(equalTo: list.widthAnchor, constant: -(insets.left + insets.right)).isActive = true
        }
        contentView.scroll(to: .zero)
        reflectScrolledClipView(contentView)
    }
}

/// Two focusable previews share one selection. A legacy dark profile has no
/// selected button until the user explicitly chooses Light or Auto.
final class SettingsThemePicker: NSControl {
    private let choices = [NSButton(title: "Light", target: nil, action: nil),
                           NSButton(title: "Auto", target: nil, action: nil)]
    var selectedSegment = -1 {
        didSet {
            for (index, button) in choices.enumerated() {
                button.state = index == selectedSegment ? .on : .off
            }
        }
    }

    init() {
        super.init(frame: .zero)
        setAccessibilityElement(false)
        let previewWidth: CGFloat = 102
        for (index, button) in choices.enumerated() {
            button.target = self
            button.action = #selector(choose(_:))
            button.isBordered = false
            button.setButtonType(.toggle)
            button.alternateTitle = button.title
            button.setAccessibilityRole(.radioButton)
            button.setAccessibilityLabel(button.title)
            button.imagePosition = .imageAbove
            button.image = Self.preview(auto: index == 1, selected: false)
            button.alternateImage = Self.preview(auto: index == 1, selected: true)
            button.font = .systemFont(ofSize: 12)
            button.widthAnchor.constraint(equalToConstant: previewWidth).isActive = true
            button.heightAnchor.constraint(equalToConstant: 88).isActive = true
        }
        let row = NSStackView(views: choices)
        row.spacing = 10
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        // NSControl has no intrinsic width here. Without this constraint the
        // inner stack absorbs the free space and crowds out the theme note.
        let count = CGFloat(choices.count)
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: previewWidth * count + row.spacing * (count - 1)),
            row.leadingAnchor.constraint(equalTo: leadingAnchor),
            row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.topAnchor.constraint(equalTo: topAnchor),
            row.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    @objc private func choose(_ sender: NSButton) {
        guard let index = choices.firstIndex(of: sender) else { return }
        selectedSegment = index
        if let action { sendAction(action, to: target) }
    }

    /// A miniature of Continue watching. Auto shows the same shelf split across
    /// both appearances, without reading any titles or frames from history.
    private static func preview(auto: Bool, selected: Bool) -> NSImage {
        NSImage(size: NSSize(width: 98, height: 66), flipped: true) { bounds in
            let window = NSBezierPath(roundedRect: bounds.insetBy(dx: 5, dy: 5), xRadius: 6, yRadius: 6)
            for dark in (auto ? [false, true] : [false]) {
                NSGraphicsContext.saveGraphicsState()
                if dark { NSBezierPath(rect: bounds.divided(atDistance: 49, from: .maxXEdge).slice).addClip() }
                NSColor.fromSRGB(dark ? PaletteRole.canvas.srgb.dark : PaletteRole.canvas.srgb.light).setFill()
                window.fill()
                let ink = NSColor.fromSRGB(dark ? PaletteRole.text.srgb.dark : PaletteRole.text.srgb.light)
                ink.withAlphaComponent(0.35).setFill()
                for x: CGFloat in [10, 14, 18] {
                    NSBezierPath(ovalIn: NSRect(x: x, y: 10, width: 2, height: 2)).fill()
                }
                ink.withAlphaComponent(0.7).setFill()
                let lines: [(CGFloat, CGFloat, CGFloat)] = [(12, 17, 32), (12, 49, 23), (74, 27, 12), (74, 40, 9)]
                for (x, y, width) in lines {
                    NSBezierPath(roundedRect: NSRect(x: x, y: y, width: width, height: 2), xRadius: 1, yRadius: 1).fill()
                }
                let gradient = NSGradient(starting: .fromSRGB(0x3271CA), ending: .fromSRGB(0x8BC7EE))
                for rect in [NSRect(x: 12, y: 23, width: 40, height: 23),
                             NSRect(x: 56, y: 23, width: 15, height: 10),
                             NSRect(x: 56, y: 36, width: 15, height: 10)] {
                    gradient?.draw(in: NSBezierPath(roundedRect: rect, xRadius: 2, yRadius: 2), angle: 45)
                }
                NSGraphicsContext.restoreGraphicsState()
            }
            NSColor.separatorColor.setStroke()
            window.stroke()
            if selected {
                NSColor.controlAccentColor.setStroke()
                let ring = NSBezierPath(roundedRect: bounds.insetBy(dx: 1.5, dy: 1.5), xRadius: 9, yRadius: 9)
                ring.lineWidth = 2.5
                ring.stroke()
            }
            return true
        }
    }
}
