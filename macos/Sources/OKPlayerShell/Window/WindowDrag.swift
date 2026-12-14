import AppKit

/// A primary-button press on a player surface that may become a window move (#1012).
/// The press stays a click until the pointer travels `threshold` points; from
/// then on the window follows the pointer, and the release is not a click.
struct WindowDrag {
    /// The Mini-Player's drag threshold, so both presentations feel the same.
    static let threshold: CGFloat = 6

    let start: CGPoint
    let frame: CGRect
    private(set) var moved = false

    init(start: CGPoint, frame: CGRect) {
        self.start = start
        self.frame = frame
    }

    /// The window origin for the pointer at `point` (screen coordinates), or nil
    /// while the press has not yet travelled far enough to be a drag.
    mutating func origin(at point: CGPoint) -> CGPoint? {
        let delta = CGPoint(x: point.x - start.x, y: point.y - start.y)
        if !moved {
            guard hypot(delta.x, delta.y) >= Self.threshold else { return nil }
            moved = true
        }
        return CGPoint(x: frame.origin.x + delta.x, y: frame.origin.y + delta.y)
    }

    static func screenPoint(of event: NSEvent, in window: NSWindow) -> CGPoint {
        // Windowless CGEvents already carry screen coordinates.
        event.window == nil && event.windowNumber != window.windowNumber
            ? event.locationInWindow : window.convertPoint(toScreen: event.locationInWindow)
    }

    mutating func move(window: NSWindow, to point: CGPoint, onBegin: () -> Void) {
        let began = !moved
        guard var target = origin(at: point) else { return }
        if began { onBegin() }
        // Keep the window top below the menu bar on the pointer's display.
        if let area = (NSScreen.screens.first { $0.frame.contains(point) } ?? window.screen)?.visibleFrame {
            target.y = min(target.y, area.maxY - window.frame.height)
        }
        window.setFrameOrigin(target)
    }
}
