import AppKit

/// The app draws its own background so that the player and sheets also have
/// the correct appearance when captured without the system window frame.
final class PlayerCanvas: NSView {
    override func draw(_ dirtyRect: NSRect) {
        Self.drawCanvas(in: bounds, appearance: effectiveAppearance)
    }

    static func drawCanvas(in bounds: NSRect, appearance: NSAppearance) {
        appearance.performAsCurrentDrawingAppearance {
            let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            if Riviera.enabled {
                Riviera.color(.canvas, dark: dark).setFill()
                bounds.fill()
                return
            }
            let base = dark ? NSColor(srgbRed: 0.035, green: 0.078, blue: 0.165, alpha: 1)
                            : NSColor(srgbRed: 0.961, green: 0.973, blue: 1, alpha: 1)
            let shade = dark ? NSColor(srgbRed: 0.063, green: 0.141, blue: 0.286, alpha: 1)
                             : NSColor(srgbRed: 0.910, green: 0.945, blue: 1, alpha: 1)
            NSGradient(starting: shade, ending: base)?.draw(in: bounds, angle: -72)
        }
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }
}
