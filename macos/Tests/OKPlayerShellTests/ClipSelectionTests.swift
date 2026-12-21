import AppKit
import XCTest
@testable import OKPlayerShell

@MainActor
final class ClipSelectionTests: XCTestCase {
    func testMarkSurvivesPreviewCacheChangeButNotReopeningTheSameMovie() {
        _ = NSApplication.shared
        let app = PlayerApp()
        var preview = SeekDetailsView(duration: 120, sourceGeneration: 1)
        var clip = ClipExportView(sourceEligible: true, sourceDuration: 120, sourceGeneration: 4)
        app.osc.querySeekDetails = { preview }
        app.osc.scrubber.queryClip = { clip }
        app.osc.refreshSeekDetails()
        app.osc.scrubber.clipIn = (4, 30, 0.25)
        XCTAssertTrue(app.hasClipStart)
        preview.sourceGeneration = 2
        app.osc.refreshSeekDetails()
        XCTAssertTrue(app.hasClipStart)
        clip.sourceGeneration = 5
        XCTAssertFalse(app.hasClipStart)
    }

    func testOptionDragUsesClipGenerationAndDiscardsGestureAcrossReopen() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        app.osc.querySeekDetails = { SeekDetailsView(duration: 120, sourceGeneration: 1) }
        app.osc.refreshSeekDetails()
        let bar = app.osc.scrubber
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 414, height: 30),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        bar.removeFromSuperview()
        window.contentView = bar
        bar.isEnabled = true
        var clip = ClipExportView(sourceEligible: true, sourceDuration: 120, sourceGeneration: 4)
        bar.queryClip = { clip }
        var generations: [UInt64] = []
        var selections: [ClosedRange<Double>] = []
        bar.onClipDrag = { generation, seconds in
            generations.append(generation)
            selections.append(seconds)
        }
        func pointer(_ type: NSEvent.EventType, _ fraction: CGFloat) throws -> NSEvent {
            let x = ScrubberView.inset + fraction * (bar.bounds.width - 2 * ScrubberView.inset)
            let point = bar.convert(NSPoint(x: x, y: bar.bounds.midY), to: nil)
            return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: .option,
                                                    timestamp: 0, windowNumber: window.windowNumber,
                                                    context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
        }
        bar.mouseDown(with: try pointer(.leftMouseDown, 0.75))
        bar.mouseDragged(with: try pointer(.leftMouseDragged, 0.5))
        bar.mouseUp(with: try pointer(.leftMouseUp, 0.25))
        XCTAssertEqual(generations, [4])
        XCTAssertEqual(selections, [30.0...90.0])

        bar.mouseDown(with: try pointer(.leftMouseDown, 0.25))
        clip.sourceGeneration = 5
        bar.mouseUp(with: try pointer(.leftMouseUp, 0.75))
        XCTAssertEqual(generations, [4])
        XCTAssertFalse(bar.isPressed)
    }
}
