import AppKit

/// Pointer geometry only. Each proposed A–B range goes through the session, including
/// short or overlong ranges that can still be corrected by dragging a handle.
@MainActor
final class ClipRangeRuler: NSView {
    private enum Part { case start, span, end }
    private struct Drag {
        let part: Part?
        let origin: CGFloat
        let range: ClosedRange<Double>?
        let fine: Bool
    }

    private final class Grip: NSView {
        let part: Part
        var enabled = false
        var adjust: ((Bool) -> Bool)?

        init(_ part: Part, label: String) {
            self.part = part
            super.init(frame: .zero)
            setAccessibilityElement(true)
            setAccessibilityLabel(label)
            setAccessibilityRole(.slider)
            focusRingType = .exterior
        }

        required init?(coder: NSCoder) { fatalError("Use init(_:label:)") }
        override var acceptsFirstResponder: Bool { enabled }

        override func drawFocusRingMask() {
            NSBezierPath(roundedRect: bounds, xRadius: 4, yRadius: 4).fill()
        }

        override var focusRingMaskBounds: NSRect { bounds }

        override func draw(_ dirtyRect: NSRect) {
            let accent = enabled ? NSColor.controlAccentColor : NSColor.disabledControlTextColor
            if part == .span {
                accent.withAlphaComponent(0.28).setFill()
                bounds.insetBy(dx: 0, dy: 4).fill()
                return
            }
            accent.setFill()
            NSBezierPath(roundedRect: bounds, xRadius: 4, yRadius: 4).fill()
            let letter: NSString = part == .start ? "A" : "B"
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 11, weight: .bold), .foregroundColor: NSColor.white,
            ]
            let size = letter.size(withAttributes: attrs)
            letter.draw(at: NSPoint(x: bounds.midX - size.width / 2, y: bounds.midY - size.height / 2),
                        withAttributes: attrs)
        }

        override func keyDown(with event: NSEvent) {
            switch KeyPress(event: event)?.key {
            case "Left", "Down": _ = accessibilityPerformDecrement()
            case "Right", "Up": _ = accessibilityPerformIncrement()
            default: super.keyDown(with: event)
            }
        }

        override func accessibilityPerformIncrement() -> Bool { enabled && adjust?(true) == true }
        override func accessibilityPerformDecrement() -> Bool { enabled && adjust?(false) == true }
    }

    var onChange: ((Double, Double) -> Void)?
    var onStep: ((_ start: Bool, _ forward: Bool) -> Bool)?
    private let start = Grip(.start, label: "Clip start A")
    private let span = Grip(.span, label: "Move clip range")
    private let end = Grip(.end, label: "Clip end B")
    private var duration = 0.0
    private var selection: ClosedRange<Double>?
    private var enabled = false
    private var drag: Drag?
    private let inset: CGFloat = 24
    var track: NSRect { bounds.insetBy(dx: inset, dy: 5) }

    init() {
        super.init(frame: .zero)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Selected clip range")
        setAccessibilityElement(true)
        toolTip = "Drag A or B to trim. Shift-drag for precision. Option-drag anywhere to replace the range."
        for grip in [start, span, end] {
            let part = grip.part
            grip.adjust = { [weak self] forward in self?.nudge(part, forward: forward) ?? false }
            grip.setAccessibilityHelp(part == .span ? "Move by one second" : "Adjust by one frame when available, otherwise one second")
            addSubview(grip)
        }
    }

    required init?(coder: NSCoder) { fatalError("Use init()") }

    func update(_ view: ClipExportView, editable: Bool) {
        let active = view.job.state.isActive
        let total = view.sourceDuration ?? 0
        isHidden = !view.sourceEligible || !total.isFinite || total <= 0
        enabled = !isHidden && editable && !active
        if !enabled || total != duration { drag = nil }
        duration = total
        selection = nil
        setAccessibilityValue(nil)
        if !isHidden, let a = active ? view.job.requestedStartSeconds : view.evaluatedStartSeconds,
           let b = active ? view.job.requestedEndSeconds : view.evaluatedEndSeconds,
           a.isFinite, b.isFinite, a >= 0, a <= b, a <= total {
            selection = a...min(b, total)
            if active || view.rangeReady {
                setAccessibilityValue(String(format: "%.2f to %.2f of %.2f seconds", a, b, total))
            }
        }
        for grip in [start, span, end] {
            grip.isHidden = selection == nil
            grip.enabled = enabled && selection != nil
            grip.setAccessibilityEnabled(grip.enabled)
            if let selection {
                let value = grip === end ? selection.upperBound : selection.lowerBound
                grip.setAccessibilityValue(NSNumber(value: value))
                grip.setAccessibilityValueDescription(String(format: "%.3f seconds", value))
            }
            grip.needsDisplay = true
        }
        needsLayout = true
        needsDisplay = true
        window?.invalidateCursorRects(for: self)
    }

    override func layout() {
        super.layout()
        guard let selection, track.width > 0 else { return }
        let left = track.minX + track.width * CGFloat(selection.lowerBound / duration)
        let right = track.minX + track.width * CGFloat(selection.upperBound / duration)
        // Outboard handles leave a movable middle even for a sub-pixel clip.
        start.frame = NSRect(x: left - inset, y: 1, width: 18, height: bounds.height - 2)
        span.frame = NSRect(x: left - 6, y: 1, width: right - left + 12, height: bounds.height - 2)
        end.frame = NSRect(x: right + 6, y: 1, width: 18, height: bounds.height - 2)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard track.width > 0 else { return }
        NSColor.labelColor.withAlphaComponent(0.07).setFill()
        NSBezierPath(roundedRect: track, xRadius: 5, yRadius: 5).fill()
        NSColor.labelColor.withAlphaComponent(0.3).setFill()
        for index in 1..<50 {
            let x = track.minX + track.width * CGFloat(index) / 50
            let height: CGFloat = index.isMultiple(of: 5) ? 12 : 5
            NSRect(x: x.rounded(), y: track.midY - height / 2, width: 1, height: height).fill()
        }
    }

    override func resetCursorRects() {
        guard enabled else { return }
        addCursorRect(bounds, cursor: .crosshair)
        guard selection != nil else { return }
        addCursorRect(span.frame, cursor: .openHand)
        for grip in [start, end] { addCursorRect(grip.frame, cursor: .resizeLeftRight) }
    }

    // The grips take keyboard and accessibility focus. The parent tracks one
    // continuous pointer gesture even when the pointer moves outside a grip.
    override func hitTest(_ point: NSPoint) -> NSView? { super.hitTest(point) == nil ? nil : self }

    override func mouseDown(with event: NSEvent) {
        guard enabled, track.width > 0 else { return }
        let point = convert(event.locationInWindow, from: nil)
        let grip = event.modifierFlags.contains(.option) ? nil : [start, span, end].first {
            !$0.isHidden && $0.frame.contains(point)
        }
        window?.makeFirstResponder(grip)
        drag = Drag(part: grip?.part, origin: point.x, range: selection, fine: event.modifierFlags.contains(.shift))
    }

    override func mouseDragged(with event: NSEvent) {
        guard let drag, enabled, track.width > 0 else { return }
        let x = convert(event.locationInWindow, from: nil).x
        let delta = Double((x - drag.origin) / track.width) * duration * (drag.fine ? 0.1 : 1)
        if let part = drag.part, let range = drag.range {
            move(part, range: range, delta: delta)
        } else {
            let a = duration * TrackGeometry.fraction(atX: Double(drag.origin), width: Double(bounds.width), inset: Double(inset))
            let b = min(duration, max(0, a + delta))
            onChange?(min(a, b), max(a, b))
        }
    }

    override func mouseUp(with event: NSEvent) { drag = nil }

    private func nudge(_ part: Part, forward: Bool) -> Bool {
        guard enabled, let selection else { return false }
        if part != .span, let onStep { return onStep(part == .start, forward) }
        return move(part, range: selection, delta: forward ? 1 : -1)
    }

    @discardableResult
    private func move(_ part: Part, range: ClosedRange<Double>, delta: Double) -> Bool {
        let a = range.lowerBound, b = range.upperBound
        let shifted: ClosedRange<Double>
        switch part {
        case .start: shifted = max(0, min(a + delta, b))...b
        case .end: shifted = a...min(duration, max(a, b + delta))
        case .span:
            let offset = max(-a, min(delta, duration - b))
            shifted = (a + offset)...(b + offset)
        }
        guard shifted != selection, let onChange else { return false }
        onChange(shifted.lowerBound, shifted.upperBound)
        return true
    }
}
