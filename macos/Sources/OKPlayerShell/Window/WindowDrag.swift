import AppKit
import SwiftUI

/// Only uncovered parts of a SwiftUI layout opt into window movement. Let
/// SwiftUI resolve its buttons and fields first, including borderless ones
/// that share a single hosting view with the rest of the page.
struct WindowDragBackground: NSViewRepresentable {
    final class Surface: NSView {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    }

    func makeNSView(context: Context) -> Surface { Surface(frame: .zero) }
    func updateNSView(_ view: Surface, context: Context) {}
}

/// A large clickable picture that also moves the window, like the video does.
/// A SwiftUI button fires on release even after a drag, because the window
/// travels along and keeps the pointer inside the button.
struct WindowDragArea: NSViewRepresentable {
    let click: () -> Void

    final class Surface: NSView {
        var click: () -> Void = {}
        private var drag: WindowDrag?

        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        override func mouseDown(with event: NSEvent) {
            drag = nil
            guard let window else { return }
            if event.modifierFlags.contains(.control) {
                // A Control-click asks for the context menu, like a right click.
                if let press = NSEvent.mouseEvent(with: .rightMouseDown, location: event.locationInWindow,
                                                  modifierFlags: [], timestamp: event.timestamp,
                                                  windowNumber: event.windowNumber, context: nil,
                                                  eventNumber: event.eventNumber, clickCount: 1, pressure: 1) {
                    rightMouseDown(with: press)
                }
                return
            }
            drag = WindowDrag(start: WindowDrag.screenPoint(of: event, in: window), frame: window.frame)
        }

        override func mouseDragged(with event: NSEvent) {
            guard var current = drag, let window else { return }
            let allowed = (window as? PlayerWindow)?.canDragByContent() ?? false
            current.move(window: window, to: WindowDrag.screenPoint(of: event, in: window), allowed: allowed) {}
            drag = current
        }

        override func mouseUp(with event: NSEvent) {
            guard let finished = drag else { return }
            drag = nil
            if !finished.moved, bounds.contains(convert(event.locationInWindow, from: nil)) { click() }
        }
    }

    func makeNSView(context: Context) -> Surface { Surface(frame: .zero) }
    func updateNSView(_ view: Surface, context: Context) { view.click = click }
}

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

    mutating func move(window: NSWindow, to point: CGPoint, allowed: Bool, onBegin: () -> Void) {
        let began = !moved
        guard var target = origin(at: point) else { return }
        if began { onBegin() }
        // Even a fullscreen drag on the video must cancel the click pair.
        guard allowed else { return }
        // Keep the window top below the menu bar on the pointer's display.
        if let area = (NSScreen.screens.first { $0.frame.contains(point) } ?? window.screen)?.visibleFrame {
            target.y = min(target.y, area.maxY - window.frame.height)
        }
        window.setFrameOrigin(target)
    }
}

/// The normal window and Mini-Player use the same inner border and anchors.
/// Native resize handles outside the content stay with AppKit.
struct WindowEdges: OptionSet {
    let rawValue: Int
    static let left = Self(rawValue: 1)
    static let right = Self(rawValue: 2)
    static let bottom = Self(rawValue: 4)
    static let top = Self(rawValue: 8)

    var cursor: NSCursor {
        if #available(macOS 15.0, *) {
            if contains(.left) && contains(.top) || contains(.right) && contains(.bottom) {
                return .frameResize(position: .topLeft, directions: .all)
            }
            if contains(.right) && contains(.top) || contains(.left) && contains(.bottom) {
                return .frameResize(position: .topRight, directions: .all)
            }
        }
        return contains(.left) || contains(.right) ? .resizeLeftRight : .resizeUpDown
    }

    static let grab: CGFloat = 8

    static func at(_ point: CGPoint, in bounds: CGRect) -> Self {
        guard bounds.contains(point) else { return [] }
        var edges: Self = []
        if point.x < bounds.minX + grab { edges.insert(.left) }
        if point.x > bounds.maxX - grab { edges.insert(.right) }
        if point.y < bounds.minY + grab { edges.insert(.bottom) }
        if point.y > bounds.maxY - grab { edges.insert(.top) }
        return edges
    }

    func proposal(from old: CGRect, delta: CGPoint) -> CGSize {
        let width = old.width + (contains(.left) ? -delta.x : contains(.right) ? delta.x : 0)
        let height = old.height + (contains(.bottom) ? -delta.y : contains(.top) ? delta.y : 0)
        return CGSize(width: width, height: height)
    }

    func anchored(_ size: CGSize, to old: CGRect) -> CGRect {
        let x = contains(.left) ? old.maxX - size.width
            : contains(.right) ? old.minX : old.midX - size.width / 2
        let y = contains(.bottom) ? old.maxY - size.height
            : contains(.top) ? old.minY : old.midY - size.height / 2
        return CGRect(origin: CGPoint(x: x, y: y), size: size)
    }
}
