import AppKit

/// A visual cue only. AppKit still owns the cursor, hit testing and live resize.
final class WindowResizeHighlight: NSView {
    private(set) var segment: NSRect = .zero

    func install(in root: NSView) {
        frame = root.bounds
        autoresizingMask = [.width, .height]
        isHidden = true
        root.addSubview(self)
        // Track the host even when the cue itself is hidden.
        root.addTrackingArea(NSTrackingArea(rect: .zero,
            options: [.inVisibleRect, .activeInKeyWindow, .mouseMoved, .mouseEnteredAndExited],
            owner: self, userInfo: nil))
        for name in [NSWindow.didResignKeyNotification, NSWindow.willStartLiveResizeNotification,
                     NSWindow.willEnterFullScreenNotification, NSWindow.willBeginSheetNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(clearForWindowChange(_:)), name: name, object: root.window)
        }
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    @objc private func clearForWindowChange(_ notification: Notification) { clear() }

    func clear() {
        if !isHidden { isHidden = true }
    }

    override func mouseExited(with event: NSEvent) { clear() }
    override func mouseEntered(with event: NSEvent) { mouseMoved(with: event) }

    override func mouseMoved(with event: NSEvent) {
        guard let window = window as? PlayerWindow, window.styleMask.contains(.resizable),
              !window.isInFullscreen, !window.isMiniPlayer, !window.isCompactMusic,
              window.attachedSheet == nil, !inLiveResize else { clear(); return }
        let p = convert(event.locationInWindow, from: nil)
        let w = bounds.width, h = bounds.height
        let dx = min(p.x, w - p.x), dy = min(p.y, h - p.y)
        // Stay close to the native edge. A full square in the corner would
        // also light up over the traffic lights.
        guard min(dx, dy) >= 0, min(dx, dy) <= 4 else { clear(); return }
        let corner: CGFloat = 26
        let next: NSRect
        if max(dx, dy) <= corner {
            next = NSRect(x: p.x < w / 2 ? 0 : w - corner, y: p.y < h / 2 ? 0 : h - corner,
                          width: corner, height: corner)
        } else if dx < dy {
            next = NSRect(x: p.x < w / 2 ? 0 : w - 4, y: corner, width: 4, height: h - 2 * corner)
        } else {
            next = NSRect(x: corner, y: p.y < h / 2 ? 0 : h - 4, width: w - 2 * corner, height: 4)
        }
        guard isHidden || next != segment else { return }
        segment = next
        isHidden = false
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        NSBezierPath(rect: segment).addClip()
        let stroke: CGFloat = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast ? 3 : 2
        let outline = NSBezierPath(roundedRect: bounds.insetBy(dx: stroke / 2, dy: stroke / 2),
                                   xRadius: 14, yRadius: 14)
        outline.lineWidth = stroke
        NSColor.controlAccentColor.setStroke()
        outline.stroke()
    }
}
