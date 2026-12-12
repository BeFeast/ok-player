import AppKit
import SwiftUI

extension PaletteRole {
    var swiftUI: Color { Color(nsColor: color) }

    /// The playback controls sit on a dark surface over video in both appearances.
    var overVideo: NSColor { NSColor.fromSRGB(srgb.dark) }

    /// Resolve the generated brand role in the drawing context's appearance.
    var color: NSColor {
        let value = srgb
        return NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            return NSColor.fromSRGB(dark ? value.dark : value.light)
        }
    }
}

extension NSColor {
    /// The vibrant dark window colour can be a low-alpha white. Replacing its
    /// alpha washes out the panel. Choose an explicit neutral tint per appearance.
    static func panelTint(opacity: CGFloat) -> NSColor {
        NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            return NSColor(srgbRed: dark ? 0.115 : 0.97, green: dark ? 0.115 : 0.97,
                           blue: dark ? 0.125 : 0.98, alpha: opacity)
        }
    }

    static func fromSRGB(_ value: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                blue: CGFloat(value & 0xFF) / 255, alpha: 1)
    }
}

/// Paints its bounds with one palette role.
final class PaletteSurface: NSView {
    let fill: PaletteRole

    init(fill: PaletteRole) {
        self.fill = fill
        super.init(frame: .zero)
    }
    required init?(coder: NSCoder) { fatalError("Use init(fill:)") }
    override func draw(_ dirtyRect: NSRect) {
        fill.color.setFill()
        bounds.fill()
    }
}

/// A rounded chrome surface with a palette fill and a one-point separator.
class PalettePanel: NSView {
    var fill: NSColor { didSet { coat?.fill = fill; needsDisplay = true } }
    var border: NSColor { didSet { coat?.border = border; needsDisplay = true } }
    private var coat: PanelCoat?
    private let radius: CGFloat

    init(fill: NSColor = PaletteRole.surface.color, border: NSColor = PaletteRole.borderSubtle.color, radius: CGFloat) {
        self.fill = fill
        self.border = border
        self.radius = radius
        super.init(frame: .zero)
    }

    required init?(coder: NSCoder) { fatalError("Use init(fill:border:radius:)") }

    override func draw(_ dirtyRect: NSRect) {
        guard coat == nil else { return }
        let rect = bounds.insetBy(dx: 0.5, dy: 0.5)
        let body = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
        effectiveAppearance.performAsCurrentDrawingAppearance {
            fill.setFill()
            body.fill()
            border.setStroke()
            body.lineWidth = 1 / (window?.backingScaleFactor ?? 1)
            body.stroke()
        }
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }
}

/// Use the system bezel so keyboard focus, disabled controls and default
/// actions match other sheets on the running version of macOS.
final class AccentButton: NSButton {
    init(label: String, target: AnyObject?, action: Selector?) {
        super.init(frame: .zero)
        title = label
        self.target = target
        self.action = action
        bezelStyle = .rounded
        bezelColor = .controlAccentColor
        setButtonType(.momentaryPushIn)
    }

    required init?(coder: NSCoder) { fatalError("Use init(label:target:action:)") }
}

/// Floating controls share a backdrop, separate from the interactive items.
/// Within-window blending samples the video, never the desktop behind it.
private final class PanelBackdrop: NSVisualEffectView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

extension PalettePanel {
    func installBackdrop(_ material: NSVisualEffectView.Material = .popover) {
        guard coat == nil else { return }
        let backdrop = PanelBackdrop(frame: bounds)
        backdrop.material = material
        backdrop.blendingMode = .withinWindow
        backdrop.state = .active
        backdrop.autoresizingMask = [.width, .height]
        backdrop.wantsLayer = true
        backdrop.layer?.cornerRadius = radius
        backdrop.layer?.cornerCurve = .continuous
        backdrop.layer?.masksToBounds = true
        backdrop.setAccessibilityElement(false)
        addSubview(backdrop, positioned: .below, relativeTo: nil)
        // A thin top coat preserves readable contrast even over bright frames.
        let coat = PanelCoat(fill: fill, border: border, radius: radius)
        coat.frame = bounds
        coat.autoresizingMask = [.width, .height]
        backdrop.addSubview(coat)
        self.coat = coat
    }
}

private final class PanelCoat: PalettePanel {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

/// A single heading inside a sheet. Keep the window title for accessibility
/// and the Window menu without printing it a second time above the content.
enum PlayerSheet {
    static func heading(_ label: NSTextField, symbol: String, in window: NSWindow) -> NSStackView {
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.backgroundColor = .windowBackgroundColor
        let icon = NSImageView()
        icon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        icon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 18, weight: .semibold)
        icon.contentTintColor = PaletteRole.link.color
        icon.setAccessibilityElement(false)
        label.font = .systemFont(ofSize: 20, weight: .bold)
        label.textColor = .labelColor
        let row = NSStackView(views: [icon, label])
        row.orientation = .horizontal
        row.alignment = .centerY
        row.spacing = 10
        return row
    }
}
