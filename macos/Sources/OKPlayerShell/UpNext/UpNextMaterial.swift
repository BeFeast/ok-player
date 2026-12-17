import AppKit

/// Shared by the two lists, whether the panel is above video or in the music window.
enum UpNextMaterial {
    static let ink = NSColor.labelColor
    static let muted = NSColor.secondaryLabelColor
    static let accent = Riviera.enabled ? PaletteRole.accent.color : NSColor.controlAccentColor
    static let link = PaletteRole.link.color

    static func tint(_ opacity: CGFloat) -> NSColor { accent.withAlphaComponent(opacity) }

    static func label(_ text: String = "", size: CGFloat, weight: NSFont.Weight = .regular,
                      color: NSColor = ink) -> NSTextField {
        let label = NSTextField(labelWithString: text)
        label.font = .systemFont(ofSize: size, weight: weight)
        label.textColor = color
        label.lineBreakMode = .byTruncatingTail
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return label
    }

    static func title(_ text: String = "", weight: NSFont.Weight = .regular) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: 13, weight: weight)
        label.textColor = ink
        label.maximumNumberOfLines = 2
        label.cell?.truncatesLastVisibleLine = true
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return label
    }

    static func symbol(_ name: String, size: CGFloat = 13) -> NSImage? {
        NSImage(systemSymbolName: name, accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: size, weight: .medium))
    }

    static func dragHandle() -> NSImage {
        let size = NSSize(width: 12, height: 15)
        let image = NSImage(size: size, flipped: false) { bounds in
            NSColor.black.setFill()
            for offset: CGFloat in [-2, 2] {
                let x = bounds.midX + offset
                for row in -1...1 {
                    let y = bounds.midY + CGFloat(row) * 5
                    NSBezierPath(ovalIn: NSRect(x: x - 1, y: y - 1, width: 2, height: 2)).fill()
                }
            }
            return true
        }
        image.isTemplate = true
        return image
    }
}
