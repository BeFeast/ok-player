import AppKit
import SwiftUI

/// A per-installation choice of artwork and chrome, independent of the
/// session's Light / Dark / Auto setting. No library or account preference
/// is involved. Auto resolves in the drawing appearance of each window.
enum Riviera {
    static let key = "OKPlayerRivieraScope"
    static let azureKey = "OKPlayerAzureLight"
    /// Give existing Beta profiles and new users the Player III layout without
    /// writing a preference or replacing an explicit choice from an earlier build.
    static func registerDefaults(in defaults: UserDefaults) {
        defaults.register(defaults: [key: true])
    }

    static var enabled: Bool { UserDefaults.standard.bool(forKey: key) }
    static var azure: Bool { enabled && UserDefaults.standard.bool(forKey: azureKey) }

    static var ink: Color { PaletteRole.text.swiftUI }
    static var muted: Color { PaletteRole.textMuted.swiftUI }
    static var accent: Color { PaletteRole.accent.swiftUI }
    static var canvas: Color { PaletteRole.canvas.swiftUI }

    static func color(_ role: PaletteRole, dark: Bool, azure: Bool = Riviera.azure) -> NSColor {
        if azure && !dark {
            let rgb: UInt32 = switch role {
            case .canvas: 0xF1F7FF
            case .surface: 0xF8FBFF
            case .surfaceRaised, .onAccent: 0xFFFFFF
            case .text: 0x102C4C
            case .textMuted: 0x405D7B
            case .border: 0x607FA0
            case .borderSubtle: 0xC5DCF3
            case .accent: 0x006AC9
            case .selected: 0xD7EBFF
            case .focus: 0x0066BD
            case .link: 0x0059AE
            case .info: 0x27496D
            case .warning, .success, .danger: role.srgb.light
            }
            return .fromSRGB(rgb)
        }
        let pair: (riviera: UInt32, scope: UInt32)
        switch role {
        case .canvas: pair = (0xF9FCFB, 0x23152F)
        case .surface: pair = (0xF4F9F8, 0x2E233B)
        case .surfaceRaised: pair = (0xE7F3F1, 0x413750)
        case .text: pair = (0x102E3A, 0xFFF8F4)
        case .textMuted: pair = (0x526971, 0xE6D9ED)
        case .border: pair = (0x688C8F, 0x9D89A6)
        case .borderSubtle: pair = (0xB9D6D7, 0x52415E)
        case .accent: pair = (0x006F73, 0xFFD2B2)
        case .onAccent: pair = (0xFFFFFF, 0x351A20)
        case .selected: pair = (0xDFEEEE, 0x52415E)
        case .focus: pair = (0x147C7B, 0xFFB381)
        case .link: pair = (0x065B61, 0xFFE7D4)
        case .info: pair = (0x106369, 0xF1C9F3)
        case .warning, .success, .danger: pair = (role.srgb.light, role.srgb.dark)
        }
        return .fromSRGB(dark ? pair.scope : pair.riviera)
    }
}

extension PaletteRole {
    var swiftUI: Color { Color(nsColor: color) }

    /// Text drawn directly over a video frame needs light ink in either mode.
    var overVideo: NSColor { NSColor.fromSRGB(srgb.dark) }

    /// The panel under the controls can follow the window independently of
    /// the title and pin, which are drawn directly over the movie.
    var transport: NSColor { Riviera.enabled ? color : overVideo }

    /// Capture only the local preference. Keep the drawing appearance dynamic.
    var color: NSColor {
        let value = srgb
        let studio = Riviera.enabled
        return NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            if studio { return Riviera.color(self, dark: dark) }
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

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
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
