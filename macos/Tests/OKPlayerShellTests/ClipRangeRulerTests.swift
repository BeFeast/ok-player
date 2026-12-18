import AppKit
import XCTest
@testable import OKPlayerShell

final class ClipRangeRulerTests: XCTestCase {
    @MainActor
    private func drag(_ ruler: ClipRangeRuler, from: CGFloat, to: CGFloat,
                      modifiers: NSEvent.ModifierFlags = []) throws {
        let window = try XCTUnwrap(ruler.window)
        window.layoutIfNeeded()
        func pointer(_ type: NSEvent.EventType, at x: CGFloat) throws -> NSEvent {
            let location = ruler.convert(NSPoint(x: x, y: ruler.bounds.midY), to: nil)
            return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: location, modifierFlags: modifiers,
                                                     timestamp: 0, windowNumber: window.windowNumber,
                                                     context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
        }
        ruler.mouseDown(with: try pointer(.leftMouseDown, at: from))
        ruler.mouseDragged(with: try pointer(.leftMouseDragged, at: to))
        ruler.mouseUp(with: try pointer(.leftMouseUp, at: to))
    }

    @MainActor
    func testDrawingEitherDirectionUsesTheSessionLabelsAndValidation() throws {
        _ = NSApplication.shared
        var view = ClipExportView(sourceEligible: true, sourceDuration: 100, evaluatedStartSeconds: 0,
                                  evaluatedEndSeconds: 10, rangeReady: true)
        var queries: [[String]] = []
        let panel = ClipExportPanel(initialView: view, queryView: { a, b, _ in
            guard let a, let b else { return nil }
            queries.append([a, b])
            view.evaluatedStartSeconds = Double(a)
            view.evaluatedEndSeconds = Double(b)
            view.evaluatedStartLabel = "00:25"
            view.evaluatedEndLabel = "01:15"
            view.rangeReady = queries.count == 1
            view.rangeReason = "Outside the allowed duration"
            return view
        }, dispatchAction: { _ in .dismissed })
        panel.window.layoutIfNeeded()
        let ruler = panel.ruler
        let quarter = ruler.track.width / 4
        try drag(ruler, from: ruler.track.midX + quarter, to: ruler.track.midX - quarter)
        XCTAssertEqual(queries, [["25.000000", "75.000000"]])
        XCTAssertEqual(panel.startField.stringValue, "00:25")
        XCTAssertEqual(panel.endField.stringValue, "01:15")
        XCTAssertTrue(panel.exportButton.isEnabled)
        try drag(ruler, from: ruler.track.midX, to: ruler.track.maxX, modifiers: .option)
        XCTAssertEqual(queries.last, ["50.000000", "100.000000"])
        XCTAssertEqual(panel.rangeHintLabel.stringValue, view.rangeReason)
        XCTAssertFalse(panel.exportButton.isEnabled)
    }

    @MainActor
    func testShortClipOnLongTimelineCanMoveAndTrimEitherHandleIndependently() throws {
        _ = NSApplication.shared
        var view = ClipExportView(sourceEligible: true, sourceDuration: 7200, evaluatedStartSeconds: 3600,
                                  evaluatedEndSeconds: 3602, rangeReady: true)
        let panel = ClipExportPanel(initialView: view, queryView: { a, b, _ in
            view.evaluatedStartSeconds = a.flatMap { Double($0) }
            view.evaluatedEndSeconds = b.flatMap { Double($0) }
            return view
        }, dispatchAction: { _ in .dismissed })
        let ruler = panel.ruler
        panel.window.layoutIfNeeded()
        let a = try XCTUnwrap(ruler.subviews.first { $0.accessibilityLabel() == "Clip start A" })
        let span = try XCTUnwrap(ruler.subviews.first { $0.accessibilityLabel() == "Move clip range" })
        let b = try XCTUnwrap(ruler.subviews.first { $0.accessibilityLabel() == "Clip end B" })
        XCTAssertLessThanOrEqual(a.frame.maxX, span.frame.minX)
        XCTAssertLessThanOrEqual(span.frame.maxX, b.frame.minX)
        XCTAssertGreaterThanOrEqual(span.frame.width, 12)
        let step = ruler.track.width / 100
        try drag(ruler, from: a.frame.midX, to: a.frame.midX - step, modifiers: .shift)
        XCTAssertEqual(view.evaluatedStartSeconds, 3592.8)
        XCTAssertEqual(view.evaluatedEndSeconds, 3602)
        try drag(ruler, from: b.frame.midX, to: b.frame.midX + step)
        XCTAssertEqual(view.evaluatedStartSeconds, 3592.8)
        XCTAssertEqual(view.evaluatedEndSeconds, 3674)
        try drag(ruler, from: span.frame.midX, to: ruler.bounds.maxX + 100)
        XCTAssertEqual(view.evaluatedStartSeconds, 7118.8)
        XCTAssertEqual(view.evaluatedEndSeconds, 7200)
        try drag(ruler, from: span.frame.midX, to: -100)
        XCTAssertEqual(view.evaluatedStartSeconds, 0)
        XCTAssertEqual(view.evaluatedEndSeconds, 81.2)
    }

    @MainActor
    func testFocusArrowKeysAndAccessibilityUseFrameStepsAndRespectBusyOrChangedMedia() throws {
        _ = NSApplication.shared
        let steps = ClipFrameSteps(fps: 24, nextStart: "00:02.041667", previousEnd: "00:04.958333")
        var view = ClipExportView(sourceEligible: true, sourceDuration: 12, defaultStartLabel: "00:02",
                                  defaultEndLabel: "00:05", evaluatedStartSeconds: 2, evaluatedEndSeconds: 5,
                                  rangeReady: true, sourceGeneration: 3, frameSteps: steps)
        let panel = ClipExportPanel(initialView: view, queryView: { _, _, _ in view }, dispatchAction: { _ in .dismissed })
        panel.window.layoutIfNeeded()
        let ruler = panel.ruler
        let a = try XCTUnwrap(ruler.subviews.first { $0.accessibilityLabel() == "Clip start A" })
        let b = try XCTUnwrap(ruler.subviews.first { $0.accessibilityLabel() == "Clip end B" })
        XCTAssertTrue(panel.window.makeFirstResponder(a))
        let right = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                                    timestamp: 0, windowNumber: panel.window.windowNumber,
                                                    context: nil, characters: "", charactersIgnoringModifiers: "",
                                                    isARepeat: false, keyCode: 124))
        a.keyDown(with: right)
        XCTAssertEqual(panel.startField.stringValue, steps.nextStart)
        XCTAssertTrue(b.accessibilityPerformDecrement())
        XCTAssertEqual(panel.endField.stringValue, steps.previousEnd)
        view.job = ClipExportJobView(state: .running, requestedStartSeconds: 2, requestedEndSeconds: 5)
        panel.refreshFromSession()
        XCTAssertFalse(a.accessibilityPerformIncrement())
        try drag(ruler, from: ruler.track.midX, to: ruler.track.maxX)
        XCTAssertEqual(panel.endField.stringValue, steps.previousEnd)
        view.job = ClipExportJobView()
        view.sourceGeneration = 4
        panel.refreshFromSession()
        XCTAssertFalse(b.accessibilityPerformDecrement())
        XCTAssertFalse(a.acceptsFirstResponder)
    }
}
