import AppKit

/// Which view AppKit hands a drag to, worked out the way AppKit does it: from the
/// deepest view under the pointer up to the first view registered for any type the
/// drag carries. A text view, an editable image view or a hosting view that
/// registered for strings would take a Finder drag before the window's drop target
/// sees it, so the checks look at every registered type, not only file URLs.
enum DropRouting {
    /// What a Finder drag of files or folders puts on the drag pasteboard.
    static let finderFileTypes: [NSPasteboard.PasteboardType] = [
        .fileURL, .init("NSFilenamesPboardType"), .URL, .string,
    ]

    /// The view a drag carrying `types` lands on at `point` (window coordinates), or
    /// `nil` when no view under the point takes it.
    static func destination(in root: NSView, atWindowPoint point: NSPoint,
                            carrying types: [NSPasteboard.PasteboardType] = finderFileTypes) -> NSView? {
        let local = root.convert(point, from: nil)
        let probe = root.superview.map { root.convert(local, to: $0) }
            ?? NSPoint(x: local.x + root.frame.minX, y: local.y + root.frame.minY)
        var view = root.hitTest(probe)
        let carried = Set(types)
        while let current = view {
            if !carried.isDisjoint(with: current.registeredDraggedTypes) { return current }
            view = current.superview
        }
        return nil
    }

    /// Points on a `grid` × `grid` lattice over `root` (window coordinates) where a
    /// drag does not land on `target`, with the view that takes it instead.
    static func misroutes(in root: NSView, target: NSView, grid: Int = 7,
                          carrying types: [NSPasteboard.PasteboardType] = finderFileTypes) -> [(NSPoint, NSView?)] {
        let bounds = root.bounds.insetBy(dx: 2, dy: 2)
        guard grid > 0, !bounds.isEmpty else { return [] }
        var misses: [(NSPoint, NSView?)] = []
        for row in 0..<grid {
            for column in 0..<grid {
                let local = NSPoint(x: bounds.minX + bounds.width * (CGFloat(column) + 0.5) / CGFloat(grid),
                                    y: bounds.minY + bounds.height * (CGFloat(row) + 0.5) / CGFloat(grid))
                let point = root.convert(local, to: nil)
                let hit = destination(in: root, atWindowPoint: point, carrying: types)
                if hit !== target { misses.append((point, hit)) }
            }
        }
        return misses
    }

    /// One line per misrouted point, for a failure message.
    static func describe(_ misses: [(NSPoint, NSView?)]) -> String {
        misses.prefix(6).map { point, view in
            "(\(Int(point.x)), \(Int(point.y))) → \(view.map { String(describing: type(of: $0)) } ?? "nothing")"
        }.joined(separator: "; ")
    }
}
