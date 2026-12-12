import AppKit

/// The app draws its own background so that the player and sheets also have
/// the correct appearance when captured without the system window frame.
final class PlayerCanvas: NSView {
    override func draw(_ dirtyRect: NSRect) {
        Self.drawCanvas(in: bounds, appearance: effectiveAppearance)
    }

    static func drawCanvas(in bounds: NSRect, appearance: NSAppearance) {
        appearance.performAsCurrentDrawingAppearance {
            NSColor.windowBackgroundColor.setFill()
            bounds.fill()
        }
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }
}
