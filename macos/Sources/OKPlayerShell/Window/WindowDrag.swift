import AppKit

/// A primary-button press on the video that may become a window move (#1012).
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
}
