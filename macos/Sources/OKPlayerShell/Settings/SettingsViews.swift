import AppKit

enum SettingsStyle {
    // The backdrop is quieter than both the selected sidebar item and the forms.
    // Resolve both colours in the window (Light can override a dark desktop).
    static let canvas = NSColor(name: nil) { appearance in
        let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        return Riviera.enabled ? Riviera.color(.canvas, dark: dark) : .fromSRGB(dark ? 0x191A1D : 0xF6F7F9)
    }

    static func group() -> PalettePanel {
        let paper = NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            return Riviera.enabled ? Riviera.color(.surface, dark: dark) : .fromSRGB(dark ? 0x26272B : 0xFFFFFF)
        }
        return PalettePanel(fill: paper, border: NSColor.labelColor.withAlphaComponent(0.075), radius: 15)
    }

    static func heading(_ title: String, size: CGFloat = 15) -> NSTextField {
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: size, weight: .semibold)
        label.textColor = .labelColor
        return label
    }

    static func column(_ rows: [NSView], in parent: NSView, inset: CGFloat = 0,
                       spacing: CGFloat = 14) {
        let stack = NSStackView(views: rows)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = spacing
        stack.translatesAutoresizingMaskIntoConstraints = false
        parent.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: parent.leadingAnchor, constant: inset),
            stack.trailingAnchor.constraint(equalTo: parent.trailingAnchor, constant: -inset),
            stack.topAnchor.constraint(equalTo: parent.topAnchor, constant: inset),
            stack.bottomAnchor.constraint(equalTo: parent.bottomAnchor, constant: -inset),
        ])
        for row in rows { row.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true }
    }

    static func form(_ rows: [NSView], spacing: CGFloat = 14) -> NSView {
        let panel = group()
        column(rows, in: panel, inset: 17, spacing: spacing)
        return panel
    }

    static func divider() -> NSBox {
        let line = NSBox()
        line.boxType = .separator
        line.heightAnchor.constraint(equalToConstant: 1).isActive = true
        return line
    }

    /// Each form row gets the remaining width for wrapping notes, while
    /// controls stay at their natural size and share a trailing edge.
    static func row(_ labels: [NSView], control: NSView) -> NSStackView {
        let text = NSStackView(views: labels)
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 4
        if let main = labels.first as? NSTextField, main.font?.pointSize == 13 {
            main.font = .systemFont(ofSize: 13, weight: .medium)
        }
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
    private var pointerArea: NSTrackingArea?
    private var hovered = false { didSet { needsDisplay = true } }

    init(destination: SettingsDestination, label: String) {
        page = destination.id
        symbol = NSImage(systemSymbolName: destination.id.symbol, accessibilityDescription: nil)
        super.init(frame: .zero)
        title = label
        setButtonType(.onOff)
        isBordered = false
        focusRingType = .exterior
        setAccessibilityRole(.radioButton)
        setAccessibilityLabel(label)
        heightAnchor.constraint(equalToConstant: page == .about ? 38 : 31).isActive = true
    }

    required init?(coder: NSCoder) { fatalError("Use init(destination:label:)") }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func accessibilityPerformPress() -> Bool {
        guard isEnabled, !isHiddenOrHasHiddenAncestor, action != nil else { return false }
        performClick(nil)
        return true
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let pointerArea { removeTrackingArea(pointerArea) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: self, userInfo: nil)
        pointerArea = area
        addTrackingArea(area)
        hovered = false
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func draw(_ dirtyRect: NSRect) {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            let selected = state == .on
            let accent = Riviera.enabled ? PaletteRole.accent.color : NSColor.controlAccentColor
            if selected || isHighlighted || hovered {
                let fill = selected ? accent.withAlphaComponent(0.18)
                                    : NSColor.labelColor.withAlphaComponent(isHighlighted ? 0.12 : 0.055)
                let shape = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 10, yRadius: 10)
                fill.setFill()
                shape.fill()
                if selected && NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast {
                    accent.setStroke()
                    shape.stroke()
                }
            }
            let color = NSColor.labelColor
            let config = NSImage.SymbolConfiguration(pointSize: 14, weight: selected ? .semibold : .medium)
                .applying(NSImage.SymbolConfiguration(paletteColors: [selected ? accent : page.tint]))
            if let glyph = symbol?.withSymbolConfiguration(config) {
                let origin = NSPoint(x: 21 - glyph.size.width / 2, y: bounds.midY - glyph.size.height / 2)
                glyph.draw(in: NSRect(origin: origin, size: glyph.size), from: .zero, operation: .sourceOver,
                           fraction: 1, respectFlipped: true, hints: nil)
            }
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineBreakMode = .byTruncatingTail
            let text = NSAttributedString(string: title, attributes: [
                .font: NSFont.systemFont(ofSize: 13, weight: selected ? .semibold : .regular),
                .foregroundColor: color, .paragraphStyle: paragraph
            ])
            text.draw(in: NSRect(x: 39, y: bounds.midY - text.size().height / 2,
                                 width: max(0, bounds.width - 47), height: text.size().height))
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

extension Notification.Name {
    static let okPlayerLightVariantChanged = Notification.Name("OKPlayerLightVariantChanged")
}

extension AppearanceTheme {
    func paletteName(azure: Bool) -> String {
        switch self {
        case .light: return azure ? "Azure Light" : "Riviera"
        case .dark: return "Scope"
        case .auto: return "Auto"
        }
    }
}

/// Presentation names stay local. Commands and saved profiles use Light, Dark and Auto.
final class SettingsThemePicker: NSControl {
    private struct Option: Equatable {
        let theme: AppearanceTheme
        var azure = false
    }
    private let options: [Option]
    let namedThemes: Bool
    let choices: [NSButton]
    private(set) var selection: AppearanceTheme = .auto
    private(set) var azure = false

    func show(_ theme: AppearanceTheme, azure: Bool) {
        selection = theme
        self.azure = namedThemes && azure
        let selected = Option(theme: theme, azure: theme == .light && self.azure)
        for (option, button) in zip(options, choices) {
            button.state = option == selected ? .on : .off
        }
    }

    init(namedThemes: Bool) {
        self.namedThemes = namedThemes
        options = AppearanceTheme.allCases.flatMap { theme -> [Option] in
            if namedThemes && theme == .light { return [Option(theme: .light), Option(theme: .light, azure: true)] }
            return [Option(theme: theme)]
        }
        choices = options.map { option in
            let title = namedThemes ? option.theme.paletteName(azure: option.azure) : option.theme.rawValue.capitalized
            return NSButton(title: title, target: nil, action: nil)
        }
        super.init(frame: .zero)
        setAccessibilityElement(false)
        let previewWidth: CGFloat = namedThemes ? 76 : 68
        for (option, button) in zip(options, choices) {
            let theme = option.theme
            button.target = self
            button.action = #selector(choose(_:))
            button.isBordered = false
            button.setButtonType(.toggle)
            button.alternateTitle = button.title
            button.setAccessibilityRole(.radioButton)
            let label = namedThemes && theme != .auto && !option.azure
                ? "\(button.title) (\(theme.rawValue.capitalized))" : button.title
            button.setAccessibilityLabel(label)
            button.toolTip = label
            button.imagePosition = .imageAbove
            button.image = Self.preview(option, selected: false, namedThemes: namedThemes)
            button.alternateImage = Self.preview(option, selected: true, namedThemes: namedThemes)
            button.font = .systemFont(ofSize: 12)
            button.widthAnchor.constraint(equalToConstant: previewWidth).isActive = true
            button.heightAnchor.constraint(equalToConstant: 72).isActive = true
        }
        let row = NSStackView(views: choices)
        row.spacing = 6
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

    required init?(coder: NSCoder) { fatalError("Use init(namedThemes:)") }

    func button(for theme: AppearanceTheme) -> NSButton? {
        let choice = Option(theme: theme, azure: theme == .light && azure)
        return zip(options, choices).first { $0.0 == choice }?.1
    }

    @objc private func choose(_ sender: NSButton) {
        guard let index = choices.firstIndex(of: sender) else { return }
        let option = options[index]
        show(option.theme, azure: option.theme == .light ? option.azure : azure)
        if let action { sendAction(action, to: target) }
    }

    private static func preview(_ option: Option, selected: Bool, namedThemes: Bool) -> NSImage {
        NSImage(size: NSSize(width: 64, height: 48), flipped: true) { bounds in
            let theme = option.theme
            let well = NSBezierPath(roundedRect: bounds.insetBy(dx: 4, dy: 4), xRadius: 10, yRadius: 10)
            let background = namedThemes && theme != .auto
                ? Riviera.color(.surfaceRaised, dark: theme == .dark, azure: option.azure)
                : NSColor.labelColor.withAlphaComponent(0.055)
            background.setFill()
            well.fill()
            let symbol: String
            let tint: NSColor
            switch theme {
            case .light:
                symbol = option.azure ? "cloud.sun.fill" : "sun.max.fill"
                tint = namedThemes ? Riviera.color(.accent, dark: false, azure: option.azure) : .systemOrange
            case .dark: symbol = "moon.stars.fill"; tint = namedThemes ? Riviera.color(.accent, dark: true) : .systemIndigo
            case .auto: symbol = "circle.lefthalf.filled"; tint = .labelColor
            }
            let config = NSImage.SymbolConfiguration(pointSize: 20, weight: .regular)
                .applying(NSImage.SymbolConfiguration(paletteColors: [tint]))
            if let image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?.withSymbolConfiguration(config) {
                let origin = NSPoint(x: bounds.midX - image.size.width / 2, y: bounds.midY - image.size.height / 2)
                image.draw(in: NSRect(origin: origin, size: image.size), from: .zero,
                           operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
            }
            if selected {
                (namedThemes && theme != .auto ? tint : NSColor.controlAccentColor).setStroke()
                well.lineWidth = 2
                well.stroke()
            }
            return true
        }
    }
}
