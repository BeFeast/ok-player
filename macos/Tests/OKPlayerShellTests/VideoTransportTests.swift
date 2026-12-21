import AppKit
import XCTest
@testable import OKPlayerShell

final class VideoTransportTests: XCTestCase {
    /// A paused video has working controls before the first pointer movement.
    func testVolumeAndDurationAreAvailableWithoutHoverOrClick() throws {
        _ = NSApplication.shared
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = decoded.result else { return XCTFail("Missing transport") }
        let osc = TransportOverlay(hideTimer: ManualHideTimer())
        let frame = NSRect(x: 0, y: 0, width: 1190, height: 720)
        let window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        osc.frame = root.bounds
        root.addSubview(osc)
        osc.query = { _ in view }
        osc.mediaTitle = { "The Blue Planet" }
        let state = SessionSnapshot(status: .paused, source: MediaSource(kind: .local, location: "film.mkv"))
        osc.sessionChanged(state)
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(osc.titleLabel.stringValue, "The Blue Planet")
        XCTAssertFalse(osc.titleLabel.isHiddenOrHasHiddenAncestor)
        XCTAssertTrue(osc.panel.bounds.contains(osc.titleLabel.frame))
        XCTAssertEqual(osc.titleLabel.frame.minX, osc.detailLabel.frame.minX, accuracy: 1)
        XCTAssertGreaterThanOrEqual(osc.titleLabel.frame.minY, osc.detailLabel.frame.maxY)
        XCTAssertEqual(osc.trailingLabel.title, view.total)
        osc.trailingLabel.performClick(nil)
        XCTAssertEqual(osc.trailingLabel.title, view.remaining)
        osc.trailingLabel.performClick(nil)
        XCTAssertEqual(osc.trailingLabel.title, view.total)
        for control in [osc.volumeSlider, osc.volumeReadout] as [NSView] {
            XCTAssertTrue(control.isDescendant(of: osc.panel))
            XCTAssertFalse(control.isHiddenOrHasHiddenAncestor)
            let area = control.convert(control.bounds, to: osc.panel)
            XCTAssertFalse(area.isEmpty)
            XCTAssertTrue(osc.panel.bounds.contains(area))
            XCTAssertGreaterThan(area.minX, osc.playButton.frame.maxX)
        }
    }
}
